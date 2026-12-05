//! The snapshot of each open code run's worktree (Issue 1100, lines L-K3 and L-K6 of
//! docs/design/lines.md): what holds a worker's own uncommitted work in its worktree without
//! reading the command. After Issue 697's option D a command written inside `bash -c`, `eval` or a
//! heredoc fed to a shell passes the text-reading hooks, and in the worker's own worktree nothing
//! else refuses it (docs/design/text-hook-refusals.md, section 5.3). Nothing can refuse it without
//! reading the command (git runs no hook before `checkout -- <path>`, `restore` or `clean`, and the
//! worker must write its worktree), so the loss is made undoable instead.
//!
//! A thread of `makibad`'s own, off the tick, takes one snapshot of every open code run per
//! interval (`MAKIBA_SNAPSHOT_INTERVAL_MS`, read at start, default 30000) into a bare repository
//! of its own, `<state>/snapshots/<task>.git`, outside the worker's write surface: one ref,
//! `refs/snapshots/worktree`, whose commits each hold the worktree's content, each on the one
//! before, made only when the content changed. The same thread removes a store once its run is no
//! longer open, so it is the store's one writer. Nothing goes into the ledger.
//!
//! The git run here is `makibad`'s, unsandboxed, on a folder the worker writes (as
//! `run_repo` requires): the git folder, index and work tree are given, never found from the
//! workplace; no hook, no fsmonitor, no submodule recursion, no system or global configuration;
//! and the store's own `info/attributes`, above any the worktree holds and written again before
//! every snapshot, turns every conversion off, so a file's bytes are kept and given back as they
//! were. The store holds every object it needs itself (no alternate: a clone's prune would take a
//! borrowed object away). Each git is killed when it runs longer than `MAKIBA_SNAPSHOT_TIMEOUT_MS`
//! (read at start, default 300000) or when `makibad` stops: a worker can make git wait for ever
//! (a named pipe where git reads an attributes or ignore file).
//!
//! Restoring is a read the worker, the secretary or the person makes with git and an index of
//! their own, which writes nothing in the store:
//! `GIT_INDEX_FILE=<file> git --git-dir <store> --work-tree <dir> read-tree <commit>`, then the
//! same with `checkout-index -a`.

use super::prepare::Places;
use super::run_repo;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The interval between two rounds, in milliseconds, read when `makibad` starts.
pub const INTERVAL_ENV: &str = "MAKIBA_SNAPSHOT_INTERVAL_MS";

/// The interval when `INTERVAL_ENV` is not set (the owner's choice for Issue 1100).
pub const INTERVAL_DEFAULT_MS: u64 = 30_000;

/// How long one git of a snapshot may run, in milliseconds, read when `makibad` starts.
pub const TIMEOUT_ENV: &str = "MAKIBA_SNAPSHOT_TIMEOUT_MS";

/// The limit when `TIMEOUT_ENV` is not set.
pub const TIMEOUT_DEFAULT_MS: u64 = 300_000;

/// The one ref of a store.
pub const REF: &str = "refs/snapshots/worktree";

/// The store's own attributes: no conversion of any kind, on the way in or out.
pub const ATTRIBUTES: &str = "* -text -eol -crlf -filter -ident -working-tree-encoding \
-export-ignore -export-subst\n";

/// Who makes a snapshot commit: no configuration is read, so the identity is given.
const IDENTITY: [(&str, &str); 4] = [
    ("GIT_AUTHOR_NAME", "makibad"),
    ("GIT_AUTHOR_EMAIL", "makibad@invalid"),
    ("GIT_COMMITTER_NAME", "makibad"),
    ("GIT_COMMITTER_EMAIL", "makibad@invalid"),
];

/// `<state>/snapshots`, beside `<state>/git` and `<state>/tmp`.
pub fn root(settings: &Path) -> PathBuf {
    settings.with_file_name("snapshots")
}

/// The store of `task`: `<state>/snapshots/<task>.git`.
pub fn store(settings: &Path, task: &str) -> PathBuf {
    root(settings).join(format!("{task}.git"))
}

/// A number of milliseconds from `var`, else `default`.
fn ms_from_env(var: &str, default: u64) -> Duration {
    let ms = std::env::var(var)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .unwrap_or(default);
    Duration::from_millis(ms)
}

/// The interval `INTERVAL_ENV` names, else the default.
pub fn interval_from_env() -> Duration {
    ms_from_env(INTERVAL_ENV, INTERVAL_DEFAULT_MS)
}

/// The limit `TIMEOUT_ENV` names, else the default.
pub fn timeout_from_env() -> Duration {
    ms_from_env(TIMEOUT_ENV, TIMEOUT_DEFAULT_MS)
}

/// When a git of a snapshot must give up: `makibad`'s stop, or its time limit.
#[derive(Clone, Copy)]
pub struct Limit<'a> {
    pub cancel: &'a AtomicBool,
    pub time: Duration,
}

