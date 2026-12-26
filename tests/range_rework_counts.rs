//! Issue 688: range 36's sequence, against `makibad` and the door of this build. A range run
//! whose test commit `makibad` pushed alone counts until its next done report, a channel `send`
//! to the worker of a run in `review` moves it to `in_use`, and with `at_once` 2 and two such
//! runs no third task is dispatched (docs/design/belt.md 3.2, 3.4).
//!
//! Each run goes as r36-665 and r36-664 went: the worker's done report with its test commit, the
//! secretary's `push` with `head` of that commit alone (pushed for real by `makibad` with git to
//! a local bare origin), `pr opened` at that head, and for the first a channel `send` with the
//! fix to write. Then, with the range active, a pass of the belt dispatches nothing; the first
//! run's done report of its fix frees its slot, and the third candidate goes in.
//!
//! `makibad` runs in this process on the stand-in base, which carries both workers' terminals
//! (without them its start fails the runs at work, `terminal_gone`); the door runs in this
//! process too, on the same `state.db`, as the secretary's and the workers' tools. While
//! `makibad` runs the range is paused: a `pr opened` of an active range makes its read due, and
//! with no `gh` here that read fails, and a failed read stops every dispatch (`fresh_read`), so a
//! "no third task" would hold for that reason alone. `gh` is a program that does not exist, so no
//! CI poll reaches a network. Once `makibad` has stopped, the range is made active, with the
//! complete read written before `makibad` started still its newest, and the belt's fill runs
//! here, as `makibad` and the door run it. The test writes `state.db` before `makibad` starts,
//! through the door, and after it stops; while it runs it reads with a read-only connection
//! (Issue 181).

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
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);
const REPO: &str = "o/p";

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

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// One worker of the range: its task, worktree and key.
struct Run {
    task: String,
    worktree: PathBuf,
    key: String,
}

struct Org {
    _tmp: tempfile::TempDir,
    state: PathBuf,
    door: Door,
    secretary: String,
    runs: Vec<Run>,
    third: String,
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

/// An active range of `p` with `at_once` 2 and three admitted candidates in a complete read; its
/// first two tasks at work, each with a verified code launch whose worktree is on its branch.
fn org() -> Org {
    common::makibad::process_knowledge();
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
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
    // SAFETY: the one test of this file sets them before it starts a thread.
    unsafe {
        std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
        std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        std::env::set_var("MAKIBA_GH", root.join("no-gh"));
    }
    let state = root.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let project = w
        .ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                 proposed_by, status, approved_by, approved_at)
             VALUES (?1, '[1, 2, 3]', 2, 3, 'Do it.', 'secretary', 'paused', 'person',
                     strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            [project],
        )
        .unwrap();
    let range = w.conn().last_insert_rowid();
    let event = |kind: &str, task: Option<&str>, payload: Value| {
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            run_task_id: task,
            ..Default::default()
        })
        .unwrap()
    };
    let approved = event("range_approved", None, json!({"range_id": range}));
    let read = event(
        "range_read",
        None,
        json!({"range_id": range, "complete": true, "activation": approved, "authors": true}),
    );
    for (position, issue) in [(0, 1), (1, 2), (2, 3)] {
        w.conn()
            .execute(
                "INSERT INTO range_candidates (range_id, read_id, position, issue, title,
                                               body, admitted)
                 VALUES (?1, ?2, ?3, ?4, 'An Issue', 'Its body.', 1)",
                params![range, read, position, issue],
            )
            .unwrap();
    }
    let mut runs = Vec::new();
    for issue in [1, 2] {
        let task = format!("r{range}-{issue}");
        let branch = format!("makiba/{task}");
        let worktree = root.join("workers/p").join(&task);
        let gitdir = makiba::daemon::run_repo::dir(&state.join("settings"), &task);
        makiba::daemon::run_repo::create(
            &repo,
            &gitdir,
            &worktree,
            &branch,
            "main",
            &state.join("git-hooks"),
        )
        .unwrap();
        let run = w
            .upsert_run(&RunUpsert {
                task_id: &task,
                project_slug: "p",
                title: Some("An Issue"),
                status: Some("in_use"),
                branch: Some(&branch),
                ..Default::default()
            })
            .unwrap();
        w.conn()
            .execute(
                "UPDATE runs SET range_id = ?1, issue_refs = ?2,
                   dispatched_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?3",
                params![range, format!("p#{issue}"), run],
            )
            .unwrap();
        event(
            "belt_dispatched",
            Some(&task),
            json!({"range_id": range, "issue": issue, "task_id": task, "design_only": false}),
        );
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, ?2, 'code', 'fake', 'Do it.', ?3, 'verified')",
                params![run, format!("{task}-s1"), worktree.to_string_lossy()],
            )
            .unwrap();
        let key = issue_key(
            &w,
            Role::Worker,
            &format!("w-{task}"),
            Some(run),
            Some(&format!("{task}-s1")),
        )
        .unwrap();
        runs.push(Run {
            task,
            worktree,
            key,
        });
    }
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    Org {
        door: Door::new(
            StateWriter::open(&state.join("state.db")).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        ),
        _tmp: tmp,
        state,
        secretary,
        runs,
        third: format!("r{range}-3"),
        daemon: None,
    }
}

