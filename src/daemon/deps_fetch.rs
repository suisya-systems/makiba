//! The project's dependencies fetched on the host after a landing changes a lock file (Issue
//! 2424).
//!
//! Workers cannot write the dependency cache, so a crate a landed pull request adds is missing on
//! the host until something fetches it there. This pass runs the project's fetch command for the
//! new main, and `dispatch` launches no new task of the project until it has.
//!
//! - The record: `deps_checked`, on the project, one per check: the tip checked (`base_head`, a
//!   `landing_scanned`'s), the range read (`from`), the lock files of `LOCKS` changed in it, the
//!   runs of the command, and the outcome: `none` (no lock file changed), `fetched`, `failed`, or
//!   `off` (the person's setting). The project's good tip G is the `base_head` of its newest
//!   record that is not `failed`; every check reads the lock files changed from G (or, when G is
//!   not an ancestor of the tip, from the `from` of the oldest scan whose `landed_event` is past
//!   G's), so scans that pile up are read as one range and a failure is never passed over.
//! - The first pass ever (no `baseline` record in the ledger) writes a baseline record at each
//!   scanned project's newest tip, and one for the organization: what landed before this pass ran
//!   is not fetched by it.
//! - The command: the setting `deps_fetch` of the project, set by the person alone (`off`, or a
//!   command line run with no shell); unset, the default of each changed lock file's row of
//!   `LOCKS`. It runs once per changed lock file, in that file's folder of a checkout of the tip
//!   written into makibad's own folder (a repository that borrows the clone's objects: the clone
//!   is not changed; every git call is killed at the timeout and at makibad's stop),
//!   with makibad's environment, so it fills the cache the workers read. Its process group is
//!   killed at the timeout and at makibad's stop.
//! - A failure raises one escalated entry for the person with the output, and a notice to the
//!   secretary; it is tried again every `RETRY` without telling again. The next record that is
//!   not `failed` withdraws it. So does the setting `off`, every pass.
//! - The hold (`held`): a project whose setting is not `off` is held while its newest record is
//!   `failed`, while its newest scan is not checked, or while a landing is recorded and not
//!   scanned (the tracking ref a run starts on can move before the scan is written). A project
//!   never scanned is held by the last only when its clone is in the repositories folder. A
//!   landing not scanned after `HOLD_TELL` is told once, in the same kind of entry.
//!
//! No state beside the ledger but the running job and the retry times.

use crate::db::Result;
use crate::db::writer::{NewEvent, StateWriter};
use crate::spec::AGENT_SECRETARY;
use crate::status_local::Mask;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The setting's key (`config`, a project's).
pub const KEY: &str = "deps_fetch";
/// The setting's value that runs nothing and holds nothing.
pub const OFF: &str = "off";
/// The lock files a landing is read for, and the command line each runs while nothing is set
/// (words separated by single spaces, as the setting's value).
pub const LOCKS: &[(&str, &str)] = &[("Cargo.lock", "cargo fetch --locked")];
/// `context_json.stop_line` of the entries this pass raises.
pub const LINE: &str = "deps_fetch";
/// How long after a failure the command runs again (milliseconds).
pub const RETRY_ENV: &str = "MAKIBA_DEPS_FETCH_RETRY_MS";
/// How long one run of the command may take (milliseconds).
pub const TIMEOUT_ENV: &str = "MAKIBA_DEPS_FETCH_TIMEOUT_MS";
/// How long a landing may stay unscanned before the person is told (milliseconds).
pub const HOLD_TELL_ENV: &str = "MAKIBA_DEPS_HOLD_TELL_MS";

const RETRY: Duration = Duration::from_secs(10 * 60);
const TIMEOUT: Duration = Duration::from_secs(15 * 60);
const HOLD_TELL: Duration = Duration::from_secs(60 * 60);
/// Bytes of output kept.
const OUTPUT_KEEP: u64 = 2000;
/// The longest value of the setting, and its most words.
const VALUE_MAX: usize = 512;
const WORDS_MAX: usize = 16;

/// The value the person sets, checked: `off`, or 1 to 16 words of printable ASCII separated by
/// single spaces, with no character a shell would read (no shell runs it).
pub fn value(v: &str) -> std::result::Result<String, String> {
    if v == OFF {
        return Ok(v.into());
    }
    let bad = |c: char| !c.is_ascii_graphic() || "'\"\\$`;|&<>".contains(c);
    let words: Vec<&str> = v.split(' ').collect();
    if v.is_empty()
        || v.len() > VALUE_MAX
        || words.len() > WORDS_MAX
        || words.iter().any(|w| w.is_empty() || w.chars().any(bad))
    {
        return Err(format!(
            "{KEY} is off, or a command of 1 to {WORDS_MAX} words separated by single spaces \
             (at most {VALUE_MAX} bytes, printable ASCII with no quote, backslash, $, backtick, \
             ;, |, &, < or >), run with no shell in the changed lock file's folder"
        ));
    }
    Ok(v.into())
}

/// The commands that run while nothing is set, by lock file.
pub fn defaults() -> Value {
    let mut m = serde_json::Map::new();
    for (lock, line) in LOCKS {
        m.insert((*lock).into(), json!(line));
    }
    Value::Object(m)
}

fn ms(var: &str, default: Duration) -> Duration {
    std::env::var(var)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .map_or(default, Duration::from_millis)
}

fn setting(c: &Connection, slug: &str) -> rusqlite::Result<Option<String>> {
    super::language::get(c, slug, KEY)
}

/// A record as `newest` reads it: (event id, landed_event, outcome, base_head).
type Record = (i64, i64, String, Option<String>);

