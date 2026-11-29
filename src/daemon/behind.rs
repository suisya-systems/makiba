//! The running build against the default branch (Issue 735).
//!
//! On 2026-11-29 two defects were chased that came from a `makibad` built before the fixes it was
//! believed to run, and nothing said so. This pass says which commit `makibad` was built from
//! (`crate::build::commit`) and how far the project's default branch has gone past it.
//!
//! - At start and every `MAKIBA_BUILD_BEHIND_INTERVAL_MS` (default five minutes), on a thread of
//!   its own (one at a time, its result written by the loop's thread): each active project with a
//!   clone has its default branch fetched into the clone (as `belt::in_clone` does, hooks off,
//!   the child killed at makibad's stop). The project the build is of is the one project whose
//!   default branch holds the build commit; none, or more than one (forks), is no comparison. A
//!   fetch that fails writes nothing.
//! - Read past the build: the tip, the landings (`--first-parent` commits) and those of them that
//!   change `src/`, and the newest of these.
//! - `build_behind` is written when the project or the tip differs from the last one this start
//!   wrote (with `project` null once no single project holds the build); one notice to the
//!   secretary when a landing that changes `src/` is newer than the last one told. A landing that
//!   changes only other paths tells nothing. Kept in memory: a new start tells again.

use super::gh::run_gh;
use crate::db::Result;
use crate::db::writer::{NewEvent, StateWriter};
use crate::spec::AGENT_SECRETARY;
use rusqlite::params;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Test seam: the least time between two scans, in milliseconds.
pub const INTERVAL_ENV: &str = "MAKIBA_BUILD_BEHIND_INTERVAL_MS";
/// The rule name of the notice (`notify_gate`).
pub const KIND: &str = "build_behind";
/// The folder whose change the notice is about.
const SRC: &str = "src/";

/// The default branch past the build, in the one project that holds it.
#[derive(Clone, Debug, PartialEq)]
struct Past {
    project: String,
    branch: String,
    tip: String,
    landings: i64,
    src_changes: i64,
    newest_src: Option<String>,
}

struct Job {
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    /// `None`: the scan could not be completed. `Some(None)`: no single project holds the build.
    rx: Receiver<Option<Option<Past>>>,
}

pub struct Behind {
    repos: PathBuf,
    interval: Duration,
    build: Option<String>,
    next: Instant,
    job: Option<Job>,
    /// The project and tip last written by this start, `None` before the first write.
    written: Option<Option<(String, String)>>,
    /// The newest landing that changes `src/` told by this start.
    told: Option<String>,
}

impl Behind {
    pub fn from_env(repos: PathBuf) -> Behind {
        let interval = std::env::var(INTERVAL_ENV)
            .ok()
            .and_then(|v| v.parse().ok())
            .map_or(Duration::from_secs(300), Duration::from_millis);
        Behind {
            repos,
            interval,
            build: crate::build::commit(),
            next: Instant::now(),
            job: None,
            written: None,
            told: None,
        }
    }

    pub fn pass(&mut self, w: &StateWriter) -> Result<()> {
        let Some(build) = self.build.clone() else {
            return Ok(());
        };
        if let Some(job) = &mut self.job {
            let got = match job.rx.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => None,
            };
            let mut job = self.job.take().expect("a job is running");
            if let Some(h) = job.handle.take() {
                let _ = h.join();
            }
            if let Some(past) = got {
                self.write(w, &build, past)?;
            }
        }
        if Instant::now() < self.next {
            return Ok(());
        }
        self.next = Instant::now() + self.interval;
        let projects: Vec<(String, String)> = w
            .conn()
            .prepare(
                "SELECT slug, coalesce(default_branch, 'main') FROM projects
                 WHERE status = 'active' ORDER BY id",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?;
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let handle = {
            let (repos, cancel) = (self.repos.clone(), cancel.clone());
            std::thread::spawn(move || {
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    scan(&repos, &projects, &build, &cancel)
                }))
                .unwrap_or(None);
                let _ = tx.send(r);
            })
        };
        self.job = Some(Job {
            cancel,
            handle: Some(handle),
            rx,
        });
        Ok(())
    }

    /// The event and the notice of a completed scan, in one transaction.
    fn write(&mut self, w: &StateWriter, build: &str, past: Option<Past>) -> Result<()> {
        let key = past.as_ref().map(|p| (p.project.clone(), p.tip.clone()));
        // Nothing new: the same project and tip, or still no project (none was ever written).
        if self.written.as_ref() == Some(&key) || (self.written.is_none() && key.is_none()) {
            return Ok(());
        }
        let tell = past
            .as_ref()
            .filter(|p| p.src_changes > 0)
            .and_then(|p| p.newest_src.clone())
            .filter(|n| self.told.as_ref() != Some(n));
        let gate = super::notify_gate::decide(KIND);
        let mut payload = json!({
            "pid": std::process::id(), "build": build,
            "project": past.as_ref().map(|p| &p.project), "branch": past.as_ref().map(|p| &p.branch),
            "tip": past.as_ref().map(|p| &p.tip), "landings": past.as_ref().map(|p| p.landings),
            "src_changes": past.as_ref().map(|p| p.src_changes),
            "newest_src": past.as_ref().and_then(|p| p.newest_src.as_ref()),
            "noticed": tell.is_some() && gate.send,
        });
        if tell.is_some() && !gate.send {
            payload["suppressed"] = gate.reason.into();
        }
        let body = past.as_ref().map(|p| notice(build, p));
        w.transaction(|w| {
            w.append_event(&NewEvent {
                kind: KIND,
                actor: Some("makibad"),
                payload: Some(&payload),
                ..Default::default()
            })?;
            if let (Some(_), Some(body), true) = (&tell, &body, gate.send) {
                send(w, body)?;
            }
            Ok(())
        })?;
        self.written = Some(key);
        if tell.is_some() {
            self.told = tell;
            if let Some(b) = &body {
                eprintln!("makibad: {b}");
            }
        }
        Ok(())
    }
}

