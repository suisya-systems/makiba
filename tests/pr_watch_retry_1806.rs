//! Issue 1806: makibad watches a head again itself after its CI watch ended without a result,
//! after a delay and a bounded number of times, and tells the secretary only when the tries
//! are used up. A new head replaces the watch as before.
//!
//! The harness is that of `pr_watch.rs`: the daemon runs in this process on the stand-in base,
//! `gh` is a stand-in script answering from files.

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
echo "$kind" >> "$dir/calls"
if [ -e "$dir/fail" ]; then echo "boom" >&2; exit 1; fi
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
            std::env::set_var("MAKIBA_PRWATCH_RETRIES", "2");
            std::env::set_var("MAKIBA_PRWATCH_RETRY_DELAY_MS", "400");
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// One organization's folder with `state.db`, a run `t1` and the secretary's key.
struct Org {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    door: Door,
    key: String,
    /// What the stand-in answers for this repository.
    gh: PathBuf,
    repo: String,
}

impl Org {
    /// `repo` is `o/<name>`; the stand-in's folder for it is made empty.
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

    /// The answer of one call of the stand-in for `head`: the lines `gh --jq` would print.
    fn answer(&self, head: &str, call: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        self.raw(head, call, &text);
    }

    /// The same, as the text itself (`--jq` prints a string without quotes).
    fn raw(&self, head: &str, call: &str, text: &str) {
        let file = self.gh.join(format!("{head}.{call}"));
        let tmp = self.gh.join("answer.tmp");
        std::fs::write(&tmp, text).unwrap();
        std::fs::rename(tmp, file).unwrap();
    }

    fn db(&self) -> Connection {
        Connection::open(self.dir.join("state.db")).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.db().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// `(head, status, conclusion)` of every watch, oldest first.
    fn rows(&self) -> Vec<(String, String, Option<String>)> {
        let db = self.db();
        let mut stmt = db
            .prepare("SELECT head_oid, status, conclusion FROM pr_watches ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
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

    /// Start `makibad` and wait until it is subscribed: it migrates the database as it opens it,
    /// which the door (opened after that in a real `makibad`) must not race.
    fn start(&self) -> Daemon {
        let before = self.events("dispatcher_started").len();
        let d = Daemon::start(&self.dir);
        wait("makibad to start", || {
            self.events("dispatcher_started").len() > before
        });
        d
    }

    fn status_of(&self, head: &str) -> String {
        self.rows()
            .into_iter()
            .find(|r| r.0 == head)
            .map(|r| r.1)
            .unwrap_or_default()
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

fn run(name: &str, status: &str, conclusion: Value) -> Value {
    json!({"name": name, "status": status, "conclusion": conclusion})
}

fn notices(org: &Org) -> i64 {
    org.count(
        "SELECT COUNT(*) FROM messages m JOIN event_deliveries d ON d.source_event_id = m.event_id
         WHERE m.kind = 'notice' AND m.recipient = 'secretary' AND m.sender = 'makibad'
           AND m.body LIKE 'The CI watch of %'",
    )
}

#[test]
fn a_watch_that_ended_without_a_result_is_watched_again_and_the_secretary_hears_when_the_tries_are_used_up()
 {
    let org = Org::new("again");
    std::fs::write(org.gh.join("fail"), "").unwrap();
    let _d = org.start();
    org.pr("opened", 9, A);
    wait("the first end", || org.events("ci_watch_failed").len() == 1);
    // The first end is not told: makibad has tries left.
    assert_eq!(notices(&org), 0);
    wait("the tries to be used up", || {
        org.events("ci_watch_failed").len() == 3
    });
    // Two watches again, no more: the bound holds.
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(org.events("ci_watch_failed").len(), 3);
    let retried = org.events("ci_watch_retried");
    assert_eq!(retried.len(), 2, "{retried:?}");
    assert!(retried.iter().all(|r| r["head_oid"] == json!(A)));
    assert_eq!(org.status_of(A), "failed");
    assert_eq!(notices(&org), 1);
    // Told once, only at the last end.
    assert_eq!(org.events("ci_completed").len(), 0);
}

#[test]
fn a_watch_again_that_reads_the_checks_ends_with_the_result_and_no_notice_of_the_failure() {
    let org = Org::new("recovers");
    std::fs::write(org.gh.join("fail"), "").unwrap();
    let _d = org.start();
    org.pr("opened", 4, A);
    wait("the first end", || org.events("ci_watch_failed").len() == 1);
    org.answer(
        A,
        "check-runs",
        &[run("build", "completed", json!("success"))],
    );
    org.raw(A, "runs", "completed\n");
    std::fs::remove_file(org.gh.join("fail")).unwrap();
    wait("the result", || org.status_of(A) == "completed");
    assert_eq!(org.events("ci_completed")[0]["status"], json!("passed"));
    assert_eq!(org.events("ci_watch_retried").len(), 1);
    assert_eq!(notices(&org), 0);
}

#[test]
fn a_new_head_replaces_the_watch_and_the_old_head_is_not_watched_again() {
    let org = Org::new("replaced");
    std::fs::write(org.gh.join("fail"), "").unwrap();
    let _d = org.start();
    org.pr("opened", 6, A);
    wait("the end of A", || org.status_of(A) == "failed");
    org.pr("pushed", 6, B);
    // The push is told apart by its place in the ledger, not by the pace of this test: on a slow
    // runner A's own first retry (its delay is 400 ms) may run before B is pushed, and that is
    // right. What must not happen is a watch of A again after the push.
    let pushed = org.count("SELECT MAX(id) FROM events WHERE kind = 'fix_pushed'");
    wait("B's tries", || {
        org.events("ci_watch_failed")
            .iter()
            .filter(|e| e["head_oid"] == json!(B))
            .count()
            >= 3
    });
    std::thread::sleep(Duration::from_millis(800));
    let after = org.count(&format!(
        "SELECT COUNT(*) FROM events WHERE kind = 'ci_watch_retried' AND id > {pushed}
           AND json_extract(payload_json, '$.head_oid') = '{A}'"
    ));
    // A's row stays as it ended: nothing watched it again after the push.
    assert_eq!(after, 0, "{:?}", org.events("ci_watch_retried"));
    let retried = org.events("ci_watch_retried");
    let of_b = retried.iter().filter(|r| r["head_oid"] == json!(B)).count();
    assert_eq!(of_b, 2, "{retried:?}");
    // The bound holds for A too.
    assert!(retried.len() <= 4, "{retried:?}");
}
