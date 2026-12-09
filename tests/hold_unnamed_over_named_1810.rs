//! Issue 1810, diff review round 1: an ordinary hold that names nothing, asked while a named hold
//! stands, is not lifted when the named change lands; a hold that names a change is not put over
//! one that names nothing, nor one that names the same number in another repository; an Issue is
//! matched through the project whose repository it is in.
//!
//! The harness is `tests/hold_until_landed_1810.rs`'s: the door and the PR watch in this process,
//! with a stand-in `gh`.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::prwatch::{self, PrWatch};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

const WATCHDOG: Duration = Duration::from_secs(60);
const HEAD: &str = "1111111111111111111111111111111111111111";
const SLUG: &str = "p1810";
const LANDS: i64 = 2;

/// The PR watch's read of a merged pull request, and CI reads of one check still running.
const STAND_IN: &str = r#"#!/bin/sh
case "$*" in
  *timelineItems*)
    echo '{"data":{"repository":{"pullRequest":{"state":"MERGED","mergedAt":"2026-12-10T00:00:00Z","mergedBy":{"login":"owner"},"headRefOid":"1111111111111111111111111111111111111111","mergeCommit":{"oid":"2222222222222222222222222222222222222222"},"title":"T"}}}}' ;;
  "pr view"*)
    echo '{"state":"MERGED","mergedAt":"2026-12-10T00:00:00Z","mergedBy":{"login":"owner"},"headRefOid":"1111111111111111111111111111111111111111","mergeCommit":{"oid":"2222222222222222222222222222222222222222"},"title":"T"}' ;;
  *check-runs*) echo '{"name":"ci","status":"in_progress","conclusion":null}' ;;
  */status*) ;;
  *actions/runs*) echo in_progress ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The stand-in `gh` and the environment, once.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(&script, STAND_IN);
        for d in ["repos", "workers", "knowledge"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // SAFETY: set once, before any test of this file reads the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_KNOWLEDGE_DIR", root.join("knowledge"));
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "20");
            std::env::set_var("MAKIBA_LAUNCH_AGENT", "fake");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

struct Org {
    _tmp: tempfile::TempDir,
    w: StateWriter,
    door: Door,
    watch: PrWatch,
    secretary: String,
}

impl Org {
    /// Project `p1810` with runs `lands` (pull request 2, which builds Issue 7), and `a`, `c`,
    /// `d`, `e` and `x`, none with a pull request yet.
    fn new() -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(SLUG, None, Some(&format!("https://github.com/o/{SLUG}")))
            .unwrap();
        for task in ["lands", "a", "c", "d", "e", "x"] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: SLUG,
                title: Some(task),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        }
        w.conn()
            .execute(
                "UPDATE runs SET issue_refs = ?1 WHERE task_id = 'lands'",
                [json!([format!("{SLUG}#7")]).to_string()],
            )
            .unwrap();
        prwatch::register(&w, "pr_opened", "lands", &format!("o/{SLUG}"), LANDS, HEAD).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        Org {
            _tmp: tmp,
            w,
            door,
            watch: PrWatch::from_env(),
            secretary,
        }
    }

    fn merge(&self, args: Value) -> Response {
        self.door
            .handle(Some(&self.secretary), "merge", args, None, true)
    }

    fn hold(&self, task: &str, more: Value) -> Response {
        let mut args = json!({"action": "hold", "task": task, "reason": "B lands first"});
        for (k, v) in more.as_object().into_iter().flatten() {
            args[k] = v.clone();
        }
        self.merge(args)
    }

    fn lift(&self, task: &str) -> Response {
        self.merge(json!({"action": "lift", "task": task}))
    }

    /// Run the PR watch until the landing of pull request 2 is recorded.
    fn land(&mut self) {
        let until = Instant::now() + WATCHDOG;
        while self.count("SELECT count(*) FROM events WHERE kind = 'pr_merged'") == 0 {
            self.watch.pass(&self.w).unwrap();
            assert!(Instant::now() < until, "no landing recorded");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn count(&self, sql: &str) -> i64 {
        self.w.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// The `merge_hold_lifted` events of `task`'s run that makibad wrote.
    fn lifted_by_makibad(&self, task: &str) -> i64 {
        self.w
            .conn()
            .query_row(
                "SELECT count(*) FROM events e JOIN runs r ON r.id = e.run_id
                 WHERE r.task_id = ?1 AND e.kind = 'merge_hold_lifted' AND e.actor = 'makibad'",
                [task],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The notices to the secretary about `task`'s run that tell a lifted hold.
    fn lift_notices(&self, task: &str) -> Vec<String> {
        let mut q = self
            .w
            .conn()
            .prepare(
                "SELECT m.body FROM messages m JOIN runs r ON r.id = m.run_id
                 WHERE r.task_id = ?1 AND m.recipient = 'secretary' AND m.kind = 'notice'
                   AND instr(m.body, 'lifted the hold') > 0",
            )
            .unwrap();
        q.query_map(params![task], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

fn kind(r: &Response) -> Option<ErrorKind> {
    r.as_ref().err().map(|e| e.kind)
}

#[test]
fn an_unnamed_hold_over_a_named_one_stays_at_the_landing() {
    let mut org = Org::new();
    let named = org.hold("a", json!({"after_pr": LANDS})).unwrap();
    let unnamed = org
        .hold("a", json!({"reason": "the person wants to look first"}))
        .unwrap();
    assert_ne!(
        named["hold"], unnamed["hold"],
        "a hold of its own: {unnamed}"
    );
    assert!(unnamed.get("until").is_none(), "{unnamed}");

    org.land();

    assert_eq!(org.lifted_by_makibad("a"), 0);
    assert!(org.lift_notices("a").is_empty());
    let r = org.lift("a").unwrap();
    assert_eq!(
        r["status"], "lifted",
        "the unnamed hold stood until this lift: {r}"
    );
}

#[test]
fn a_named_hold_over_an_unnamed_one_is_refused() {
    let org = Org::new();
    org.hold("c", json!({})).unwrap();
    let r = org.hold("c", json!({"after_pr": LANDS}));
    assert_eq!(kind(&r), Some(ErrorKind::Conflict), "{r:?}");
}

/// Diff review round 2: the same number in another repository is another wait.
#[test]
fn a_named_hold_in_another_repository_is_not_the_standing_one() {
    let org = Org::new();
    let first = org.hold("a", json!({"after_pr": LANDS})).unwrap();
    assert_eq!(first["until"]["repo"], format!("o/{SLUG}"), "{first}");
    // The task's pull request is now one of another repository.
    prwatch::register(&org.w, "pr_opened", "a", "o/other", 5, HEAD).unwrap();
    let r = org.hold("a", json!({"after_pr": LANDS}));
    assert_eq!(kind(&r), Some(ErrorKind::Conflict), "{r:?}");
}

/// Diff review round 4: an Issue of another project's repository is matched through that
/// project's runs, as an order's is.
#[test]
fn an_issue_of_another_projects_repository_is_matched_through_that_project() {
    let org = Org::new();
    org.w
        .ensure_project("q", None, Some("https://github.com/o/q"))
        .unwrap();
    prwatch::register(&org.w, "pr_opened", "c", "o/q", 5, HEAD).unwrap();
    let held = org.hold("c", json!({"after_issue": 7})).unwrap();
    assert_eq!(held["until"]["repo"], "o/q", "{held}");
    assert_eq!(held["until"]["project"], "q", "{held}");
    // The task's own project, for its own repository.
    let own = org.hold("e", json!({"after_issue": 7})).unwrap();
    assert_eq!(own["until"]["project"], SLUG, "{own}");
}
