//! Issue 1564: when CI fails at a head that is only the test commit, `makibad` tells the worker to
//! go on itself, and the secretary's notice of that result is held.
//!
//! The daemon runs in this process on the stand-in base, and `makiba pr` is the door's verb called
//! through `Door::handle` with the secretary's key. `gh` is a stand-in script (`MAKIBA_GH`) that
//! answers a head's check runs from a file. The project's clone is a small repository in
//! `MAKIBA_REPOS_DIR`. Every wait is on a recorded result; its time cap only ends a hang.

mod common;

use common::makibad;
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::daemon::{door::Door, door::issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const STAND_IN: &str = r#"#!/bin/sh
# gh api [--paginate] <endpoint> [--jq <expr>]: a head's check runs from its file; any other
# list is empty; any other call fails.
ep=""
for a in "$@"; do
  case "$a" in repos/*) ep="$a"; break ;; esac
done
case "$ep" in
  repos/*/commits/*/check-runs*) oid=${ep#*/commits/}; oid=${oid%%/*}
    path=${ep#repos/}; owner=${path%%/*}; rest=${path#*/}; name=${rest%%/*}
    file="$FAKE_GH_DIR/${owner}_${name}.$oid"
    if [ -e "$file" ]; then cat "$file"; fi ;;
  repos/*/commits/*/status*|repos/*/actions/runs*) ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
exit 0
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The stand-in's folder, which also holds the clones. The environment is set once, before any
/// daemon of this process starts.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "40");
            std::env::set_var("MAKIBA_PRWATCH_BUDGET_MS", "600");
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn commit(dir: &Path, file: &str, message: &str) -> String {
    let path = dir.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, message).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "-m", message]);
    git(dir, &["rev-parse", "HEAD"])
}

const TRAILED: &str = "Add the test\n\nAcceptance-Test: tests/t.rs";

/// What the head sent to CI holds over the default branch.
#[derive(Clone, Copy)]
enum Head {
    /// One commit that declares its test.
    TestCommit,
    /// The test commit and one more.
    PastTestCommit,
    /// One commit that declares nothing.
    NoTrailer,
    /// One commit that declares its test and changes a workflow.
    Workflow,
}

/// A clone at `dir` with `origin/main` and a branch of the shape `head`; its head.
fn clone(dir: &Path, head: Head) -> String {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    let base = commit(dir, "README.md", "Start");
    git(dir, &["update-ref", "refs/remotes/origin/main", &base]);
    git(dir, &["switch", "-q", "-c", "work"]);
    match head {
        Head::TestCommit => commit(dir, "tests/t.rs", TRAILED),
        Head::PastTestCommit => {
            commit(dir, "tests/t.rs", TRAILED);
            commit(dir, "src/lib.rs", "The change")
        }
        Head::NoTrailer => commit(dir, "tests/t.rs", "Add the test"),
        Head::Workflow => {
            std::fs::create_dir_all(dir.join(".github/workflows")).unwrap();
            std::fs::write(dir.join(".github/workflows/ci.yml"), "on: push\n").unwrap();
            git(dir, &["add", ".github/workflows/ci.yml"]);
            commit(dir, "tests/t.rs", TRAILED)
        }
    }
}

/// One organization: its `state.db`, a run `t1` in review of a project with a clone, and pull
/// request 5 recorded at the clone's head.
struct Org {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    door: Door,
    key: String,
    repo: String,
    head: String,
}

