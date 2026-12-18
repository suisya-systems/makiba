//! Issue 2312: makibad rebuilds a run's never-pushed branch from its base, so that no worker runs a
//! git step that moves its branch (`git switch -C`, `git apply` of a rebuild patch) to make its
//! test commit again.
//!
//! The record's whole life:
//!
//! - Created by the secretary's verb `rebuild` (`ask`, in the door's transaction): the event
//!   `rebuild_asked` {task_id, keep, reason}; its event id is the request's id.
//! - Open (`OPEN`) while no `branch_rebuilt` or `rebuild_failed` of the run is newer.
//!   `rebuild_stuck` does not close it.
//! - Read by `park` (an open request is a reason to park an idle run), `park::unpark` (wakes
//!   nothing while one is open), the door's `push` and `update` and the push's job (refused while
//!   one is open), and `Rebuild::pass`.
//! - Ended by `branch_rebuilt`, or `rebuild_failed` for a refusal before anything moved, each in
//!   the transaction that wakes the run (`park::unpark_rebuilt`) and tells the worker; a run held
//!   after an auto-mode refusal (`auto_refused::HELD`) is not woken, and only the secretary is
//!   told. Also ended by the run's close (`end_closed`, reason `closed`); the close waits for a
//!   job that runs (`Running`), and the outcome is written only while its request is still open.
//! - Stuck: a failure after the old workplace was moved aside, or a start of makibad that finds
//!   the moving marker of an open request, writes `rebuild_stuck` once and tells the secretary;
//!   the request stays open and the run parked, so that a person finishes by hand and closes it.
//!
//! The job (a thread of its own; it touches no record):
//!
//! 1. Checks, nothing moved: the run's work tree holds nothing uncommitted, untracked, half-done
//!    or in a checked-out submodule (`close::uncommitted`); the base is fetched into the project's
//!    repository; the branch is not at origin; the old head is handed to the project's repository
//!    as `refs/makiba/rebuilt/<task>/<request>`; each kept path is a regular file at the old head
//!    that the base did not change since the branch began.
//! 2. The marker `<state>/rebuild/<task>-<request>`, then the workplace and the run's git folder
//!    renamed aside in their own folders.
//! 3. A fresh run repository and work tree on the base (`run_repo::create_for_project`), as
//!    prepare makes them, before any worker has them (Issue 241: makibad never writes into a run
//!    repository a worker has had).
//! 4. Each kept path's old bytes under `<kept>/rebuilt/<request>/`, and the old kept folder (a
//!    real folder only, never followed) as `<kept>/before-rebuild-<request>`.
//! 5. The tracked-files check's saved state reset (`hooks::tracked_files::reset_state`), so the
//!    worker's next call takes the fresh work tree's state.
//!
//! After the outcome is committed, the old folders are taken out (`run_repo::take_out`) and the
//! marker removed.

use super::door;
use super::park;
use super::prepare::Places;
use super::run_repo;
use crate::base::Base;
use crate::db::Result;
use crate::db::writer::{StateWriter, write_event};
use crate::hooks::tracked_files as hook;
use crate::spec::{AGENT_SECRETARY, TAG_ORG, TAG_TASK_ID};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

/// A rebuild of the run `r` is open: a `rebuild_asked` with no `branch_rebuilt` or
/// `rebuild_failed` of the run after it.
pub const OPEN: &str = "EXISTS (SELECT 1 FROM events ra WHERE ra.run_id = r.id
    AND ra.kind = 'rebuild_asked'
    AND NOT EXISTS (SELECT 1 FROM events rd WHERE rd.run_id = r.id
                    AND rd.kind IN ('branch_rebuilt', 'rebuild_failed') AND rd.id > ra.id))";

/// The most paths one request keeps.
pub const MAX_KEEP: usize = 200;

/// The tasks whose job runs in this process.
pub type Running = Arc<Mutex<HashSet<String>>>;

/// Whether the job of `task` runs.
pub fn is_running(running: &Running, task: &str) -> bool {
    running
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(task)
}

