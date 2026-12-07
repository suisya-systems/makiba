//! Issue 1490 (follow-up of Issue 1473): `push` and `update` refuse a test commit that the
//! acceptance checker's `--test-commit` mode refuses (it changes a path it neither declares nor may
//! change as a test helper), before it reaches origin, where it could not be made again.
//!
//! - A push of a test commit that also changes an undeclared file under tests/ (the case of
//!   PR 1486) and a source file finishes `failed`; the notice names the commit and both paths; the
//!   branch is not at origin. Made again with only its declared test, it goes.
//! - A push with `head` naming such a test commit, under a fix, is refused the same way.
//! - An `update` that would send such a test commit is refused; origin stays where it was.
//! - A test commit that also adds helpers under tests/common/ and tests/fixtures/ goes.
//!
//! The world is built as tests/push_protected_after_test_commit.rs builds its own: `makibad` runs
//! in this process (tests/common/makibad.rs), the project's clone sits in the repositories folder
//! with a local bare origin of its own, and `gh` is a stand-in that fails every call. No network
//! and no socket.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

/// Every call fails: neither verb reads a pull request from GitHub.
const STAND_IN: &str = "#!/bin/sh\necho \"unexpected call: $*\" >&2\nexit 1\n";

const LIB_RS: &str = "pub fn f() {}\n";
const TEST_RS: &str = "#[test]\nfn adds() {\n    assert_eq!(2 + 2, 4);\n}\n";
const DECLARES: &str = "test: the failing test\n\nAcceptance-Test: tests/adds.rs";

/// The files of a test commit that declares only the first of them.
const UNDECLARED: [(&str, &str); 3] = [
    ("tests/adds.rs", TEST_RS),
    ("tests/cases.json", "[1]\n"),
    ("src/lib.rs", "pub fn f() -> u8 {\n    1\n}\n"),
];

/// The organization's folders and the stand-in, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let gh = root.join("gh");
        common::exe::write(&gh, STAND_IN);
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_GH", &gh);
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        }
        root
    })
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "init.defaultBranch=main",
        ])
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

/// Write `files` under `dir`, then commit them all with `msg`; the new commit's id.
fn commit_in(dir: &Path, msg: &str, files: &[(&str, &str)]) -> String {
    for (path, text) in files {
        let dest = dir.join(path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, text).unwrap();
        git(dir, &["add", path]);
    }
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// A run of the project `<name>`, in use, whose code worktree is on the branch
/// `makiba/<name>-task`, made from `main` of the project's repository, whose origin is a local bare
/// repository of its own.
struct Org {
    task: String,
    branch: String,
    origin: PathBuf,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    secretary: String,
    daemon: Option<Daemon>,
}

impl Drop for Org {
    fn drop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }
}

fn org(name: &str) -> Org {
    let root = root();
    let clone = root.join("repos").join(name);
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    commit_in(
        &clone,
        "first",
        &[("file.txt", "first\n"), ("src/lib.rs", LIB_RS)],
    );
    let origin = root.join(format!("origin-{name}.git"));
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    git(
        &clone,
        &["remote", "add", "origin", &origin.to_string_lossy()],
    );
    git(&clone, &["push", "-q", "origin", "main"]);
    git(&clone, &["fetch", "-q", "origin"]);
    let state = root.join(format!("state-{name}"));
    std::fs::create_dir_all(&state).unwrap();
    let task = format!("{name}-task");
    let branch = format!("makiba/{task}");
    let worktree = root.join("workers").join(&task);
    makiba::daemon::run_repo::create(
        &clone,
        &makiba::daemon::run_repo::dir(&state.join("settings"), &task),
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: &task,
            project_slug: name,
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, format!("{task}-s1"), worktree.to_string_lossy()],
        )
        .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    Org {
        task,
        branch,
        origin,
        state,
        worktree,
        door: Door::new(w, Arc::new(Stub::new()), "fake".into()),
        secretary,
        daemon: None,
    }
}

