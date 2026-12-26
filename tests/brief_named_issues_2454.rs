//! Issue 2454: a worker whose Issue names other Issues gets their text with its brief.
//!
//! - A one-off dispatch of an Issue whose body names `#8` carries the title, body and comments of
//!   `#8`, read by makibad, after the Issue's own text; an Issue it names that cannot be read is
//!   said so, and the worker is told to ask the secretary. An Issue that asks to read the goal
//!   ledger carries the ledger's text.
//! - A range task's brief carries the text the range's read kept for its candidate.
//! - A brief that names no other Issue and asks for no ledger gets no such section.
//! - The worker's rules say where the text is, and that a text it lacks is asked of the secretary
//!   by a blocked report, never fetched.
//!
//! No daemon and no network: `gh` is a stand-in script (`MAKIBA_GH`) that answers `issue view`
//! from files.

mod common;

use makiba::agents::{Role as AgentRole, rules_path, write_rules};
use makiba::base::stub::Stub;
use makiba::daemon::belt::fill;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once, OnceLock};

const BRIEF: &str = "Secretary brief.";

const STAND_IN: &str = r#"#!/bin/sh
[ "$1 $2" = "issue view" ] || { echo "unexpected call: $1 $2" >&2; exit 2; }
f="$FAKE_GH_DIR/issue-$3.json"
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
            common::issue_authors::answers(STAND_IN, common::issue_authors::Known::Flat),
        );
        for d in ["answers", "repos", "workers", "docs", "knowledge", "share"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::create_dir_all(root.join("goals").join("o")).unwrap();
        let answer = |n: i64, v: Value| {
            std::fs::write(
                root.join("answers").join(format!("issue-{n}.json")),
                v.to_string(),
            )
            .unwrap();
        };
        answer(
            7,
            json!({"title": "Seven", "body": "Read #8 and #99 first, then fix.", "comments": []}),
        );
        answer(
            8,
            json!({"title": "Eight", "body": "Body of eight.",
                   "comments": [{"id": "C1", "author": {"login": "someone"},
                                 "createdAt": "2026-12-01T00:00:00Z",
                                 "body": "A comment on eight."}]}),
        );
        answer(
            9,
            json!({"title": "Nine", "body": "Read the goal ledger before the design.", "comments": []}),
        );
        answer(
            10,
            json!({"title": "Ten", "body": "Only itself: no other Issue.", "comments": []}),
        );
        std::fs::write(
            root.join("goals").join("o").join("p2454c.md"),
            "# Goals\n\n## G1 Ledger clause heading\n\n- unmet if: the ledger text marker\n",
        )
        .unwrap();
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_KNOWLEDGE_DIR", root.join("knowledge"));
            std::env::set_var("MAKIBA_GOALS_DIR", root.join("goals"));
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

fn brief(db: &Path, task: &str) -> String {
    Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap()
        .query_row(
            "SELECT l.brief FROM run_launch l JOIN runs r ON r.id = l.run_id
             WHERE r.task_id = ?1 ORDER BY l.id LIMIT 1",
            [task],
            |r| r.get(0),
        )
        .unwrap()
}

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    secretary: String,
}

impl Org {
    fn new(slug: &str) -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        Org {
            _tmp: tmp,
            db,
            door,
            secretary,
        }
    }

    fn dispatch(&self, task: &str, project: &str, issue: i64) -> String {
        let args = json!({"kind": "code", "task_id": task, "title": "fix",
                          "project": project, "brief": BRIEF, "issue": issue});
        self.door
            .handle(Some(&self.secretary), "dispatch", args.clone(), None, true)
            .unwrap_or_else(|e| panic!("dispatch {args} refused: {e:?}"));
        brief(&self.db, task)
    }
}

#[test]
fn a_one_off_brief_carries_the_text_of_the_issues_its_issue_names() {
    let org = Org::new("p2454a");
    let b = org.dispatch("t7", "p2454a", 7);
    for part in [
        "Issue #7: Seven",
        "Issue #8: Eight",
        "Body of eight.",
        "someone",
        "A comment on eight.",
    ] {
        assert!(b.contains(part), "{part:?} not in the brief: {b}");
    }
    // #99 cannot be read: the brief says so and sends the worker to the secretary.
    assert!(b.contains("#99"), "{b}");
    assert!(b.contains("ask the secretary"), "{b}");
    assert!(
        b.find("Issue #7: Seven").unwrap() < b.find("Issue #8: Eight").unwrap(),
        "the Issue's own text comes first: {b}"
    );
}

#[test]
fn a_brief_that_names_no_other_issue_gets_no_named_section() {
    let org = Org::new("p2454b");
    let b = org.dispatch("t10", "p2454b", 10);
    assert!(b.contains("Issue #10: Ten"), "{b}");
    assert!(!b.contains("ask the secretary"), "{b}");
    assert!(!b.contains("Goal ledger"), "{b}");
}

#[test]
fn an_issue_that_asks_for_the_goal_ledger_carries_its_text() {
    let org = Org::new("p2454c");
    let b = org.dispatch("t9", "p2454c", 9);
    assert!(b.contains("Goal ledger"), "{b}");
    assert!(b.contains("Ledger clause heading"), "{b}");
    assert!(b.contains("the ledger text marker"), "{b}");
}

#[test]
fn a_range_brief_carries_the_text_its_read_kept_for_the_candidate() {
    init();
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    let project = w
        .ensure_project("p2454d", None, Some("https://github.com/o/p2454d"))
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                 proposed_by, status, approved_by, approved_at)
             VALUES (?1, '[1]', 1, 1, 'Head.', 'secretary', 'active', 'person',
                     strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            params![project],
        )
        .unwrap();
    let range = w.conn().last_insert_rowid();
    let event = |kind: &str, payload: Value| {
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            ..Default::default()
        })
        .unwrap()
    };
    let approved = event("range_approved", json!({"range_id": range}));
    // The read of the range: its candidate names #5, whose text the read kept.
    let read = event(
        "range_read",
        json!({"range_id": range, "complete": true, "activation": approved,
               "named_text": {"1": "\n\nNamed Issue marker #5: Five\n"}}),
    );
    w.conn()
        .execute(
            "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                                           admitted)
             VALUES (?1, ?2, 0, 1, 'One', 'Read #5 first.', 1)",
            params![range, read],
        )
        .unwrap();
    let task = format!("r{range}-1");
    assert_eq!(
        w.transaction(|w| fill(w, "fake")).unwrap(),
        vec![task.clone()]
    );
    drop(w);
    let b = brief(&db, &task);
    assert!(b.contains("Named Issue marker #5: Five"), "{b}");
    assert!(b.contains("Issue #1: One"), "{b}");
}

#[test]
fn the_workers_rules_say_where_the_text_is_and_never_to_fetch_it() {
    init();
    write_rules(AgentRole::Worker).unwrap();
    let text = std::fs::read_to_string(rules_path(AgentRole::Worker)).unwrap();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for phrase in [
        "follow your Issue in your brief",
        "ask the secretary for it by a `blocked` report",
        "never fetch it from GitHub",
    ] {
        assert!(text.contains(phrase), "{phrase:?} not in the rules");
    }
}