impl Drop for Behind {
    fn drop(&mut self) {
        if let Some(job) = &mut self.job {
            job.cancel.store(true, Ordering::SeqCst);
            if let Some(h) = job.handle.take() {
                let _ = h.join();
            }
        }
    }
}

/// The notice's text, which the person's status line says too.
pub fn notice_line(build: &str, branch: &str, src_changes: i64) -> String {
    format!(
        "makibad runs {}; {branch} has {src_changes} later changes to src/; rebuild and restart \
         to use them",
        crate::build::short(build)
    )
}

fn notice(build: &str, p: &Past) -> String {
    format!(
        "{} ({} of {} is now {}, {} landings after the build).",
        notice_line(build, &p.branch, p.src_changes),
        p.branch,
        p.project,
        crate::build::short(&p.tip),
        p.landings
    )
}

/// A notice from makibad to the secretary, with its delivery (as exe.rs writes its own).
fn send(w: &StateWriter, body: &str) -> Result<()> {
    let sent = w.append_event(&NewEvent {
        kind: "message_sent",
        actor: Some("makibad"),
        ..Default::default()
    })?;
    w.conn().execute(
        "INSERT INTO messages (event_id, sender, recipient, kind, body)
         VALUES (?1, 'makibad', ?2, 'notice', ?3)",
        params![sent, AGENT_SECRETARY, body],
    )?;
    let message = w.conn().last_insert_rowid();
    w.conn().execute(
        "UPDATE events SET payload_json = json_object('message_id', ?1) WHERE id = ?2",
        params![message, sent],
    )?;
    w.conn().execute(
        "INSERT INTO event_deliveries (source_event_id, recipient, status, attempt)
         VALUES (?1, ?2, 'pending', 0)",
        params![sent, AGENT_SECRETARY],
    )?;
    Ok(())
}

/// The scan on its thread. `None`: a fetch or a read failed, so nothing is known.
fn scan(
    repos: &Path,
    projects: &[(String, String)],
    build: &str,
    cancel: &AtomicBool,
) -> Option<Option<Past>> {
    let mut found: Vec<Past> = Vec::new();
    for (slug, branch) in projects {
        let clone = repos.join(slug);
        if !clone.join(".git").exists() && !clone.join("HEAD").exists() {
            continue;
        }
        let dir = clone.display().to_string();
        let tracking = format!("refs/remotes/origin/{branch}");
        let git = |args: &[&str]| {
            let mut all = vec!["-C", dir.as_str(), "-c", super::run_repo::HOOKS_OFF];
            all.extend_from_slice(args);
            run_gh("git", &all, cancel)
        };
        git(&[
            "fetch",
            "--no-tags",
            "--quiet",
            "origin",
            &format!("+refs/heads/{branch}:{tracking}"),
        ])
        .ok()?;
        // Not an ancestor, or not a commit of this repository at all: not this project.
        if git(&["merge-base", "--is-ancestor", build, &tracking]).is_err() {
            continue;
        }
        let tip = git(&["rev-parse", "--verify", &tracking]).ok()?;
        let range = format!("{build}..{tip}", tip = tip.trim());
        let count = |extra: &[&str]| -> Option<i64> {
            let mut a = vec!["rev-list", "--first-parent", "--count", range.as_str()];
            a.extend_from_slice(extra);
            git(&a).ok()?.trim().parse().ok()
        };
        let landings = count(&[])?;
        let src_changes = count(&["--", SRC])?;
        let newest = git(&["rev-list", "-1", "--first-parent", &range, "--", SRC]).ok()?;
        let newest = newest.trim();
        found.push(Past {
            project: slug.clone(),
            branch: branch.clone(),
            tip: tip.trim().to_string(),
            landings,
            src_changes,
            newest_src: (!newest.is_empty()).then(|| newest.to_string()),
        });
    }
    Some(if found.len() == 1 { found.pop() } else { None })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_names_the_short_build_and_the_count() {
        assert_eq!(
            notice_line(&"ab".repeat(20), "main", 3),
            "makibad runs abababababab; main has 3 later changes to src/; rebuild and restart \
             to use them"
        );
    }
}
