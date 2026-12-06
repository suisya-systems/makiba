//! Issue 1436 (follow-up of Issue 1422): `push` and `update` refuse a head whose commits after
//! the branch's test commit M change a path the acceptance check protects after a test commit and
//! calls not approvable (`scripts/acceptance-check.sh --after-test-commit`), so CI would fail the
//! branch. The refusal names each such path and the two ways out; nothing reaches origin.
//!
//! - A push of a fix after M that adds `.github/trust-paths` (the case of PR 1433) finishes
//!   `failed`; the notice names the path, the test commit and "a pull request of its own"; origin
//!   stays at M.
//! - A push of a fix after M that changes only a source file finishes `done`; origin is the fix.
//! - A push of a fix that changes the declared test (approvable: the person may accept it at the
//!   merge, Issue 994) finishes `done`.
//! - An `update` with origin at M and the worktree at a fix that adds `.github/x` finishes
//!   `failed`; the notice names `.github/x`; origin stays at M.
//!
//! The world is built as tests/push_fix_task_same_branch.rs builds its own: `makibad` runs in this
//! process (tests/common/makibad.rs), the project's clone sits in the repositories folder with a
//! local bare origin of its own, and `gh` is a stand-in that fails every call. The watch of the
//! branch's pull request and a failed CI run at M are written into state.db while no makibad runs,
//! so the check of Issue 307 lets a head past M go. No network and no socket.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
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