/// Whether a rebuild of `task`'s run is open.
pub fn open(c: &Connection, task: &str) -> rusqlite::Result<bool> {
    c.query_row(
        &format!("SELECT EXISTS (SELECT 1 FROM runs r WHERE r.task_id = ?1 AND {OPEN})"),
        [task],
        |r| r.get(0),
    )
}

/// Why `p` is not a plain path of the work tree a request may keep, if it is not. Also read by
/// the door's `keep` (Issue 2368), which refuses the kept folder first in words of its own.
pub(super) fn refused_path(p: &str) -> Option<&'static str> {
    if p.is_empty() {
        return Some("is empty");
    }
    if p.contains('\0') {
        return Some("holds a NUL");
    }
    if p.starts_with('/') {
        return Some("is absolute");
    }
    let parts: Vec<&str> = p.split('/').collect();
    if parts
        .iter()
        .any(|c| c.is_empty() || *c == "." || *c == "..")
    {
        return Some("has an empty, . or .. component");
    }
    if parts.iter().any(|c| c.eq_ignore_ascii_case(".git")) {
        return Some("is in git's own folder");
    }
    if parts[0] == run_repo::KEEP {
        return Some("is in the kept folder, which a rebuild keeps whole");
    }
    None
}

/// The secretary's `rebuild` of `task`, keeping `keep`, in the door's transaction: the answer, or
/// why it is refused (nothing written).
pub fn ask(
    w: &StateWriter,
    task: &str,
    keep: &[String],
    reason: &str,
) -> Result<std::result::Result<Value, String>> {
    if keep.len() > MAX_KEEP {
        return Ok(Err(format!(
            "{} paths are named, more than {MAX_KEEP}",
            keep.len()
        )));
    }
    for p in keep {
        if let Some(why) = refused_path(p) {
            return Ok(Err(format!("the path {p:?} {why}")));
        }
    }
    let mut keep: Vec<String> = keep.to_vec();
    keep.sort();
    keep.dedup();
    let c = w.conn();
    let run: Option<(String, Option<String>, Option<String>)> = c
        .query_row(
            "SELECT r.status, l.kind, l.stage FROM runs r
             LEFT JOIN run_launch l ON l.id = (SELECT max(id) FROM run_launch WHERE run_id = r.id)
             WHERE r.task_id = ?1",
            [task],
            |r| r.try_into(),
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            e => Err(e),
        })?;
    let Some((status, kind, stage)) = run else {
        return Ok(Err(format!("there is no task {task:?}")));
    };
    if kind.as_deref() != Some("code") {
        return Ok(Err(format!("task {task:?} is not a code run")));
    }
    if !["in_use", "parked"].contains(&status.as_str()) {
        return Ok(Err(format!(
            "the run is {status}; only a run at work or parked is rebuilt"
        )));
    }
    if stage.as_deref() != Some("verified") {
        return Ok(Err(format!(
            "the run's newest launch is {}, not verified",
            stage.as_deref().unwrap_or("missing")
        )));
    }
    let pushed: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events e JOIN runs r ON r.id = e.run_id
                        WHERE r.task_id = ?1 AND e.kind = 'branch_pushed')",
        [task],
        |r| r.get(0),
    )?;
    if pushed {
        return Ok(Err(
            "the branch was pushed: a pushed branch is never rebuilt".into(),
        ));
    }
    if let Some((repo, pr)) = super::push::open_pr(c, task)? {
        return Ok(Err(format!(
            "the run has the pull request {repo}#{pr}: its branch is never rebuilt"
        )));
    }
    let under_way: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM commands WHERE verb IN ('push', 'update')
                        AND status = 'accepted' AND json_extract(args_json, '$.task') = ?1)",
        [task],
        |r| r.get(0),
    )?;
    if under_way {
        return Ok(Err(
            "a push or update of the task is under way: ask again once it has ended".into(),
        ));
    }
    if open(c, task)? {
        return Ok(Err("a rebuild of the task is open already".into()));
    }
    let stopped: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events s JOIN runs r ON r.id = s.run_id
                        WHERE r.task_id = ?1 AND s.kind = 'tracked_write_stopped'
                          AND NOT EXISTS (SELECT 1 FROM events a
                                WHERE a.kind = 'tracked_write_answered'
                                  AND json_extract(a.payload_json, '$.stop_id')
                                      = json_extract(s.payload_json, '$.stop_id')
                                  AND json_extract(a.payload_json, '$.answer') = 'no'))",
        [task],
        |r| r.get(0),
    )?;
    if stopped {
        return Ok(Err(
            "the run is stopped by the check after its calls: the person answers that first".into(),
        ));
    }
    let id = write_event(
        w,
        "rebuild_asked",
        AGENT_SECRETARY,
        Some(task),
        &json!({"task_id": task, "keep": keep, "reason": reason}),
    )?;
    Ok(Ok(
        json!({"task": task, "status": "accepted", "request": id}),
    ))
}