/// The project's newest record.
fn newest(c: &Connection, project: i64) -> rusqlite::Result<Option<Record>> {
    c.query_row(
        "SELECT id, coalesce(json_extract(payload_json, '$.landed_event'), 0),
                json_extract(payload_json, '$.outcome'), json_extract(payload_json, '$.base_head')
         FROM events WHERE kind = 'deps_checked' AND project_id = ?1 ORDER BY id DESC LIMIT 1",
        [project],
        |r| r.try_into(),
    )
    .optional()
}

/// The project's newest scan: (landed_event, base_head, task of its run).
fn newest_scan(c: &Connection, project: i64) -> rusqlite::Result<Option<(i64, String, String)>> {
    c.query_row(
        "SELECT json_extract(e.payload_json, '$.landed_event'),
                json_extract(e.payload_json, '$.base_head'), r.task_id
         FROM events e JOIN runs r ON r.id = e.run_id
         WHERE e.kind = 'landing_scanned' AND r.project_id = ?1
           AND json_extract(e.payload_json, '$.base_head') IS NOT NULL
         ORDER BY json_extract(e.payload_json, '$.landed_event') DESC, e.id DESC LIMIT 1",
        [project],
        |r| r.try_into(),
    )
    .optional()
}

/// A landing as `newest_merge` reads it: (event id, merge commit, when it was recorded).
type Merge = (i64, String, String);

/// The project's newest landing recorded.
fn newest_merge(c: &Connection, project: i64) -> rusqlite::Result<Option<Merge>> {
    c.query_row(
        "SELECT e.id, json_extract(e.payload_json, '$.merge_commit'), e.occurred_at
         FROM events e JOIN runs r ON r.id = e.run_id
         WHERE e.kind = 'pr_merged' AND r.project_id = ?1
           AND json_extract(e.payload_json, '$.merge_commit') IS NOT NULL
         ORDER BY e.id DESC LIMIT 1",
        [project],
        |r| r.try_into(),
    )
    .optional()
}

/// The project's newest landing that is scanned.
fn newest_scanned(c: &Connection, project: i64) -> rusqlite::Result<Option<i64>> {
    c.query_row(
        "SELECT max(json_extract(e.payload_json, '$.landed_event')) FROM events e
         JOIN runs r ON r.id = e.run_id WHERE e.kind = 'landing_scanned' AND r.project_id = ?1",
        [project],
        |r| r.get(0),
    )
}

/// `newest_scanned`, kept until the ledger changes (Issue 2562).
fn kept_scanned(w: &StateWriter, project: i64) -> rusqlite::Result<Option<i64>> {
    w.kept(format!("deps_fetch: newest scanned {project}"), || {
        newest_scanned(w.conn(), project)
    })
}

/// `newest_merge`, kept likewise. For a project without a landing it reads those of every other.
fn kept_merge(w: &StateWriter, project: i64) -> rusqlite::Result<Option<Merge>> {
    w.kept(format!("deps_fetch: newest merge {project}"), || {
        newest_merge(w.conn(), project)
    })
}

/// `setting`, kept likewise. For a project without one it reads those of every project and key.
fn kept_setting(w: &StateWriter, slug: &str) -> rusqlite::Result<Option<String>> {
    w.kept(format!("deps_fetch: setting {slug}"), || {
        setting(w.conn(), slug)
    })
}

/// `newest`, kept likewise.
fn kept_newest(w: &StateWriter, project: i64) -> rusqlite::Result<Option<Record>> {
    w.kept(format!("deps_fetch: newest record {project}"), || {
        newest(w.conn(), project)
    })
}

/// Read what `sweep` asks of each project's history before its transaction, in which nothing read
/// is kept (Issue 2562), and only what `sweep` asks: its setting; of a project that is `off` its
/// newest record, of another its newest landing and, when it has one, the newest that is scanned.
/// An error is dropped here, and `sweep`'s own read gives it.
fn read_ahead(w: &StateWriter) {
    let of = |project: i64, slug: &str| -> rusqlite::Result<()> {
        if kept_setting(w, slug)?.as_deref() == Some(OFF) {
            kept_newest(w, project)?;
        } else if kept_merge(w, project)?.is_some() {
            kept_scanned(w, project)?;
        }
        Ok(())
    };
    for (project, slug) in projects(w.conn()).unwrap_or_default() {
        let _ = of(project, &slug);
    }
}

/// Whether rule 3 holds the project: its newest landing `merge` is not scanned (`scanned`: the
/// newest one that is). A project never scanned only when its clone is in `repos`. The answer is
/// the merge commit and the seconds since the landing was recorded.
fn unscanned(
    c: &Connection,
    merge: Option<Merge>,
    slug: &str,
    repos: Option<&Path>,
    scanned: impl FnOnce() -> rusqlite::Result<Option<i64>>,
) -> rusqlite::Result<Option<(String, f64)>> {
    let Some((merged, merge, at)) = merge else {
        return Ok(None);
    };
    let age = c.query_row(
        "SELECT (julianday('now') - julianday(?1)) * 86400.0",
        [at],
        |r| r.get(0),
    )?;
    let waits = match scanned()? {
        Some(s) => merged > s,
        None => repos.is_some_and(|d| d.join(slug).is_dir()),
    };
    Ok(waits.then_some((merge, age)))
}

