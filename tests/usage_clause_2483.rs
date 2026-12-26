//! Declared test of Issue 2483 (slice D of Issue 2407): what each goal-ledger clause has cost so far
//! and the landed pull requests under it.
//!
//! - makibad records, when it dispatches a task, the goal clause its Issue names, or none
//!   (`delegate_sent`, `$.goal_clause`);
//! - the status read's `usage` carries which clause each task has and the landed pull requests;
//! - the screen model carries `usage.clauses`: per clause the four sums, the cost as the price table
//!   gives it and its landed pull requests; a task whose Issue names no clause sums under a row with
//!   `clause` null; a clause the ledger no longer has still shows under its id.
//!
//! The door runs in this process on the stand-in base, with a stand-in `gh` that answers
//! `issue view` from files.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::screen::{self, Words};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Once, OnceLock};

#[path = "screen_rows_1262.rs"]
mod rows;

const STAND_IN: &str = r#"#!/bin/sh
[ "$1 $2" = "issue view" ] || { echo "unexpected call: $1 $2" >&2; exit 2; }
num=$3; shift 3
repo=
while [ $# -gt 0 ]; do
  case "$1" in
    --repo) repo=$2; shift 2 ;;
    --json) shift 2 ;;
    *) echo "unexpected argument: $1" >&2; exit 2 ;;
  esac
done
r=${repo#github.com/}
f="$FAKE_GH_DIR/${r%%/*}_${r#*/}/issue-$num.json"
if [ -e "$f" ]; then cat "$f"; else echo "not found" >&2; exit 1; fi
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(
            &script,
            common::issue_authors::answers(STAND_IN, common::issue_authors::Known::PerRepository),
        );
        for d in ["answers", "repos", "workers", "docs"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    answers: PathBuf,
    door: Door,
    secretary: String,
    slug: String,
}

impl Org {
    fn new(slug: &str) -> Org {
        let home = init();
        let answers = home.join("answers").join(format!("o_{slug}"));
        std::fs::create_dir_all(&answers).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(tmp.path()).unwrap().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        Org {
            _tmp: tmp,
            db,
            answers,
            door,
            secretary,
            slug: slug.into(),
        }
    }

    fn issue(&self, n: i64, body: &str) {
        let v = json!({"title": "T", "body": body, "comments": []});
        std::fs::write(self.answers.join(format!("issue-{n}.json")), v.to_string()).unwrap();
    }

    fn dispatch(&self, task: &str, issue: Option<i64>) {
        let mut args = json!({"kind": "code", "task_id": task, "title": "fix",
                              "project": self.slug, "brief": "Brief."});
        if let Some(n) = issue {
            args["issue"] = json!(n);
        }
        self.door
            .handle(Some(&self.secretary), "dispatch", args.clone(), None, true)
            .unwrap_or_else(|e| panic!("dispatch {args} refused: {e:?}"));
    }

    fn clause(&self, task: &str) -> Value {
        let c = Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let text: String = c
            .query_row(
                "SELECT e.payload_json FROM events e JOIN runs r ON r.id = e.run_id
                 WHERE r.task_id = ?1 AND e.kind = 'delegate_sent'",
                [task],
                |r| r.get(0),
            )
            .unwrap();
        let p: Value = serde_json::from_str(&text).unwrap();
        p.get("goal_clause").cloned().unwrap_or(Value::Null)
    }
}

#[test]
fn a_dispatch_records_the_clause_its_issue_names_or_none() {
    let org = Org::new("p2483");
    org.issue(
        1,
        "## Why\nx\n\n## Goal clause\n\n- G13 What a landed change cost\n\n## Ask\ny",
    );
    org.issue(2, "## Why\nno clause here\n");
    org.dispatch("t1", Some(1));
    org.dispatch("t2", Some(2));
    org.dispatch("t3", Some(3)); // unreadable
    org.dispatch("t4", None);
    assert_eq!(org.clause("t1"), json!(13));
    for t in ["t2", "t3", "t4"] {
        assert!(org.clause(t).is_null(), "{t}");
    }
}

#[test]
fn the_status_read_ties_each_task_to_its_clause_and_lists_the_landed_pull_requests() {
    let org = Org::new("p2483b");
    org.issue(1, "## Goal clause\n- G13 x\n");
    org.dispatch("t1", Some(1));
    org.dispatch("t2", None);
    let w = StateWriter::open(&org.db).unwrap();
    for (id, task) in [("a", "t1"), ("b", "t2")] {
        w.conn()
            .execute(
                "INSERT INTO usage_calls (call_id, launch_id, task_id, role, model, input, output,
                                          cache_write, cache_read, at)
                 VALUES (?1, NULL, ?2, 'worker', 'm', 1, 1, 1, 1, '2026-12-20T12:00:00.000Z')",
                rusqlite::params![id, task],
            )
            .unwrap();
    }
    w.conn()
        .execute(
            "INSERT INTO events (kind, actor, run_id, payload_json)
             VALUES ('pr_merged', 'makibad', (SELECT id FROM runs WHERE task_id = 't1'),
                     '{\"repo\":\"o/p2483b\",\"pr\":7,\"task_id\":\"t1\"}')",
            [],
        )
        .unwrap();
    let u = makiba::status_local::read(&org.db).unwrap()["usage"].clone();
    assert_eq!(u["task_clauses"], json!({"t1": 13}), "{u}");
    assert_eq!(
        u["landed"],
        json!([{"task_id": "t1", "repo": "o/p2483b", "pr": 7}]),
        "{u}"
    );
}