/// The run's close ends a rebuild still open (reason `closed`), in the close's transaction.
pub fn end_closed(w: &StateWriter, task: &str) -> Result<()> {
    if open(w.conn(), task)? {
        write_event(
            w,
            "rebuild_failed",
            "makibad",
            Some(task),
            &json!({"task_id": task, "reason": "closed"}),
        )?;
    }
    Ok(())
}

/// One open request, as the pass reads it.
#[derive(Clone)]
struct Job {
    request: i64,
    task: String,
    project: String,
    branch: String,
    default_branch: String,
    worktree: Option<String>,
    keep: Vec<String>,
}

enum Outcome {
    /// Nothing moved: why.
    Refused(String),
    Rebuilt {
        old: String,
        base: String,
        /// The old kept folder's new place, or what became of it.
        kept: std::result::Result<String, String>,
        /// The folders moved aside, taken out once the outcome is written.
        holds: Vec<(PathBuf, PathBuf)>,
    },
    /// Something moved and the job could not finish: why.
    Stuck(String),
}

pub struct Rebuild {
    places: Places,
    /// This organization's `makiba.org` tag.
    org: String,
    state: PathBuf,
    running: Running,
    tx: Sender<(Job, Outcome)>,
    rx: Receiver<(Job, Outcome)>,
}

impl Rebuild {
    pub fn new(places: Places, org: String) -> Rebuild {
        let state = places
            .state_db
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let (tx, rx) = channel();
        Rebuild {
            places,
            org,
            state,
            running: Running::default(),
            tx,
            rx,
        }
    }

    /// The tasks whose job runs, which the close waits for.
    pub fn running(&self) -> Running {
        Arc::clone(&self.running)
    }

    fn marker(&self, j: &Job) -> PathBuf {
        marker(&self.state, j)
    }