/// Whether a new task of `project` waits for its dependencies (`dispatch`): see the module.
pub(super) fn held(c: &Connection, project: i64, repos: Option<&Path>) -> rusqlite::Result<bool> {
    let Some(slug) = c
        .query_row("SELECT slug FROM projects WHERE id = ?1", [project], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
    else {
        return Ok(false);
    };
    if setting(c, &slug)?.as_deref() == Some(OFF) {
        return Ok(false);
    }
    let last = newest(c, project)?;
    if last.as_ref().is_some_and(|l| l.2 == "failed") {
        return Ok(true);
    }
    if let Some((landed, _, _)) = newest_scan(c, project)?
        && last.as_ref().is_none_or(|l| l.1 < landed)
    {
        return Ok(true);
    }
    let scanned = || newest_scanned(c, project);
    Ok(unscanned(c, newest_merge(c, project)?, &slug, repos, scanned)?.is_some())
}

/// A check due: the project, its tip and the range's possible starts.
#[derive(Clone)]
struct Due {
    project: i64,
    slug: String,
    landed: i64,
    tip: String,
    /// G, when there is one.
    good: Option<String>,
    /// The `from` of the oldest scan past G's `landed_event`.
    fallback: Option<String>,
    /// The person's command, split; `None`: the defaults.
    command: Option<Vec<String>>,
}

/// One run of the command.
#[derive(Clone)]
struct Ran {
    folder: String,
    argv: Vec<String>,
    exit: Option<String>,
}

/// What a check found.
struct Found {
    from: String,
    locks: Vec<String>,
    runs: Vec<Ran>,
    failed: bool,
    output: String,
}

struct Job {
    due: Due,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    rx: Receiver<Option<Found>>,
}

/// The pass of the loop.
pub struct DepsFetch {
    repos: PathBuf,
    work: PathBuf,
    retry: Duration,
    timeout: Duration,
    hold_tell: Duration,
    job: Option<Job>,
    baselined: bool,
    not_before: HashMap<i64, Instant>,
}

impl DepsFetch {
    /// The pass over the clones of `repos`, checking out into `work` (makibad's own folder).
    pub fn new(repos: PathBuf, work: PathBuf) -> DepsFetch {
        DepsFetch {
            repos,
            work,
            retry: ms(RETRY_ENV, RETRY),
            timeout: ms(TIMEOUT_ENV, TIMEOUT),
            hold_tell: ms(HOLD_TELL_ENV, HOLD_TELL),
            job: None,
            baselined: false,
            not_before: HashMap::new(),
        }
    }

    /// The retry, the timeout of one run, and how long an unscanned landing waits to be told.
    pub fn times(mut self, retry: Duration, timeout: Duration, hold_tell: Duration) -> DepsFetch {
        (self.retry, self.timeout, self.hold_tell) = (retry, timeout, hold_tell);
        self
    }

    pub fn pass(&mut self, w: &StateWriter) -> Result<()> {
        if !self.baselined {
            w.transaction(baseline)?;
            self.baselined = true;
        }
        if let Some(job) = &mut self.job {
            let got = match job.rx.try_recv() {
                Ok(f) => Some(f),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(None),
            };
            if let Some(found) = got {
                let mut job = self.job.take().expect("a job is running");
                if let Some(h) = job.handle.take() {
                    let _ = h.join();
                }
                match found {
                    Some(f) => {
                        let failed = f.failed;
                        w.transaction(|w| record(w, &job.due, Some(&f)))?;
                        if failed {
                            self.not_before
                                .insert(job.due.project, Instant::now() + self.retry);
                        }
                    }
                    None => {
                        self.not_before
                            .insert(job.due.project, Instant::now() + self.retry);
                    }
                }
            }
        }
        read_ahead(w);
        w.transaction(|w| sweep(w, &self.repos, self.hold_tell))?;
        if self.job.is_some() {
            return Ok(());
        }
        let now = Instant::now();
        // Kept until the ledger changes (Issue 2562).
        for due in w.kept("deps_fetch: due", || due(w.conn()))? {
            // A failed check, or one that wrote nothing, waits its retry time: it does not hold
            // the one job slot from the other projects.
            if self.not_before.get(&due.project).is_some_and(|t| *t > now) {
                continue;
            }
            if due.command.as_ref().is_some_and(|c| c == &[OFF]) {
                w.transaction(|w| record(w, &due, None))?;
                continue;
            }
            let (tx, rx) = channel();
            let cancel = Arc::new(AtomicBool::new(false));
            let clone = self.repos.join(&due.slug);
            let work = self.work.join(&due.slug);
            let (d, c, timeout) = (due.clone(), cancel.clone(), self.timeout);
            let handle = std::thread::spawn(move || {
                let f = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    check(&clone, &work, &d, timeout, &c)
                }))
                .unwrap_or(None);
                let _ = tx.send(f);
            });
            self.job = Some(Job {
                due,
                cancel,
                handle: Some(handle),
                rx,
            });
            break;
        }
        Ok(())
    }
}

impl Drop for DepsFetch {
    fn drop(&mut self) {
        if let Some(job) = &mut self.job {
            job.cancel.store(true, Ordering::SeqCst);
            if let Some(h) = job.handle.take() {
                let _ = h.join();
            }
        }
    }
}

/// Every project: (id, slug).
fn projects(c: &Connection) -> rusqlite::Result<Vec<(i64, String)>> {
    let mut q = c.prepare("SELECT id, slug FROM projects ORDER BY id")?;
    q.query_map([], |r| r.try_into())?.collect()
}

/// The projects with a scan: (id, slug).
fn scanned_projects(c: &Connection) -> rusqlite::Result<Vec<(i64, String)>> {
    let mut q = c.prepare(
        "SELECT DISTINCT p.id, p.slug FROM projects p JOIN runs r ON r.project_id = p.id
         JOIN events e ON e.run_id = r.id WHERE e.kind = 'landing_scanned' ORDER BY p.id",
    )?;
    q.query_map([], |r| r.try_into())?.collect()
}

/// The first pass ever: a baseline record at each scanned project's newest tip, and the
/// organization's, so that a restart writes none again.
fn baseline(w: &StateWriter) -> Result<()> {
    let c = w.conn();
    let done: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'deps_checked'
                        AND json_extract(payload_json, '$.baseline') = 1)",
        [],
        |r| r.get(0),
    )?;
    if done {
        return Ok(());
    }
    for (project, slug) in scanned_projects(c)? {
        if newest(c, project)?.is_some() {
            continue;
        }
        let Some((landed, tip, _)) = newest_scan(c, project)? else {
            continue;
        };
        let payload = json!({"baseline": true, "landed_event": landed, "base_head": tip,
                             "from": tip, "locks": [], "runs": [], "outcome": "none"});
        event(w, Some(&slug), &payload)?;
    }
    event(w, None, &json!({"baseline": true, "outcome": "none"}))?;
    Ok(())
}

