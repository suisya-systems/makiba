//! The registered projects' repositories in the list of known private strings (Issue 2051, line
//! L-K14): the `OWNER/NAME` of every repository not known to be public joins the machine's strings
//! in `private_strings::FILE`. This is no hook: it is the pass of `makibad` that writes the file,
//! kept beside the list's reader.
//!
//! - Targets: every project with an origin, whatever its status. A github.com repository is one
//!   target whatever the letter case and however many projects name it; any other origin is one of
//!   its own, never read and never public.
//! - The read, `gh api --hostname github.com repos/OWNER/NAME` on a thread, one at a time: once
//!   per start and then `MAKIBA_VISIBILITY_INTERVAL_MS` (default ten minutes) after the last. Only
//!   `"visibility": "public"` is public; a read that fails is private.
//! - A reading that differs from the repository's newest one is recorded (`repo_visibility_read`).
//!   A repository not yet read by this start goes by that record; with none it is private.
//! - The file is written at the start and whenever what it should hold changes. A write that fails
//!   takes the file away if it can and is tried again, and until one succeeds push refuses.

use super::private_strings::{self, Kind, Known, MIN_LEN};
use crate::daemon::gh;
use crate::db::writer::{NewEvent, StateWriter};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The event of a repository's changed reading.
pub const EVENT: &str = "repo_visibility_read";
/// Test seam: the time from one read of a repository to its next.
pub const INTERVAL_ENV: &str = "MAKIBA_VISIBILITY_INTERVAL_MS";
/// A read that takes longer is ended and counts as private.
const READ_TIMEOUT: Duration = Duration::from_secs(20);

/// `OWNER/NAME` of an origin on github.com, in the URL's letter case.
fn github_repo(url: &str) -> Option<String> {
    let url = url.trim();
    let (authority, path) = match url.split_once("://") {
        Some((_, after)) => after.split_once('/')?,
        None => url.split_once(':')?,
    };
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if !host.eq_ignore_ascii_case("github.com")
        || path.trim_end_matches('/').split('/').count() != 2
    {
        return None;
    }
    // Both parts go into an API path as they are.
    let part = |p: &str| {
        !p.bytes().all(|b| b == b'.')
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    private_strings::owner_name(path).filter(|r| r.split('/').all(part))
}

/// One repository of the registered projects.
struct Target {
    /// `OWNER/NAME` to read on github.com; `None` for any other origin.
    github: Option<String>,
    /// What the list holds while it is not public.
    name: Option<String>,
    /// The newest recorded reading: `(ok, private)`.
    recorded: Option<(bool, bool)>,
    /// When this start's last read of it ended.
    read_at: Option<Instant>,
}

struct Job {
    identity: String,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    rx: Receiver<(bool, bool)>,
}

/// The pass of the loop.
pub struct PrivateRepos {
    dir: PathBuf,
    /// The machine's strings, derived at the start; why not, when they could not be.
    machine: Result<Vec<Known>, String>,
    gh: String,
    interval: Duration,
    targets: BTreeMap<String, Target>,
    job: Option<Job>,
    /// The list in the file, as this start last wrote it.
    written: Option<Vec<Known>>,
    /// Whether this start wrote the file at all.
    wrote: bool,
    /// The last failure said on stderr.
    said: Option<String>,
}

impl PrivateRepos {
    /// The pass over the hooks folder `dir`; the machine's strings are derived here.
    pub fn from_env(dir: PathBuf) -> PrivateRepos {
        let interval = std::env::var(INTERVAL_ENV)
            .ok()
            .and_then(|v| v.parse().ok())
            .map_or(Duration::from_secs(600), Duration::from_millis);
        PrivateRepos {
            dir,
            machine: private_strings::derive_here(),
            gh: gh::program(),
            interval,
            targets: BTreeMap::new(),
            job: None,
            written: None,
            wrote: false,
            said: None,
        }
    }

    /// Take in what was read, start the next read due and bring the file up to date. The error is
    /// why the file does not hold what it should: while there is one, nothing may trust it.
    pub fn pass(&mut self, w: &StateWriter) -> Result<(), String> {
        self.harvest(w);
        let done = self.publish(w);
        self.start();
        done
    }

    /// Bring the file up to date with the projects and their readings, without reading GitHub.
    pub fn publish(&mut self, w: &StateWriter) -> Result<(), String> {
        let done = self.write_list(w);
        if let Err(why) = &done
            && self.said.as_ref() != Some(why)
        {
            eprintln!("makibad: the list of known private strings: {why}");
        }
        self.said = done.as_ref().err().cloned();
        done
    }

    fn write_list(&mut self, w: &StateWriter) -> Result<(), String> {
        let file = self.dir.join(private_strings::FILE);
        let mut wanted = match &self.machine {
            Ok(list) => list.clone(),
            // No list without the machine's strings: a reader of the file would trust it.
            Err(why) => {
                let _ = std::fs::remove_file(&file);
                return Err(format!(
                    "they could not be derived at makibad's start ({why}); restart makibad once \
                     they can be"
                ));
            }
        };
        self.sync(w).map_err(|e| {
            format!("the registered projects cannot be read ({e}); makibad retries")
        })?;
        for t in self.targets.values() {
            let public = t.recorded.is_some_and(|(_, private)| !private);
            if let Some(name) = t.name.as_ref().filter(|n| !public && n.len() >= MIN_LEN)
                && !wanted.iter().any(|k| &k.value == name)
            {
                wanted.push(Known {
                    kind: Kind::PrivateRepo,
                    value: name.clone(),
                });
            }
        }
        if self.written.as_ref() == Some(&wanted) {
            return Ok(());
        }
        if let Err(why) = private_strings::write(&self.dir, &wanted) {
            let _ = std::fs::remove_file(&file);
            self.written = None;
            let when = if self.wrote {
                "the list could not be brought up to date"
            } else {
                "the list could not be written at makibad's start"
            };
            return Err(format!("{when} ({why}); makibad retries"));
        }
        self.written = Some(wanted);
        self.wrote = true;
        Ok(())
    }

    /// The targets as the `projects` table has them now; a new one takes its newest record.
    fn sync(&mut self, w: &StateWriter) -> rusqlite::Result<()> {
        let urls: Vec<String> = w
            .conn()
            .prepare("SELECT origin_url FROM projects WHERE origin_url IS NOT NULL ORDER BY id")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut old = std::mem::take(&mut self.targets);
        for url in urls {
            let github = github_repo(&url);
            let identity = match &github {
                Some(repo) => repo.to_ascii_lowercase(),
                None => url.clone(),
            };
            if self.targets.contains_key(&identity) {
                continue;
            }
            let target = match old.remove(&identity) {
                Some(t) => t,
                None => Target {
                    recorded: match &github {
                        Some(_) => newest(w, &identity)?,
                        None => None,
                    },
                    name: github.clone().or_else(|| private_strings::owner_name(&url)),
                    github,
                    read_at: None,
                },
            };
            self.targets.insert(identity, target);
        }
        Ok(())
    }

    /// Record what the thread read, when it differs from the newest record.
    fn harvest(&mut self, w: &StateWriter) {
        let Some(job) = &mut self.job else { return };
        let reading = match job.rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => (false, true),
        };
        if let Some(h) = job.handle.take() {
            let _ = h.join();
        }
        let identity = job.identity.clone();
        self.job = None;
        let Some(t) = self.targets.get_mut(&identity) else {
            return;
        };
        t.read_at = Some(Instant::now());
        if t.recorded == Some(reading) {
            return;
        }
        let (ok, private) = reading;
        let payload = json!({"repo": identity, "ok": ok, "private": private});
        let appended = w.append_event(&NewEvent {
            kind: EVENT,
            actor: Some("makibad"),
            payload: Some(&payload),
            ..Default::default()
        });
        match appended {
            Ok(_) => t.recorded = Some(reading),
            Err(e) => {
                eprintln!("makibad: cannot record a repository's visibility: {e}");
                // A private reading holds even unrecorded.
                if private {
                    t.recorded = Some(reading);
                }
            }
        }
    }

    /// Start the read due longest: one never read by this start first.
    fn start(&mut self) {
        if self.job.is_some() {
            return;
        }
        let due = self
            .targets
            .iter()
            .filter(|(_, t)| t.read_at.is_none_or(|at| at.elapsed() >= self.interval))
            .filter_map(|(identity, t)| Some((t.read_at, identity, t.github.as_ref()?)))
            .min_by_key(|(at, _, _)| *at);
        let Some((_, identity, repo)) = due else {
            return;
        };
        let (identity, path) = (identity.clone(), format!("repos/{repo}"));
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (gh, stop) = (self.gh.clone(), Arc::clone(&cancel));
        let handle = std::thread::spawn(move || {
            let args = ["api", "--hostname", "github.com", &path];
            let answer = gh::run_gh_for(&gh, &args, &stop, READ_TIMEOUT)
                .ok()
                .and_then(|out| serde_json::from_str::<Value>(&out).ok());
            let visibility = answer.as_ref().and_then(|v| v["visibility"].as_str());
            let _ = tx.send((visibility.is_some(), visibility != Some("public")));
        });
        self.job = Some(Job {
            identity,
            cancel,
            handle: Some(handle),
            rx,
        });
    }
}

