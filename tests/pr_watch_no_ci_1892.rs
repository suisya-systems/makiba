//! Issue 1892: a CI watch that ends `no_checks:` in a repository known to have no CI (the
//! newest fetch of its project found no CI file, and no CI result was ever recorded for it) is
//! not watched again: the secretary hears at the first end, and the notice asks for the landing
//! instead of another watch. Any other `no_checks:` end is watched again as before (Issue 1806).
//!
//! The harness is that of `pr_watch_retry_1806.rs`: the daemon runs in this process on the
//! stand-in base, `gh` is a stand-in script answering from files; here it answers nothing, so the
//! head has no check runs and no statuses.

mod common;

use common::makibad;
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::daemon::{door::Door, door::issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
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

impl Org {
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

    /// A CI result once recorded for another pull request of this repository.
    fn had_ci(&self) {
        let w = StateWriter::open(&self.dir.join("state.db")).unwrap();
        w.append_event(&NewEvent {
            kind: "ci_completed",
            actor: Some("makibad"),
            payload: Some(&json!({"repo": self.repo, "pr": 1, "head_oid": B,
                                  "status": "passed", "fail_count": 0, "pending_count": 0,
                                  "total_checks": 1, "probe_attempts": 1})),
            ..Default::default()
        })
        .unwrap();
    }
}

#[test]
fn a_repository_known_to_have_no_ci_is_told_at_the_first_no_checks_end_with_the_landing_to_ask() {
    let org = Org::new("bare");
    org.fetched(true);
    let _d = org.start();
    org.pr("opened", 3, A);
    wait("the first end", || org.events("ci_watch_failed").len() == 1);
    wait("the notice", || notices(&org).len() == 1);
    // Longer than the retry delay and a whole watch again: nothing watches it again.
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(org.events("ci_watch_retried").len(), 0);
    let failed = org.events("ci_watch_failed");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(
        failed[0]["reason"]
            .as_str()
            .unwrap()
            .starts_with("no_checks:")
    );
    assert_eq!(org.status_of(A), "failed");
    let told = notices(&org);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("mcp__makiba__merge `request` at this head"),
        "{}",
        told[0]
    );
    assert!(!told[0].contains("makiba pr pushed"), "{}", told[0]);
}

#[test]
fn a_no_checks_end_of_a_repository_not_known_to_be_without_ci_is_watched_again_as_before() {
    // Its project's fetch found a CI file.
    let org = Org::new("hasci");
    org.fetched(false);
    let _d = org.start();
    org.pr("opened", 5, A);
    wait("the first end", || org.events("ci_watch_failed").len() == 1);
    assert!(notices(&org).is_empty());
    wait("a watch again", || {
        !org.events("ci_watch_retried").is_empty()
    });
    wait("the tries to be used up", || {
        org.events("ci_watch_failed").len() == 3
    });
    wait("the notice", || notices(&org).len() == 1);
    assert!(notices(&org)[0].contains("makiba pr pushed"));
}

#[test]
fn a_no_checks_end_is_watched_again_where_a_ci_result_was_ever_recorded_for_the_repository() {
    let org = Org::new("hadci");
    org.fetched(true);
    org.had_ci();
    let _d = org.start();
    org.pr("opened", 7, A);
    wait("the first end", || org.events("ci_watch_failed").len() == 1);
    assert!(notices(&org).is_empty());
    wait("a watch again", || {
        !org.events("ci_watch_retried").is_empty()
    });
}

#[test]
fn a_no_checks_end_with_no_fetch_of_the_project_recorded_is_watched_again() {
    let org = Org::new("unfetched");
    let _d = org.start();
    org.pr("opened", 2, A);
    wait("the first end", || org.events("ci_watch_failed").len() == 1);
    assert!(notices(&org).is_empty());
    wait("a watch again", || {
        !org.events("ci_watch_retried").is_empty()
    });
}