    /// One pass: write the outcomes of the jobs that ended, then start the job of each open
    /// request whose run is parked and has no terminal left.
    pub fn pass(&mut self, w: &StateWriter, base: &dyn Base) -> Result<()> {
        while let Ok((j, outcome)) = self.rx.try_recv() {
            match self.finish(w, &j, &outcome) {
                Ok(()) => {
                    self.running
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&j.task);
                }
                Err(e) => {
                    eprintln!(
                        "makibad: rebuild of {}: cannot record its outcome: {e}",
                        j.task
                    );
                    let _ = self.tx.send((j, outcome));
                    break;
                }
            }
        }
        type Row = (Job, String, bool);
        let rows: Vec<Row> = w
            .conn()
            .prepare(
                "SELECT ra.id, r.task_id, p.slug, COALESCE(r.branch, 'makiba/' || r.task_id),
                        COALESCE(p.default_branch, 'main'),
                        (SELECT worktree FROM run_launch WHERE run_id = r.id AND kind = 'code'
                         ORDER BY id DESC LIMIT 1),
                        json_extract(ra.payload_json, '$.keep'), r.status,
                        EXISTS (SELECT 1 FROM events s WHERE s.run_id = r.id
                                AND s.kind = 'rebuild_stuck' AND s.id > ra.id)
                 FROM events ra JOIN runs r ON r.id = ra.run_id
                 JOIN projects p ON p.id = r.project_id
                 WHERE ra.kind = 'rebuild_asked'
                   AND NOT EXISTS (SELECT 1 FROM events rd WHERE rd.run_id = r.id
                                   AND rd.kind IN ('branch_rebuilt', 'rebuild_failed')
                                   AND rd.id > ra.id)
                 ORDER BY ra.id",
            )?
            .query_map([], |r| {
                let keep: Option<String> = r.get(6)?;
                Ok((
                    Job {
                        request: r.get(0)?,
                        task: r.get(1)?,
                        project: r.get(2)?,
                        branch: r.get(3)?,
                        default_branch: r.get(4)?,
                        worktree: r.get(5)?,
                        keep: keep
                            .and_then(|k| serde_json::from_str(&k).ok())
                            .unwrap_or_default(),
                    },
                    r.get(7)?,
                    r.get(8)?,
                ))
            })?
            .collect::<std::result::Result<_, _>>()?;
        let mut listed: Option<Option<Vec<crate::base::Terminal>>> = None;
        for (j, status, stuck) in rows {
            if stuck || is_running(&self.running, &j.task) {
                continue;
            }
            let marker = self.marker(&j);
            if marker.symlink_metadata().is_ok() {
                // A start of makibad after a job that moved the old workplace aside.
                w.transaction(|w| {
                    stuck_record(
                        w,
                        &self.places,
                        &j,
                        "makibad stopped while it rebuilt the branch, after the old workplace \
                         was moved aside",
                        &marker,
                    )
                })?;
                continue;
            }
            if status != "parked" {
                continue;
            }
            // `run_parked` is written before the terminal is ended: only a list that shows none
            // of the task's terminals lets the job start.
            let terminals = listed.get_or_insert_with(|| base.list().ok());
            let Some(terminals) = terminals else {
                continue;
            };
            let left = terminals.iter().any(|t| {
                t.tags.get(TAG_ORG) == Some(&self.org)
                    && t.tags.get(TAG_TASK_ID).map(String::as_str) == Some(j.task.as_str())
            });
            if left {
                continue;
            }
            self.running
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(j.task.clone());
            let (places, state, tx) = (self.places.clone(), self.state.clone(), self.tx.clone());
            std::thread::spawn(move || {
                super::crash::arm(&state);
                let outcome = work(&places, &state, &j);
                let _ = tx.send((j, outcome));
            });
        }
        Ok(())
    }

    /// Write `outcome` of `j`, while its request is open; then take out what it moved aside.
    fn finish(&self, w: &StateWriter, j: &Job, outcome: &Outcome) -> Result<()> {
        let marker = self.marker(j);
        let written = w.transaction(|w| {
            let still: bool = w.conn().query_row(
                "SELECT EXISTS (SELECT 1 FROM events ra WHERE ra.id = ?1
                     AND ra.kind = 'rebuild_asked'
                     AND NOT EXISTS (SELECT 1 FROM events rd WHERE rd.run_id = ra.run_id
                                     AND rd.kind IN ('branch_rebuilt', 'rebuild_failed')
                                     AND rd.id > ra.id))",
                [j.request],
                |r| r.get(0),
            )?;
            if !still {
                return Ok(false);
            }
            let task = j.task.as_str();
            let c = j.request;
            match outcome {
                Outcome::Stuck(why) => {
                    stuck_record(w, &self.places, j, why, &marker)?;
                    Ok(false)
                }
                Outcome::Refused(why) => {
                    write_event(
                        w,
                        "rebuild_failed",
                        "makibad",
                        Some(task),
                        &json!({"task_id": task, "request": c, "reason": why}),
                    )?;
                    let woken = wake(
                        w,
                        task,
                        c,
                        &format!(
                            "makibad did not rebuild {} (rebuild request {c}): {why}. Nothing in \
                             your workplace was changed. Report blocked with what is in the way, \
                             or clear it (commit nothing; keep what you need in {}) and ask the \
                             secretary to ask again.",
                            j.branch,
                            run_repo::KEEP
                        ),
                    )?;
                    door::notice(
                        w,
                        AGENT_SECRETARY,
                        task,
                        &format!(
                            "The rebuild of {task} (request {c}) is refused, nothing moved: {why}.{}",
                            not_woken(woken)
                        ),
                    )?;
                    Ok(false)
                }
                Outcome::Rebuilt {
                    old, base, kept, ..
                } => {
                    let (b12, o12) = (short(base), short(old));
                    let keep = run_repo::KEEP;
                    write_event(
                        w,
                        "branch_rebuilt",
                        "makibad",
                        Some(task),
                        &json!({
                            "task_id": task, "request": c, "branch": j.branch, "old": old,
                            "base": base, "keep": j.keep,
                            "moved_keep": kept.as_ref().ok(),
                        }),
                    )?;
                    let kept_words = match kept {
                        Ok(at) => format!(", and your old kept folder is {at}/"),
                        Err(what) => format!("; {what}"),
                    };
                    let woken = wake(
                        w,
                        task,
                        c,
                        &format!(
                            "makibad rebuilt {} from origin/{} at {b12}; your old head {o12} is \
                             kept in the clone as refs/makiba/rebuilt/{task}/{c}. The paths you \
                             named are in {keep}/rebuilt/{c}/ as they were at {o12}{kept_words}. \
                             Put each file in place with the Read and Write tools, remake the \
                             rest with Edit or Write, then git add and git commit the test commit \
                             as under Test first; run no git step that moves the branch.",
                            j.branch, j.default_branch
                        ),
                    )?;
                    door::notice(
                        w,
                        AGENT_SECRETARY,
                        task,
                        &format!(
                            "makibad rebuilt {} (rebuild request {c}) from origin/{} at {b12}; \
                             the old head {o12} is kept in the project's repository as \
                             refs/makiba/rebuilt/{task}/{c}, the kept paths ({}) are in \
                             {keep}/rebuilt/{c}/ of the worktree{kept_words}.{}",
                            j.branch,
                            j.default_branch,
                            if j.keep.is_empty() {
                                "none".to_string()
                            } else {
                                j.keep.join(", ")
                            },
                            not_woken(woken)
                        ),
                    )?;
                    Ok(true)
                }
            }
        })?;
        if written && let Outcome::Rebuilt { holds, .. } = outcome {
            for (top, path) in holds {
                if let Err(e) = run_repo::take_out(top, path) {
                    eprintln!(
                        "makibad: rebuild of {}: cannot take out {}: {e}",
                        j.task,
                        path.display()
                    );
                }
            }
            if let Err(e) = std::fs::remove_file(&marker)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                eprintln!(
                    "makibad: rebuild of {}: cannot remove {}: {e}",
                    j.task,
                    marker.display()
                );
            }
        }
        Ok(())
    }
}