impl Org {
    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.state.clone(), stop.clone());
        let d =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
        self.daemon = Some((stop, d));
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            let up = self.conn().and_then(|c| {
                c.query_row(
                    "SELECT count(*) FROM events WHERE kind = 'base_resynced'",
                    [],
                    |r| r.get::<_, i64>(0),
                )
            });
            if up.is_ok_and(|n| n > 0) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("makibad did not handle its first Resync within {WAIT:?}");
    }

    fn conn(&self) -> rusqlite::Result<Connection> {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
    }

    fn commit(&self, msg: &str, files: &[(&str, &str)]) -> String {
        commit_in(&self.worktree, msg, files)
    }

    /// The secretary's `verb`, accepted by the door; its status once makibad has finished it.
    fn run(&self, verb: &str, args: Value) -> String {
        let r: Response = self
            .door
            .handle(Some(&self.secretary), verb, args, None, true);
        assert!(r.is_ok(), "{verb}: {r:?}");
        let sql = "SELECT status FROM commands WHERE verb = ?1
                   AND json_extract(args_json, '$.task') = ?2 ORDER BY id DESC LIMIT 1";
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            let s: Option<String> = self
                .conn()
                .and_then(|c| {
                    c.query_row(sql, [verb, &self.task], |r| r.get(0))
                        .optional()
                })
                .unwrap_or(None);
            if let Some(s) = s.filter(|s| s != "accepted") {
                return s;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("the {verb} of {} is not finished after {WAIT:?}", self.task);
    }

    /// The commit the branch names at the origin, if it is there.
    fn at_origin(&self) -> Option<String> {
        let out = Command::new("git")
            .arg("--git-dir")
            .arg(&self.origin)
            .args([
                "rev-parse",
                "--verify",
                "-q",
                &format!("refs/heads/{}", self.branch),
            ])
            .output()
            .unwrap();
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// The bodies of makibad's notices to the secretary about the run.
    fn notices(&self) -> Vec<String> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT m.body FROM messages m JOIN runs r ON r.id = m.run_id
                 WHERE m.kind = 'notice' AND m.sender = 'makibad'
                   AND m.recipient = 'secretary' AND r.task_id = ?1 ORDER BY m.id",
            )
            .unwrap();
        q.query_map([&self.task], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// `verb` finishes `failed`, and its notice names the test commit `m` and both paths it may
    /// not change.
    fn assert_refused(&self, verb: &str, args: Value, m: &str) {
        let status = self.run(verb, args);
        assert_eq!(status, "failed", "{:?}", self.notices());
        let why = self.notices().pop().unwrap_or_default();
        for words in [
            "test commit",
            &m[..12],
            "src/lib.rs",
            "tests/cases.json",
            "nothing was pushed",
        ] {
            assert!(
                why.contains(words),
                "the refusal does not name {words:?}: {why}"
            );
        }
    }
}

/// The case of PR 1486: refused before it reaches origin, so it can be made again, and then it
/// goes.
#[test]
fn a_test_commit_with_undeclared_paths_is_refused_and_can_be_made_again() {
    let mut o = org("undeclared-push");
    let before = git(&o.worktree, &["rev-parse", "HEAD"]);
    let m = o.commit(DECLARES, &UNDECLARED);
    o.start();
    o.assert_refused("push", json!({"task": o.task}), &m);
    assert_eq!(o.at_origin(), None, "nothing reaches origin");

    git(&o.worktree, &["reset", "-q", "--soft", &before]);
    git(&o.worktree, &["rm", "-q", "--cached", "tests/cases.json"]);
    let again = o.commit(
        DECLARES,
        &[("tests/adds.rs", TEST_RS), ("src/lib.rs", LIB_RS)],
    );
    let status = o.run("push", json!({"task": o.task}));
    assert_eq!(status, "done", "{:?}", o.notices());
    assert_eq!(o.at_origin(), Some(again), "the commit made again is sent");
}

/// `push` with `head`: the commit judged is the test commit sent, not the worktree's head.
#[test]
fn a_test_commit_pushed_by_head_under_a_fix_is_refused() {
    let mut o = org("undeclared-head");
    let m = o.commit(DECLARES, &UNDECLARED);
    o.commit("fix: the fix", &[("file.txt", "fixed\n")]);
    o.start();
    o.assert_refused("push", json!({"task": o.task, "head": m}), &m);
    assert_eq!(o.at_origin(), None, "nothing reaches origin");
}

/// `update` sends the worktree's head too: with the branch at origin at its starting point, a test
/// commit made on it is refused the same way.
#[test]
fn an_update_that_would_send_the_test_commit_is_refused() {
    let mut o = org("undeclared-update");
    let before = git(&o.worktree, &["rev-parse", "HEAD"]);
    git(
        &o.worktree,
        &[
            "push",
            "-q",
            &o.origin.to_string_lossy(),
            &format!("{before}:refs/heads/{}", o.branch),
        ],
    );
    let m = o.commit(DECLARES, &UNDECLARED);
    o.start();
    o.assert_refused("update", json!({"task": o.task, "base": "main"}), &m);
    assert_eq!(o.at_origin(), Some(before), "origin stays where it was");
}

/// Test helpers by place need no declaration.
#[test]
fn a_test_commit_with_test_helpers_goes() {
    let mut o = org("helpers-push");
    let m = o.commit(
        DECLARES,
        &[
            ("tests/adds.rs", TEST_RS),
            ("tests/common/mod.rs", "pub fn two() -> u8 {\n    2\n}\n"),
            ("tests/fixtures/cases.json", "[1]\n"),
        ],
    );
    o.start();
    let status = o.run("push", json!({"task": o.task}));
    assert_eq!(status, "done", "{:?}", o.notices());
    assert_eq!(o.at_origin(), Some(m), "the test commit is sent");
}
