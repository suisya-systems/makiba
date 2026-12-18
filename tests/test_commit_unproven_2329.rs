//! Issue 2329: a test commit whose CI does not fail no longer stalls the fix.
//!
//! When every CI check at a pull request's head that is only its test commit has finished and
//! none failed, `makibad` records it once (`test_commit_unproven`, naming the pull request, the
//! test commit and the checks) and says so in plain words to the secretary and the worker. Under
//! `repository_mode` `limits` the fix may go at once; under `adapt`, or with no mode chosen, the
//! person is asked first. The merge gate then gives `ci_not_failed`, a warning only the person's
//! key lands, never `passed`.
//!
//! Three worlds, all in this process, with one stand-in `gh` and one repositories folder:
//!
//! - A: `makibad` watches CI of pull request 5 (as `tests/test_commit_go_on.rs`): the record, the
//!   notices and the question (cases 1, 4, 5, 6, 8).
//! - B: the door on real git repositories (as `tests/gate_without_ci.rs`): the `pr` verb's check
//!   of a pushed head and the merge gate (cases 2, 3, 4, 5, 7); a case that needs a merge
//!   approval mode runs in a child of this binary with the mode set.
//! - C: `makibad` pushes the branch for real to a local bare origin (as
//!   `tests/push_test_commit.rs`): the fix's push (case 9).
//!
//! Every wait is on a recorded result or a mark the stand-in writes; its time cap only ends a hang.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec};
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The stand-in for `gh`. `pr view <n> --repo o/<name> ...` prints `<name>/view.<n>`. `api ...
/// repos/o/<name>/commits/<sha>/check-runs` prints `<name>/<sha>.check-runs` and adds a line to
/// `<name>/calls.<sha>`; `.../status` prints `<name>/<sha>.status`; `.../actions/runs?head_sha=
/// <sha>...` prints `<name>/<sha>.runs`; each prints nothing when its file is missing. Any other
/// call fails.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  name=${5#*/}; cat "$FAKE_GH_DIR/$name/view.$3"; exit 0
fi
ep=""
for a in "$@"; do
  case "$a" in repos/*) ep="$a"; break ;; esac
done
path=${ep#repos/}; rest=${path#*/}; name=${rest%%/*}; dir="$FAKE_GH_DIR/$name"
case "$ep" in
  repos/*/commits/*/check-runs*) kind=check-runs; oid=${ep#*/commits/}; oid=${oid%%/*}
    mkdir -p "$dir"; echo x >> "$dir/calls.$oid" ;;
  repos/*/commits/*/status*) kind=status; oid=${ep#*/commits/}; oid=${oid%%/*} ;;
  repos/*/actions/runs*) kind=runs; oid=${ep#*head_sha=}; oid=${oid%%&*} ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
if [ -e "$dir/$oid.$kind" ]; then cat "$dir/$oid.$kind"; fi
exit 0
"#;

const WAIT: Duration = Duration::from_secs(60);
const ACTIONS: i64 = 15368;
const T1: &str = "2026-11-05T01:00:00Z";

/// The merge gate's warning, word for word the Issue's.
const WARNING: &str = "CI did not fail at the test commit: the test was not shown to fail first";

static HOME: OnceLock<PathBuf> = OnceLock::new();
static INIT: Once = Once::new();

/// The stand-in's folder, which also holds `repos/`. The environment is set once, before any
/// thread of this process starts.
fn init() -> &'static Path {
    INIT.call_once(|| {
        makibad::process_knowledge();
        let home = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let script = home.join("gh");
        common::exe::write(&script, STAND_IN);
        std::fs::create_dir_all(home.join("repos")).unwrap();
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", &home);
            std::env::set_var("MAKIBA_REPOS_DIR", home.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", home.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", home.join("docs"));
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "40");
            std::env::set_var("MAKIBA_PRWATCH_BUDGET_MS", "600");
            std::env::set_var("MAKIBA_GATE_READ_WAIT_MS", "0");
        }
        HOME.set(home).unwrap();
    });
    HOME.get().unwrap()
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
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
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

/// One commit of `files` (`None` removes the file) with `message` in `dir`; its id.
fn commit(dir: &Path, files: &[(&str, Option<&str>)], message: &str) -> String {
    for (path, content) in files {
        let dest = dir.join(path);
        match content {
            None => std::fs::remove_file(&dest).unwrap(),
            Some(text) => {
                std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
                std::fs::write(&dest, text).unwrap();
            }
        }
    }
    git(dir, &["add", "--all"]);
    git(dir, &["commit", "-q", "--allow-empty", "-m", message]);
    git(dir, &["rev-parse", "HEAD"])
}

const TRAILED: &str = "Add the test\n\nAcceptance-Test: tests/t.rs";
const TEST_FILE: &str = "#[test]\nfn t() {}\n";

fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !ok() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The record's first sentence, which the secretary and the worker both read.
fn first_sentence(head: &str, repo: &str, pr: i64) -> String {
    format!(
        "This repository's CI did not fail at the test commit {} of {repo}#{pr}, so CI cannot \
         prove the test first here.",
        &head[..7]
    )
}

fn question_text(head: &str, repo: &str, pr: i64) -> String {
    format!(
        "CI did not fail at the test commit {} of {repo}#{pr}: add CI that runs the declared \
         test, or go on without the test-first proof?",
        &head[..7]
    )
}

/// Append `kind` with `payload` to the `state.db` at `db`, as makibad writes it.
fn append(db: &Path, kind: &str, task: Option<&str>, payload: Value) {
    let w = StateWriter::open(db).unwrap();
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: task,
        ..Default::default()
    })
    .unwrap();
}

/// An owner question of task `t1`'s run, escalated, as makibad puts one to the person; its id.
fn owner_entry(db: &Path, task: &str, question: &str) -> i64 {
    let w = StateWriter::open(db).unwrap();
    let context = json!({
        "by": "makibad", "to": makiba::spec::AGENT_PERSON, "owner": true,
        "stop_line": "test_first",
        "background": "CI did not fail at the test commit.",
        "if_yes": "go on", "if_no": "wait", "recommend": "none", "why": "the person decides",
        "recommend_answer": "none",
    });
    w.conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, context_json, status)
             VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'question', ?2, ?3, 'escalated')",
            params![task, question, context.to_string()],
        )
        .unwrap();
    w.conn().last_insert_rowid()
}

/// The `test_commit_unproven` record of `repo#pr` at `test`, with `mode` and `pending`.
fn unproven(db: &Path, task: &str, repo: &str, pr: i64, test: &str, mode: Value, pending: Value) {
    append(
        db,
        "test_commit_unproven",
        Some(task),
        json!({"repo": repo, "pr": pr, "test_commit": test, "checks": ["tests"],
               "mode": mode, "pending": pending}),
    );
}

/// The payloads of the `test_commit_unproven` events in `c`, oldest first.
fn records(c: &Connection) -> Vec<Value> {
    let mut st = c
        .prepare("SELECT payload_json FROM events WHERE kind = 'test_commit_unproven' ORDER BY id")
        .unwrap();
    st.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
        .collect()
}

// ==== A: makibad watches CI of pull request 5 ====================================================

/// One organization of world A: its `state.db`, a run `t1` of project `<name>` whose clone holds
/// `origin/main` and a branch whose one commit declares its test, and pull request 5 recorded at
/// that head.
struct Watched {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    door: Door,
    secretary: String,
    name: String,
    repo: String,
    head: String,
}

