//! The running build against the default branch (Issue 735).
//!
//! On 2026-11-29 two defects were chased that came from a `makibad` built before the fixes it was
//! believed to run, and nothing said so. This pass says which commit `makibad` was built from
//! (`crate::build::commit`) and how far the project's default branch has gone past it.
//!
//! - At start and every `MAKIBA_BUILD_BEHIND_INTERVAL_MS` (default five minutes), on a thread of
//!   its own (one at a time, its result written by the loop's thread): each active project with a
//!   clone has its default branch fetched into a ref of this pass's own,
//!   `refs/makiba/build-behind/<branch>` (hooks off, the child killed at makibad's stop), never
//!   into `refs/remotes/origin/*`, which the landings and the updates fetch at the same time; its
//!   tip is read once and every read is of that commit. The project the build is of is the one project whose
//!   default branch holds the build commit; none, or more than one (forks), is no comparison.
//! - A fetch that fails is said in makibad's log at every scan (Issue 1696). The scan goes on, and
//!   completes without that project when two others hold the build, or when one does and the failed
//!   project's clone holds no first commit of the build's history (it is no fork). Otherwise the
//!   failed project may hold the build: nothing is written, and the log says nothing is compared.
//! - Read past the build: the tip, the landings (`--first-parent` commits) and those of them that
//!   change `src/`, and the newest of these.
//! - `build_behind` is written when the project, the branch or the tip differs from the last one
//!   this start wrote (with `project` null once no single project holds the build). A landing that
//!   changes `src/` and is newer than the last one told (not it, and not one of its ancestors, so a
//!   rewind tells nothing) is told: the event says it (`noticed`, or `suppressed` with the gate's
//!   reason) and makibad's log says the line. The gate (`notify_gate::decide`) holds the notice to
//!   the secretary back since Issue 1991 (`person_only`): only the person can rebuild, and reads it
//!   in `makiba status` and on the screen (`screen::model`'s `behind_words`). A landing that
//!   changes only other paths tells nothing. Kept in memory: a new start tells again.

