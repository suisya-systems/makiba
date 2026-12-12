//! Issue 749: makibad holds the queue of the full-suite grant (line S-20 of docs/design/lines.md).
//!
//! A worker whose ask for the full-suite grant is refused because another task holds it is put in a
//! first-come queue and told its place. When the holder's grant ends (its done or blocked report,
//! a release, its run's close, or the end of a suite still running in its worktree), makibad gives
//! the grant to the first queued task and sends its worker a notice that the grant is its; the
//! worker does not ask again. A queued task that is closed or releases its place leaves the queue;
//! a queued worker's own report keeps its place; a second ask keeps it too; a restart keeps the
//! queue.
//!
//! Each test has a state folder of its own with three code runs, its door on the same `state.db`
//! and `makibad` in this process on the stand-in base, as `tests/suite_grant.rs` does.

mod common;

use common::{exe, makibad};
use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec};
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{Role, TAG_ORG, TAG_ROLE, TAG_SPAWN, TAG_TASK_ID, worker_agent_id};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

/// The full suite of this project, as the range brief runs it.
const FULL: &str = "cargo nextest run --locked --no-fail-fast";

/// What makibad's notice to the worker whose turn it is says.
const YOURS: &str = "the full-suite grant is yours";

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

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// One code run of the organization: its task, worktree, worker key and its launch's spawn id.
struct Run {
    task: String,
    worktree: PathBuf,
    key: String,
    spawn: String,
}

struct Org {
    state: PathBuf,
    door: Door,
    person: String,
    a: Run,
    b: Run,
    c: Run,
    daemon: Option<Daemon>,
}

impl Drop for Org {
    fn drop(&mut self) {
        self.stop();
    }
}

/// An organization of its own state folder `state-<name>`, with the code runs `<name>a`, `<name>b`
/// and `<name>c` dispatched by the secretary, `in_use`, their launches verified, each worktree a run
/// repository whose hooks path is `<state>/git-hooks`; `makibad` started.
fn org(name: &str) -> Org {
    let root = root();
    let state = root.join(format!("state-{name}"));
    std::fs::create_dir_all(&state).unwrap();
    let db = state.join("state.db");
    let w = StateWriter::open(&db).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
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
        let (run_id, worktree, spawn): (i64, String, String) = w
            .conn()
            .query_row(
                "SELECT r.id, l.worktree, l.spawn_id FROM run_launch l JOIN runs r ON r.id = l.run_id
                 WHERE r.task_id = ?1",
                [&task],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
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
            spawn,
        }
    };
    let a = run(format!("{name}a"));
    let b = run(format!("{name}b"));
    let c = run(format!("{name}c"));
    let mut org = Org {
        state,
        door,
        person,
        a,
        b,
        c,
        daemon: None,
    };
    org.start();
    org
}