impl Drop for PrivateRepos {
    fn drop(&mut self) {
        if let Some(job) = &mut self.job {
            job.cancel.store(true, Ordering::SeqCst);
            if let Some(h) = job.handle.take() {
                let _ = h.join();
            }
        }
    }
}

/// The newest recorded reading of `repo`: `(ok, private)`.
fn newest(w: &StateWriter, repo: &str) -> rusqlite::Result<Option<(bool, bool)>> {
    let payload: Option<String> = w
        .conn()
        .query_row(
            "SELECT payload_json FROM events
             WHERE kind = ?1 AND json_extract(payload_json, '$.repo') = ?2
             ORDER BY id DESC LIMIT 1",
            [EVENT, repo],
            |r| r.get(0),
        )
        .optional()?;
    Ok(payload.map(|p| {
        let v: Value = serde_json::from_str(&p).unwrap_or(Value::Null);
        // Anything but a plain `false` is private.
        (
            v["ok"] == json!(true),
            v["private"].as_bool().unwrap_or(true),
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_github_com_origin_is_read() {
        for url in [
            "https://github.com/Stand-In/Repo.One",
            "https://github.com/Stand-In/Repo.One.git",
            "git@github.com:Stand-In/Repo.One.git",
            "ssh://git@github.com/Stand-In/Repo.One",
        ] {
            assert_eq!(
                github_repo(url).as_deref(),
                Some("Stand-In/Repo.One"),
                "{url}"
            );
        }
        for url in [
            "https://example.com/stand-in/repo",
            "https://github.com/stand-in",
            "https://github.com/stand-in/repo/more",
            "https://github.com/stand-in/..",
            "/srv/git/stand-in/repo",
        ] {
            assert_eq!(github_repo(url), None, "{url}");
        }
    }
}