fn not_woken(woken: bool) -> &'static str {
    if woken {
        " The worker is woken with a notice saying where things are."
    } else {
        " The worker is not woken: the run is held (an auto-mode refusal waits for the person) or \
         no longer parked; tell the worker this notice's places once it is back."
    }
}

fn short(id: &str) -> &str {
    &id[..id.len().min(12)]
}

/// `<state>/rebuild/<task>-<request>`.
fn marker(state: &Path, j: &Job) -> PathBuf {
    state
        .join("rebuild")
        .join(format!("{}-{}", j.task, j.request))
}

/// The folders a job of `j` moves aside: (workplace, its holding name), (git folder, its holding
/// name). `None` when the workplace is not known.
fn holding(places: &Places, j: &Job) -> Option<((PathBuf, PathBuf), (PathBuf, PathBuf))> {
    let wp = PathBuf::from(j.worktree.as_deref()?);
    let gd = run_repo::dir(&places.settings, &j.task);
    let wp_hold = wp
        .parent()?
        .join(format!(".makiba-rebuild-{}-{}", j.task, j.request));
    let gd_hold = gd
        .parent()?
        .join(format!(".rebuild-{}-{}", j.task, j.request));
    Some(((wp, wp_hold), (gd, gd_hold)))
}

/// `rebuild_stuck` and the secretary's notice, in the caller's transaction.
fn stuck_record(w: &StateWriter, places: &Places, j: &Job, why: &str, marker: &Path) -> Result<()> {
    let task = j.task.as_str();
    let c = j.request;
    write_event(
        w,
        "rebuild_stuck",
        "makibad",
        Some(task),
        &json!({"task_id": task, "request": c, "reason": why,
                "marker": marker.display().to_string()}),
    )?;
    let places_words = match holding(places, j) {
        Some(((wp, wp_hold), (gd, gd_hold))) => format!(
            "The old workplace is at {} (its place is {}), its git folder at {} (its place is \
             {}); ",
            wp_hold.display(),
            wp.display(),
            gd_hold.display(),
            gd.display()
        ),
        None => String::new(),
    };
    door::notice(
        w,
        AGENT_SECRETARY,
        task,
        &format!(
            "The rebuild of {task} (request {c}) stopped after the old workplace was moved aside: \
             {why}. The run stays parked and nothing wakes it. {places_words}the old head is \
             refs/makiba/rebuilt/{task}/{c} in the project's repository; the marker is {}. \
             Finish by hand (put the old folders back, or remove the new ones), then close the \
             run.",
            marker.display()
        ),
    )?;
    Ok(())
}

