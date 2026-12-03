//! Issue 1215: GitHub may keep reporting a finished Actions check run as `in_progress` while it
//! already carries its conclusion. The PR watch reads such a run by its conclusion, so the head
//! concludes; a check run of another producer, or one with no conclusion, is still pending.
//!
//! The daemon runs in this process on the stand-in base, `makiba pr` is the door's verb, and `gh`
//! is a stand-in script (`MAKIBA_GH`) that answers the watch's calls from files in a folder named
//! by the repository, as in tests/pr_watch.rs.

mod common;

use common::makibad;
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::daemon::prwatch::bucket;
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

const STAND_IN: &str = r#"#!/bin/sh
# gh api --paginate <endpoint> --jq <expr>: the answer is the file of that call, if any.
ep="$3"
case "$ep" in
  repos/*/commits/*/check-runs*) kind=check-runs ;;
  repos/*/commits/*/status*) kind=status ;;
  repos/*/actions/runs*) kind=runs ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
path=${ep#repos/}; owner=${path%%/*}; rest=${path#*/}; name=${rest%%/*}; rest=${rest#*/}
dir="$FAKE_GH_DIR/${owner}_${name}"
case "$kind" in
  runs) oid=${ep#*head_sha=}; oid=${oid%%&*} ;;
  *) oid=${rest#commits/}; oid=${oid%%/*} ;;
esac
if [ -e "$dir/$oid.$kind" ]; then cat "$dir/$oid.$kind"; fi
exit 0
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
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "40");
            std::env::set_var("MAKIBA_PRWATCH_BUDGET_MS", "600");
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
    gh: PathBuf,
    repo: String,
}

impl Org {
    fn new(name: &str) -> Org {
        let home = init();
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
        let gh = home.join(format!("o_{name}"));
        std::fs::create_dir_all(&gh).unwrap();
        Org {
            _tmp: tmp,
            dir,
            door,
            key,
            gh,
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

    /// The answer of one call of the stand-in for `head`, as the text `gh --jq` would print.
    fn raw(&self, head: &str, call: &str, text: &str) {
        let file = self.gh.join(format!("{head}.{call}"));
        let tmp = self.gh.join("answer.tmp");
        std::fs::write(&tmp, text).unwrap();
        std::fs::rename(tmp, file).unwrap();
    }

    fn answer(&self, head: &str, call: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        self.raw(head, call, &text);
    }

    fn db(&self) -> Connection {
        Connection::open(self.dir.join("state.db")).unwrap()
    }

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

    fn status_of(&self, head: &str) -> String {
        self.db()
            .query_row(
                "SELECT status FROM pr_watches WHERE head_oid = ?1 ORDER BY id DESC LIMIT 1",
                [head],
                |r| r.get(0),
            )
            .unwrap_or_default()
    }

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

/// Waits for `ok`; the 20 s cap is only a hang watchdog.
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

/// An Actions check run.
fn actions(name: &str, status: &str, conclusion: Value) -> Value {
    json!({"name": name, "status": status, "conclusion": conclusion, "app": "github-actions"})
}

/// Watches head A of a pull request whose check runs are `runs` and whose workflow run has
/// finished, and returns the one `ci_completed` it records.
fn concluded(org: &Org, runs: &[Value]) -> Value {
    org.answer(A, "check-runs", runs);
    org.raw(A, "runs", "completed\n");
    let _d = org.start();
    org.pr("opened", 1, A);
    wait("the watch to conclude", || {
        !org.events("ci_completed").is_empty()
    });
    assert_eq!(org.status_of(A), "completed");
    let done = org.events("ci_completed");
    assert_eq!(done.len(), 1, "{done:?}");
    assert_eq!(org.events("ci_watch_failed").len(), 0);
    done[0].clone()
}

#[test]
fn a_failed_head_concludes_although_a_check_run_reads_in_progress_with_a_conclusion() {
    let org = Org::new("stale_failed");
    let done = concluded(
        &org,
        &[
            actions("scope", "in_progress", json!("success")),
            actions("tests", "completed", json!("failure")),
            actions("lint", "completed", json!("success")),
        ],
    );
    assert_eq!(done["head_oid"], json!(A));
    assert_eq!(done["status"], json!("failed"));
    assert_eq!(done["fail_count"], json!(1));
    assert_eq!(done["pending_count"], json!(0));
    assert_eq!(done["total_checks"], json!(3));
}

#[test]
fn a_green_head_concludes_passed_although_a_check_run_reads_in_progress_with_success() {
    let org = Org::new("stale_green");
    let done = concluded(
        &org,
        &[
            actions("scope", "in_progress", json!("success")),
            actions("tests", "completed", json!("success")),
            actions("lint", "completed", json!("success")),
        ],
    );
    assert_eq!(done["status"], json!("passed"));
    assert_eq!(done["pending_count"], json!(0));
    assert_eq!(done["total_checks"], json!(3));
}

#[test]
fn the_bucket_takes_an_actions_conclusion_over_a_stale_status() {
    let b = |v: Value| bucket(&v);
    assert_eq!(b(actions("s", "in_progress", json!("success"))), "pass");
    assert_eq!(b(actions("s", "in_progress", json!("failure"))), "fail");
    assert_eq!(b(actions("s", "queued", json!("skipped"))), "skipping");
    assert_eq!(b(actions("s", "completed", json!("success"))), "pass");
    // No conclusion, or one not known: still running.
    assert_eq!(b(actions("s", "in_progress", Value::Null)), "pending");
    assert_eq!(
        b(json!({"name": "s", "status": "in_progress", "app": "github-actions"})),
        "pending"
    );
    assert_eq!(b(actions("s", "in_progress", json!("weird"))), "pending");
    // Another producer may put an old check run back to work with its old conclusion on it.
    assert_eq!(
        b(json!({"name": "s", "status": "in_progress", "conclusion": "success", "app": "some-ci"})),
        "pending"
    );
    assert_eq!(
        b(json!({"name": "s", "status": "in_progress", "conclusion": "success"})),
        "pending"
    );
}