impl Org {
    /// `name` is unique in this file: the project's slug and the repository `o/<name>`. CI's one
    /// check at the head concludes `conclusion`.
    fn new(name: &str, shape: Head, conclusion: &str, run_status: &str) -> Org {
        let home = init();
        let head = clone(&home.join("repos").join(name), shape);
        let gh = home.join(format!("o_{name}.{head}"));
        let check = json!({"name": "tests", "status": "completed", "conclusion": conclusion,
                           "id": 1, "app": "other-ci", "url": null});
        std::fs::write(&gh, format!("{check}\n")).unwrap();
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
        let key = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let org = Org {
            _tmp: tmp,
            dir,
            door,
            key,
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
                Some(&self.key),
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

    /// `(body, held)` of the messages to `recipient` that begin with `start`, oldest first.
    fn messages(&self, recipient: &str, start: &str) -> Vec<(String, bool)> {
        let db = self.db();
        let mut stmt = db
            .prepare(
                "SELECT m.body, coalesce(json_extract(e.payload_json, '$.held'), 0)
                 FROM messages m JOIN events e ON e.id = m.event_id
                 WHERE m.recipient = ?1 ORDER BY m.id",
            )
            .unwrap();
        stmt.query_map([recipient], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .filter(|(body, _): &(String, bool)| body.starts_with(start))
            .collect()
    }

    fn go_ons(&self) -> Vec<(String, bool)> {
        self.messages("w-t1", "CI failed at your test commit")
    }

    /// The secretary's notices of a CI result of pull request 5.
    fn notices(&self) -> Vec<(String, bool)> {
        let mut all = self.messages("secretary", &format!("CI failed for {}#5 ", self.repo));
        all.extend(self.messages("secretary", &format!("CI passed for {}#5 ", self.repo)));
        all
    }

    fn go_on_text(&self) -> String {
        format!(
            "CI failed at your test commit {} of {}#5. Go on: commit the change if you have not, \
             and report as your rules say. makibad tells you this in the secretary's place.",
            &self.head[..7],
            self.repo
        )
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

fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(60);
    while !ok() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

const TOLD: &str = " makibad told the worker to go on.";

#[test]
fn a_failed_test_commit_sends_the_worker_on_once_and_holds_the_secretarys_notice() {
    let org = Org::new("lone", Head::TestCommit, "failure", "review");
    let _daemon = org.start();
    wait("the first result", || org.results() == 1);

    assert_eq!(org.go_ons(), vec![(org.go_on_text(), false)]);
    assert_eq!(org.run_status(), "in_use");
    let notices = org.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].0.contains(TOLD), "{notices:?}");
    assert!(notices[0].1, "the secretary's notice is not held");

    // A rerun that fails again at the same head: nothing more to the worker, and the secretary's
    // notice is an ordinary one.
    org.pr("rerun");
    wait("the second result", || org.results() == 2);
    assert_eq!(org.go_ons().len(), 1);
    let notices = org.notices();
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert!(!notices[1].0.contains(TOLD), "{notices:?}");
    assert!(!notices[1].1, "the second notice is held");
}

/// One result, and nothing of the go-on: the secretary is told as before.
fn no_go_on(name: &str, shape: Head, conclusion: &str, run_status: &str) {
    let org = Org::new(name, shape, conclusion, run_status);
    let _daemon = org.start();
    wait("the result", || org.results() == 1);

    assert_eq!(org.go_ons(), Vec::<(String, bool)>::new(), "{name}");
    let notices = org.notices();
    assert_eq!(notices.len(), 1, "{name}: {notices:?}");
    assert!(!notices[0].0.contains(TOLD), "{name}: {notices:?}");
    assert!(!notices[0].1, "{name}: the secretary's notice is held");
}

#[test]
fn a_head_past_the_test_commit_gets_no_go_on() {
    no_go_on("past", Head::PastTestCommit, "failure", "review");
}

#[test]
fn a_head_that_declares_no_test_gets_no_go_on() {
    no_go_on("plain", Head::NoTrailer, "failure", "review");
}

#[test]
fn a_test_commit_that_changes_a_workflow_gets_no_go_on() {
    no_go_on("workflow", Head::Workflow, "failure", "review");
}

#[test]
fn a_run_whose_worker_is_lost_gets_no_go_on() {
    no_go_on("lost", Head::TestCommit, "failure", "failed");
}

#[test]
fn a_passed_test_commit_gets_no_go_on() {
    no_go_on("passed", Head::TestCommit, "success", "review");
}