fn event(w: &StateWriter, slug: Option<&str>, payload: &Value) -> Result<i64> {
    w.append_event(&NewEvent {
        kind: "deps_checked",
        actor: Some("makibad"),
        payload: Some(payload),
        project_slug: slug,
        ..Default::default()
    })
}

/// The checks due, one per project with a scan not checked, or a failure to try again.
fn due(c: &Connection) -> Result<Vec<Due>> {
    let mut out = Vec::new();
    for (project, slug) in scanned_projects(c)? {
        let Some((landed, tip, _)) = newest_scan(c, project)? else {
            continue;
        };
        let last = newest(c, project)?;
        let fresh = last.as_ref().is_none_or(|l| l.1 < landed);
        let retry = last.as_ref().is_some_and(|l| l.2 == "failed");
        if !fresh && !retry {
            continue;
        }
        let good: Option<(Option<String>, i64)> = c
            .query_row(
                "SELECT json_extract(payload_json, '$.base_head'),
                        coalesce(json_extract(payload_json, '$.landed_event'), 0)
                 FROM events WHERE kind = 'deps_checked' AND project_id = ?1
                   AND json_extract(payload_json, '$.outcome') != 'failed'
                 ORDER BY id DESC LIMIT 1",
                [project],
                |r| r.try_into(),
            )
            .optional()?;
        let (good, past) = good.map_or((None, 0), |(g, l)| (g, l));
        let fallback: Option<String> = c
            .query_row(
                "SELECT json_extract(e.payload_json, '$.from') FROM events e
                 JOIN runs r ON r.id = e.run_id
                 WHERE e.kind = 'landing_scanned' AND r.project_id = ?1
                   AND json_extract(e.payload_json, '$.landed_event') > ?2
                 ORDER BY json_extract(e.payload_json, '$.landed_event'), e.id LIMIT 1",
                params![project, past],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let command = setting(c, &slug)?.map(|v| v.split(' ').map(String::from).collect());
        out.push(Due {
            project,
            slug,
            landed,
            tip,
            good,
            fallback,
            command,
        });
    }
    Ok(out)
}

/// git in `repo`, hooks off, killed at `timeout` and at `cancel` (`gh::run_gh_for`): its trimmed
/// output, or `None`.
fn git<S: AsRef<std::ffi::OsStr>>(
    repo: &Path,
    args: &[S],
    timeout: Duration,
    cancel: &AtomicBool,
) -> Option<String> {
    let out = git_raw(repo, args, timeout, cancel)?;
    Some(String::from_utf8_lossy(&out).trim().to_string())
}

/// `git` with its output as bytes, as it is: a path may begin or end with white space, and need
/// not be UTF-8.
fn git_raw<S: AsRef<std::ffi::OsStr>>(
    repo: &Path,
    args: &[S],
    timeout: Duration,
    cancel: &AtomicBool,
) -> Option<Vec<u8>> {
    let mut all = vec![
        std::ffi::OsStr::new("-c"),
        std::ffi::OsStr::new(super::run_repo::HOOKS_OFF),
        std::ffi::OsStr::new("-c"),
        std::ffi::OsStr::new("core.quotePath=false"),
    ];
    all.extend(args.iter().map(AsRef::as_ref));
    super::gh::run_bounded("git", &all, Some(repo), cancel, timeout, "git").ok()
}

/// The check on its thread; `None`: nothing to write (git failed or makibad stops).
fn check(
    clone: &Path,
    work: &Path,
    d: &Due,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Option<Found> {
    let git = |repo: &Path, args: &[&str]| git(repo, args, timeout, cancel);
    let ancestor = |g: &String| git(clone, &["merge-base", "--is-ancestor", g, &d.tip]).is_some();
    let from = d
        .good
        .clone()
        .filter(ancestor)
        .or_else(|| d.fallback.clone())
        .unwrap_or_else(|| d.tip.clone());
    // The paths changed and still there at the tip (`d`: not the deleted), in one git call, so a
    // git that fails or is stopped writes nothing rather than a range with a lock file left out;
    // `-z`: each path as it is, never quoted.
    let changed = git_raw(
        clone,
        &[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "--diff-filter=d",
            &from,
            &d.tip,
        ],
        timeout,
        cancel,
    )?;
    // Each path as its bytes, which need not be UTF-8: the folder a command runs in is the
    // path's own, and only the record shows it as text.
    let mut locks: Vec<&[u8]> = changed
        .split(|b| *b == 0)
        .filter(|p| {
            let name = p.rsplit(|b| *b == b'/').next().unwrap_or(p);
            LOCKS.iter().any(|(l, _)| l.as_bytes() == name)
        })
        .collect();
    locks.sort();
    let mut found = Found {
        from,
        locks: locks
            .iter()
            .map(|l| String::from_utf8_lossy(l).into_owned())
            .collect(),
        runs: Vec::new(),
        failed: false,
        output: String::new(),
    };
    if locks.is_empty() {
        return Some(found);
    }
    let _ = std::fs::remove_dir_all(work);
    // The tip's tree in a repository of makibad's own that borrows the clone's objects: the
    // clone itself is not changed.
    let tree = work.join("tree");
    std::fs::create_dir_all(work).ok()?;
    let os = std::ffi::OsStr::new;
    let made = self::git(
        work,
        &[
            os("clone"),
            os("-q"),
            os("--shared"),
            os("--no-checkout"),
            clone.as_os_str(),
            tree.as_os_str(),
        ],
        timeout,
        cancel,
    )
    .is_some()
        && git(&tree, &["checkout", "-q", "--detach", &d.tip]).is_some();
    if !made {
        let _ = std::fs::remove_dir_all(work);
        return None;
    }
    for (n, lock) in locks.iter().enumerate() {
        let lock = Path::new(std::ffi::OsStr::from_bytes(lock));
        let name = lock.file_name().map(|f| f.as_bytes()).unwrap_or_default();
        let argv: Vec<String> = match &d.command {
            Some(c) => c.clone(),
            None => LOCKS
                .iter()
                .find(|(l, _)| l.as_bytes() == name)
                .map(|(_, line)| line.split(' ').map(String::from).collect())
                .unwrap_or_default(),
        };
        let at = lock.parent().unwrap_or(Path::new(""));
        let folder = at.to_string_lossy().into_owned();
        let log = work.join(format!("output-{n}"));
        let exit = run(&argv, &tree.join(at), &log, timeout, cancel);
        if cancel.load(Ordering::SeqCst) {
            let _ = std::fs::remove_dir_all(work);
            return None;
        }
        let ok = exit.as_deref() == Some("0");
        found.runs.push(Ran {
            folder: if folder.is_empty() {
                ".".into()
            } else {
                folder
            },
            argv,
            exit,
        });
        if !ok {
            found.failed = true;
            found.output = tail(&log);
            break;
        }
    }
    let _ = std::fs::remove_dir_all(work);
    Some(found)
}

/// Run `argv` in `cwd`, output into `log`, in its own process group, killed at `timeout` or at
/// `cancel`: its exit code, `signal <n>`, `timeout`, or `None` when it did not start.
fn run(
    argv: &[String],
    cwd: &Path,
    log: &Path,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Option<String> {
    let (program, args) = argv.split_first()?;
    let out = File::create(log).ok()?;
    let err = out.try_clone().ok()?;
    let started = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .process_group(0)
        .spawn();
    let mut child = match started {
        Ok(c) => c,
        Err(e) => {
            let _ = std::fs::write(log, format!("{program}: {e}\n"));
            return Some("not started".into());
        }
    };
    let end = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(s)) => {
                return Some(match (s.code(), s.signal()) {
                    (Some(c), _) => c.to_string(),
                    (None, Some(n)) => format!("signal {n}"),
                    _ => "unknown".into(),
                });
            }
            Ok(None) => {}
            Err(_) => return Some("unknown".into()),
        }
        let stop = cancel.load(Ordering::SeqCst);
        if stop || Instant::now() >= end {
            // SAFETY: a negative pid names the process group the child was started in (its own).
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.kill();
            let _ = child.wait();
            return Some("timeout".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The last `OUTPUT_KEEP` bytes of `log`, as text.
fn tail(log: &Path) -> String {
    let Ok(mut f) = File::open(log) else {
        return String::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(OUTPUT_KEEP)));
    let mut raw = Vec::new();
    let _ = f.take(OUTPUT_KEEP).read_to_end(&mut raw);
    String::from_utf8_lossy(&raw)
        .chars()
        .map(|c| if c.is_control() && c != '\n' { ' ' } else { c })
        .collect()
}

fn short(s: &str) -> &str {
    &s[..s.len().min(7)]
}

/// The open entries of `slug` (of `reason` alone when given) withdrawn: how many.
fn withdraw(w: &StateWriter, slug: &str, reason: Option<&str>) -> Result<usize> {
    Ok(w.conn().execute(
        "UPDATE pending SET status = 'withdrawn',
           context_json = json_set(context_json, '$.withdrawn_by', 'makibad')
         WHERE run_id IS NULL AND status IN ('open', 'escalated', 'set_aside')
           AND json_extract(context_json, '$.stop_line') = ?1
           AND json_extract(context_json, '$.project') = ?2
           AND (?3 IS NULL OR json_extract(context_json, '$.reason') = ?3)",
        params![LINE, slug, reason],
    )?)
}

/// An escalated entry for the person and the secretary's notice: its id.
fn raise(w: &StateWriter, slug: &str, question: &str, context: Value) -> Result<i64> {
    w.conn().execute(
        "INSERT INTO pending (run_id, kind, question, context_json, status)
         VALUES (NULL, 'question', ?1, ?2, 'escalated')",
        params![question, context.to_string()],
    )?;
    let id = w.conn().last_insert_rowid();
    super::door::notice_untasked(
        w,
        AGENT_SECRETARY,
        &format!(
            "{slug}: pending entry {id} is escalated for the person ({KEY}): {question} Put it to \
             the person with its link; the answer comes back to you."
        ),
    )?;
    Ok(id)
}

/// The record of a check (`found`), or of the setting `off`, with its entry or withdrawal, in the
/// caller's transaction. A check whose project moved on while it ran is dropped.
fn record(w: &StateWriter, d: &Due, found: Option<&Found>) -> Result<()> {
    let c = w.conn();
    let last = newest(c, d.project)?;
    let still = newest_scan(c, d.project)?.is_some_and(|s| s.0 == d.landed)
        && last
            .as_ref()
            .is_none_or(|l| l.1 < d.landed || l.2 == "failed");
    if !still {
        return Ok(());
    }
    let was_failed = last.as_ref().is_some_and(|l| l.2 == "failed");
    let mask = Mask::new(c);
    let (outcome, mut payload) = match found {
        None => (
            OFF,
            json!({"landed_event": d.landed, "base_head": d.tip, "from": d.tip, "locks": [],
                   "runs": [], "outcome": OFF}),
        ),
        Some(f) => {
            let outcome = if f.locks.is_empty() {
                "none"
            } else if f.failed {
                "failed"
            } else {
                "fetched"
            };
            let runs: Vec<Value> = f
                .runs
                .iter()
                .map(|r| json!({"folder": r.folder, "argv": r.argv, "exit": r.exit}))
                .collect();
            (
                outcome,
                json!({"landed_event": d.landed, "base_head": d.tip, "from": f.from,
                       "locks": f.locks, "runs": runs, "outcome": outcome,
                       "exit": f.runs.last().and_then(|r| r.exit.clone()),
                       "output": mask.text(&f.output)}),
            )
        }
    };
    // A check written: the landing it waited for is scanned.
    withdraw(w, &d.slug, Some("unscanned"))?;
    if outcome == "failed" {
        if !was_failed {
            let f = found.expect("a failure is a check");
            let ran = f.runs.last().expect("a failure ran");
            let command = ran.argv.join(" ");
            let question = format!(
                "`{command}` failed for {} at {} after {} changed (exit {}); launches of {} wait. \
                 Fix the host so it succeeds (makibad tries again every few minutes), or set \
                 {KEY} off for the project?",
                d.slug,
                short(&d.tip),
                f.locks.join(", "),
                ran.exit.as_deref().unwrap_or("?"),
                d.slug
            );
            let context = json!({
                "by": "makibad", "to": crate::spec::AGENT_PERSON, "stop_line": LINE,
                "project": d.slug, "reason": "failed", "owner": true,
                "command": command, "folder": ran.folder, "output": payload["output"],
                "background": "Workers cannot write the dependency cache, so makibad fetches a \
                               landed lock file's dependencies on the host before it starts the \
                               project's next task. The fetch failed.",
                "if_yes": "makibad keeps trying; the project's new tasks wait until it succeeds",
                "if_no": format!("the person runs makiba config set {KEY} off --project {}, and \
                                  new tasks start without the fetch", d.slug),
                "recommend": "Fix the host.", "why": "a task started now cannot build",
                "recommend_answer": "yes",
            });
            let id = raise(w, &d.slug, &question, context)?;
            payload["entry"] = json!(id);
        }
    } else if withdraw(w, &d.slug, None)? > 0 || was_failed {
        super::door::notice_untasked(
            w,
            AGENT_SECRETARY,
            &format!(
                "{}: {KEY} is {outcome} at {}; the project's new tasks start again, and its \
                 entries are withdrawn.",
                d.slug,
                short(&d.tip)
            ),
        )?;
    }
    event(w, Some(&d.slug), &payload)?;
    Ok(())
}

/// Each pass: the setting `off` withdraws a project's entries (and records `off` over a failure);
/// a landing not scanned after `hold_tell` is told once.
fn sweep(w: &StateWriter, repos: &Path, hold_tell: Duration) -> Result<()> {
    for (project, slug) in projects(w.conn())? {
        let off = kept_setting(w, &slug)?.as_deref() == Some(OFF);
        if off {
            let last = kept_newest(w, project)?;
            // `off` over a failure, at the newest scan (a later one than the failed check's
            // too), so the failure does not stand while another project's check runs.
            if last.is_some_and(|l| l.2 == "failed")
                && let Some((landed, tip, _)) = newest_scan(w.conn(), project)?
            {
                let d = Due {
                    project,
                    slug: slug.clone(),
                    landed,
                    tip,
                    good: None,
                    fallback: None,
                    command: None,
                };
                record(w, &d, None)?;
            }
            if withdraw(w, &slug, None)? > 0 {
                super::door::notice_untasked(
                    w,
                    AGENT_SECRETARY,
                    &format!(
                        "{slug}: {KEY} is off; the project's new tasks start without the fetch, \
                         and its entries are withdrawn."
                    ),
                )?;
            }
            continue;
        }
        let scanned = || kept_scanned(w, project);
        let landed = kept_merge(w, project)?;
        let Some((merge, age)) = unscanned(w.conn(), landed, &slug, Some(repos), scanned)? else {
            continue;
        };
        if age < hold_tell.as_secs_f64() {
            continue;
        }
        let told: bool = w.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM pending WHERE run_id IS NULL
                            AND json_extract(context_json, '$.stop_line') = ?1
                            AND json_extract(context_json, '$.project') = ?2
                            AND json_extract(context_json, '$.key') = ?3)",
            params![LINE, slug, format!("unscanned:{merge}")],
            |r| r.get(0),
        )?;
        if told {
            continue;
        }
        let question = format!(
            "The landing of {} in {slug} is not scanned yet, so makibad cannot fetch its \
             dependencies, and the project's new tasks wait. Fix the clone's fetch (yes), or set \
             {KEY} off for the project?",
            short(&merge)
        );
        let context = json!({
            "by": "makibad", "to": crate::spec::AGENT_PERSON, "stop_line": LINE,
            "project": slug, "reason": "unscanned", "key": format!("unscanned:{merge}"),
            "owner": true,
            "background": "makibad reads a landing's lock files once its landing scan has \
                           fetched the project's clone; that scan has not been written.",
            "if_yes": "the project's new tasks wait until the scan and the fetch are written",
            "if_no": format!("the person runs makiba config set {KEY} off --project {slug}"),
            "recommend": "Fix the clone's fetch.", "why": "new tasks would start unchecked",
            "recommend_answer": "yes",
        });
        raise(w, &slug, &question, context)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::writer::RunUpsert;

    /// A landing of `slug` recorded and scanned at `tip` from `from`: the landing's event.
    fn scanned(w: &StateWriter, slug: &str, task: &str, from: &str, tip: &str) -> i64 {
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: slug,
            status: Some("completed"),
            ..Default::default()
        })
        .unwrap();
        let landed = w
            .append_event(&NewEvent {
                kind: "pr_merged",
                actor: Some("makibad"),
                run_task_id: Some(task),
                payload: Some(&json!({"merge_commit": tip})),
                ..Default::default()
            })
            .unwrap();
        w.append_event(&NewEvent {
            kind: "landing_scanned",
            actor: Some("makibad"),
            run_task_id: Some(task),
            payload: Some(&json!({"landed_event": landed, "base_head": tip, "from": from})),
            ..Default::default()
        })
        .unwrap();
        landed
    }

    fn set(w: &StateWriter, slug: &str, value: &str) {
        w.append_event(&NewEvent {
            kind: "config_set",
            actor: Some("person"),
            payload: Some(&json!({"project": slug, "key": KEY, "value": value})),
            ..Default::default()
        })
        .unwrap();
    }

    /// Issue 2562: the newest scanned landing is read ahead of the sweep only where the sweep asks
    /// it: not of a project that is off, nor of one without a landing.
    #[test]
    fn the_newest_scanned_landing_is_read_ahead_only_where_the_sweep_asks_it() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        scanned(&w, "on", "t1", "a", "b");
        scanned(&w, "off", "t2", "a", "b");
        set(&w, "off", OFF);
        w.upsert_run(&RunUpsert {
            task_id: "t3",
            project_slug: "bare",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        read_ahead(&w);
        let mut read = Vec::new();
        for (project, slug) in projects(w.conn()).unwrap() {
            let mut fresh = false;
            w.kept(format!("deps_fetch: newest scanned {project}"), || {
                fresh = true;
                Result::Ok(None::<i64>)
            })
            .unwrap();
            if !fresh {
                read.push(slug);
            }
        }
        assert_eq!(read, ["on"]);
    }

    /// Issue 2562: with a project without a landing and one that is off beside it, what a pass
    /// costs while nothing changes does not grow with the landings, checks and settings of a third.
    #[test]
    fn a_warm_pass_costs_the_same_on_twice_the_history_of_another_project() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU64, Ordering};
        let steps = |landings: usize| {
            let dir = tempfile::tempdir().unwrap();
            let mut w = StateWriter::open(&dir.path().join("state.db")).unwrap();
            for (task, slug) in [("b", "bare"), ("o", "off")] {
                w.upsert_run(&RunUpsert {
                    task_id: task,
                    project_slug: slug,
                    status: Some("in_use"),
                    ..Default::default()
                })
                .unwrap();
            }
            set(&w, "off", OFF);
            for i in 0..landings {
                let landed = scanned(&w, "p", &format!("t{i}"), "a", "a");
                w.append_event(&NewEvent {
                    kind: "deps_checked",
                    actor: Some("makibad"),
                    project_slug: Some("p"),
                    payload: Some(&json!({"landed_event": landed, "outcome": "none"})),
                    ..Default::default()
                })
                .unwrap();
                set(&w, "p", "cargo fetch");
            }
            // Every scan is checked, so no pass starts a check.
            let mut pass = DepsFetch::new(dir.path().join("repos"), dir.path().join("work"));
            for _ in 0..2 {
                pass.pass(&w).unwrap();
                assert!(pass.job.is_none());
            }
            let count = Arc::new(AtomicU64::new(0));
            let of = count.clone();
            w.conn_mut()
                .progress_handler(
                    1,
                    Some(move || {
                        of.fetch_add(1, Ordering::Relaxed);
                        false
                    }),
                )
                .unwrap();
            pass.pass(&w).unwrap();
            assert!(pass.job.is_none());
            count.load(Ordering::Relaxed)
        };
        assert_eq!(steps(20), steps(40));
    }

    /// Issue 2562: the read made ahead of the sweep gives no error of its own. A scan record whose
    /// `landed_event` is no integer stops nothing while its project is off, where the sweep does
    /// not read it; once the project is not off, the sweep's own read says it.
    #[test]
    fn a_scan_record_that_cannot_be_read_stops_the_pass_only_where_the_sweep_reads_it() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        scanned(&w, "p", "t1", "a", "b");
        w.append_event(&NewEvent {
            kind: "landing_scanned",
            actor: Some("makibad"),
            run_task_id: Some("t1"),
            payload: Some(&json!({"landed_event": "none"})),
            ..Default::default()
        })
        .unwrap();
        let sweep = || w.transaction(|w| sweep(w, dir.path(), HOLD_TELL));
        set(&w, "p", OFF);
        read_ahead(&w);
        sweep().unwrap();
        set(&w, "p", "cargo fetch");
        read_ahead(&w);
        assert!(sweep().is_err());
    }

    /// The changed lock files are read in one git call: a deleted one is left out, and a check
    /// stopped before it writes nothing (never a range with a lock file left out).
    #[test]
    fn the_changed_lock_files_are_read_in_one_call() {
        let dir = tempfile::tempdir().unwrap();
        let clone = dir.path().join("clone");
        std::fs::create_dir_all(clone.join("a")).unwrap();
        std::fs::create_dir_all(clone.join("b")).unwrap();
        // A folder whose name git would quote, and whose first byte trimming would drop.
        let odd = " c\td";
        std::fs::create_dir_all(clone.join(odd)).unwrap();
        let git_ok = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&clone)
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
        };
        git_ok(&["init", "-q"]);
        std::fs::write(clone.join("a/Cargo.lock"), "a1").unwrap();
        std::fs::write(clone.join("b/Cargo.lock"), "b1").unwrap();
        std::fs::write(clone.join(odd).join("Cargo.lock"), "c1").unwrap();
        let odd_lock = format!("{odd}/Cargo.lock");
        git_ok(&["add", "a/Cargo.lock", "b/Cargo.lock", &odd_lock]);
        git_ok(&["commit", "-q", "-m", "one"]);
        let one = git_ok(&["rev-parse", "HEAD"]);
        std::fs::write(clone.join("a/Cargo.lock"), "a2").unwrap();
        std::fs::write(clone.join(&odd_lock), "c2").unwrap();
        // Names that are not UTF-8: a source file, and a folder with a lock file.
        let raw = |b: &[u8]| PathBuf::from(std::ffi::OsStr::from_bytes(b));
        let bin = clone.join("e");
        std::fs::create_dir_all(bin.join(raw(b"f\xff"))).unwrap();
        std::fs::write(bin.join(raw(b"x\xfe.rs")), "1").unwrap();
        std::fs::write(bin.join(raw(b"f\xff")).join("Cargo.lock"), "f1").unwrap();
        git_ok(&["add", "e"]);
        git_ok(&["rm", "-q", "b/Cargo.lock"]);
        git_ok(&["commit", "-q", "-am", "two"]);
        let two = git_ok(&["rev-parse", "HEAD"]);
        let d = Due {
            project: 1,
            slug: "p".into(),
            landed: 1,
            tip: two,
            good: Some(one),
            fallback: None,
            command: Some(vec!["true".into()]),
        };
        let work = dir.path().join("work");
        let go = AtomicBool::new(false);
        let f = check(&clone, &work, &d, Duration::from_secs(60), &go).unwrap();
        assert_eq!(
            f.locks,
            [odd_lock.as_str(), "a/Cargo.lock", "e/f\u{fffd}/Cargo.lock"],
            "the deleted lock file is left out, an oddly named folder's is kept"
        );
        // Each command ran in its lock file's own folder (a folder not there fails the run).
        assert!(!f.failed, "{}", f.output);
        assert_eq!(f.runs.len(), 3);
        let stop = AtomicBool::new(true);
        assert!(
            check(&clone, &work, &d, Duration::from_secs(60), &stop).is_none(),
            "a stopped check writes nothing"
        );
    }

    /// A git call of the check ends at makibad's stop and at its deadline, whatever git does.
    #[test]
    fn a_git_call_of_the_check_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let stop = AtomicBool::new(true);
        let at = Instant::now();
        assert_eq!(
            git(dir.path(), &["--version"], Duration::from_secs(60), &stop),
            None,
            "a stopped check runs no git"
        );
        assert!(at.elapsed() < Duration::from_secs(5));
        let go = AtomicBool::new(false);
        assert!(git(dir.path(), &["--version"], Duration::from_secs(60), &go).is_some());
    }

    /// A check that writes nothing (its clone cannot be read) waits its retry time, so another
    /// project's check is not starved behind it.
    #[test]
    fn a_check_that_writes_nothing_does_not_starve_another_project() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        let repos = dir.path().join("repos");
        let mut pass = DepsFetch::new(repos.clone(), dir.path().join("work")).times(
            Duration::from_secs(60),
            Duration::from_secs(30),
            Duration::from_secs(3600),
        );
        pass.pass(&w).unwrap();
        for slug in ["a", "b"] {
            w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
                .unwrap();
        }
        // b's clone: two commits, the second changing only a source file.
        let b = repos.join("b");
        std::fs::create_dir_all(&b).unwrap();
        let git = |args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(&b)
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
            assert!(ok.status.success(), "git {args:?}");
            String::from_utf8_lossy(&ok.stdout).trim().to_string()
        };
        git(&["init", "-q"]);
        std::fs::write(b.join("x.rs"), "1").unwrap();
        git(&["add", "x.rs"]);
        git(&["commit", "-q", "-m", "one"]);
        let one = git(&["rev-parse", "HEAD"]);
        std::fs::write(b.join("x.rs"), "2").unwrap();
        git(&["commit", "-q", "-am", "two"]);
        let two = git(&["rev-parse", "HEAD"]);
        // a has no clone: its check writes nothing.
        scanned(&w, "a", "ta", "a0", "a1");
        scanned(&w, "b", "tb", &one, &two);
        let checked = |w: &StateWriter| -> bool {
            w.conn()
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM events e JOIN projects p ON p.id = e.project_id
                     WHERE e.kind = 'deps_checked' AND p.slug = 'b')",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
        };
        let end = Instant::now() + Duration::from_secs(30);
        while !checked(&w) {
            assert!(Instant::now() < end, "b was never checked");
            pass.pass(&w).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The first pass ever writes one baseline at each scanned project's newest tip, which holds
    /// nothing and is the range's start of the next check; a restart writes none again.
    #[test]
    fn the_first_pass_ever_writes_a_baseline_once() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        scanned(&w, "p", "t1", "a0", "a1");
        let p: i64 = w
            .conn()
            .query_row("SELECT id FROM projects WHERE slug = 'p'", [], |r| r.get(0))
            .unwrap();
        assert!(held(w.conn(), p, None).unwrap(), "scanned, not checked");
        let repos = dir.path().join("repos");
        let mut pass = DepsFetch::new(repos.clone(), dir.path().join("work"));
        pass.pass(&w).unwrap();
        let last = newest(w.conn(), p).unwrap().unwrap();
        assert_eq!((last.2.as_str(), last.3.as_deref()), ("none", Some("a1")));
        assert!(
            !held(w.conn(), p, None).unwrap(),
            "the baseline holds nothing"
        );
        let count = |w: &StateWriter| -> i64 {
            w.conn()
                .query_row(
                    "SELECT count(*) FROM events WHERE kind = 'deps_checked'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
        };
        let before = count(&w);
        drop(pass);
        DepsFetch::new(repos, dir.path().join("work"))
            .pass(&w)
            .unwrap();
        assert_eq!(count(&w), before, "a restart writes no baseline again");
        // The next scan's check reads its range from the baseline's tip.
        scanned(&w, "p", "t2", "a1", "a2");
        let due = due(w.conn()).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].good.as_deref(), Some("a1"));
        assert_eq!(due[0].fallback.as_deref(), Some("a1"));
    }

    #[test]
    fn the_value_is_off_or_plain_words() {
        assert!(value("off").is_ok());
        assert!(value("cargo fetch --locked").is_ok());
        assert!(value("/usr/local/bin/fetch-deps").is_ok());
        for bad in [
            "",
            "cargo  fetch",
            "a;b",
            "a|b",
            "$HOME/x",
            "a 'b'",
            "a\tb",
            " cargo",
        ] {
            assert!(value(bad).is_err(), "{bad:?}");
        }
        assert!(value("a ".repeat(17).trim_end()).is_err());
    }
}
