//! Issue 676: `branch_pushed.test_commit` (Issue 654) and the run's count, against a branch that
//! `makibad` pushes for real with git.
//!
//! `makibad` runs in this process on the stand-in base; the door runs in this process too, on the
//! same `state.db`, and is called as the secretary's and the worker's tools, as
//! `tests/push_verb.rs` does. The project `p` is a git repository whose `main` is pushed to a local
//! bare `origin`: no network. Each test has its own run, worktree and state folder. The run is in
//! a paused range, so `belt[]` of the read surface lists it and the belt dispatches nothing. The
//! stand-in base carries the worker's terminal: without it, `makibad`'s start would fail the run
//! at work (`terminal_gone`).
//!
//! The test writes `state.db` only before `makibad` starts and through the door afterwards; it
//! reads with a read-only connection (Issue 181).
//!
//! 1. The test commit pushed with `head` while the worktree holds the fix too: marked, and the
//!    run's fix stays due (it counts).
//! 2. The test commit pushed without `head`: marked, the run counts; the fix pushed after it, past
//!    the fix's done report: not marked, the run does not count.
//! 3. A branch that declares no acceptance test: not marked, the run does not count after its
//!    push.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec};
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

/// The pull request the failed CI run at the test commit is recorded on.
const REPO: &str = "o/p";
const PR: i64 = 1;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .stdin(Stdio::null())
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
        common::makibad::process_knowledge();
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("file.txt"), "first\n").unwrap();
        git(&repo, &["add", "file.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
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

/// The commit `refs/heads/<branch>` names at the origin, if it exists there.
fn at_origin(branch: &str) -> Option<String> {
    let out = Command::new("git")
        .arg("--git-dir")
        .arg(root().join("origin.git"))
        .args([
            "rev-parse",
            "--verify",
            "-q",
            &format!("refs/heads/{branch}"),
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

struct Org {
    task: String,
    branch: String,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    secretary: String,
    worker: String,
    daemon: Option<Daemon>,
}

/// Stops the daemon when the test ends, passed or failed.
impl Drop for Org {
    fn drop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }
}

/// An `in_use` code run of `task` in a paused range of `p`, with a `verified` launch whose
/// worktree is on `makiba/<task>`, made from `main` of the project's repository, and the keys of
/// the secretary and the worker.
fn org(task: &str) -> Org {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let worktree = root.join("workers/p").join(task);
    let gitdir = makiba::daemon::run_repo::dir(&state.join("settings"), task);
    makiba::daemon::run_repo::create(
        &root.join("repos/p"),
        &gitdir,
        &worktree,
        &branch,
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
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                 proposed_by, status, approved_by, approved_at)
             VALUES ((SELECT project_id FROM runs WHERE id = ?1), '[1]', 1, 1, 'Do it.',
                     'secretary', 'paused', 'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            [run],
        )
        .unwrap();
    w.conn()
        .execute(
            "UPDATE runs SET range_id = last_insert_rowid() WHERE id = ?1",
            [run],
        )
        .unwrap();
    let spawn = format!("{task}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            params![run, spawn, worktree.to_string_lossy()],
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
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    Org {
        task: task.into(),
        branch,
        state: state.clone(),
        worktree,
        door: Door::new(
            StateWriter::open(&state.join("state.db")).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        ),
        secretary,
        worker,
        daemon: None,
    }
}

impl Org {
    /// Before `makibad` starts: a failed CI run at `head` on a pull request of this task, what
    /// push.rs's check before CI reads to let the rest of the branch go after its test commit.
    fn failed_ci_at(&self, head: &str) {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id, status, conclusion)
                 VALUES (?1, ?2, ?3, (SELECT id FROM runs WHERE task_id = ?4), 'completed',
                         'failed')",
                params![REPO, PR, head, self.task],
            )
            .unwrap();
        w.append_event(&NewEvent {
            kind: "ci_completed",
            actor: Some("makibad"),
            payload: Some(&json!({"repo": REPO, "pr": PR, "head_oid": head, "status": "failed"})),
            run_task_id: Some(&self.task),
            ..Default::default()
        })
        .unwrap();
    }

    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag, task) = (self.state.clone(), stop.clone(), self.task.clone());
        let org = self.state.to_string_lossy().into_owned();
        // The worker's terminal, on the stand-in base makibad connects to: without it the run at
        // work has no terminal and makibad's start fails it (`terminal_gone`).
        let connect = move || -> Box<dyn Base> {
            let stub = Stub::new();
            stub.launch(&LaunchSpec {
                argv: vec![],
                cwd: "/".into(),
                name: format!("w-{task}"),
                tags: BTreeMap::from([
                    ("makiba.org".to_string(), org.clone()),
                    ("makiba.role".to_string(), "worker".to_string()),
                    ("makiba.task_id".to_string(), task.clone()),
                    ("makiba.spawn".to_string(), format!("{task}-s1")),
                ]),
                env: BTreeMap::new(),
                unset: vec![],
            })
            .unwrap();
            Box::new(stub)
        };
        let d = std::thread::spawn(move || makibad::run_until(&dir, &connect, flag));
        self.daemon = Some((stop, d));
        // The first `Resync` handled: `base_resynced` is written last, after the view is rebuilt
        // (spec section 10), so the door's writes cannot race makibad's start writes (Issue 181).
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

    fn call(&self, key: &str, verb: &str, args: Value) -> Response {
        self.door.handle(Some(key), verb, args, None, true)
    }

    /// The worker's report `state` (`done`), through the door.
    fn report(&self, state: &str) {
        let mut args =
            json!({"state": state, "task": self.task, "text": format!("{state} report")});
        if state == "done" {
            args["lessons"] = json!("Lessons: none matched");
        }
        let r = self.call(&self.worker, "report", args);
        assert!(r.is_ok(), "report {state}: {r:?}");
    }

    /// The secretary's message to the worker, through the door.
    fn send_to_worker(&self, text: &str) {
        let r = self.call(
            &self.secretary,
            "send",
            json!({"to": format!("w-{}", self.task), "text": text}),
        );
        assert!(r.is_ok(), "send: {r:?}");
    }

    /// A commit in the worktree; returns its id.
    fn commit(&self, path: &str, body: &str, message: &str) -> String {
        let file = self.worktree.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, body).unwrap();
        git(&self.worktree, &["add", path]);
        git(&self.worktree, &["commit", "-q", "-m", message]);
        git(&self.worktree, &["rev-parse", "HEAD"])
    }

    /// The test commit: it declares `tests/x.rs`.
    fn test_commit(&self) -> String {
        self.commit(
            "tests/x.rs",
            "#[test]\nfn t() {}\n",
            "test\n\nAcceptance-Test: tests/x.rs",
        )
    }

    /// The secretary's `push`, with `head` or without; waits until `makibad` has finished it, and
    /// asserts it `done`.
    fn push(&self, head: Option<&str>) {
        let args = match head {
            Some(h) => json!({"task": self.task, "head": h}),
            None => json!({"task": self.task}),
        };
        let r = self.call(&self.secretary, "push", args);
        assert!(r.is_ok(), "push: {r:?}");
        let sql = "SELECT status FROM commands WHERE verb = 'push'
                   AND json_extract(args_json, '$.task') = ?1 ORDER BY id DESC LIMIT 1";
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            let s: Option<String> = self
                .conn()
                .and_then(|c| c.query_row(sql, [&self.task], |r| r.get(0)).optional())
                .unwrap_or(None);
            if let Some(s) = s.filter(|s| s != "accepted") {
                assert_eq!(s, "done", "the push ended {s}: {:?}", self.notices());
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("the push of {} is not finished after {WAIT:?}", self.task);
    }

    /// The payload of this run's newest `branch_pushed`.
    fn pushed(&self) -> Value {
        let text: String = self
            .conn()
            .unwrap()
            .query_row(
                "SELECT e.payload_json FROM events e JOIN runs r ON r.id = e.run_id
                 WHERE e.kind = 'branch_pushed' AND r.task_id = ?1 ORDER BY e.id DESC LIMIT 1",
                [&self.task],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }

    /// `counts` of this run's entry in `belt[]` of the read surface.
    fn counts(&self) -> bool {
        let belt = makiba::daemon::belt::read_belt(&self.conn().unwrap()).unwrap();
        let it = belt
            .iter()
            .find(|b| b["task_id"] == json!(self.task))
            .unwrap_or_else(|| panic!("{} is not in belt[]: {belt:?}", self.task));
        it["counts"]
            .as_bool()
            .unwrap_or_else(|| panic!("counts is not a boolean: {it}"))
    }

    fn status(&self) -> String {
        self.conn()
            .unwrap()
            .query_row(
                "SELECT status FROM runs WHERE task_id = ?1",
                [&self.task],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The bodies of `makibad`'s notices to the secretary about this run.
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

    /// The pushed head and its mark, and the run in review with its count.
    fn assert_pushed(&self, head: &str, test_commit: bool, counts: bool) {
        assert_eq!(at_origin(&self.branch).as_deref(), Some(head));
        let p = self.pushed();
        assert_eq!(p["head"], json!(head), "{p}");
        assert_eq!(p["test_commit"], json!(test_commit), "{p}");
        assert_eq!(self.status(), "review");
        assert_eq!(self.counts(), counts, "counts after the push of {head}");
    }
}

/// 1. The test commit pushed with `head`, the worktree at the fix after it: `test_commit` true,
///    and the run's fix stays due.
#[test]
fn a_test_commit_pushed_with_head_is_marked_and_its_fix_stays_due() {
    let mut org = org("h1");
    let test = org.test_commit();
    org.commit("fix.txt", "fix\n", "fix");
    org.start();
    org.report("done");
    assert_eq!(org.status(), "review");
    assert!(org.counts(), "done, nothing pushed yet");

    org.push(Some(&test));
    org.assert_pushed(&test, true, true);
}

/// 2. The test commit pushed without `head`: `test_commit` true, the run counts. The fix pushed
///    after the fix's done report: `test_commit` false, the run does not count.
#[test]
fn a_test_commit_pushed_without_head_is_marked_and_the_fix_after_it_is_not() {
    let mut org = org("h2");
    let test = org.test_commit();
    org.failed_ci_at(&test);
    org.start();
    org.report("done");
    assert!(org.counts(), "done, nothing pushed yet");

    org.push(None);
    org.assert_pushed(&test, true, true);

    org.send_to_worker("CI failed at your test commit: write the fix.");
    assert_eq!(org.status(), "in_use");
    let fix = org.commit("fix.txt", "fix\n", "fix");
    org.report("done");
    assert_eq!(org.status(), "review");
    assert!(!org.counts(), "the fix is done and waits for its push");

    org.push(None);
    org.assert_pushed(&fix, false, false);
}

/// 3. A branch that declares no acceptance test: `test_commit` false, and the run does not count
///    after its push.
#[test]
fn a_branch_without_an_acceptance_test_is_not_marked() {
    let mut org = org("h3");
    let head = org.commit("plain.txt", "plain\n", "plain");
    org.start();
    org.report("done");
    assert!(org.counts(), "done, nothing pushed yet");

    org.push(None);
    org.assert_pushed(&head, false, false);
}