impl Org {
    /// Starts `makibad` on a stand-in base where each run has its worker's terminal, so that
    /// makibad does not fail a run for a terminal it cannot find; checks that it did not.
    fn start(&mut self) {
        let before = self.statuses();
        let resyncs = self.count("base_resynced");
        let org = std::fs::canonicalize(&self.state)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let terminals: Vec<(String, String)> = [&self.a, &self.b, &self.c]
            .iter()
            .map(|r| (r.task.clone(), r.spawn.clone()))
            .collect();
        let connect = move || -> Box<dyn makiba::base::Base> {
            let s = Stub::new();
            for (task, spawn) in &terminals {
                s.launch(&LaunchSpec {
                    argv: vec![],
                    cwd: "/".into(),
                    name: format!("w-{task}"),
                    tags: BTreeMap::from([
                        (TAG_ORG.to_string(), org.clone()),
                        (TAG_ROLE.to_string(), "worker".to_string()),
                        (TAG_TASK_ID.to_string(), task.clone()),
                        (TAG_SPAWN.to_string(), spawn.clone()),
                    ]),
                    env: BTreeMap::new(),
                    unset: vec![],
                })
                .unwrap();
            }
            Box::new(s)
        };
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.state.clone(), stop.clone());
        let d = std::thread::spawn(move || makibad::run_until(&dir, &connect, flag));
        self.daemon = Some((stop, d));
        let until = Instant::now() + WAIT;
        while self.count("base_resynced") <= resyncs {
            assert!(
                Instant::now() < until,
                "makibad did not handle its first Resync within {WAIT:?}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        // The premise: makibad found each run's terminal, so it lost none and failed none.
        for kind in ["terminal_gone", "anomaly_raised"] {
            assert_eq!(self.count(kind), 0, "makibad wrote {kind}");
        }
        assert_eq!(self.statuses(), before, "makibad changed a run's status");
    }

    /// The number of events of `kind`.
    fn count(&self, kind: &str) -> i64 {
        self.conn()
            .query_row("SELECT count(*) FROM events WHERE kind = ?1", [kind], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// The status of each run, by task.
    fn statuses(&self) -> Vec<(String, String)> {
        let c = self.conn();
        let mut q = c
            .prepare("SELECT task_id, status FROM runs ORDER BY task_id")
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn stop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    /// A tool call of the worker of `run`.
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

    /// The payloads of the events of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<Value> {
        let c = self.conn();
        let mut q = c
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        q.query_map([kind], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str(&p.unwrap()).unwrap())
            .collect()
    }
}

fn granted(answer: &Value) -> bool {
    answer["granted"]
        .as_bool()
        .expect("the answer says granted")
}

/// `makiba hook full-suite` on a Bash payload of `command`, the agent's folder `dir`.
fn hook(dir: &Path, command: &str) -> Output {
    let payload = json!({"tool_name": "Bash", "tool_input": {"command": command}}).to_string();
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "full-suite"])
        .env("CLAUDE_PROJECT_DIR", dir)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _ = child.stdin.take().unwrap().write_all(payload.as_bytes());
    child.wait_with_output().unwrap()
}

fn code(out: &Output) -> i32 {
    out.status.code().unwrap_or(-1)
}

/// Waits until the hook on `command` in `dir` exits with `want`; panics after `WAIT`.
fn hook_comes_to(dir: &Path, command: &str, want: i32) {
    let until = Instant::now() + WAIT;
    loop {
        let out = hook(dir, command);
        if code(&out) == want {
            return;
        }
        assert!(
            Instant::now() < until,
            "the hook on {command:?} in {} exits {} not {want}: {}",
            dir.display(),
            code(&out),
            String::from_utf8_lossy(&out.stderr)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A stand-in for a running suite: an executable named `cargo-nextest` that sleeps, started with
/// its working folder `dir`. Killed and reaped when dropped.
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

impl Org {
    /// The tasks of the grants of the ledger, oldest first.
    fn grants(&self) -> Vec<String> {
        self.events("suite_granted")
            .iter()
            .map(|p| p["task_id"].as_str().unwrap().to_string())
            .collect()
    }

    /// Waits until the grants of the ledger are `want`, oldest first; panics after `WAIT`.
    fn grants_come_to(&self, want: &[&Run]) {
        let want: Vec<String> = want.iter().map(|r| r.task.clone()).collect();
        let until = Instant::now() + WAIT;
        loop {
            let got = self.grants();
            if got == want {
                return;
            }
            assert!(
                Instant::now() < until,
                "the grants are {got:?}, not {want:?}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The bodies of makibad's notices to the worker of `run` that say the grant is its.
    fn notices(&self, run: &Run) -> Vec<String> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = ?1
                 ORDER BY id",
            )
            .unwrap();
        q.query_map([worker_agent_id(&run.task)], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .filter(|b| b.contains(YOURS))
            .collect()
    }

    /// The person abandons `run` (Issue 2045), with their own command.
    fn abandon(&self, run: &Run) {
        let r = self.door.handle(
            Some(&self.person),
            "close",
            json!({"task_id": run.task, "abandon": true, "reason": "not needed"}),
            None,
            false,
        );
        assert!(r.is_ok(), "the close of {}: {r:?}", run.task);
    }
}

/// The ask of `run` is refused and queued at `place`.
fn queued_at(org: &Org, run: &Run, place: i64) {
    let r = org.ask(run);
    assert!(!granted(&r), "the ask of {} was granted: {r}", run.task);
    assert_eq!(r["queued"], json!(true), "{} not queued: {r}", run.task);
    assert_eq!(r["place"], json!(place), "the place of {}: {r}", run.task);
}

/// 1. Two tasks queued behind a holder get the grant in order, each with a notice, and neither
///    asks again; a second ask keeps its place.
#[test]
fn two_tasks_queued_behind_a_holder_get_the_grant_in_order_with_a_notice_each() {
    let org = org("q1");
    assert!(granted(&org.ask(&org.a)));
    queued_at(&org, &org.b, 1);
    queued_at(&org, &org.c, 2);
    queued_at(&org, &org.b, 1);
    queued_at(&org, &org.c, 2);
    org.report(&org.a, "done");
    org.grants_come_to(&[&org.a, &org.b]);
    assert_eq!(org.notices(&org.b).len(), 1, "{:?}", org.notices(&org.b));
    assert!(org.notices(&org.c).is_empty(), "{:?}", org.notices(&org.c));
    hook_comes_to(&org.b.worktree, FULL, 0);
    assert_eq!(code(&hook(&org.c.worktree, FULL)), 2, "c went before b");
    org.report(&org.b, "done");
    org.grants_come_to(&[&org.a, &org.b, &org.c]);
    assert_eq!(org.notices(&org.c).len(), 1, "{:?}", org.notices(&org.c));
    assert_eq!(org.notices(&org.b).len(), 1, "{:?}", org.notices(&org.b));
    hook_comes_to(&org.c.worktree, FULL, 0);
    assert!(org.notices(&org.a).is_empty(), "{:?}", org.notices(&org.a));
}

/// 2. A queued task that is closed leaves the queue: it is never given the grant.
#[test]
fn a_closed_queued_task_is_skipped() {
    let org = org("q2");
    assert!(granted(&org.ask(&org.a)));
    queued_at(&org, &org.b, 1);
    queued_at(&org, &org.c, 2);
    org.abandon(&org.b);
    org.report(&org.a, "done");
    org.grants_come_to(&[&org.a, &org.c]);
    assert_eq!(org.notices(&org.c).len(), 1, "{:?}", org.notices(&org.c));
    assert!(org.notices(&org.b).is_empty(), "{:?}", org.notices(&org.b));
}

/// 3. A queued task that releases its place leaves the queue.
#[test]
fn a_queued_task_that_releases_its_place_is_skipped() {
    let org = org("q3");
    assert!(granted(&org.ask(&org.a)));
    queued_at(&org, &org.b, 1);
    queued_at(&org, &org.c, 2);
    let r = org.worker(
        &org.b,
        "suite",
        json!({"state": "release", "task": org.b.task}),
    );
    let r = r.expect("the release of a place");
    assert_eq!(r["left_queue"], json!(true), "{r}");
    queued_at(&org, &org.c, 1);
    org.report(&org.a, "done");
    org.grants_come_to(&[&org.a, &org.c]);
    assert_eq!(org.notices(&org.c).len(), 1, "{:?}", org.notices(&org.c));
    assert!(org.notices(&org.b).is_empty(), "{:?}", org.notices(&org.b));
}

/// 4. A queued worker's own done or blocked report keeps its place.
#[test]
fn a_queued_workers_report_keeps_its_place() {
    let org = org("q4");
    assert!(granted(&org.ask(&org.a)));
    queued_at(&org, &org.b, 1);
    queued_at(&org, &org.c, 2);
    org.report(&org.b, "blocked");
    org.report(&org.c, "done");
    org.report(&org.a, "done");
    org.grants_come_to(&[&org.a, &org.b]);
    assert_eq!(org.notices(&org.b).len(), 1, "{:?}", org.notices(&org.b));
    org.report(&org.b, "done");
    org.grants_come_to(&[&org.a, &org.b, &org.c]);
    assert_eq!(org.notices(&org.c).len(), 1, "{:?}", org.notices(&org.c));
}

/// 5. The queue is the ledger's: a restart of makibad keeps it and its order.
#[test]
fn the_queue_survives_a_restart() {
    let mut org = org("q5");
    assert!(granted(&org.ask(&org.a)));
    queued_at(&org, &org.b, 1);
    queued_at(&org, &org.c, 2);
    org.stop();
    org.start();
    org.report(&org.a, "done");
    org.grants_come_to(&[&org.a, &org.b]);
    org.report(&org.b, "done");
    org.grants_come_to(&[&org.a, &org.b, &org.c]);
    assert_eq!(org.notices(&org.b).len(), 1, "{:?}", org.notices(&org.b));
    assert_eq!(org.notices(&org.c).len(), 1, "{:?}", org.notices(&org.c));
}

/// 6. The holder's run closing hands the grant to the first queued task.
#[test]
fn the_grant_passes_on_when_the_holders_run_closes() {
    let org = org("q6");
    assert!(granted(&org.ask(&org.a)));
    queued_at(&org, &org.b, 1);
    org.abandon(&org.a);
    org.grants_come_to(&[&org.a, &org.b]);
    assert_eq!(org.notices(&org.b).len(), 1, "{:?}", org.notices(&org.b));
    hook_comes_to(&org.b.worktree, FULL, 0);
}

/// 7. A suite still running in the holder's worktree holds the grant past its report; when it
///    ends, the first queued task is given the grant with no ask of its own.
#[test]
fn the_grant_passes_on_when_a_running_suite_ends() {
    let org = org("q7");
    assert!(granted(&org.ask(&org.a)));
    let running = Running::start(&org.a.worktree);
    org.report(&org.a, "done");
    let r = org.ask(&org.b);
    assert!(!granted(&r), "granted while the holder's suite runs: {r}");
    assert_eq!(r["how"], json!("running"), "{r}");
    assert_eq!(r["queued"], json!(true), "{r}");
    assert_eq!(r["place"], json!(1), "{r}");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        org.grants(),
        vec![org.a.task.clone()],
        "handed while it runs"
    );
    drop(running);
    org.grants_come_to(&[&org.a, &org.b]);
    assert_eq!(org.notices(&org.b).len(), 1, "{:?}", org.notices(&org.b));
}
