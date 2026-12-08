//! The newest release of makiba (Issue 1588), which the screen names before the person updates:
//! what they type and approve is then that release, never one not named yet.
//!
//! - Only a `makibad` whose door can upgrade it reads (`can_upgrade` of `dispatcher_started`). At
//!   its start and then once a day, on a thread of its own (one at a time, its result written by
//!   the loop's thread, the child killed at makibad's stop), it reads the manifest the installer
//!   reads for the latest release: `latest/download/manifest.json` under `MAKIBA_RELEASES_URL`,
//!   else under the releases of makiba, with `curl`, else `wget`.
//! - `release_read` is written when the version differs from the one this start wrote last. A
//!   read that fails (no program, an answer over the bound, no `X.Y.Z`) gives no version: it is
//!   written only after one that gave a version.
//!
//! Nothing is downloaded or installed here.

use super::gh::{GhError, run_gh_tail};
use crate::db::Result;
use crate::db::writer::{NewEvent, StateWriter};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Test seam: the time between two reads, in milliseconds.
pub const INTERVAL_ENV: &str = "MAKIBA_RELEASE_READ_INTERVAL_MS";
const EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// The releases of makiba, as `scripts/install.sh` names them.
const RELEASES: &str = "https://github.com/suisya-systems/makiba/releases";
/// The most of an answer that is read; a longer one is no manifest.
const BOUND: usize = 64 * 1024;

struct Job {
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    rx: Receiver<Option<String>>,
}

pub struct Release {
    /// The manifest of the latest release; `None` when this `makibad` reads none.
    manifest: Option<String>,
    interval: Duration,
    next: Instant,
    job: Option<Job>,
    /// What the last read that ended gave, `None` also before the first one.
    latest: Option<String>,
    /// The version this start wrote last, `None` also before the first write. While it differs
    /// from `latest`, the write is tried again on each pass: the next read may be a day away.
    written: Option<String>,
}

impl Release {
    pub fn from_env(can_upgrade: bool) -> Release {
        let releases = std::env::var("MAKIBA_RELEASES_URL")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| RELEASES.into());
        let interval = std::env::var(INTERVAL_ENV)
            .ok()
            .and_then(|v| v.parse().ok())
            .map_or(EVERY, Duration::from_millis);
        Release {
            manifest: can_upgrade.then(|| format!("{releases}/latest/download/manifest.json")),
            interval,
            next: Instant::now(),
            job: None,
            latest: None,
            written: None,
        }
    }

    pub fn pass(&mut self, w: &StateWriter) -> Result<()> {
        let Some(manifest) = &self.manifest else {
            return Ok(());
        };
        if let Some(job) = &mut self.job {
            let latest = match job.rx.try_recv() {
                Ok(latest) => latest,
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => None,
            };
            let mut job = self.job.take().expect("a job is running");
            if let Some(h) = job.handle.take() {
                let _ = h.join();
            }
            self.latest = latest;
        }
        if self.latest != self.written {
            write(w, self.latest.as_deref())?;
            self.written = self.latest.clone();
        }
        if Instant::now() < self.next {
            return Ok(());
        }
        self.next = Instant::now() + self.interval;
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let handle = {
            let (manifest, cancel) = (manifest.clone(), cancel.clone());
            std::thread::spawn(move || {
                let curl = ["-fsSL", "--max-time", "30", &manifest];
                let wget = ["-q", "-T", "30", "-O", "-", &manifest];
                let _ = tx.send(read(&[("curl", &curl), ("wget", &wget)], &cancel));
            })
        };
        self.job = Some(Job {
            cancel,
            handle: Some(handle),
            rx,
        });
        Ok(())
    }
}

impl Drop for Release {
    fn drop(&mut self) {
        if let Some(job) = &mut self.job {
            job.cancel.store(true, Ordering::SeqCst);
            if let Some(h) = job.handle.take() {
                let _ = h.join();
            }
        }
    }
}

fn write(w: &StateWriter, version: Option<&str>) -> Result<()> {
    let payload = json!({"pid": std::process::id(), "version": version});
    w.transaction(|w| {
        w.append_event(&NewEvent {
            kind: "release_read",
            actor: Some("makibad"),
            payload: Some(&payload),
            ..Default::default()
        })
        .map(|_| ())
    })
}

/// The version of the manifest that the first of `programs` that is there prints.
fn read(programs: &[(&str, &[&str])], cancel: &AtomicBool) -> Option<String> {
    for (program, args) in programs {
        match run_gh_tail(program, args, cancel, BOUND) {
            Ok((out, false)) => {
                let manifest: Value = serde_json::from_slice(&out).ok()?;
                return manifest["version"]
                    .as_str()
                    .filter(|v| crate::upgrade::is_version(v))
                    .map(str::to_string);
            }
            Err(GhError::Missing) => {}
            Ok((_, true)) | Err(_) => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const GONE: (&str, &[&str]) = ("/nonexistent/program", &[]);

    fn sh<'a>(args: &'a [&'a str; 2]) -> (&'a str, &'a [&'a str]) {
        ("sh", args)
    }

    #[test]
    fn the_second_program_is_asked_only_when_the_first_is_not_there() {
        let never = AtomicBool::new(false);
        let one = ["-c", r#"echo '{"version":"1.2.3"}'"#];
        let two = ["-c", r#"echo '{"version":"4.5.6"}'"#];
        let failed = ["-c", "exit 22"];
        let found = |programs: &[(&str, &[&str])]| read(programs, &never);
        assert_eq!(found(&[GONE, sh(&two)]).as_deref(), Some("4.5.6"));
        assert_eq!(found(&[sh(&one), sh(&two)]).as_deref(), Some("1.2.3"));
        assert_eq!(found(&[sh(&failed), sh(&two)]), None);
        assert_eq!(found(&[GONE, GONE]), None);
    }

    #[test]
    fn an_answer_over_the_bound_gives_no_version() {
        let never = AtomicBool::new(false);
        // The end that is kept would parse by itself.
        let long = [
            "-c",
            r#"head -c 70000 /dev/zero | tr '\0' ' '; echo '{"version":"1.2.3"}'"#,
        ];
        assert_eq!(read(&[sh(&long)], &never), None);
        assert_eq!(read(&[GONE, sh(&long)], &never), None);
    }

    #[test]
    fn a_write_that_fails_is_made_on_a_later_pass() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        // A read that ended, and the next one a day away.
        let (tx, rx) = channel();
        tx.send(Some("1.2.3".to_string())).unwrap();
        let mut release = Release::from_env(true);
        release.next = Instant::now() + EVERY;
        release.job = Some(Job {
            cancel: Arc::new(AtomicBool::new(false)),
            handle: None,
            rx,
        });
        let sql = |s: &str| w.conn().execute_batch(s).unwrap();
        sql("CREATE TEMP TRIGGER refuse BEFORE INSERT ON events
             BEGIN SELECT RAISE(ABORT, 'refused'); END");
        assert!(release.pass(&w).is_err());
        sql("DROP TRIGGER refuse");
        release.pass(&w).unwrap();
        release.pass(&w).unwrap();
        let written: String = w
            .conn()
            .query_row(
                "SELECT group_concat(json_extract(payload_json, '$.version'))
                 FROM events WHERE kind = 'release_read'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(written, "1.2.3");
    }

    #[test]
    fn the_releases_are_the_installers() {
        let installer = include_str!("../../scripts/install.sh");
        assert!(installer.contains(&format!("MAKIBA_RELEASES_URL:-{RELEASES}}}")));
    }
}
