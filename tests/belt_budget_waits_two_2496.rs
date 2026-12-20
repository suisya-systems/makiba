//! Issue 2496, diff review: two tasks of a range whose budget is spent both wait for the same
//! Issue, and that Issue is admitted for its design only, waiting for the second of them. Starting
//! it unblocks neither (it cannot land before the second task, which waits for it), so makibad does
//! not ask about it, whichever task it would name, and a yes recorded for it starts nothing.
//!
//! No daemon: the range's rows are written as `makibad` writes them, `belt::fill` runs in this
//! process, and the door is called in this process on the stand-in base. No `gh` call is made.

use makiba::base::stub::Stub;
use makiba::daemon::belt::fill;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, StateWriter};
use makiba::spec::Role;
use rusqlite::params;
use serde_json::{Value, json};
use std::sync::{Arc, Once, OnceLock};

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

fn init() {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        for d in ["repos", "workers", "docs", "knowledge"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", root.join("no-gh"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_KNOWLEDGE_DIR", root.join("knowledge"));
        }
    });
}

fn event(w: &StateWriter, kind: &str, task: Option<&str>, payload: Value) -> i64 {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: task,
        ..Default::default()
    })
    .unwrap()
}

/// A complete read of range `range` begun now: #1 and #2 ready, #3 admitted for its design only
/// and waiting for #2.
fn read(w: &StateWriter, range: i64, activation: i64, slug: &str) {
    let through: i64 = w
        .conn()
        .query_row("SELECT coalesce(max(id), 0) FROM events", [], |r| r.get(0))
        .unwrap();
    let read = event(
        w,
        "range_read",
        None,
        json!({"range_id": range, "complete": true, "through": through,
               "activation": activation, "repo": format!("o/{slug}")}),
    );
    w.conn()
        .execute("DELETE FROM range_candidates WHERE range_id = ?1", [range])
        .unwrap();
    for (pos, (issue, waits)) in [(1, None), (2, None), (3, Some("[2]"))]
        .into_iter()
        .enumerate()
    {
        w.conn()
            .execute(
                "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                                               admitted, waits_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'Body.', 1, ?6)",
                params![
                    range,
                    read,
                    pos as i64,
                    issue,
                    format!("Issue {issue}"),
                    waits
                ],
            )
            .unwrap();
    }
}

#[test]
fn an_issue_waiting_for_another_task_that_waits_for_it_is_not_asked_nor_started() {
    init();
    let slug = "p2496two";
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    let project = w
        .ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
        .unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    w.conn()
        .execute(
            "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                 proposed_by, status, approved_by, approved_at)
             VALUES (?1, '[1, 2, 3]', 2, 2, 'Brief head.', 'secretary', 'active', 'person',
                     strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            params![project],
        )
        .unwrap();
    let range = w.conn().last_insert_rowid();
    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    let activation = event(&w, "range_approved", None, json!({"range_id": range}));
    read(&w, range, activation, slug);
    let (a, b) = (format!("r{range}-1"), format!("r{range}-2"));
    let fill = || {
        w.transaction(|w| fill(w, "fake"))
            .unwrap_or_else(|e| panic!("fill: {e:?}"))
    };
    assert_eq!(fill(), vec![a.clone(), b.clone()]);
    for (task, pr) in [(&a, 41), (&b, 42)] {
        w.conn()
            .execute(
                "UPDATE runs SET status = 'in_use' WHERE task_id = ?1",
                [task],
            )
            .unwrap();
        event(
            &w,
            "pr_opened",
            Some(task),
            json!({"repo": format!("o/{slug}"), "pr": pr, "head_oid": "a".repeat(40)}),
        );
        door.handle(
            Some(&secretary),
            "merge",
            json!({"action": "hold", "task": task, "after_issue": 3,
                   "reason": "it lands after #3"}),
            None,
            true,
        )
        .unwrap_or_else(|e| panic!("hold {task}: {e:?}"));
    }
    fill();
    fill();
    let asked: i64 = w
        .conn()
        .query_row(
            "SELECT count(*) FROM pending
             WHERE json_extract(context_json, '$.key') LIKE 'budget_waits:%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        asked, 0,
        "#3 waits for {b}, which waits for #3: nothing to ask"
    );

    // A yes recorded for #3 naming the first task (as an entry asked before the second task's
    // wait was recorded would be) starts nothing either.
    w.conn()
        .execute(
            "INSERT INTO pending (kind, question, context_json, status)
             VALUES ('question', 'asked', ?1, 'escalated')",
            [
                json!({"by": "makibad", "stop_line": "budget", "range_id": range, "to": "person",
                    "key": format!("budget_waits:{range}:3"), "waits_task": a,
                    "waits_issue": 3})
                .to_string(),
            ],
        )
        .unwrap();
    let id = w.conn().last_insert_rowid();
    door.handle(
        Some(&person),
        "answer",
        json!({"id": id, "answer": "yes"}),
        None,
        true,
    )
    .unwrap_or_else(|e| panic!("answer: {e:?}"));
    read(&w, range, activation, slug);
    assert_eq!(fill(), Vec::<String>::new());
}