/// What CI's one check at the head does.
#[derive(Clone, Copy)]
enum Check {
    /// Completed with this conclusion.
    Done(&'static str),
    /// Still running.
    Running,
}

impl Watched {
    /// `mode` is the project's `repository_mode` set by the person, or none chosen.
    fn new(name: &str, check: Check, run_status: &str, mode: Option<&str>) -> Watched {
        let home = init();
        let clone = home.join("repos").join(name);
        assert!(!clone.exists(), "the name {name} is used twice");
        std::fs::create_dir_all(&clone).unwrap();
        git(&clone, &["init", "-q", "-b", "main"]);
        let base = commit(&clone, &[("README.md", Some("Start\n"))], "Start");
        git(&clone, &["update-ref", "refs/remotes/origin/main", &base]);
        git(&clone, &["switch", "-q", "-c", "work"]);
        let head = commit(&clone, &[("tests/t.rs", Some(TEST_FILE))], TRAILED);
        let line = match check {
            Check::Done(conclusion) => json!({"name": "tests", "status": "completed",
                                              "conclusion": conclusion, "id": 1,
                                              "app": "other-ci", "url": null}),
            Check::Running => json!({"name": "tests", "status": "in_progress",
                                     "conclusion": null, "id": 1, "app": "other-ci",
                                     "url": null}),
        };
        std::fs::create_dir_all(home.join(name)).unwrap();
        std::fs::write(
            home.join(name).join(format!("{head}.check-runs")),
            format!("{line}\n"),
        )
        .unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: name,
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        if let Some(mode) = mode {
            door.handle(
                Some(&person),
                "config",
                json!({"action": "set", "key": "repository_mode", "project": name,
                       "value": mode}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("config set repository_mode {mode}: {e:?}"));
        }
        let org = Watched {
            _tmp: tmp,
            dir,
            door,
            secretary,
            name: name.into(),
            repo: format!("o/{name}"),
            head,
        };
        org.pr("opened");
        org.db()
            .execute(
                "UPDATE runs SET status = ?1 WHERE task_id = 't1'",
                [run_status],
            )
            .unwrap();
        org
    }

    fn pr(&self, state: &str) -> Value {
        self.door
            .handle(
                Some(&self.secretary),
                "pr",
                json!({"state": state, "repo": self.repo, "pr": 5, "head": self.head,
                       "task": "t1"}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("pr {state}: {e:?}"))
    }

    fn db(&self) -> Connection {
        let c = Connection::open(self.dir.join("state.db")).unwrap();
        c.busy_timeout(Duration::from_secs(5)).unwrap();
        c
    }

    fn run_status(&self) -> String {
        self.db()
            .query_row("SELECT status FROM runs WHERE task_id = 't1'", [], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// The results of CI recorded so far.
    fn results(&self) -> i64 {
        self.db()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'ci_completed'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The bodies of the messages to `recipient` that begin with `start`, oldest first.
    fn messages(&self, recipient: &str, start: &str) -> Vec<String> {
        let db = self.db();
        let mut stmt = db
            .prepare("SELECT body FROM messages WHERE recipient = ?1 ORDER BY id")
            .unwrap();
        stmt.query_map([recipient], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .filter(|body: &String| body.starts_with(start))
            .collect()
    }

    /// makibad's notices to the worker that begin with the record's first sentence.
    fn told(&self) -> Vec<String> {
        self.messages("w-t1", &first_sentence(&self.head, &self.repo, 5))
    }

    /// The secretary's notices of a CI result of pull request 5.
    fn notices(&self) -> Vec<String> {
        let mut all = self.messages("secretary", &format!("CI failed for {}#5 ", self.repo));
        all.extend(self.messages("secretary", &format!("CI passed for {}#5 ", self.repo)));
        all
    }

    /// The pending entries that ask the question of this record: (id, status, context).
    fn questions(&self) -> Vec<(i64, String, Value)> {
        let db = self.db();
        let mut st = db
            .prepare("SELECT id, status, context_json FROM pending WHERE question = ?1 ORDER BY id")
            .unwrap();
        st.query_map([question_text(&self.head, &self.repo, 5)], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?))
        })
        .unwrap()
        .map(|r| {
            let (id, status, context) = r.unwrap();
            (id, status, serde_json::from_str(&context).unwrap())
        })
        .collect()
    }

    /// The stand-in's reads of the head's checks so far.
    fn reads(&self) -> usize {
        std::fs::read_to_string(init().join(&self.name).join(format!("calls.{}", self.head)))
            .map(|t| t.lines().count())
            .unwrap_or(0)
    }

    fn start(&self) -> Daemon {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (dir, stop) = (self.dir.clone(), Arc::clone(&stop));
            std::thread::spawn(move || {
                makibad::run_until(&dir, &|| Box::new(Stub::new()) as Box<dyn Base>, stop)
            })
        };
        Daemon {
            stop,
            thread: Some(thread),
        }
    }
}

/// `makibad` in this process, stopped when dropped.
struct Daemon {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<(), String>>>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// 1. Under `limits`, CI that passes at the test commit alone: one record naming the pull
///    request, the test commit and the checks; the worker is told to go on, once, and is at work
///    again; the secretary's notice says it, and the person is asked nothing.
#[test]
fn under_limits_a_passed_test_commit_is_recorded_once_and_the_worker_goes_on() {
    let org = Watched::new("limits", Check::Done("success"), "review", Some("limits"));
    let _daemon = org.start();
    wait("the first result", || org.results() == 1);

    let first = first_sentence(&org.head, &org.repo, 5);
    assert_eq!(
        records(&org.db()),
        vec![
            json!({"repo": org.repo, "pr": 5, "test_commit": org.head, "checks": ["tests"],
                    "mode": "limits", "pending": null})
        ]
    );
    assert_eq!(
        org.told(),
        vec![format!(
            "{first} Go on: commit the change and report as your rules say; the merge will need \
             the person's key."
        )]
    );
    assert_eq!(org.run_status(), "in_use");
    let notices = org.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    let said = format!(
        "{first} The fix may be pushed; its merge comes to the person's key with a warning."
    );
    assert!(notices[0].contains(&said), "{notices:?}");
    assert_eq!(org.questions(), vec![], "limits asks the person nothing");
}

/// 5, its first half. Under `adapt`, and with no mode chosen, the person is asked, in one owner
/// question the record names; the worker is told to wait and its run is not moved.
#[test]
fn under_adapt_or_no_mode_the_person_is_asked_once() {
    for (name, mode) in [("adapt", Some("adapt")), ("unset", None)] {
        let org = Watched::new(name, Check::Done("success"), "review", mode);
        let _daemon = org.start();
        wait("the first result", || org.results() == 1);

        let asked = org.questions();
        assert_eq!(asked.len(), 1, "{name}: {asked:?}");
        let (id, status, context) = &asked[0];
        assert_eq!(status, "escalated", "{name}");
        assert_eq!(context["owner"], json!(true), "{name}: {context}");
        assert_eq!(
            records(&org.db()),
            vec![json!({"repo": org.repo, "pr": 5, "test_commit": org.head,
                        "checks": ["tests"], "mode": mode, "pending": id})],
            "{name}"
        );
        let first = first_sentence(&org.head, &org.repo, 5);
        assert_eq!(
            org.told(),
            vec![format!(
                "{first} Wait: the person is asked whether to go on without the proof; the \
                 secretary tells you the answer."
            )],
            "{name}"
        );
        assert_eq!(org.run_status(), "review", "{name}");
        let notices = org.notices();
        let said = format!(
            "{first} The person is asked, in pending entry {id}, whether to add CI that runs the \
             declared test or go on without the test-first proof."
        );
        assert!(notices[0].contains(&said), "{name}: {notices:?}");
    }
}

/// 4, its first half. CI that fails at the test commit: no record, no question; the worker is
/// sent on as today. A rerun that passes there afterwards is no record either: the test failed
/// first at that commit, and that failed run is the proof.
#[test]
fn a_failed_test_commit_is_not_this_case() {
    let org = Watched::new("failed", Check::Done("failure"), "review", Some("limits"));
    let _daemon = org.start();
    wait("the result", || org.results() == 1);
    assert_eq!(records(&org.db()), Vec::<Value>::new());
    assert_eq!(org.questions(), vec![]);
    assert_eq!(org.told(), Vec::<String>::new());
    assert_eq!(
        org.messages("w-t1", "CI failed at your test commit").len(),
        1,
        "today's go-on"
    );

    let line = json!({"name": "tests", "status": "completed", "conclusion": "success", "id": 1,
                      "app": "other-ci", "url": null});
    std::fs::write(
        init()
            .join(&org.name)
            .join(format!("{}.check-runs", org.head)),
        format!("{line}\n"),
    )
    .unwrap();
    org.pr("rerun");
    wait("the rerun's result", || org.results() == 2);
    assert_eq!(records(&org.db()), Vec::<Value>::new());
    assert_eq!(org.questions(), vec![]);
    assert_eq!(org.told(), Vec::<String>::new());
}

/// 6. A cancelled check is a failed result, and a running one gives none: neither is recorded.
#[test]
fn a_cancelled_or_running_test_commit_is_not_this_case() {
    let org = Watched::new(
        "cancelled",
        Check::Done("cancelled"),
        "review",
        Some("limits"),
    );
    let _daemon = org.start();
    wait("the result", || org.results() == 1);
    assert_eq!(records(&org.db()), Vec::<Value>::new());
    assert_eq!(org.told(), Vec::<String>::new());

    let org = Watched::new("running", Check::Running, "review", Some("limits"));
    let _daemon = org.start();
    wait("the checks read three times", || org.reads() >= 3);
    assert_eq!(org.results(), 0);
    assert_eq!(records(&org.db()), Vec::<Value>::new());
    assert_eq!(org.told(), Vec::<String>::new());
}

/// 8. A held run (its auto mode stop is escalated): the record and the secretary's notice are
///    written; the worker gets no notice and its run stays as it was.
#[test]
fn a_held_run_gets_no_notice_and_is_not_moved() {
    let org = Watched::new("held", Check::Done("success"), "review", Some("limits"));
    org.db()
        .execute(
            "INSERT INTO pending (run_id, kind, question, context_json, status)
             VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 'question', 'q?',
                     '{\"stop_line\": \"auto_mode\"}', 'escalated')",
            [],
        )
        .unwrap();
    let _daemon = org.start();
    wait("the result", || org.results() == 1);
    assert_eq!(records(&org.db()).len(), 1);
    assert_eq!(org.told(), Vec::<String>::new());
    assert_eq!(org.run_status(), "review");
    let first = first_sentence(&org.head, &org.repo, 5);
    let notices = org.notices();
    assert!(notices[0].contains(&first), "{notices:?}");
}

// ==== B: the door on real git repositories =======================================================

/// Run the calling test's body in a child of this binary with `MAKIBA_MERGE_APPROVAL_MODE` set:
/// `true` in the child (run the body), `false` in the parent once the child passed.
fn in_mode(mode: &str, test: &str) -> bool {
    if std::env::var("GATE_TEST_CHILD").is_ok() {
        assert_eq!(
            std::env::var(gate::MODE_ENV).as_deref(),
            Ok(mode),
            "the child runs in its mode"
        );
        return true;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--test-threads=1", "--nocapture"])
        .env("GATE_TEST_CHILD", "1")
        .env(gate::MODE_ENV, mode)
        .output()
        .unwrap();
    let text =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "{test} in mode {mode} failed:\n{text}"
    );
    assert!(
        text.contains("1 passed"),
        "{test} did not run in the child:\n{text}"
    );
    false
}

/// One pull request's world: an origin, the project's clone, `state.db` and a door. PR 7 is from
/// the branch `feature` into `main`; its first commit is the test commit.
struct Case {
    _tmp: tempfile::TempDir,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    secretary: String,
    person: String,
    /// The base's tip and the test commit.
    base: String,
    test: String,
}

impl Case {
    /// `files` go into the base beside the code.
    fn new(name: &str, files: &[(&str, Option<&str>)]) -> Case {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        let gh = home.join(name);
        std::fs::create_dir_all(&gh).unwrap();
        let state = tmp.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let db = state.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let run = w
            .upsert_run(&RunUpsert {
                task_id: "t1",
                project_slug: name,
                title: Some("T"),
                status: Some("in_use"),
                branch: Some("feature"),
                ..Default::default()
            })
            .unwrap();
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2, default_branch = 'main' WHERE slug = ?1",
                [name, &format!("https://github.com/o/{name}")],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, 't1-s1', 'code', 'fake', 'b', '/nonexistent', 'verified')",
                [run],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let mut base_files = vec![("calc.py", Some("def add(a, b):\n    return a - b\n"))];
        base_files.extend_from_slice(files);
        let base = commit(&origin, &base_files, "base");
        let clone = home.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git(
            &home.join("repos"),
            &["clone", "-q", origin.to_str().unwrap(), name],
        );
        let url = format!("https://github.com/o/{name}");
        git(&clone, &["remote", "set-url", "origin", &url]);
        git(
            &clone,
            &[
                "config",
                &format!("url.{}.insteadOf", origin.display()),
                &url,
            ],
        );
        git(&origin, &["checkout", "-q", "-b", "feature"]);
        let test = commit(&origin, &[("tests/t.rs", Some(TEST_FILE))], TRAILED);
        let c = Case {
            _tmp: tmp,
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            secretary,
            person,
            base,
            test,
        };
        c.publish();
        c
    }

    /// Publish the origin's HEAD as PR 7's head, tied to `t1` by a watch; the head.
    fn publish(&self) -> String {
        let head = git(&self.origin, &["rev-parse", "HEAD"]);
        git(&self.origin, &["update-ref", "refs/pull/7/head", &head]);
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head,
                          "headRefName": "feature"});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
        self.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES
                 (?1, 7, ?2, (SELECT id FROM runs WHERE task_id = 't1'))",
                params![self.repo, head],
            )
            .unwrap();
        head
    }

    /// The fix after the test commit, published.
    fn fix(&self) -> String {
        commit(
            &self.origin,
            &[("calc.py", Some("def add(a, b):\n    return a + b\n"))],
            "fix add",
        );
        self.publish()
    }

    fn conn(&self) -> Connection {
        let c = Connection::open(&self.db).unwrap();
        c.busy_timeout(Duration::from_secs(5)).unwrap();
        c
    }

    fn ci(&self, status: &str, head: &str) {
        append(
            &self.db,
            "ci_completed",
            Some("t1"),
            json!({"repo": self.repo, "pr": 7, "head_oid": head, "status": status,
                   "fail_count": 0, "pending_count": 0, "total_checks": 1, "probe_attempts": 1}),
        );
    }

    /// The limits record of the test commit.
    fn limits(&self) {
        unproven(
            &self.db,
            "t1",
            &self.repo,
            7,
            &self.test,
            json!("limits"),
            Value::Null,
        );
    }

    /// A passed diff review of `head` by the worker of `t1`, recorded as the door records it.
    fn review(&self, head: &str) {
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        self.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                params![
                    makiba::spec::worker_agent_id("t1"),
                    json!({"result": answer}).to_string()
                ],
            )
            .unwrap();
    }

    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), text).unwrap();
    }

    /// GitHub's pull request run at `sha`, on the base, and its check `name` concluded.
    fn check(&self, sha: &str, name: &str, conclusion: &str) {
        self.answer(
            sha,
            "runs",
            &[json!({"wf": 1, "suite": 1, "created": T1, "bases": [self.base]})],
        );
        self.answer(
            sha,
            "check-runs",
            &[json!({"app": ACTIONS, "name": name, "status": "completed",
                     "conclusion": conclusion, "completed_at": T1, "suite": 1, "id": 1})],
        );
    }

    /// The `pr` verb's record of `head` as pushed, asked by the secretary.
    fn pushed(&self, head: &str) -> Result<Value, makiba::spec::DoorError> {
        self.door.handle(
            Some(&self.secretary),
            "pr",
            json!({"state": "pushed", "repo": self.repo, "pr": 7, "head": head, "task": "t1"}),
            None,
            false,
        )
    }

    /// The gate's answer at `head`, asked with the person's key.
    fn gate_at(&self, head: &str) -> Value {
        self.door
            .handle(
                Some(&self.person),
                "gate",
                json!({"repo": self.repo, "pr": 7, "head": head}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("gate: {e:?}"))
    }

    /// The secretary's `merge` request at `head`, after the watch's readiness.
    fn request(&self, head: &str) -> Value {
        append(
            &self.db,
            "queue_readiness",
            None,
            json!({"repo": self.repo, "pr": 7, "head_oid": head, "verdict": "ready"}),
        );
        self.door
            .handle(
                Some(&self.secretary),
                "merge",
                json!({"action": "request", "repo": self.repo, "pr": 7, "head": head}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("merge: {e:?}"))
    }

    /// `merge approve` of entry `id` with `key`, with the sum of the text it prints now.
    fn approve(&self, key: &str, tool: bool, id: i64) -> Result<Value, makiba::spec::DoorError> {
        let printed = makiba::status_local::merge_entry_text(&self.db, id)
            .unwrap_or_else(|e| panic!("entry {id}: {e}"));
        self.door.handle(
            Some(key),
            "merge",
            json!({"action": "approve", "id": id, "shown": sha256_hex(&printed)}),
            None,
            tool,
        )
    }

    fn attempts(&self) -> i64 {
        self.conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'merge_attempted'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }
}

/// 2. Under `limits` the `pr` verb records the fix's head after the test commit: the check before
///    CI takes the record where it would ask for a failed run.
#[test]
fn under_limits_the_fixs_head_is_recorded() {
    let c = Case::new("prlimits", &[]);
    c.ci("passed", &c.test);
    let fix = c.fix();
    let refused = c.pushed(&fix).unwrap_err();
    assert!(
        refused.message.contains("no failed CI run is recorded"),
        "without the record: {refused:?}"
    );
    c.limits();
    let r = c.pushed(&fix);
    assert!(r.is_ok(), "with the record: {r:?}");
}

/// 5, its second half. Under `adapt` the fix's head is recorded only after the person's yes to
/// the entry the record names.
#[test]
fn under_adapt_the_fixs_head_waits_for_the_persons_yes() {
    let c = Case::new("pradapt", &[]);
    c.ci("passed", &c.test);
    let id = owner_entry(&c.db, "t1", &question_text(&c.test, &c.repo, 7));
    unproven(&c.db, "t1", &c.repo, 7, &c.test, json!("adapt"), json!(id));
    let fix = c.fix();
    let refused = c.pushed(&fix).unwrap_err();
    assert!(
        refused.message.contains("no failed CI run is recorded"),
        "before the yes: {refused:?}"
    );
    c.door
        .handle(
            Some(&c.person),
            "answer",
            json!({"id": id, "answer": "yes"}),
            None,
            false,
        )
        .unwrap_or_else(|e| panic!("answer: {e:?}"));
    let r = c.pushed(&fix);
    assert!(r.is_ok(), "after the yes: {r:?}");
}

/// 3. The merge of the fix, CI passed at its head: verdict `ci_not_failed`, a person's entry with
///    the warning, which only the person's key lands.
fn the_person_alone_lands_it(name: &str, mode: &str) {
    let c = Case::new(name, &[]);
    c.ci("passed", &c.test);
    c.limits();
    let fix = c.fix();
    c.ci("passed", &fix);
    c.review(&fix);

    let v = c.gate_at(&fix);
    assert_eq!(v["verdict"], json!("ci_not_failed"), "{v}");
    assert_eq!(v["allow"], json!(true), "{v}");
    assert_eq!(v["warn"], json!(true), "{v}");

    let a = c.request(&fix);
    assert_eq!(a["status"], json!("pending"), "{a}");
    assert_eq!(a["mode"], json!(mode), "{a}");
    assert_eq!(a["warnings"], json!([WARNING]), "{a}");
    let id = a["pending_id"].as_i64().unwrap();
    let e = c.approve(&c.secretary, true, id).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Denied, "{e:?}");
    assert_eq!(c.attempts(), 0);
    let a = c.approve(&c.person, false, id).unwrap();
    assert_eq!(a["status"], json!("accepted"), "{a}");
    assert_eq!(c.attempts(), 1);
}