/// Wake the run after its rebuild's outcome and leave `body` for its worker; nothing for a held
/// run. Whether it was woken.
fn wake(w: &StateWriter, task: &str, request: i64, body: &str) -> Result<bool> {
    let held: bool = w.conn().query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM runs r WHERE r.task_id = ?1 AND {})",
            super::auto_refused::HELD
        ),
        [task],
        |r| r.get(0),
    )?;
    if held || !park::unpark_rebuilt(w, task, json!(request))? {
        return Ok(false);
    }
    door::notice(w, &crate::spec::worker_agent_id(task), task, body)?;
    Ok(true)
}

/// `git -C <repo>` on the project's repository, no hook, literal paths.
fn clone_git(repo: &Path, args: &[&str]) -> std::result::Result<Vec<u8>, String> {
    let o = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", run_repo::HOOKS_OFF])
        .args(args)
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if o.status.success() {
        Ok(o.stdout)
    } else {
        Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&o.stderr).trim()
        ))
    }
}

fn clone_text(repo: &Path, args: &[&str]) -> std::result::Result<String, String> {
    clone_git(repo, args).map(|b| String::from_utf8_lossy(&b).trim().to_string())
}

/// What the checks found: the old head, the base, each kept path's blob and whether it runs.
struct Checked {
    repo: PathBuf,
    old: String,
    base: String,
    blobs: Vec<(String, String, bool)>,
}

/// Why the kept folder of the work tree `wt` cannot be carried into the fresh workplace, if it
/// cannot: git ignores it, so only a real folder (or none) is moved, and anything else at its name
/// would be taken out with the old workplace.
fn kept_folder_refused(wt: &Path) -> Option<String> {
    match wt.join(run_repo::KEEP).symlink_metadata() {
        Ok(m) if !m.file_type().is_dir() => Some(format!(
            "{} in the worktree is not a folder (a link or a file): move it into a folder of that \
             name, or remove it, so the rebuild keeps it",
            run_repo::KEEP
        )),
        _ => None,
    }
}