impl Org {
    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.state.clone(), stop.clone());
        let org = self.state.to_string_lossy().into_owned();
        let tasks: Vec<String> = self.runs.iter().map(|r| r.task.clone()).collect();
        // Both workers' terminals, on the stand-in base makibad connects to.
        let connect = move || -> Box<dyn Base> {
            let stub = Stub::new();
            for task in &tasks {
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
            }
            Box::new(stub)
        };
        let d = std::thread::spawn(move || makibad::run_until(&dir, &connect, flag));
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

    fn call(&self, key: &str, verb: &str, args: Value) -> Response {
        self.door.handle(Some(key), verb, args, None, true)
    }

    fn report(&self, i: usize, state: &str) {
        let r = &self.runs[i];
        let mut args = json!({"state": state, "task": r.task, "text": format!("{state} report")});
        if state == "done" {
            args["lessons"] = json!("Lessons: none matched");
        }
        let a = self.call(&r.key, "report", args);
        assert!(a.is_ok(), "report {state} of {}: {a:?}", r.task);
    }

    /// The test commit of run `i`: it declares `tests/x.rs`.
    fn test_commit(&self, i: usize) -> String {
        let wt = &self.runs[i].worktree;
        std::fs::create_dir_all(wt.join("tests")).unwrap();
        std::fs::write(wt.join("tests/x.rs"), "#[test]\nfn t() {}\n").unwrap();
        git(wt, &["add", "tests/x.rs"]);
        git(
            wt,
            &[
                "commit",
                "-q",
                "-m",
                "Test\n\nAcceptance-Test: tests/x.rs\nCo-Authored-By: A <a@example.com>",
            ],
        );
        git(wt, &["rev-parse", "HEAD"])
    }

    /// The secretary's `push` of run `i` with `head`; waits until `makibad` has finished it,
    /// asserts it `done`, and returns the `test_commit` of its `branch_pushed`.
    fn push(&self, i: usize, head: &str) -> Value {
        let task = &self.runs[i].task;
        let r = self.call(&self.secretary, "push", json!({"task": task, "head": head}));
        assert!(r.is_ok(), "push: {r:?}");
        let sql = "SELECT status FROM commands WHERE verb = 'push'
                   AND json_extract(args_json, '$.task') = ?1 ORDER BY id DESC LIMIT 1";
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            let s: Option<String> = self
                .conn()
                .and_then(|c| c.query_row(sql, [task], |r| r.get(0)).optional())
                .unwrap_or(None);
            if let Some(s) = s.filter(|s| s != "accepted") {
                assert_eq!(s, "done", "the push of {task} ended {s}");
                let text: String = self
                    .conn()
                    .unwrap()
                    .query_row(
                        "SELECT e.payload_json FROM events e JOIN runs r ON r.id = e.run_id
                         WHERE e.kind = 'branch_pushed' AND r.task_id = ?1
                         ORDER BY e.id DESC LIMIT 1",
                        [task],
                        |r| r.get(0),
                    )
                    .unwrap();
                let p: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(p["head"], json!(head), "{p}");
                return p["test_commit"].clone();
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("the push of {task} is not finished after {WAIT:?}");
    }

    /// The secretary's `pr opened` of run `i` at `head`, pull request `i + 1`.
    fn pr_opened(&self, i: usize, head: &str) {
        let r = self.call(
            &self.secretary,
            "pr",
            json!({"state": "opened", "repo": REPO, "pr": i + 1, "head": head,
                   "task": self.runs[i].task}),
        );
        assert!(r.is_ok(), "pr opened: {r:?}");
    }

    /// The secretary's channel message to the worker of run `i`.
    fn send(&self, i: usize, text: &str) {
        let r = self.call(
            &self.secretary,
            "send",
            json!({"to": format!("w-{}", self.runs[i].task), "text": text}),
        );
        assert!(r.is_ok(), "send: {r:?}");
    }

    fn status(&self, task: &str) -> Option<String> {
        self.conn()
            .unwrap()
            .query_row("SELECT status FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .optional()
            .unwrap()
    }

    /// `counts` of run `i`'s entry in `belt[]` of the read surface.
    fn counts(&self, i: usize) -> bool {
        let task = &self.runs[i].task;
        let belt = makiba::daemon::belt::read_belt(&self.conn().unwrap()).unwrap();
        let it = belt
            .iter()
            .find(|b| b["task_id"] == json!(task))
            .unwrap_or_else(|| panic!("{task} is not in belt[]: {belt:?}"));
        it["counts"]
            .as_bool()
            .unwrap_or_else(|| panic!("counts is not a boolean: {it}"))
    }

    /// Stops `makibad` and waits for its thread.
    fn stop(&mut self) {
        let (stop, d) = self.daemon.take().expect("makibad runs");
        stop.store(true, Ordering::SeqCst);
        d.join().unwrap().unwrap();
    }

    /// The range active again, as the person's approval left it, with `makibad` stopped.
    fn activate(&self) {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        let n = w
            .conn()
            .execute("UPDATE ranges SET status = 'active'", [])
            .unwrap();
        assert_eq!(n, 1);
    }

    /// A pass of the belt, as `makibad`'s: the tasks it dispatched.
    fn fill(&self) -> Vec<String> {
        StateWriter::open(&self.state.join("state.db"))
            .unwrap()
            .transaction(|w| makiba::daemon::belt::fill(w, "fake"))
            .unwrap()
    }

    /// The runs `max_concurrent_workers` counts.
    fn busy(&self) -> usize {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        makiba::daemon::dispatch::busy(&w).unwrap()
    }

    /// Nothing of the third candidate: no run, no `belt_dispatched`.
    fn assert_no_third(&self, at: &str) {
        assert_eq!(self.status(&self.third), None, "{at}: a third run");
        let n: i64 = self
            .conn()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'belt_dispatched'
                   AND json_extract(payload_json, '$.task_id') = ?1",
                [&self.third],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0, "{at}: the third candidate was dispatched");
        assert_eq!(self.busy(), 2, "{at}: max_concurrent_workers' count");
    }
}