#[test]
fn under_acceptance_the_person_alone_lands_an_unproven_fix() {
    if !in_mode(
        "acceptance",
        "under_acceptance_the_person_alone_lands_an_unproven_fix",
    ) {
        return;
    }
    the_person_alone_lands_it("mergeacc", "acceptance");
}

#[test]
fn under_human_the_person_alone_lands_an_unproven_fix() {
    if !in_mode(
        "human",
        "under_human_the_person_alone_lands_an_unproven_fix",
    ) {
        return;
    }
    the_person_alone_lands_it("mergehuman", "human");
}

/// 4, its second half. A test commit whose CI failed keeps today's verdict `passed`, with no
/// warning of this kind, even beside a record of the same commit.
#[test]
fn a_failed_run_at_the_test_commit_keeps_todays_verdict() {
    let c = Case::new("gatefailed", &[]);
    c.ci("failed", &c.test);
    c.check(&c.test, "test", "failure");
    let fix = c.fix();
    c.ci("passed", &fix);
    c.check(&fix, "test", "success");
    c.review(&fix);
    let v = c.gate_at(&fix);
    assert_eq!(v["verdict"], json!("passed"), "{v}");
    c.limits();
    let v = c.gate_at(&fix);
    assert_eq!(v["verdict"], json!("passed"), "with a record too: {v}");
    assert!(!v["reason"].as_str().unwrap().contains(WARNING), "{v}");
}

