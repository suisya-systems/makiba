//! Issue 725: a close's git calls and its ending of the run's terminals run off the tick, so a
//! close held in one of them does not hold the heartbeat, and the close still completes once it
//! goes on.
//!
//! `makibad` runs in this process on `Local` (tests/common/local.rs), the door in this process too,
//! on the same `state.db`, with the person's key; the run is made as tests/close_off_tick.rs makes
//! one (a real worktree of the run's own repository, a `verified` launch, its terminal, a done
//! report).
//!
//! The step is made slow by a debug build's hold point, as tests/close_off_tick.rs holds the
//! removal (Issue 644): `close_terminals` in `<state>/makibad.hold-at` holds the close before it
//! ends the run's terminals, `close_git` before its first git call on the run's repository, until
//! the test removes `<state>/makibad.held`. While it is held the close is still `accepted`, the
//! worktree in its place, and the heartbeat must go on being written; once released, the close is
//! `done` and the worktree out of its place. A step on the tick would hold the tick there, and the
//! heartbeat with it.
//!
//! The workers, documents and repositories folders are one temporary root per test process; each
//! test has its own state folder.

mod common;

use common::local::Local;
use common::makibad;
use makiba::base::{Base, LaunchSpec};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// makibad's heartbeat interval (`daemon::HEARTBEAT`), and the slack a beat may be late by.
const HEARTBEAT: Duration = Duration::from_secs(10);
const SLACK: Duration = Duration::from_secs(5);
/// How long the test watches the heartbeat while the step is held.
const WATCH: Duration = Duration::from_secs(25);
const WAIT: Duration = Duration::from_secs(60);

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The root of the organization's folders, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(root.join("workers")).unwrap();
        std::fs::create_dir_all(root.join("docs")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let origin = root.join("origin.git");
        git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        }
        root
    })
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

struct Org {
    state: PathBuf,
    base: Local,
    daemon: Option<Daemon>,
}

/// Lets a held step go, stops the daemon and ends every terminal when the test ends.
impl Drop for Org {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.state.join("makibad.held"));
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
        for t in self.base.list().unwrap_or_default() {
            let _ = self.base.end(&t.id);
        }
    }
}

impl Org {
    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, base, flag) = (self.state.clone(), self.base.clone(), stop.clone());
        let d =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(base.clone()), flag));
        self.daemon = Some((stop, d));
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            if self.read::<i64>("SELECT subscribed FROM dispatcher") == Some(1) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("makibad did not subscribe within {WAIT:?}");
    }

    fn read<T: rusqlite::types::FromSql>(&self, sql: &str) -> Option<T> {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .and_then(|c| c.query_row(sql, [], |r| r.get(0)))
        .ok()
    }

    fn heartbeat(&self) -> Option<String> {
        self.read("SELECT heartbeat_at FROM dispatcher WHERE id = 1")
    }

    fn close_status(&self) -> Option<String> {
        self.read("SELECT status FROM commands WHERE verb = 'close' ORDER BY id DESC LIMIT 1")
    }

    fn held(&self) -> PathBuf {
        self.state.join("makibad.held")
    }

    fn terminals(&self) -> usize {
        self.base.list().map(|l| l.len()).unwrap_or_default()
    }
}