#[test]
fn two_runs_whose_test_commits_were_pushed_alone_hold_both_slots_of_at_once_2() {
    let mut org = org();
    let first = org.runs[0].task.clone();
    let second = org.runs[1].task.clone();
    let test_a = org.test_commit(0);
    let test_b = org.test_commit(1);
    org.start();
    assert!(org.counts(0) && org.counts(1), "both at work");
    assert_eq!(org.busy(), 2, "at start");

    // r36-665: done with its test commit, the test commit pushed alone with `head`, the pull
    // request opened at that head, then the channel message with the fix to write.
    org.report(0, "done");
    assert_eq!(org.status(&first).as_deref(), Some("review"));
    assert!(org.counts(0), "done, nothing pushed yet");
    assert_eq!(org.busy(), 2, "the first run's done");

    assert_eq!(org.push(0, &test_a), json!(true), "test_commit of the push");
    assert_eq!(org.status(&first).as_deref(), Some("review"));
    assert!(
        org.counts(0),
        "its test commit pushed alone: its fix is due"
    );
    assert_eq!(org.busy(), 2, "the first run's push");

    org.pr_opened(0, &test_a);
    assert!(org.counts(0), "pr opened at the test commit");
    assert_eq!(org.busy(), 2, "the first run's pr opened");

    org.send(0, "CI failed at the test commit. Go on with the fix.");
    assert_eq!(
        org.status(&first).as_deref(),
        Some("in_use"),
        "the channel send moves the run in review to in_use"
    );
    assert!(org.counts(0), "sent back to its fix");
    assert_eq!(org.busy(), 2, "the send to the first run");

    // r36-664: done with its test commit, pushed alone with `head`, pull request opened.
    org.report(1, "done");
    assert!(org.counts(1), "done, nothing pushed yet");
    assert_eq!(org.push(1, &test_b), json!(true), "test_commit of the push");
    assert_eq!(org.status(&second).as_deref(), Some("review"));
    assert!(
        org.counts(1),
        "its test commit pushed alone: its fix is due"
    );
    org.pr_opened(1, &test_b);
    assert!(org.counts(1), "pr opened at the test commit");
    assert_eq!(org.busy(), 2, "the second run's push and pr opened");

    // The range active, its complete read still its newest: a pass of the belt finds both slots
    // of `at_once` 2 taken and dispatches nothing.
    org.stop();
    org.activate();
    assert_eq!(org.fill(), Vec::<String>::new(), "a pass of the belt");
    org.assert_no_third("a pass of the belt with both slots taken");

    // A blocked report in the fix keeps the first run at work.
    org.report(0, "blocked");
    assert_eq!(org.status(&first).as_deref(), Some("in_use"));
    org.assert_no_third("the first run's blocked report");

    // The done report of the first run's fix frees its slot: the third candidate goes in, in
    // the transaction of that report.
    org.report(0, "done");
    assert_eq!(org.status(&first).as_deref(), Some("review"));
    assert!(!org.counts(0), "the fix is done and waits for its push");
    assert!(
        org.status(&org.third).is_some(),
        "the third candidate goes in once a slot is free"
    );
}