const TEST_RS: &str = "#[test]\nfn adds() {\n    assert_eq!(2 + 2, 4);\n}\n";
const DECLARES: &str = "test: the failing test\n\nAcceptance-Test: tests/adds.rs";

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
    git(dir, &["commit", "-q", "--allow-empty", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// Two runs of the project `<name>` on the branch `makiba/<name>-first`: the first task
/// `<name>-first`, completed, with no worktree, which watched the branch's pull request; the second
/// `<name>-fix`, in use, whose code worktree is on that branch, made from `main` of the project's
/// repository, whose origin is a local bare repository of its own.
struct Org {
    project: String,
    second: String,
    repo: String,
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
        self.stop();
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
        &[("file.txt", "first\n"), ("src/lib.rs", "pub fn f() {}\n")],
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
    let first = format!("{name}-first");
    let second = format!("{name}-fix");
    let branch = format!("makiba/{first}");
    let worktree = root.join("workers").join(&second);
    let gitdir = makiba::daemon::run_repo::dir(&state.join("settings"), &second);
    makiba::daemon::run_repo::create(
        &clone,
        &gitdir,
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: &first,
        project_slug: name,
        status: Some("completed"),
        branch: Some(&branch),
        ..Default::default()
    })
    .unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: &second,
            project_slug: name,
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    let spawn = format!("{second}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, spawn, worktree.to_string_lossy()],
        )
        .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    Org {
        project: name.into(),
        second,
        repo: format!("o/{name}"),
        branch,
        origin,
        state: state.clone(),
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

    fn stop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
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

    fn call(&self, verb: &str, args: Value) -> Response {
        self.door
            .handle(Some(&self.secretary), verb, args, None, true)
    }

    /// The test commit M, sent to the origin's branch by hand as an earlier push would have, and
    /// its pull request 1 watched by the first task with a failed CI run at M, written while no
    /// makibad runs.
    fn test_commit_failed_at_origin(&self) -> String {
        let m = self.commit(DECLARES, &[("tests/adds.rs", TEST_RS)]);
        git(
            &self.worktree,
            &[
                "push",
                "-q",
                &self.origin.to_string_lossy(),
                &format!("{m}:refs/heads/{}", self.branch),
            ],
        );
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        let first = format!("{}-first", self.project);
        let run = w
            .upsert_run(&RunUpsert {
                task_id: &first,
                project_slug: &self.project,
                status: Some("completed"),
                branch: Some(&self.branch),
                ..Default::default()
            })
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id, status, conclusion,
                                         finished_at)
                 VALUES (?1, 1, ?2, ?3, 'completed', 'failure', '2026-12-01T00:00:00.000Z')",
                rusqlite::params![self.repo, m, run],
            )
            .unwrap();
        w.append_event(&NewEvent {
            kind: "ci_completed",
            actor: Some("makibad"),
            payload: Some(
                &json!({"repo": self.repo, "pr": 1, "head_oid": m, "status": "failed",
                        "fail_count": 1, "pending_count": 0, "total_checks": 1,
                        "probe_attempts": 1}),
            ),
            ..Default::default()
        })
        .unwrap();
        m
    }

    /// The status of the second task's newest `verb` once makibad has finished it.
    fn finished(&self, verb: &str) -> String {
        let sql = "SELECT status FROM commands WHERE verb = ?1
                   AND json_extract(args_json, '$.task') = ?2 ORDER BY id DESC LIMIT 1";
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            let s: Option<String> = self
                .conn()
                .and_then(|c| {
                    c.query_row(sql, [verb, &self.second], |r| r.get(0))
                        .optional()
                })
                .unwrap_or(None);
            if let Some(s) = s.filter(|s| s != "accepted") {
                return s;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!(
            "the {verb} of {} is not finished after {WAIT:?}",
            self.second
        );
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

    /// The bodies of makibad's notices to the secretary about the second run.
    fn notices(&self) -> Vec<String> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT m.body FROM messages m JOIN runs r ON r.id = m.run_id
                 WHERE m.kind = 'notice' AND m.sender = 'makibad'
                   AND m.recipient = 'secretary' AND r.task_id = ?1 ORDER BY m.id",
            )
            .unwrap();
        q.query_map([&self.second], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

/// The refusal names `path`, the test commit and the way out of a pull request of its own.
fn assert_refuses(why: &str, path: &str, m: &str) {
    for words in [path, "test commit", "pull request of its own", &m[..12]] {
        assert!(
            why.contains(words),
            "the refusal does not name {words:?}: {why}"
        );
    }
}

/// The case of PR 1433: a fix commit adds a file under .github/ after the test commit.
#[test]
fn a_push_of_a_fix_that_adds_a_file_under_github_is_refused() {
    let mut o = org("github-push");
    let m = o.test_commit_failed_at_origin();
    o.commit(
        "fix: the fix and a trust list",
        &[("file.txt", "fixed\n"), (".github/trust-paths", "src/\n")],
    );
    o.start();
    let r = o.call("push", json!({"task": o.second}));
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(o.finished("push"), "failed", "{:?}", o.notices());
    assert_eq!(
        o.at_origin(),
        Some(m.clone()),
        "origin stays at the test commit"
    );
    assert_refuses(
        &o.notices().pop().unwrap_or_default(),
        ".github/trust-paths",
        &m,
    );
}

/// A fix that changes only a source file goes.
#[test]
fn a_push_of_a_fix_that_changes_only_source_goes() {
    let mut o = org("source-push");
    o.test_commit_failed_at_origin();
    let fix = o.commit(
        "fix: the fix",
        &[("src/lib.rs", "pub fn f() -> u8 { 1 }\n")],
    );
    o.start();
    let r = o.call("push", json!({"task": o.second}));
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(o.finished("push"), "done", "{:?}", o.notices());
    assert_eq!(o.at_origin(), Some(fix), "the fix is sent");
}

/// A change of the declared test after the test commit is approvable (the person may accept it at
/// the merge), so the push does not refuse it.
#[test]
fn a_push_of_a_fix_that_changes_the_declared_test_goes() {
    let mut o = org("declared-push");
    o.test_commit_failed_at_origin();
    let fix = o.commit(
        "fix: the fix and an approved edit of the declared test",
        &[
            ("file.txt", "fixed\n"),
            (
                "tests/adds.rs",
                "#[test]\nfn adds() {\n    assert_eq!(1 + 3, 4);\n}\n",
            ),
        ],
    );
    o.start();
    let r = o.call("push", json!({"task": o.second}));
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(o.finished("push"), "done", "{:?}", o.notices());
    assert_eq!(o.at_origin(), Some(fix), "the fix is sent");
}

/// `update` sends the worktree's head too: with origin at the test commit and a fix that adds a
/// file under .github/, it is refused the same way.
#[test]
fn an_update_to_a_fix_that_adds_a_file_under_github_is_refused() {
    let mut o = org("github-update");
    let m = o.test_commit_failed_at_origin();
    o.commit(
        "fix: the fix and a workflow file",
        &[("file.txt", "fixed\n"), (".github/x", "x\n")],
    );
    o.start();
    let r = o.call("update", json!({"task": o.second, "base": "main"}));
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(o.finished("update"), "failed", "{:?}", o.notices());
    assert_eq!(
        o.at_origin(),
        Some(m.clone()),
        "origin stays at the test commit"
    );
    assert_refuses(&o.notices().pop().unwrap_or_default(), ".github/x", &m);
}