/// Wait up to `limit` for `done`, polling the heartbeat meanwhile into `beats`.
fn watch(org: &Org, beats: &mut Beats, limit: Duration, done: impl Fn() -> bool) -> bool {
    let until = Instant::now() + limit;
    loop {
        beats.poll(org);
        if done() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The heartbeat's changes as the test's clock saw them, from `since`.
struct Beats {
    since: Instant,
    last: Option<String>,
    changes: Vec<Instant>,
}

impl Beats {
    fn new(org: &Org) -> Beats {
        Beats {
            since: Instant::now(),
            last: org.heartbeat(),
            changes: Vec::new(),
        }
    }

    fn poll(&mut self, org: &Org) {
        let now = org.heartbeat();
        if now.is_some() && now != self.last {
            self.changes.push(Instant::now());
            self.last = now;
        }
    }

    /// The longest time the heartbeat did not move, from `since` to now.
    fn longest_gap(&self) -> Duration {
        let mut at = self.since;
        let mut longest = Duration::ZERO;
        for c in self.changes.iter().chain(std::iter::once(&Instant::now())) {
            longest = longest.max(c.duration_since(at));
            at = *c;
        }
        longest
    }
}

/// A run of `task` with a real worktree, a `verified` launch whose terminal runs, and a done
/// report; `makibad` started with `hold` in `makibad.hold-at`, its heartbeat written. Returns the
/// organization, the door, the person's key and the worktree.
fn run_held(task: &str, hold: &str) -> (Org, Door, String, PathBuf) {
    let root = root();
    let state = root.join(format!("state-{task}"));
    let settings = state.join("settings");
    std::fs::create_dir_all(&settings).unwrap();
    let mut org = Org {
        state: state.clone(),
        base: Local::new(),
        daemon: None,
    };
    std::fs::write(settings.join(format!("{task}.json")), "{}").unwrap();
    let wt = root.join("workers/p").join(task);
    makiba::daemon::run_repo::create(
        &root.join("repos/p"),
        &makiba::daemon::run_repo::dir(&settings, task),
        &wt,
        &format!("makiba/{task}"),
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();

    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
    let spawn = format!("{task}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, spawn, wt.to_string_lossy()],
        )
        .unwrap();
    let worker = issue_key(
        &w,
        Role::Worker,
        &format!("w-{task}"),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    org.base
        .launch(&LaunchSpec {
            argv: vec!["sleep".into(), "600".into()],
            cwd: root.to_path_buf(),
            name: spawn.clone(),
            tags: BTreeMap::from([
                ("makiba.role".to_string(), "worker".to_string()),
                ("makiba.task_id".to_string(), task.to_string()),
                ("makiba.spawn".to_string(), spawn.clone()),
                (
                    "makiba.org".to_string(),
                    state.to_string_lossy().into_owned(),
                ),
            ]),
            env: BTreeMap::new(),
            unset: vec![],
        })
        .unwrap();
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Local::new()),
        "fake".into(),
    );
    door.handle(
        Some(&worker),
        "report",
        json!({"state": "done", "task": task, "text": "finished"}),
        None,
        false,
    )
    .unwrap();

    std::fs::write(state.join("makibad.hold-at"), hold).unwrap();
    org.start();
    let until = Instant::now() + WAIT;
    while org.heartbeat().is_none() {
        assert!(
            Instant::now() < until,
            "no heartbeat within {WAIT:?} of the start"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    (org, door, person, wt)
}

/// Close the run of `task` (`abandon` as given) while the close is held at `hold`: the close
/// reaches the hold, stays `accepted` with the worktree in its place while the heartbeat goes on,
/// and is `done` with the worktree out of its place once released. Returns the organization.
fn close_held(task: &str, hold: &str, abandon: bool) -> Org {
    let (org, door, person, wt) = run_held(task, hold);
    let mut beats = Beats::new(&org);
    door.handle(
        Some(&person),
        "close",
        json!({"task_id": task, "abandon": abandon}),
        None,
        false,
    )
    .expect("the close is accepted");

    assert!(
        watch(&org, &mut beats, WAIT, || org.held().exists()),
        "the close did not reach its hold {hold} within {WAIT:?} (close {:?}; the worktree {} \
         exists: {})",
        org.close_status(),
        wt.display(),
        wt.exists()
    );
    watch(&org, &mut beats, WATCH, || false);
    assert!(
        org.held().exists(),
        "the close is still held after the watch"
    );
    assert_eq!(
        org.close_status().as_deref(),
        Some("accepted"),
        "the close is not finished while it is held at {hold}"
    );
    assert!(
        wt.exists(),
        "the worktree is in its place while {hold} is held"
    );
    assert!(
        beats.changes.len() >= 2,
        "the heartbeat moved {} times in the {:?} after the close",
        beats.changes.len(),
        beats.since.elapsed()
    );
    let gap = beats.longest_gap();
    assert!(
        gap <= HEARTBEAT + SLACK,
        "the heartbeat did not move for {gap:?} while the close was held at {hold}"
    );

    std::fs::remove_file(org.held()).unwrap();
    assert!(
        watch(&org, &mut beats, WAIT, || org.close_status().as_deref()
            == Some("done")),
        "the close is not done within {WAIT:?} of the release of {hold}: {:?}",
        org.close_status()
    );
    assert!(!wt.exists(), "the worktree is out of its place");
    org
}

/// A close held before it ends the run's terminals keeps the heartbeat, and completes once
/// released, with the run's terminal ended.
#[test]
fn a_close_held_before_ending_the_terminals_keeps_the_heartbeat() {
    let org = close_held("t1", "close_terminals", true);
    assert_eq!(org.terminals(), 0, "the run's terminal is ended");
}

/// A close held before its first git call on the run's repository (the unsaved-work check)
/// keeps the heartbeat, and completes once released.
#[test]
fn a_close_held_before_its_git_checks_keeps_the_heartbeat() {
    close_held("g1", "close_git", false);
}
