//! Issue 2411: the notice by which `makibad` tells a worker to go on does not contradict a wait
//! recorded for the run. A task held until another change lands is told, at its test commit's
//! failed CI, that the hold stands and what it waits for; it is not told to commit the change.
//!
//! The daemon runs in this process on the stand-in base, and the door's verbs are called through
//! `Door::handle` with the secretary's key. `gh` is a stand-in script (`MAKIBA_GH`) that answers
//! a head's check runs from a file. Every wait is on a recorded result; its time cap only ends a
//! hang.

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

/// A clone at `dir` with `origin/main` and a branch of one commit that declares its test; its head.
fn clone(dir: &Path) -> String {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    let base = commit(dir, "README.md", "Start");
    git(dir, &["update-ref", "refs/remotes/origin/main", &base]);
    git(dir, &["switch", "-q", "-c", "work"]);
    commit(
        dir,
        "tests/t.rs",
        "Add the test\n\nAcceptance-Test: tests/t.rs",
    )
}

/// One organization: its `state.db`, a run `t1` in review of a project with a clone, and pull
/// request 5 recorded at the clone's head, whose one CI check failed.
struct Org {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    door: Door,
    key: String,
    repo: String,
    head: String,
}

impl Org {
    fn new(name: &str) -> Org {
        let home = init();
        let head = clone(&home.join("repos").join(name));
        let check = json!({"name": "tests", "status": "completed", "conclusion": "failure",
                           "id": 1, "app": "other-ci", "url": null});
        std::fs::write(home.join(format!("o_{name}.{head}")), format!("{check}\n")).unwrap();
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
        org.call(
            "pr",
            json!({"state": "opened", "repo": org.repo, "pr": 5, "head": org.head,
                              "task": "t1"}),
        );
        org.db()
            .execute("UPDATE runs SET status = 'review' WHERE task_id = 't1'", [])
            .unwrap();
        org
    }

    fn call(&self, verb: &str, args: Value) -> Value {
        self.door
            .handle(Some(&self.key), verb, args, None, false)
            .unwrap_or_else(|e| panic!("{verb}: {e:?}"))
    }

    fn db(&self) -> Connection {
        let c = Connection::open(self.dir.join("state.db")).unwrap();
        c.busy_timeout(Duration::from_secs(5)).unwrap();
        c
    }

    fn results(&self) -> i64 {
        self.db()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'ci_completed'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The bodies of the messages to the worker that begin with `start`, oldest first.
    fn to_worker(&self, start: &str) -> Vec<String> {
        let db = self.db();
        let mut stmt = db
            .prepare("SELECT body FROM messages WHERE recipient = 'w-t1' ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .filter(|b| b.starts_with(start))
            .collect()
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

const START: &str = "CI failed at your test commit";

#[test]
fn a_hold_until_a_landing_is_named_in_the_go_on_notice_and_no_commit_is_asked_for() {
    let org = Org::new("held");
    let held = org.call(
        "merge",
        json!({"action": "hold", "task": "t1", "after_pr": 77,
               "reason": "commit nothing before o/held#77 lands"}),
    );
    assert_eq!(held["status"], "held", "{held}");
    let _daemon = org.start();
    wait("the first result", || org.results() == 1);

    let notices = org.to_worker(START);
    assert_eq!(notices.len(), 1, "{notices:?}");
    let text = &notices[0];
    assert!(text.contains("o/held#77"), "the hold is not named: {text}");
    assert!(text.contains("still stands"), "{text}");
    assert!(
        !text.contains("Go on: commit the change"),
        "the notice tells the worker to commit under a hold: {text}"
    );
}

#[test]
fn without_a_hold_the_go_on_notice_is_as_before() {
    let org = Org::new("free");
    let _daemon = org.start();
    wait("the first result", || org.results() == 1);

    assert_eq!(
        org.to_worker(START),
        vec![format!(
            "CI failed at your test commit {} of {}#5. Go on: commit the change if you have not, \
             and report as your rules say. makibad tells you this in the secretary's place.",
            &org.head[..7],
            org.repo
        )]
    );
}
