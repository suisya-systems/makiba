//! Issue 667: the steps "ask before the full suite" and "one full suite at a time" (S-1 and S-2 of
//! docs/design/lines.md) are held by makibad, not only by the brief.
//!
//! A worker asks for the full-suite grant through the door's verb `suite`; makibad grants it when
//! no run holds it and otherwise answers with the holder, recording both. The grant ends at the
//! holder's next done or blocked report, at a release, at the run's close or when the run fails
//! (its worker is gone), from the ledger alone; a suite still running in the holder's worktree
//! holds it until it ends, a failed run's too. The worker's hook `full-suite` refuses a full
//! cargo suite while makibad's marker of the task's grant is absent, so a skipped ask is seen.
//!
//! Each test has a state folder of its own with two code runs, its door on the same `state.db`
//! and `makibad` in this process on the stand-in base, as `tests/design_first_push.rs` does. The
//! base holds each run's worker terminal, so that makibad does not fail a run for a terminal it
//! cannot find; each start checks that it did not.

mod common;

use common::{exe, makibad};
use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec};
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{Role, TAG_ORG, TAG_ROLE, TAG_SPAWN, TAG_TASK_ID};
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
    secretary: String,
    a: Run,
    b: Run,
    daemon: Option<Daemon>,
}

impl Drop for Org {
    fn drop(&mut self) {
        self.stop();
    }
}