/// 7. The repository's own acceptance check succeeded at head: with an unproven test commit the
///    verdict is still `ci_not_failed`, never `passed`; without a record it is `passed` as today.
#[test]
fn the_repositorys_own_check_does_not_pass_an_unproven_test_commit() {
    let c = Case::new("ownacc", &[(".github/acceptance-check", Some("acc\n"))]);
    c.ci("passed", &c.test);
    let fix = c.fix();
    c.ci("passed", &fix);
    c.check(&fix, "acc", "success");
    c.review(&fix);
    let v = c.gate_at(&fix);
    assert_eq!(v["verdict"], json!("passed"), "without a record: {v}");
    c.limits();
    let v = c.gate_at(&fix);
    assert_eq!(v["verdict"], json!("ci_not_failed"), "{v}");
    assert_eq!(v["warn"], json!(true), "{v}");
}

// ==== C: makibad pushes the branch for real ======================================================

const REPO_P: &str = "o/p";
const PR_P: i64 = 1;

/// The project `p`'s repository with `main` pushed to a local bare origin, made once.
fn project_p() -> &'static Path {
    static ORIGIN: OnceLock<PathBuf> = OnceLock::new();
    ORIGIN.get_or_init(|| {
        let home = init();
        let repo = home.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        commit(&repo, &[("file.txt", Some("first\n"))], "first");
        let origin = home.join("origin-p.git");
        git(home, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        origin
    })
}

