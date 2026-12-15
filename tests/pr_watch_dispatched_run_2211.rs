//! Issue 2211: a workflow run the pull request's own events do not start (a release rehearsal
//! started by hand with `workflow_dispatch` on the branch) is no check of the pull request: a job
//! of it that ended cancelled, with no runner ever assigned, does not make the CI watch fail.
//!
//! The harness is that of `pr_watch_no_ci_1892.rs`: the daemon runs in this process on the
//! stand-in base, `gh` is a stand-in script that prints what the `--jq` of each call would print.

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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

// Suite 7 belongs to a release run started by hand at this head, suite 8 to the pull request's
// own run.
const STAND_IN: &str = r#"#!/bin/sh
case "$3" in
  repos/*/commits/*/check-runs*)
    echo '{"name":"build (macos)","status":"completed","conclusion":"cancelled","id":1,"app":"github-actions","suite":7}'
    echo '{"name":"ci","status":"completed","conclusion":"success","id":2,"app":"github-actions","suite":8}' ;;
  repos/*/commits/*/status*) exit 0 ;;
  repos/*/actions/runs*event=workflow_dispatch*) echo '{"check_suite_id":7}' ;;
  repos/*/actions/runs*) exit 0 ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The stand-in's folder. The environment is set once, before any daemon of this process starts.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "40");
            std::env::set_var("MAKIBA_PRWATCH_BUDGET_MS", "600");
            std::env::set_var("MAKIBA_PRWATCH_RETRIES", "2");
            std::env::set_var("MAKIBA_PRWATCH_RETRY_DELAY_MS", "400");
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// One organization's folder with `state.db`, a run `t1` and the secretary's key.
struct Org {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    door: Door,
    key: String,
    repo: String,
}

impl Org {
    fn new(name: &str) -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let key = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        Org {
            _tmp: tmp,
            dir,
            door,
            key,
            repo: format!("o/{name}"),
        }
    }

    fn pr(&self, state: &str, number: i64, head: &str) -> Value {
        self.door
            .handle(
                Some(&self.key),
                "pr",
                json!({"state": state, "repo": self.repo, "pr": number, "head": head, "task": "t1"}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("pr {state}: {e:?}"))
    }

    fn db(&self) -> Connection {
        Connection::open(self.dir.join("state.db")).unwrap()
    }

    /// The payloads of the events of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<Value> {
        let db = self.db();
        let mut stmt = db
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        stmt.query_map([kind], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    }

    /// Start `makibad` and wait until it is subscribed.
    fn start(&self) -> Daemon {
        let before = self.events("dispatcher_started").len();
        let d = Daemon::start(&self.dir);
        wait("makibad to start", || {
            self.events("dispatcher_started").len() > before
        });
        d
    }
}

/// `makibad` in this process, stopped when dropped.
struct Daemon {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<(), String>>>,
}

impl Daemon {
    fn start(dir: &Path) -> Daemon {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (dir, stop) = (dir.to_path_buf(), Arc::clone(&stop));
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

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(20);
    while Instant::now() < until {
        if ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for {what}");
}

#[test]
fn a_cancelled_job_of_a_run_started_by_hand_is_not_a_failure_of_the_pull_request() {
    let org = Org::new("dispatched");
    let _d = org.start();
    org.pr("opened", 4, A);
    wait("the watch to conclude", || {
        !org.events("ci_completed").is_empty()
    });
    let done = org.events("ci_completed");
    assert_eq!(done.len(), 1, "{done:?}");
    assert_eq!(done[0]["status"], "passed", "{:?}", done[0]);
    assert_eq!(done[0]["total_checks"], 1, "{:?}", done[0]);
}
