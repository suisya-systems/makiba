//! Issue 1892: a `no_checks:` end held for a watch again (the repository was not yet known to
//! have no CI) is still watched again when a fetch of its project then finds no CI file, and the
//! secretary hears at that next end, with the landing to ask for. Holding it and then skipping
//! its watch again would leave the secretary never told.
//!
//! The harness is that of `pr_watch_no_ci_1892.rs`.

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
# gh api --paginate <endpoint> --jq <expr>: no check runs, no statuses, no workflow runs.
case "$3" in
  repos/*/commits/*/check-runs*|repos/*/commits/*/status*|repos/*/actions/runs*) exit 0 ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The environment is set once, before any daemon of this process starts.
fn init() {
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
            // Long enough for the fetch to be recorded between the end and the watch again.
            std::env::set_var("MAKIBA_PRWATCH_RETRY_DELAY_MS", "1000");
        }
    });
}

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// One organization's folder with `state.db`, a run `t1` and the secretary's key.
struct Org {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    door: Door,
    key: String,
    repo: String,
}

impl Org {
    /// `repo` is `o/<name>`.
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

    /// The fetch of the project of this repository, done, as `project` records it.
    fn fetched(&self, no_ci: bool) {
        let result = json!({"ok": true, "result": {"slug": "p", "repo": self.repo,
            "action": "clone", "default_branch": "main", "head": B, "no_ci": no_ci,
            "publish_only": false}});
        self.db()
            .execute(
                "INSERT INTO commands (actor, verb, args_json, status, result_json, finished_at)
                 VALUES ('secretary', 'project', ?1, 'done', ?2, strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                rusqlite::params![
                    json!({"slug": "p", "repo": self.repo}).to_string(),
                    result.to_string()
                ],
            )
            .unwrap();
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

/// The bodies of makibad's notices to the secretary about a CI watch, oldest first.
fn notices(org: &Org) -> Vec<String> {
    let db = org.db();
    let mut stmt = db
        .prepare(
            "SELECT m.body FROM messages m JOIN event_deliveries d ON d.source_event_id = m.event_id
             WHERE m.kind = 'notice' AND m.recipient = 'secretary' AND m.sender = 'makibad'
               AND m.body LIKE 'The CI watch of %' ORDER BY m.id",
        )
        .unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn a_held_no_checks_end_is_watched_again_and_told_once_a_fetch_finds_no_ci() {
    let org = Org::new("late");
    let _d = org.start();
    org.pr("opened", 3, A);
    wait("the first end", || org.events("ci_watch_failed").len() == 1);
    // Held: not yet known to have no CI.
    assert!(notices(&org).is_empty());
    org.fetched(true);
    wait("the notice", || notices(&org).len() == 1);
    assert_eq!(org.events("ci_watch_retried").len(), 1);
    assert_eq!(org.events("ci_watch_failed").len(), 2);
    let told = notices(&org);
    assert!(
        told[0].contains("mcp__makiba__merge `request` at this head"),
        "{}",
        told[0]
    );
    // Told once: the told end is not watched again.
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(org.events("ci_watch_retried").len(), 1);
    assert_eq!(notices(&org).len(), 1);
}