/// The commit `refs/heads/<branch>` names at the origin, if it exists there.
fn at_origin(branch: &str) -> Option<String> {
    let out = Command::new("git")
        .arg("--git-dir")
        .arg(project_p())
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

type Running = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

struct Pushing {
    task: String,
    branch: String,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    secretary: String,
    worker: String,
    person: String,
    daemon: Option<Running>,
}

impl Drop for Pushing {
    fn drop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }
}

impl Pushing {
    /// An `in_use` code run of `task` in a paused range of `p`, with a `verified` launch whose
    /// worktree is on `makiba/<task>`, made from `main`.
    fn new(task: &str) -> Pushing {
        let home = init();
        project_p();
        let state = home.join(format!("state-{task}"));
        std::fs::create_dir_all(&state).unwrap();
        let branch = format!("makiba/{task}");
        let worktree = home.join("workers/p").join(task);
        let gitdir = makiba::daemon::run_repo::dir(&state.join("settings"), task);
        makiba::daemon::run_repo::create(
            &home.join("repos/p"),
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
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        Pushing {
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
            person,
            daemon: None,
        }
    }

    fn db(&self) -> PathBuf {
        self.state.join("state.db")
    }

    /// Before `makibad` starts: the run's pull request, whose CI passed at `head`.
    fn passed_ci_at(&self, head: &str) {
        let w = StateWriter::open(&self.db()).unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id, status, conclusion)
                 VALUES (?1, ?2, ?3, (SELECT id FROM runs WHERE task_id = ?4), 'completed',
                         'passed')",
                params![REPO_P, PR_P, head, self.task],
            )
            .unwrap();
        drop(w);
        append(
            &self.db(),
            "ci_completed",
            Some(&self.task),
            json!({"repo": REPO_P, "pr": PR_P, "head_oid": head, "status": "passed"}),
        );
    }

    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag, task) = (self.state.clone(), stop.clone(), self.task.clone());
        let org = self.state.to_string_lossy().into_owned();
        // The worker's terminal, on the stand-in base makibad connects to.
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
        wait("makibad's first Resync", || {
            self.conn()
                .and_then(|c| {
                    c.query_row(
                        "SELECT count(*) FROM events WHERE kind = 'base_resynced'",
                        [],
                        |r| r.get::<_, i64>(0),
                    )
                })
                .is_ok_and(|n| n > 0)
        });
    }

    fn conn(&self) -> rusqlite::Result<Connection> {
        Connection::open_with_flags(self.db(), OpenFlags::SQLITE_OPEN_READ_ONLY)
    }

    fn call(&self, key: &str, verb: &str, args: Value) -> makiba::daemon::door::Response {
        self.door.handle(Some(key), verb, args, None, true)
    }

    fn report(&self) {
        let args = json!({"state": "done", "task": self.task, "text": "done report",
                          "lessons": "Lessons: none matched"});
        let r = self.call(&self.worker, "report", args);
        assert!(r.is_ok(), "report: {r:?}");
    }

    fn commit(&self, path: &str, body: &str, message: &str) -> String {
        commit(&self.worktree, &[(path, Some(body))], message)
    }

    /// The secretary's `push`; waits until `makibad` has finished it; how it ended.
    fn push(&self) -> String {
        let r = self.call(&self.secretary, "push", json!({"task": self.task}));
        assert!(r.is_ok(), "push: {r:?}");
        let id = r.unwrap()["command_id"].as_i64();
        let sql = "SELECT id, status FROM commands WHERE verb = 'push'
                   AND json_extract(args_json, '$.task') = ?1 ORDER BY id DESC LIMIT 1";
        let mut ended = None;
        wait("the push's end", || {
            let row: Option<(i64, String)> = self
                .conn()
                .and_then(|c| {
                    c.query_row(sql, [&self.task], |r| Ok((r.get(0)?, r.get(1)?)))
                        .optional()
                })
                .unwrap_or(None);
            ended = row
                .filter(|(n, s)| id.is_none_or(|i| i == *n) && s != "accepted")
                .map(|(_, s)| s);
            ended.is_some()
        });
        ended.unwrap()
    }

    /// The bodies of makibad's notices to the secretary, oldest first.
    fn notices(&self) -> Vec<String> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT body FROM messages WHERE kind = 'notice' AND sender = 'makibad'
                   AND recipient = 'secretary' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The test commit pushed alone, then the fix committed and reported: (test, fix).
    fn up_to_the_fix(&mut self) -> (String, String) {
        let test = self.commit(
            "tests/x.rs",
            TEST_FILE,
            "test\n\nAcceptance-Test: tests/x.rs",
        );
        self.passed_ci_at(&test);
        self.start();
        self.report();
        assert_eq!(self.push(), "done", "{:?}", self.notices());
        assert_eq!(at_origin(&self.branch).as_deref(), Some(test.as_str()));
        let r = self.call(
            &self.secretary,
            "send",
            json!({"to": format!("w-{}", self.task), "text": "Write the fix."}),
        );
        assert!(r.is_ok(), "send: {r:?}");
        let fix = self.commit("fix.txt", "fix\n", "fix");
        self.report();
        (test, fix)
    }
}

