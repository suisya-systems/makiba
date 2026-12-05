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
//! and the store's own `info/attributes`, above any the worktree holds, turns every conversion
//! off, so a file's bytes are kept and given back as they were. The objects borrow the project
//! clone's (read only to the worker), never the run's own repository.
//!
//! Restoring is a read the worker, the secretary or the person makes with git and an index of
//! their own, which writes nothing in the store:
//! `GIT_INDEX_FILE=<file> git --git-dir <store> --work-tree <dir> read-tree <commit>`, then the
//! same with `checkout-index -a`.

use super::prepare::Places;
use super::run_repo;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The interval between two rounds, in milliseconds, read when `makibad` starts.
pub const INTERVAL_ENV: &str = "MAKIBA_SNAPSHOT_INTERVAL_MS";

/// The interval when `INTERVAL_ENV` is not set (the owner's choice for Issue 1100).
pub const INTERVAL_DEFAULT_MS: u64 = 30_000;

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

/// The interval `INTERVAL_ENV` names, else the default.
pub fn interval_from_env() -> Duration {
    let ms = std::env::var(INTERVAL_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .unwrap_or(INTERVAL_DEFAULT_MS);
    Duration::from_millis(ms)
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

/// Make the store of a run whose project clone is `clone`, when it is not there: bare, with the
/// clone's object format, its objects borrowed from the clone's, and the attributes above.
fn make(store: &Path, clone: &Path) -> Result<(), String> {
    if store.join("HEAD").is_file() {
        return Ok(());
    }
    let format = {
        let mut c = Command::new("git");
        c.arg("-C")
            .arg(clone)
            .args(["-c", run_repo::HOOKS_OFF])
            .args(["rev-parse", "--show-object-format"])
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .stdin(Stdio::null());
        run_repo::out(c, "the clone's object format")?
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
    run_repo::out(c, "git init of the snapshot store")?;
    let info = store.join("info");
    std::fs::create_dir_all(&info).map_err(|e| format!("{}: {e}", info.display()))?;
    std::fs::write(info.join("attributes"), ATTRIBUTES)
        .map_err(|e| format!("{}: {e}", info.display()))?;
    // No exclude of the store's own: the worktree's ignore files alone decide.
    std::fs::write(info.join("exclude"), "").map_err(|e| format!("{}: {e}", info.display()))?;
    let objects = clone.join(".git").join("objects");
    if objects.is_dir() {
        let alt = store.join("objects").join("info");
        std::fs::create_dir_all(&alt).map_err(|e| format!("{}: {e}", alt.display()))?;
        let objects = std::path::absolute(&objects).unwrap_or(objects);
        std::fs::write(
            alt.join("alternates"),
            format!("{}\n", objects.to_string_lossy()),
        )
        .map_err(|e| format!("{}: {e}", alt.display()))?;
    }
    Ok(())
}

/// One snapshot of `workplace`, the worktree of `task` in `project`: `Ok(true)` when a commit was
/// made, `Ok(false)` when the content is the last snapshot's.
pub fn take(places: &Places, project: &str, task: &str, workplace: &Path) -> Result<bool, String> {
    if !workplace.is_dir() {
        return Err(format!("the worktree {} is not there", workplace.display()));
    }
    let store = store(&places.settings, task);
    make(&store, &places.repos.join(project))?;
    let mut add = git(&store, Some(workplace));
    add.args(["add", "-A", "--ignore-errors", "--", "."]);
    // A file git cannot read is said and left out; the rest is taken.
    let o = add.output().map_err(|e| format!("cannot run git: {e}"))?;
    if !o.status.success() {
        eprintln!(
            "makibad: snapshot of {task}: git add: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        );
    }
    let mut write = git(&store, Some(workplace));
    write.arg("write-tree");
    let tree = run_repo::out(write, "git write-tree")?;
    let last = {
        let mut c = git(&store, None);
        c.args(["rev-parse", "--verify", "-q", &format!("{REF}^{{commit}}")]);
        c.output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
    };
    if let Some(last) = &last {
        let mut c = git(&store, None);
        c.args(["rev-parse", &format!("{last}^{{tree}}")]);
        if run_repo::out(c, "the last snapshot's tree")? == tree {
            return Ok(false);
        }
    }
    let mut commit = git(&store, None);
    commit.args(["commit-tree", &tree, "-m", &format!("snapshot of {task}")]);
    if let Some(last) = &last {
        commit.args(["-p", last]);
    }
    let new = run_repo::out(commit, "git commit-tree")?;
    let mut update = git(&store, None);
    update.args(["update-ref", REF, &new]);
    match &last {
        Some(last) => update.arg(last),
        None => update.arg(""),
    };
    run_repo::out(update, "git update-ref")?;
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
    let runs = open_code_runs(&places.state_db)?;
    for (task, project) in &runs {
        if !plain(task) || !plain(project) {
            continue;
        }
        let workplace = places.workplace("code", project, task);
        if !workplace.is_dir() {
            continue;
        }
        if let Err(why) = take(places, project, task, &workplace) {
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

/// The thread of `makibad` that runs a round every `every` until `stop` is set; joined at the
/// stop.
pub struct Snapshots {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Snapshots {
    pub fn start(places: Places, every: Duration) -> Snapshots {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("snapshots".into())
            .spawn(move || {
                while !flag.load(Ordering::SeqCst) {
                    if let Err(why) = round(&places) {
                        eprintln!("makibad: snapshot round: {why}");
                    }
                    let until = Instant::now() + every;
                    while !flag.load(Ordering::SeqCst) && Instant::now() < until {
                        std::thread::sleep(Duration::from_millis(50).min(every));
                    }
                }
            })
            .ok();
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