use super::gh::{GhError, run_gh};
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
/// Where the pass fetches each default branch in a project's clone: no other writer.
const OWN_REFS: &str = "refs/makiba/build-behind";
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
    /// `newest_src` is newer than the landing last told.
    newer: bool,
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
    /// The project, branch and tip last written by this start, `None` before the first write.
    written: Option<Option<(String, String, String)>>,
    /// The project and the newest landing that changes `src/` told by this start.
    told: Option<(String, String)>,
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
            let (repos, cancel, told) = (self.repos.clone(), cancel.clone(), self.told.clone());
            std::thread::spawn(move || {
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    scan(&repos, &projects, &build, told.as_ref(), &cancel)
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
        let key = past
            .as_ref()
            .map(|p| (p.project.clone(), p.branch.clone(), p.tip.clone()));
        // Nothing new: the same project, branch and tip (Issue 807), or still no project (none was
        // ever written).
        if self.written.as_ref() == Some(&key) || (self.written.is_none() && key.is_none()) {
            return Ok(());
        }
        let tell = past
            .as_ref()
            .filter(|p| p.src_changes > 0 && p.newer)
            .and_then(|p| Some((p.project.clone(), p.newest_src.clone()?)));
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
        // This start told one already: a repeat waits for another message (Issue 1555).
        let repeat = self.told.is_some();
        w.transaction(|w| {
            w.append_event(&NewEvent {
                kind: KIND,
                actor: Some("makibad"),
                payload: Some(&payload),
                ..Default::default()
            })?;
            if let (Some(_), Some(body), true) = (&tell, &body, gate.send) {
                let message = send(w, body)?;
                if repeat {
                    super::delivery::hold(w, message)?;
                }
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
fn send(w: &StateWriter, body: &str) -> Result<i64> {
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
    Ok(message)
}

/// The answer of a yes-or-no call of git: exit 0 yes, exit 1 no, anything else unknown (`None`).
fn answer(r: std::result::Result<String, GhError>) -> Option<bool> {
    match r {
        Ok(_) => Some(true),
        Err(GhError::Failed(f)) if f.exit == Some(1) => Some(false),
        Err(_) => None,
    }
}

/// The scan on its thread, `told` the newest landing that changes `src/` told by this start. `None`: a fetch or a read failed, so nothing is known.
fn scan(
    repos: &Path,
    projects: &[(String, String)],
    build: &str,
    told: Option<&(String, String)>,
    cancel: &AtomicBool,
) -> Option<Option<Past>> {
    let mut found: Vec<Past> = Vec::new();
    let mut unfetched: Vec<&str> = Vec::new();
    for (slug, branch) in projects {
        let clone = repos.join(slug);
        if !clone.join(".git").exists() && !clone.join("HEAD").exists() {
            continue;
        }
        // A ref of this pass's own: the clone's `refs/remotes/origin/*` are fetched by the
        // landings and the updates, and two fetches of one ref at once fail to lock it.
        let own = format!("{OWN_REFS}/{branch}");
        let git = |args: &[&str]| git_in(&clone, args, cancel);
        // `--refmap=`: without it git also updates `refs/remotes/origin/<branch>` from the
        // remote's configured refspec. No `FETCH_HEAD` either: another fetch may be writing it.
        let fetched = git(&[
            "fetch",
            "--no-tags",
            "--quiet",
            "--refmap=",
            "--no-write-fetch-head",
            "origin",
            &format!("+refs/heads/{branch}:{own}"),
        ]);
        if let Err(e) = fetched {
            let why = match e {
                GhError::Cancelled => return None,
                GhError::Missing => "git is not there".to_string(),
                // What git said, on one line; the message names only the exit status.
                GhError::Failed(f) => match f.stderr.split_whitespace().collect::<Vec<_>>() {
                    said if said.is_empty() => f.message,
                    said => said.join(" "),
                },
            };
            eprintln!("makibad: build behind: the fetch of {branch} of {slug} failed: {why}");
            unfetched.push(slug);
            continue;
        }
        // The tip read once: every read below is of this commit.
        let tip = git(&["rev-parse", "--verify", &format!("{own}^{{commit}}")]).ok()?;
        let tip = tip.trim();
        // Not a commit of this repository, or not an ancestor of its tip: not this project. Any
        // other failure (a timeout, a broken clone) is a scan not completed.
        let commit = format!("{build}^{{commit}}");
        if !answer(git(&["rev-parse", "--verify", "--quiet", &commit]))? {
            continue;
        }
        if !answer(git(&["merge-base", "--is-ancestor", build, tip]))? {
            continue;
        }
        let range = format!("{build}..{tip}");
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
            tip: tip.to_string(),
            landings,
            src_changes,
            newest_src: (!newest.is_empty()).then(|| newest.to_string()),
            newer: false,
        });
    }
    // A project not fetched may hold the build too: with fewer than two holders read, the answer
    // is known only when one holds it and no such project can be a fork of it.
    if !unfetched.is_empty() && found.len() < 2 {
        let apart = match found.first() {
            Some(p) => share_no_history(repos, &p.project, build, &unfetched, cancel),
            None => Some(false),
        };
        if apart != Some(true) {
            eprintln!(
                "makibad: build behind: nothing is compared: {} may hold the build",
                unfetched.join(", ")
            );
            return None;
        }
    }
    if found.len() != 1 {
        return Some(None);
    }
    let mut p = found.pop().expect("one project");
    // A newer landing than the one told: not that one, and not an older one of the same history
    // (a rewind of the branch does not tell an old landing again). One told of another project,
    // or no longer in the clone, is not compared.
    let clone = repos.join(&p.project);
    p.newer = match (&p.newest_src, told) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(_), Some((project, _))) if *project != p.project => true,
        (Some(n), Some((_, t))) if n == t => false,
        (Some(n), Some((_, t))) => {
            let commit = format!("{t}^{{commit}}");
            !answer(git_in(
                &clone,
                &["rev-parse", "--verify", "--quiet", &commit],
                cancel,
            ))? || !answer(git_in(
                &clone,
                &["merge-base", "--is-ancestor", n, t],
                cancel,
            ))?
        }
    };
    Some(Some(p))
}

/// Whether no clone of `others` holds a first commit of the build's history (read in `holder`'s
/// clone), so that none of them is a fork of it. A shallow clone, the holder's or another, cannot
/// say, nor one with no commit. `None`: not read.
fn share_no_history(
    repos: &Path,
    holder: &str,
    build: &str,
    others: &[&str],
    cancel: &AtomicBool,
) -> Option<bool> {
    let git = |slug: &str, args: &[&str]| git_in(&repos.join(slug), args, cancel);
    for slug in others.iter().copied().chain([holder]) {
        let shallow = git(slug, &["rev-parse", "--is-shallow-repository"]).ok()?;
        if shallow.trim() != "false" {
            return Some(false);
        }
    }
    let roots = git(holder, &["rev-list", "--max-parents=0", build]).ok()?;
    for slug in others {
        // A clone with no commit (made while its repository was empty) cannot say either.
        if git(slug, &["rev-list", "-n", "1", "--all"])
            .ok()?
            .trim()
            .is_empty()
        {
            return Some(false);
        }
        for root in roots.lines() {
            let commit = format!("{root}^{{commit}}");
            if answer(git(slug, &["rev-parse", "--verify", "--quiet", &commit]))? {
                return Some(false);
            }
        }
    }
    Some(true)
}

/// `git -C <clone>` with the hooks off, the child killed when `cancel` is set.
fn git_in(
    clone: &Path,
    args: &[&str],
    cancel: &AtomicBool,
) -> std::result::Result<String, GhError> {
    let dir = clone.display().to_string();
    let mut all = vec!["-C", dir.as_str(), "-c", super::run_repo::HOOKS_OFF];
    all.extend_from_slice(args);
    run_gh("git", &all, cancel)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn commit(dir: &Path, file: &str) -> String {
        std::fs::create_dir_all(dir.join(file).parent().unwrap()).unwrap();
        std::fs::write(dir.join(file), file).unwrap();
        git(dir, &["add", file]);
        git(dir, &["commit", "-q", "-m", file]);
        git(dir, &["rev-parse", "HEAD"])
    }

    #[test]
    fn exit_one_is_no_and_other_failures_are_unknown() {
        let never = AtomicBool::new(false);
        assert_eq!(answer(run_gh("true", &[], &never)), Some(true));
        assert_eq!(answer(run_gh("false", &[], &never)), Some(false));
        assert_eq!(answer(run_gh("sh", &["-c", "exit 128"], &never)), None);
        assert_eq!(answer(Err(GhError::Cancelled)), None);
    }

    /// The origin `o` with a base commit, its clone `repos/p`; the base's id.
    fn fixture(root: &Path) -> String {
        let o = root.join("o");
        std::fs::create_dir_all(&o).unwrap();
        git(&o, &["init", "-q", "-b", "main"]);
        let base = commit(&o, "README.md");
        git(&o, &["checkout", "-q", "--detach"]);
        std::fs::create_dir_all(root.join("repos")).unwrap();
        git(
            &root.join("repos"),
            &["clone", "-q", o.to_str().unwrap(), "p"],
        );
        base
    }

    #[test]
    fn a_rewind_is_not_a_newer_landing_and_another_build_is_not_this_project() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let o = root.join("o");
        let build = fixture(root);
        let never = AtomicBool::new(false);
        let projects = [("p".to_string(), "main".to_string())];
        git(&o, &["checkout", "-q", "main"]);
        let a = commit(&o, "src/a.rs");
        let b = commit(&o, "src/b.rs");
        let past = scan(&root.join("repos"), &projects, &build, None, &never)
            .unwrap()
            .unwrap();
        assert_eq!(
            (past.src_changes, past.newest_src.as_deref()),
            (2, Some(&*b))
        );
        assert!(past.newer);
        // The clone's tracking ref, which other passes fetch, is not written.
        let p = root.join("repos").join("p");
        assert_eq!(git(&p, &["rev-parse", "refs/remotes/origin/main"]), build);
        // Told b, then main rewound to a: a is older than b, nothing newer.
        let told = ("p".to_string(), b.clone());
        git(&o, &["reset", "-q", "--hard", &a]);
        let past = scan(&root.join("repos"), &projects, &build, Some(&told), &never)
            .unwrap()
            .unwrap();
        assert_eq!(past.newest_src.as_deref(), Some(&*a));
        assert!(!past.newer);
        // A commit not in this repository: no project holds it, and the scan is complete.
        let other = "0".repeat(40);
        assert_eq!(
            scan(&root.join("repos"), &projects, &other, None, &never),
            Some(None)
        );
    }

    /// A fork `q` that holds the build but not the landing told in `p`: with both, no single
    /// project (and the scan completes); with the fork alone, its landing is newer.
    #[test]
    fn a_fork_without_the_landing_told_does_not_stop_the_scan() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let o = root.join("o");
        let build = fixture(root);
        let never = AtomicBool::new(false);
        git(&o, &["checkout", "-q", "main"]);
        let b = commit(&o, "src/b.rs");
        let f = root.join("f");
        git(root, &["clone", "-q", o.to_str().unwrap(), "f"]);
        git(&f, &["reset", "-q", "--hard", &build]);
        let c = commit(&f, "src/c.rs");
        git(&f, &["checkout", "-q", "--detach"]);
        git(
            &root.join("repos"),
            // Not by hard links: the fork's clone has no object of `b`.
            &["clone", "-q", "--no-local", f.to_str().unwrap(), "q"],
        );
        let told = ("p".to_string(), b.clone());
        let both = [
            ("p".to_string(), "main".to_string()),
            ("q".to_string(), "main".to_string()),
        ];
        assert_eq!(
            scan(&root.join("repos"), &both, &build, Some(&told), &never),
            Some(None)
        );
        let fork = [("q".to_string(), "main".to_string())];
        let past = scan(&root.join("repos"), &fork, &build, Some(&told), &never)
            .unwrap()
            .unwrap();
        assert_eq!(past.newest_src.as_deref(), Some(&*c));
        assert!(past.newer);
        // Told in q itself a commit q no longer has: compared as not told.
        let gone = ("q".to_string(), b);
        let past = scan(&root.join("repos"), &fork, &build, Some(&gone), &never)
            .unwrap()
            .unwrap();
        assert!(past.newer);
    }

    #[test]
    fn the_line_names_the_short_build_and_the_count() {
        assert_eq!(
            notice_line(&"ab".repeat(20), "main", 3),
            "makibad runs abababababab; main has 3 later changes to src/; rebuild and restart \
             to use them"
        );
    }
}