/// 9. makibad's push of the fix after the test commit alone: refused with no record, as today;
///    let go with a limits record; under adapt let go only after the person's yes.
#[test]
fn the_fixs_push_goes_by_the_record() {
    // (a) No record: today's refusal, nothing more at origin.
    let mut org = Pushing::new("u1");
    let (test, _fix) = org.up_to_the_fix();
    assert_ne!(org.push(), "done");
    assert_eq!(at_origin(&org.branch).as_deref(), Some(test.as_str()));
    let notices = org.notices();
    assert!(
        notices
            .iter()
            .any(|n| n.contains("no failed CI run is recorded")),
        "{notices:?}"
    );

    // (b) A limits record of the run's pull request at the test commit: the fix goes.
    let mut org = Pushing::new("u2");
    let (test, fix) = org.up_to_the_fix();
    unproven(
        &org.db(),
        &org.task,
        REPO_P,
        PR_P,
        &test,
        json!("limits"),
        Value::Null,
    );
    assert_eq!(org.push(), "done", "{:?}", org.notices());
    assert_eq!(at_origin(&org.branch).as_deref(), Some(fix.as_str()));

    // (c) An adapt record: refused while the person's entry is open; after the yes, the fix goes.
    let mut org = Pushing::new("u3");
    let (test, fix) = org.up_to_the_fix();
    let id = owner_entry(&org.db(), &org.task, &question_text(&test, REPO_P, PR_P));
    unproven(
        &org.db(),
        &org.task,
        REPO_P,
        PR_P,
        &test,
        json!("adapt"),
        json!(id),
    );
    assert_ne!(org.push(), "done");
    assert_eq!(at_origin(&org.branch).as_deref(), Some(test.as_str()));
    let r = org.door.handle(
        Some(&org.person),
        "answer",
        json!({"id": id, "answer": "yes"}),
        None,
        false,
    );
    assert!(r.is_ok(), "answer: {r:?}");
    assert_eq!(org.push(), "done", "{:?}", org.notices());
    assert_eq!(at_origin(&org.branch).as_deref(), Some(fix.as_str()));
}
