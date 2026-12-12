//! Issue 790 (follow-up of Issue 749): the status of a run handed the full-suite grant.
//!
//! The hand-off's notice starts a turn of the worker that runs the full suite, so the run handed
//! the grant is at work: `in_use`, never left in `review`. Two cases of PR 781:
//!
//! 1. A queued run that reported done (in review) and is then handed the grant by the holder's
//!    done report goes back to `in_use` (`door::suite_hand_off` sends it back, as a message does).
//! 2. A queued worker whose own done report hands the grant to itself (the holder's suite has
//!    ended and nothing handed it on yet) keeps its run `in_use`: the report moves the run to
//!    review first and hands the grant on last.
//!
//! makibad is never started: every act goes through the Door on the test's own `state.db`, so no
//! pass of makibad hands the grant on between two acts of the test.

mod common;

use common::exe;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{Role, worker_agent_id};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, OnceLock};

/// What makibad's notice to the worker handed the grant says.
const YOURS: &str = "the full-suite grant is yours";

fn git(dir: &Path, args: &[&str]) {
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
}

/// The root of the organization's folders, made once per process, with the project `p`.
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
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        }
        root
    })
}

/// One code run: its task, worktree and worker key.
struct Run {
    task: String,
    worktree: PathBuf,
    key: String,
}

struct Org {
    state: PathBuf,
    door: Door,
    a: Run,
    b: Run,
}

/// An organization of its own state folder `state-<name>`, with the code runs `<name>a` and
/// `<name>b` dispatched by the secretary, `in_use`, their launches verified, each worktree a run
/// repository. No makibad runs.
fn org(name: &str) -> Org {
    let root = root();
    let state = root.join(format!("state-{name}"));
    std::fs::create_dir_all(&state).unwrap();
    let db = state.join("state.db");
    let w = StateWriter::open(&db).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    let run = |task: String| -> Run {
        let branch = format!("makiba/{task}");
        let r = door.handle(
            Some(&secretary),
            "dispatch",
            json!({"kind": "code", "task_id": task, "title": format!("the task {task}"),
                   "brief": "CI at your final head runs the whole suite; ask for the suite grant only for a reason of your own",
                   "project": "p", "branch": branch}),
            None,
            true,
        );
        assert!(r.is_ok(), "dispatch {task}: {r:?}");
        let (run_id, worktree): (i64, String) = w
            .conn()
            .query_row(
                "SELECT r.id, l.worktree FROM run_launch l JOIN runs r ON r.id = l.run_id
                 WHERE r.task_id = ?1",
                [&task],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let worktree = PathBuf::from(worktree);
        makiba::daemon::run_repo::create(
            &root.join("repos/p"),
            &makiba::daemon::run_repo::dir(&state.join("settings"), &task),
            &worktree,
            &branch,
            "main",
            &state.join("git-hooks"),
        )
        .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: &task,
            project_slug: "p",
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "UPDATE run_launch SET stage = 'verified' WHERE run_id = ?1",
                [run_id],
            )
            .unwrap();
        let key = issue_key(&w, Role::Worker, &format!("w-{task}"), Some(run_id), None).unwrap();
        Run {
            task,
            worktree,
            key,
        }
    };
    let a = run(format!("{name}a"));
    let b = run(format!("{name}b"));
    Org { state, door, a, b }
}