fn row(task: &str, model: &str, input: i64) -> Value {
    let r = json!({"role": "worker", "model": model, "input": input, "output": 0,
                   "cache_write": 0, "cache_read": 0, "calls": 1, "unknown": []});
    json!({"task_id": task, "by_role": [r], "input": input, "output": 0, "cache_write": 0,
           "cache_read": 0, "calls": 1, "unknown": []})
}

fn clauses(lang: &str) -> Value {
    let mut status = rows::fixture();
    status["usage"] = json!({
        "prices": {"m-one": {"input": 3, "output": 15, "cache_write": 3.75, "cache_read": 0.3}},
        "tasks": [row("r1-10", "m-one", 1_000_000), row("r1-11", "m-one", 1_000_000),
                  row("r1-12", "m-one", 2_000_000), row("other", "m-one", 1_000_000),
                  row("r1-13", "m-two", 5)],
        "overhead": null, "days": [],
        "task_clauses": {"r1-10": 13, "r1-11": 13, "r1-12": 99, "r1-13": 13},
        "landed": [{"task_id": "r1-10", "repo": "o/loom", "pr": 5},
                   {"task_id": "other", "repo": "o/loom", "pr": 6}],
    });
    screen::model(&status, 1_795_514_400_000, &Words::new(lang))["usage"]["clauses"].clone()
}

fn by(list: &Value, clause: Value) -> &Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|c| c["clause"] == clause)
        .unwrap_or_else(|| panic!("no clause {clause} in {list}"))
}

#[test]
fn a_clause_sums_its_tasks_and_lists_their_landed_pull_requests() {
    let c = clauses("en");
    let g13 = by(&c, json!(13));
    assert_eq!(g13["input"], json!(2_000_005), "{g13}");
    // One task has a model with no price: the clause's cost is unknown, not a partial sum.
    assert!(g13["cost"].is_null(), "{g13}");
    assert_eq!(g13["cost_unknown"]["models"], json!(["m-two"]));
    assert_eq!(
        g13["prs"],
        json!([{"task_id": "r1-10", "repo": "o/loom", "pr": 5}])
    );
    assert!(g13["words"]["label"].as_str().unwrap().contains("G13"));
}

#[test]
fn a_clause_the_ledger_no_longer_has_still_shows_under_its_id() {
    let c = clauses("en");
    let g99 = by(&c, json!(99));
    assert_eq!(g99["input"], json!(2_000_000), "{g99}");
    assert!((g99["cost"].as_f64().unwrap() - 6.0).abs() < 1e-9, "{g99}");
    assert_eq!(g99["prs"], json!([]));
    assert!(g99["words"]["label"].as_str().unwrap().contains("G99"));
}

#[test]
fn a_task_whose_issue_names_no_clause_sums_under_no_clause_in_both_languages() {
    for lang in ["en", "ja"] {
        let c = clauses(lang);
        let none = by(&c, Value::Null);
        assert_eq!(none["input"], json!(1_000_000), "{none}");
        assert_eq!(
            none["prs"],
            json!([{"task_id": "other", "repo": "o/loom", "pr": 6}])
        );
        let label = none["words"]["label"].as_str().unwrap();
        assert!(!label.is_empty() && !label.contains('G'), "{lang}: {label}");
    }
    let en = by(&clauses("en"), Value::Null)["words"]["label"].clone();
    let ja = by(&clauses("ja"), Value::Null)["words"]["label"].clone();
    assert_eq!(en, json!("no clause"));
    assert_ne!(en, ja);
}