/// Step 1: nothing moves. `Err`: why the rebuild is refused.
fn check(places: &Places, j: &Job) -> std::result::Result<Checked, String> {
    let wt = j
        .worktree
        .as_deref()
        .ok_or("the run has no code worktree")?;
    let real = std::fs::canonicalize(wt).map_err(|e| format!("worktree {wt}: {e}"))?;
    let under =
        std::fs::canonicalize(&places.workers).is_ok_and(|t| real.starts_with(&t) && real != t);
    if !under || real != Path::new(wt) {
        return Err(format!(
            "{wt} is not a folder of its own under the workers folder {}",
            places.workers.display()
        ));
    }
    let gitdir = run_repo::dir(&places.settings, &j.task);
    if !run_repo::is_run(&gitdir, &real) {
        return Err(format!("{wt} has no repository of its own"));
    }
    let on = run_repo::read(&gitdir, &real, &["symbolic-ref", "--short", "-q", "HEAD"])
        .unwrap_or_default();
    if on != j.branch {
        return Err(format!("the worktree is on {on:?}, not on {}", j.branch));
    }
    for half in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-merge",
        "rebase-apply",
        "sequencer",
    ] {
        if gitdir.join(half).symlink_metadata().is_ok() {
            return Err(format!(
                "the worktree is in the middle of an operation ({half})"
            ));
        }
    }
    if let Some(why) = super::close::uncommitted(&gitdir, &real) {
        return Err(why);
    }
    if let Some(why) = kept_folder_refused(&real) {
        return Err(why);
    }
    let repo = places.repos.join(&j.project);
    let base = super::push::fetched_base(&repo, &j.default_branch).map_err(|e| {
        format!(
            "the base {} cannot be fetched from origin ({e})",
            j.default_branch
        )
    })?;
    if super::push::branch_at_origin(&repo, &j.branch)
        .map_err(|e| format!("origin cannot be read ({e})"))?
    {
        return Err(format!(
            "{} is at origin already: a pushed branch is never rebuilt",
            j.branch
        ));
    }
    let old = run_repo::read(
        &gitdir,
        &real,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/heads/{}^{{commit}}", j.branch),
        ],
    )?;
    let kept_ref = format!("refs/makiba/rebuilt/{}/{}", j.task, j.request);
    run_repo::deliver(&gitdir, &real, &repo, &old, &kept_ref, true)?;
    let fork = clone_text(&repo, &["merge-base", &old, &base])
        .map_err(|e| format!("the branch and the base share no commit ({e})"))?;
    let mut blobs = Vec::new();
    for p in &j.keep {
        let entry = clone_git(&repo, &["ls-tree", "-z", "--full-tree", &old, "--", p])?;
        let entry = String::from_utf8_lossy(&entry);
        let found = entry.split('\0').find_map(|e| {
            let (meta, path) = e.split_once('\t')?;
            let f: Vec<&str> = meta.split(' ').collect();
            (path == p && f.len() == 3 && f[1] == "blob" && ["100644", "100755"].contains(&f[0]))
                .then(|| (f[2].to_string(), f[0] == "100755"))
        });
        let Some((blob, exec)) = found else {
            return Err(format!(
                "{p} is not a regular file at the old head {}",
                short(&old)
            ));
        };
        let changed = clone_git(&repo, &["diff", "--name-only", "-z", &fork, &base, "--", p])?;
        if !changed.is_empty() {
            return Err(format!(
                "the base changed {p} since the branch began: the worker writes it again on the \
                 new base"
            ));
        }
        blobs.push((p.clone(), blob, exec));
    }
    Ok(Checked {
        repo,
        old,
        base,
        blobs,
    })
}