impl Org {
    fn conn(&self) -> Connection {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    fn worker(&self, run: &Run, verb: &str, args: Value) -> Response {
        self.door.handle(Some(&run.key), verb, args, None, true)
    }

    /// The worker of `run` asks for the grant; the answer.
    fn ask(&self, run: &Run) -> Value {
        let r = self.worker(run, "suite", json!({"state": "ask", "task": run.task}));
        r.unwrap_or_else(|e| panic!("the ask of {}: {e:?}", run.task))
    }

    /// The worker of `run` reports `state`.
    fn report(&self, run: &Run, state: &str) {
        let mut args = json!({"state": state, "task": run.task, "text": format!("{state} report")});
        if state == "done" {
            args["lessons"] = json!("Lessons: none matched");
        }
        let r = self.worker(run, "report", args);
        assert!(r.is_ok(), "report {state} of {}: {r:?}", run.task);
    }

    /// The status of `run`.
    fn status(&self, run: &Run) -> String {
        self.conn()
            .query_row(
                "SELECT status FROM runs WHERE task_id = ?1",
                [&run.task],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The tasks of the grants of the ledger, oldest first.
    fn grants(&self) -> Vec<String> {
        let c = self.conn();
        let mut q = c
            .prepare("SELECT payload_json FROM events WHERE kind = 'suite_granted' ORDER BY id")
            .unwrap();
        q.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| {
                let p: Value = serde_json::from_str(&p.unwrap()).unwrap();
                p["task_id"].as_str().unwrap().to_string()
            })
            .collect()
    }

    /// The number of makibad's notices to the worker of `run` that say the grant is its.
    fn notices(&self, run: &Run) -> usize {
        let c = self.conn();
        let mut q = c
            .prepare("SELECT body FROM messages WHERE sender = 'makibad' AND recipient = ?1")
            .unwrap();
        q.query_map([worker_agent_id(&run.task)], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .filter(|b| b.contains(YOURS))
            .count()
    }
}

/// The ask of `run` is refused and queued at `place`.
fn queued_at(org: &Org, run: &Run, place: i64) -> Value {
    let r = org.ask(run);
    assert_eq!(r["granted"], json!(false), "{} was granted: {r}", run.task);
    assert_eq!(r["queued"], json!(true), "{} not queued: {r}", run.task);
    assert_eq!(r["place"], json!(place), "the place of {}: {r}", run.task);
    r
}

/// A stand-in for a running suite: an executable named `cargo-nextest` that sleeps, started with
/// its working folder `dir`. Killed and reaped when dropped, so that no zombie of it is left.
struct Running(Child);

impl Running {
    fn start(dir: &Path) -> Running {
        let bin = tempfile::tempdir().unwrap().keep();
        let program = bin.join("cargo-nextest");
        // Not the last command, so that the shell does not exec it and keeps its name.
        exe::write(&program, "#!/bin/sh\nsleep 120\ntrue\n");
        let child = Command::new(&program)
            .args(["nextest", "run"])
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Running(child)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// 1. A queued run in review that is handed the grant by the holder's done report is `in_use`
///    again, with the notice that the grant is its.
#[test]
fn a_run_in_review_handed_the_grant_goes_back_to_in_use() {
    let org = org("s1");
    assert_eq!(org.ask(&org.a)["granted"], json!(true));
    queued_at(&org, &org.b, 1);
    org.report(&org.b, "done");
    assert_eq!(org.status(&org.b), "review", "the premise: b is in review");
    assert_eq!(
        org.grants(),
        vec![org.a.task.clone()],
        "no grant handed yet"
    );
    org.report(&org.a, "done");
    assert_eq!(
        org.grants(),
        vec![org.a.task.clone(), org.b.task.clone()],
        "the holder's done report hands the grant to b"
    );
    assert_eq!(org.notices(&org.b), 1);
    assert_eq!(
        org.status(&org.b),
        "in_use",
        "a run in review handed the grant is at work again"
    );
    assert_eq!(org.status(&org.a), "review");
}

/// 2. A queued worker whose own done report hands the grant to itself (the holder's suite ended
///    and no pass handed it on) keeps its run `in_use`.
#[test]
fn a_self_hand_off_in_the_workers_own_done_report_keeps_the_run_in_use() {
    let org = org("s2");
    assert_eq!(org.ask(&org.a)["granted"], json!(true));
    let running = Running::start(&org.a.worktree);
    org.report(&org.a, "done");
    let r = queued_at(&org, &org.b, 1);
    assert_eq!(
        r["how"],
        json!("running"),
        "the premise: a's suite holds it: {r}"
    );
    drop(running);
    assert_eq!(
        org.grants(),
        vec![org.a.task.clone()],
        "handed before b's report"
    );
    assert_eq!(org.status(&org.b), "in_use");
    org.report(&org.b, "done");
    assert_eq!(
        org.grants(),
        vec![org.a.task.clone(), org.b.task.clone()],
        "b's own done report hands the grant to b"
    );
    assert_eq!(org.notices(&org.b), 1);
    assert_eq!(
        org.status(&org.b),
        "in_use",
        "a run handed the grant in its own done report stays at work"
    );
}