/// Run `cmd`, killing it when `limit` says so; its output, or why it has none.
fn run(mut cmd: Command, what: &str, limit: Limit) -> Result<Output, String> {
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{what}: cannot run git: {e}"))?;
    // Read both pipes off this thread, so a git that writes much is never held on a full pipe.
    let drain = |p: Option<Box<dyn Read + Send>>| {
        std::thread::Builder::new().spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = p {
                let _ = p.read_to_end(&mut buf);
            }
            buf
        })
    };
    let readers = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    )
    .and_then(|out| {
        drain(
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        )
        .map(|err| (out, err))
    });
    // A reader that cannot be started: the git is killed and reaped, never left running.
    let (out, err) = match readers {
        Ok(r) => r,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{what}: cannot read git's output: {e}"));
        }
    };
    let until = Instant::now() + limit.time;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{what}: {e}"));
            }
        }
        let stopped = limit.cancel.load(Ordering::SeqCst);
        if stopped || Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            let _ = (out.join(), err.join());
            return Err(if stopped {
                format!("{what}: stopped with makibad")
            } else {
                format!(
                    "{what}: did not finish within {} ms",
                    limit.time.as_millis()
                )
            });
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    Ok(Output {
        status,
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
    })
}

/// Run `cmd`: its trimmed output, or git's message after `what`.
fn out(cmd: Command, what: &str, limit: Limit) -> Result<String, String> {
    let o = run(cmd, what, limit)?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
    } else {
        Err(format!(
            "{what}: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ))
    }
}

/// git on the store, reading no configuration but the store's own, running no hook.
fn git(store: &Path, work: Option<&Path>) -> Command {
    let mut c = Command::new("git");
    c.current_dir(store)
        .env("GIT_DIR", store)
        .env("GIT_INDEX_FILE", store.join("index"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_CONFIG")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_ATTR_SOURCE")
        .envs(IDENTITY)
        .args([
            "-c",
            run_repo::HOOKS_OFF,
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.safecrlf=false",
            "-c",
            "core.symlinks=true",
            "-c",
            "submodule.recurse=false",
        ])
        .stdin(Stdio::null());
    match work {
        Some(w) => c.env("GIT_WORK_TREE", w),
        None => c.env_remove("GIT_WORK_TREE"),
    };
    c
}

/// Make the store of a run whose project clone is `clone` when it is not there (bare, with the
/// clone's object format), and write its attributes and exclude file again, so a store a stop or
/// a crash left half made is mended before it is used.
fn make(store: &Path, clone: &Path, limit: Limit) -> Result<(), String> {
    if !store.join("HEAD").is_file() {
        let format = {
            let mut c = Command::new("git");
            c.arg("-C")
                .arg(clone)
                .args(["-c", run_repo::HOOKS_OFF])
                .args(["rev-parse", "--show-object-format"])
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .stdin(Stdio::null());
            out(c, "the clone's object format", limit)?
        };
        let parent = store
            .parent()
            .ok_or_else(|| format!("{} has no parent", store.display()))?;
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        let mut c = Command::new("git");
        c.args(["-c", run_repo::HOOKS_OFF, "init", "-q", "--bare"])
            .arg(format!("--object-format={format}"))
            .arg(store)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .stdin(Stdio::null());
        out(c, "git init of the snapshot store", limit)?;
    }
    let info = store.join("info");
    std::fs::create_dir_all(&info).map_err(|e| format!("{}: {e}", info.display()))?;
    let attributes = info.join("attributes");
    if std::fs::read(&attributes).ok().as_deref() != Some(ATTRIBUTES.as_bytes()) {
        std::fs::write(&attributes, ATTRIBUTES)
            .map_err(|e| format!("{}: {e}", attributes.display()))?;
    }
    // No exclude of the store's own: the worktree's ignore files alone decide.
    let exclude = info.join("exclude");
    if std::fs::read(&exclude)
        .map(|t| !t.is_empty())
        .unwrap_or(true)
    {
        std::fs::write(&exclude, "").map_err(|e| format!("{}: {e}", exclude.display()))?;
    }
    Ok(())
}

/// One snapshot of `workplace`, the worktree of `task` in `project`: `Ok(true)` when a commit was
/// made, `Ok(false)` when the content is the last snapshot's. Each git may run for as long as
/// `TIMEOUT_ENV` says.
pub fn take(places: &Places, project: &str, task: &str, workplace: &Path) -> Result<bool, String> {
    let never = AtomicBool::new(false);
    take_with(
        places,
        project,
        task,
        workplace,
        Limit {
            cancel: &never,
            time: timeout_from_env(),
        },
    )
}

/// `take`, each git killed as `limit` says.
pub fn take_with(
    places: &Places,
    project: &str,
    task: &str,
    workplace: &Path,
    limit: Limit,
) -> Result<bool, String> {
    if !workplace.is_dir() {
        return Err(format!("the worktree {} is not there", workplace.display()));
    }
    let store = store(&places.settings, task);
    make(&store, &places.repos.join(project), limit)?;
    // A git killed at its limit or at a stop leaves its lock. This thread is the store's one
    // writer and runs one git at a time, so a lock found here is such a leftover.
    for lock in [
        "index.lock",
        "HEAD.lock",
        "packed-refs.lock",
        "refs/snapshots/worktree.lock",
    ] {
        match std::fs::remove_file(store.join(lock)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("{}: {e}", store.join(lock).display()));
            }
            _ => {}
        }
    }
    let mut add = git(&store, Some(workplace));
    add.args(["add", "-A", "--ignore-errors", "--", "."]);
    // A file git cannot read is said and left out; the rest is taken.
    let o = run(add, "git add", limit)?;
    if !o.status.success() {
        eprintln!(
            "makibad: snapshot of {task}: git add: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        );
    }
    let mut write = git(&store, Some(workplace));
    write.arg("write-tree");
    let tree = out(write, "git write-tree", limit)?;
    let last = {
        let mut c = git(&store, None);
        c.args(["rev-parse", "--verify", "-q", &format!("{REF}^{{commit}}")]);
        run(c, "the last snapshot", limit)
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
    };
    if let Some(last) = &last {
        let mut c = git(&store, None);
        c.args(["rev-parse", &format!("{last}^{{tree}}")]);
        if out(c, "the last snapshot's tree", limit)? == tree {
            return Ok(false);
        }
    }
    let mut commit = git(&store, None);
    commit.args(["commit-tree", &tree, "-m", &format!("snapshot of {task}")]);
    if let Some(last) = &last {
        commit.args(["-p", last]);
    }
    let new = out(commit, "git commit-tree", limit)?;
    let mut update = git(&store, None);
    update.args(["update-ref", REF, &new]);
    match &last {
        Some(last) => update.arg(last),
        None => update.arg(""),
    };
    out(update, "git update-ref", limit)?;
    Ok(true)
}

/// The open code runs: task and project, from the ledger at `db`, read only.
fn open_code_runs(db: &Path) -> Result<Vec<(String, String)>, String> {
    let c = rusqlite::Connection::open_with_flags(
        db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| e.to_string())?;
    c.busy_timeout(Duration::from_secs(5))
        .map_err(|e| e.to_string())?;
    let mut st = c
        .prepare(
            "SELECT r.task_id, p.slug FROM runs r JOIN projects p ON p.id = r.project_id
             WHERE r.status IN ('queued', 'in_use', 'review', 'suspended', 'parked')
               AND EXISTS (SELECT 1 FROM run_launch l WHERE l.run_id = r.id AND l.kind = 'code')
             ORDER BY r.id",
        )
        .map_err(|e| e.to_string())?;
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())
}