/// The whole job of `j`.
fn work(places: &Places, state: &Path, j: &Job) -> Outcome {
    let checked = match check(places, j) {
        Ok(c) => c,
        Err(why) => return Outcome::Refused(why),
    };
    let Some(((wp, wp_hold), (gd, gd_hold))) = holding(places, j) else {
        return Outcome::Refused("the run has no code worktree".into());
    };
    // Step 2: the marker first, so that a start of makibad after a move finds it.
    let marker = marker(state, j);
    let made = (|| -> std::io::Result<()> {
        let dir = marker.parent().unwrap_or(state);
        std::fs::create_dir_all(dir)?;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&marker)?
            .sync_all()?;
        std::fs::File::open(dir)?.sync_all()
    })();
    if let Err(e) = made {
        let _ = std::fs::remove_file(&marker);
        return Outcome::Refused(format!(
            "the marker {} cannot be made: {e}",
            marker.display()
        ));
    }
    if let Err(e) = std::fs::rename(&wp, &wp_hold) {
        let _ = std::fs::remove_file(&marker);
        return Outcome::Refused(format!("the workplace cannot be moved aside: {e}"));
    }
    if let Err(e) = std::fs::rename(&gd, &gd_hold) {
        if std::fs::rename(&wp_hold, &wp).is_ok() {
            let _ = std::fs::remove_file(&marker);
            return Outcome::Refused(format!("the run's git folder cannot be moved aside: {e}"));
        }
        return Outcome::Stuck(format!("the run's git folder cannot be moved aside: {e}"));
    }
    super::crash::point("rebuild_moved");
    let rest = || -> std::result::Result<std::result::Result<String, String>, String> {
        super::crash::hold("rebuild_create");
        let hooks = places.settings.with_file_name("git-hooks");
        let hooks = std::path::absolute(&hooks).map_err(|e| format!("{}: {e}", hooks.display()))?;
        run_repo::create_for_project(
            &checked.repo,
            &gd,
            &wp,
            &j.branch,
            &checked.base,
            &hooks,
            &j.project,
        )
        .map_err(|e| format!("the fresh workplace cannot be made: {e}"))?;
        // Step 4, into the fresh workplace no worker has had.
        let into = wp
            .join(run_repo::KEEP)
            .join("rebuilt")
            .join(j.request.to_string());
        for (p, blob, exec) in &checked.blobs {
            let dest = into.join(p);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("{}: {e}", parent.display()))?;
            }
            let bytes = clone_git(&checked.repo, &["cat-file", "blob", blob])?;
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(if *exec { 0o755 } else { 0o644 })
                .open(&dest)
                .map_err(|e| format!("{}: {e}", dest.display()))?;
            f.write_all(&bytes)
                .map_err(|e| format!("{}: {e}", dest.display()))?;
        }
        let old_keep = wp_hold.join(run_repo::KEEP);
        let moved = format!("{}/before-rebuild-{}", run_repo::KEEP, j.request);
        let kept = match old_keep.symlink_metadata() {
            Ok(m) if m.file_type().is_dir() => {
                std::fs::rename(&old_keep, wp.join(&moved))
                    .map_err(|e| format!("the old kept folder cannot be moved: {e}"))?;
                Ok(moved)
            }
            // The check refused this; met here, the old workplace is kept (stuck), not taken out.
            Ok(_) => {
                return Err(
                    "the old kept folder became a link or a file after the check; it is in the old \
                     workplace"
                        .to_string(),
                );
            }
            Err(_) => Err("there was no old kept folder".to_string()),
        };
        // Step 5: the check after the worker's calls reads the fresh work tree.
        let d = super::tracked_files::dir(&places.settings.with_file_name("git-hooks"), &j.task);
        if d.is_dir() {
            let _lock = hook::lock(&d, hook::LOCK_WAIT)?;
            hook::reset_state(&d)?;
        }
        Ok(kept)
    };
    match rest() {
        Ok(kept) => Outcome::Rebuilt {
            old: checked.old,
            base: checked.base,
            kept,
            holds: vec![
                (places.workers.clone(), wp_hold),
                (run_repo::root(&places.settings), gd_hold),
            ],
        },
        Err(why) => Outcome::Stuck(why),
    }
}

#[cfg(test)]
mod tests {
    use super::{kept_folder_refused, refused_path};

    #[test]
    fn a_kept_folder_that_is_not_a_folder_is_refused_before_anything_moves() {
        let root = std::env::temp_dir().join(format!("rebuild-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (none, dir, file, link) = (
            root.join("none"),
            root.join("dir"),
            root.join("file"),
            root.join("link"),
        );
        for wt in [&none, &dir, &file, &link] {
            std::fs::create_dir_all(wt).unwrap();
        }
        let keep = super::run_repo::KEEP;
        std::fs::create_dir(dir.join(keep)).unwrap();
        std::fs::write(file.join(keep), b"notes").unwrap();
        std::os::unix::fs::symlink(dir.join(keep), link.join(keep)).unwrap();
        assert_eq!(kept_folder_refused(&none), None);
        assert_eq!(kept_folder_refused(&dir), None);
        assert!(kept_folder_refused(&file).is_some());
        assert!(kept_folder_refused(&link).is_some());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_kept_path_is_a_plain_path_of_the_work_tree() {
        for ok in ["tests/adds.rs", "a", "src/x/y.rs", ".github-like/x"] {
            assert_eq!(refused_path(ok), None, "{ok}");
        }
        for bad in [
            "",
            "/abs",
            "a//b",
            "./a",
            "a/../b",
            "..",
            "a/",
            ".git/config",
            "x/.GIT/y",
            ".makiba-keep/x",
            "a\0b",
        ] {
            assert!(refused_path(bad).is_some(), "{bad:?}");
        }
    }
}