/// An organization of its own state folder `state-<name>`, with the code runs `<name>a` and
/// `<name>b` dispatched by the secretary, `in_use`, their launches verified, each worktree a run
/// repository whose hooks path is `<state>/git-hooks`; `makibad` started.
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
                   "brief": "run the full suite once", "project": "p", "branch": branch}),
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
    let mut org = Org {
        state,
        door,
        secretary,
        a,
        b,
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
        let terminals: Vec<(String, String)> = [&self.a, &self.b]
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

    /// The run `run` made `failed` in the ledger while makibad is stopped, as a run whose worker
    /// is gone.
    fn fail(&self, run: &Run) {
        assert!(self.daemon.is_none(), "makibad is stopped first");
        let c = Connection::open(self.state.join("state.db")).unwrap();
        let n = c
            .execute(
                "UPDATE runs SET status = 'failed' WHERE task_id = ?1",
                [&run.task],
            )
            .unwrap();
        assert_eq!(n, 1);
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
        let r = self.worker(
            run,
            "report",
            json!({"state": state, "task": run.task, "text": format!("{state} report")}),
        );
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

/// 1. One grant at a time: the second ask is answered with the holder, and both are recorded.
#[test]
fn a_second_grant_is_refused_while_one_is_held() {
    let org = org("g1");
    let first = org.ask(&org.a);
    assert!(granted(&first), "the first ask: {first}");
    let second = org.ask(&org.b);
    assert!(!granted(&second), "the second ask was granted: {second}");
    assert_eq!(second["holder"], json!(org.a.task), "{second}");
    let grants = org.events("suite_granted");
    assert_eq!(grants.len(), 1, "{grants:?}");
    assert_eq!(grants[0]["task_id"], json!(org.a.task));
    let refusals = org.events("suite_refused");
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    assert_eq!(refusals[0]["task_id"], json!(org.b.task));
    assert_eq!(refusals[0]["holder"], json!(org.a.task));
}

/// 2. The holder's done or blocked report ends the grant; its start report does not.
#[test]
fn the_grant_ends_at_the_holders_report_and_the_next_is_granted() {
    let org = org("g2");
    assert!(granted(&org.ask(&org.a)));
    org.report(&org.a, "start");
    let r = org.ask(&org.b);
    assert!(!granted(&r), "a start report ended the grant: {r}");
    org.report(&org.a, "blocked");
    let r = org.ask(&org.b);
    assert!(
        granted(&r),
        "the holder's blocked report did not end it: {r}"
    );
    let r = org.ask(&org.a);
    assert!(!granted(&r), "two grants at once: {r}");
    assert_eq!(r["holder"], json!(org.b.task));
    org.report(&org.b, "done");
    let r = org.ask(&org.a);
    assert!(granted(&r), "the holder's done report did not end it: {r}");
}

/// 3. The grant is the ledger's: a restart of makibad keeps it.
#[test]
fn a_grant_held_survives_a_restart() {
    let mut org = org("g3");
    assert!(granted(&org.ask(&org.a)));
    org.stop();
    org.start();
    let r = org.ask(&org.b);
    assert!(!granted(&r), "the grant was lost at the restart: {r}");
    assert_eq!(r["holder"], json!(org.a.task));
}

/// 4. A suite still running in the holder's worktree holds the grant after its release.
#[test]
fn a_running_suite_holds_the_grant_past_its_release() {
    let org = org("g4");
    assert!(granted(&org.ask(&org.a)));
    let running = Running::start(&org.a.worktree);
    org.report(&org.a, "done");
    let r = org.ask(&org.b);
    assert!(!granted(&r), "granted while the holder's suite runs: {r}");
    assert_eq!(r["holder"], json!(org.a.task));
    assert_eq!(r["how"], json!("running"), "{r}");
    drop(running);
    let r = org.ask(&org.b);
    assert!(granted(&r), "not granted after the suite ended: {r}");
}

/// 5. A worker releases its own grant only; the secretary releases any, with a reason.
#[test]
fn a_worker_releases_only_its_own_and_the_secretary_releases_any() {
    let org = org("g5");
    assert!(granted(&org.ask(&org.a)));
    let r = org.worker(
        &org.b,
        "suite",
        json!({"state": "release", "task": org.a.task}),
    );
    let e = r.expect_err("a worker released another's grant");
    assert_eq!(e.kind.as_str(), "denied", "{e:?}");
    assert!(!granted(&org.ask(&org.b)));
    let r = org.door.handle(
        Some(&org.secretary),
        "suite",
        json!({"state": "release", "task": org.a.task}),
        None,
        true,
    );
    let e = r.expect_err("a release with no reason went");
    assert_eq!(e.kind.as_str(), "usage", "{e:?}");
    let r = org.door.handle(
        Some(&org.secretary),
        "suite",
        json!({"state": "release", "task": org.a.task, "reason": "its worker is stuck"}),
        None,
        true,
    );
    assert!(r.is_ok(), "the secretary's release: {r:?}");
    let r = org.ask(&org.b);
    assert!(granted(&r), "not granted after the release: {r}");
    let released = org.events("suite_released");
    assert_eq!(released.len(), 1, "{released:?}");
    assert_eq!(released[0]["task_id"], json!(org.a.task));
}

/// 6. Without the grant the full suite is refused, naming the hook, the step and the tool; a run
///    narrowed to a target and any other command go.
#[test]
fn the_hook_refuses_the_full_suite_without_the_grant() {
    let org = org("g6");
    let dir = &org.a.worktree;
    let out = hook(dir, FULL);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        code(&out),
        2,
        "the full suite went without the grant: {err}"
    );
    for part in [
        "by hook full-suite",
        "(line S-1 in docs/design/lines.md)",
        "suite",
    ] {
        assert!(err.contains(part), "the refusal lacks {part:?}: {err}");
    }
    for full in [
        "cargo test --locked",
        "cargo nextest run -E 'test(x)'",
        "cd . && cargo nextest run",
    ] {
        assert_eq!(code(&hook(dir, full)), 2, "{full} went without the grant");
    }
    for narrowed in [
        "cargo nextest run --locked --test door",
        "cargo nextest run --lib",
        "cargo test --locked --doc",
        "cargo build",
        "echo cargo test",
        // The argument of bash -c is not the command's own words (Issue 1098; section 5.3 of
        // docs/design/text-hook-refusals.md names this pass).
        "bash -c \"cargo test\"",
    ] {
        let out = hook(dir, narrowed);
        assert_eq!(
            code(&out),
            0,
            "{narrowed} was refused: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// 7. While the grant is held its worktree runs the full suite and the other's does not; a second
///    suite while one runs is refused; after the holder's done report it is refused again.
#[test]
fn the_hook_passes_the_full_suite_while_the_grant_is_held_and_refuses_it_after() {
    let org = org("g7");
    assert!(granted(&org.ask(&org.a)));
    hook_comes_to(&org.a.worktree, FULL, 0);
    assert_eq!(code(&hook(&org.b.worktree, FULL)), 2, "the other run went");
    {
        let _running = Running::start(&org.a.worktree);
        let out = hook(&org.a.worktree, FULL);
        assert_eq!(
            code(&out),
            2,
            "a second suite went while one runs: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    hook_comes_to(&org.a.worktree, FULL, 0);
    org.report(&org.a, "done");
    hook_comes_to(&org.a.worktree, FULL, 2);
}

/// 8. Where the run cannot be read the full suite is refused, saying why; other commands go.
#[test]
fn the_hook_refuses_where_it_cannot_read_the_task() {
    let dir = tempfile::tempdir().unwrap();
    let out = hook(dir.path(), "cargo test");
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(code(&out), 2, "a full suite went outside a run: {err}");
    assert!(err.contains("cannot be read"), "no reason: {err}");
    assert_eq!(code(&hook(dir.path(), "cargo build")), 0);
}

/// 10. A failed run's worker is gone: its grant ends, and the next ask is granted; but a suite
///     still running in its worktree holds the grant until it ends.
#[test]
fn a_failed_runs_grant_ends_unless_its_suite_still_runs() {
    let mut org = org("g10");
    assert!(granted(&org.ask(&org.a)));
    org.stop();
    org.fail(&org.a);
    org.start();
    let running = Running::start(&org.a.worktree);
    let r = org.ask(&org.b);
    assert!(
        !granted(&r),
        "granted while the failed run's suite runs: {r}"
    );
    assert_eq!(r["holder"], json!(org.a.task), "{r}");
    assert_eq!(r["how"], json!("running"), "{r}");
    drop(running);
    let r = org.ask(&org.b);
    assert!(granted(&r), "a failed run's grant still held: {r}");
    let grants = org.events("suite_granted");
    assert_eq!(grants.len(), 2, "{grants:?}");
    assert_eq!(grants[1]["task_id"], json!(org.b.task));
}

// ---- lines.md -----------------------------------------------------------------------------------

fn repo_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// True when `v` holds a string equal to `text` or ending with it.
fn holds_string(v: &Value, text: &str) -> bool {
    match v {
        Value::String(s) => s == text || s.ends_with(text),
        Value::Array(a) => a.iter().any(|x| holds_string(x, text)),
        Value::Object(o) => o.values().any(|x| holds_string(x, text)),
        _ => false,
    }
}

/// Why `reference` names nothing that exists, or `None`.
fn missing(reference: &str) -> Option<String> {
    if reference == "Open" {
        return None;
    }
    if let Some(name) = reference.strip_prefix("hook ") {
        let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", name])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        return String::from_utf8_lossy(&out.stderr)
            .contains("usage:")
            .then(|| format!("no hook named {name}"));
    }
    if let Some((file, text)) = reference.split_once(".json: ") {
        let file = format!("{file}.json");
        let Ok(raw) = std::fs::read_to_string(repo_root().join(&file)) else {
            return Some(format!("no file {file}"));
        };
        let settings: Value = serde_json::from_str(&raw).unwrap();
        return (!holds_string(&settings, text)).then(|| format!("{file} holds no {text:?}"));
    }
    if reference.starts_with("tests/") {
        let (file, func) = reference
            .split_once("::")
            .map_or((reference, None), |(f, n)| (f, Some(n)));
        let Ok(text) = std::fs::read_to_string(repo_root().join(file)) else {
            return Some(format!("no test file {file}"));
        };
        return func
            .filter(|f| !text.contains(&format!("fn {f}(")))
            .map(|f| format!("{file} has no fn {f}"));
    }
    Some("not a hook, a settings entry, a test or Open".into())
}

/// 9. lines.md lists the steps decided, each with a holder that exists or marked Open, and S-1 and
///    S-2 name this test and the hook.
#[test]
fn lines_md_lists_the_steps_with_a_holder_or_open() {
    let doc = std::fs::read_to_string(repo_root().join("docs/design/lines.md")).unwrap();
    assert!(
        doc.contains("\n## Steps decided for a task or a range\n"),
        "lines.md has no section of the steps decided"
    );
    let mut failed = Vec::new();
    let mut rows = std::collections::BTreeMap::new();
    for row in doc.lines().filter(|l| l.starts_with("| S-")) {
        let cells: Vec<&str> = row.trim_matches('|').split(" | ").collect();
        let id = cells[0].split_whitespace().next().unwrap().to_string();
        let held = cells.last().unwrap().to_string();
        let refs: Vec<&str> = held.split('`').skip(1).step_by(2).collect();
        if refs.is_empty() {
            failed.push(format!("{id} names nothing"));
        }
        for r in &refs {
            if let Some(why) = missing(r) {
                failed.push(format!("{id}: `{r}`: {why}"));
            }
        }
        rows.insert(id, held);
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
    for (id, wants) in [
        ("S-1", ["`hook full-suite`", "`tests/suite_grant.rs::"]),
        ("S-2", ["`hook full-suite`", "`tests/suite_grant.rs::"]),
    ] {
        let held = rows
            .get(id)
            .unwrap_or_else(|| panic!("lines.md has no row {id}"));
        for want in wants {
            assert!(held.contains(want), "{id} does not name {want}: {held}");
        }
    }
}