/// A plain name: no separator, not `.` or `..`.
fn plain(s: &str) -> bool {
    !s.is_empty() && s != "." && s != ".." && !s.contains(['/', '\\'])
}

/// One round: a snapshot of each open code run whose worktree is there, then the store of every
/// run no longer open removed. Each failure is said in `makibad.log` and the round goes on.
pub fn round(places: &Places) -> Result<(), String> {
    let never = AtomicBool::new(false);
    round_with(
        places,
        Limit {
            cancel: &never,
            time: timeout_from_env(),
        },
    )
}

/// `round`, each git killed as `limit` says; a stop ends it early.
pub fn round_with(places: &Places, limit: Limit) -> Result<(), String> {
    let runs = open_code_runs(&places.state_db)?;
    for (task, project) in &runs {
        if limit.cancel.load(Ordering::SeqCst) {
            return Ok(());
        }
        if !plain(task) || !plain(project) {
            continue;
        }
        let workplace = places.workplace("code", project, task);
        if !workplace.is_dir() {
            continue;
        }
        if let Err(why) = take_with(places, project, task, &workplace, limit) {
            eprintln!("makibad: snapshot of {task}: {why}");
        }
    }
    let root = root(&places.settings);
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(task) = name.strip_suffix(".git") else {
            continue;
        };
        if runs.iter().any(|(t, _)| t == task) {
            continue;
        }
        if let Err(why) = run_repo::remove_under(&root, &entry.path()) {
            eprintln!("makibad: snapshot of {task}: {why}");
        }
    }
    Ok(())
}

/// The thread of `makibad` that runs a round every `every` until it is dropped; the drop stops
/// the git under way and joins the thread.
pub struct Snapshots {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Snapshots {
    pub fn start(places: Places, every: Duration, time: Duration) -> Snapshots {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("snapshots".into())
            .spawn(move || {
                let limit = Limit {
                    cancel: &flag,
                    time,
                };
                while !flag.load(Ordering::SeqCst) {
                    if let Err(why) = round_with(&places, limit) {
                        eprintln!("makibad: snapshot round: {why}");
                    }
                    let until = Instant::now() + every;
                    while !flag.load(Ordering::SeqCst) && Instant::now() < until {
                        std::thread::sleep(Duration::from_millis(50).min(every));
                    }
                }
            });
        let thread = match thread {
            Ok(t) => Some(t),
            Err(e) => {
                eprintln!(
                    "makibad: the snapshot thread did not start ({e}): no worktree is kept until the next start"
                );
                None
            }
        };
        Snapshots { stop, thread }
    }
}

impl Drop for Snapshots {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
