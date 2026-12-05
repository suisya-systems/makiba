//! Issue 942: a range's `budget_tasks` stop withdrawn when its budget is no longer spent is asked
//! again when the budget is spent again (Issue 927, `withdraw_budget` in src/daemon/belt.rs).
//!
//! Spend: a range with `budget_tasks` 1 has its one place taken and two candidates left, so the
//! belt's fill asks the budget stop. Abandon: the run closes abandoned with no landing, so it no
//! longer counts, and the next fill withdraws the stop as makibad's own before the refill. Spend
//! again: that fill dispatches #5 into the freed place while #6 is left, so the stop is asked
//! again by a new entry, once.
//!
//! No daemon: the range's rows are written as `makibad` writes them and `belt::fill` runs in this
//! process. Nothing reads GitHub: `MAKIBA_GH` names a path where no program is, and the folders
//! a dispatch may write are this test's own.

use makiba::daemon::belt::fill;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::params;
use serde_json::{Value, json};

/// The `budget_tasks` entries of range `range`, oldest first: id, status, `withdrawn_by`.
fn budget_stops(w: &StateWriter, range: i64) -> Vec<(i64, String, Option<String>)> {
    let mut q = w
        .conn()
        .prepare(
            "SELECT id, status, json_extract(context_json, '$.withdrawn_by') FROM pending
             WHERE json_extract(context_json, '$.range_id') = ?1
               AND json_extract(context_json, '$.key') = ?2 ORDER BY id",
        )
        .unwrap();
    q.query_map(params![range, format!("budget_tasks:{range}")], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    })
    .unwrap()
    .collect::<rusqlite::Result<_>>()
    .unwrap()
}

fn escalated(w: &StateWriter) -> i64 {
    w.conn()
        .query_row(
            "SELECT count(*) FROM pending WHERE status = 'escalated'",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn a_budget_spent_again_after_an_abandoned_run_is_asked_again() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    for d in ["repos", "workers", "docs", "knowledge"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    // SAFETY: the one test of this file; it starts no thread of its own before these calls.
    unsafe {
        std::env::set_var("MAKIBA_GH", root.join("no-gh"));
        std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
        std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        std::env::set_var("MAKIBA_KNOWLEDGE_DIR", root.join("knowledge"));
        std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "4");
    }
    let w = StateWriter::open(&root.join("state.db")).unwrap();
    let project = w
        .ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                 proposed_by, status, approved_by, approved_at)
             VALUES (?1, '[5,6]', 1, 1, 'Brief head.', 'secretary', 'active', 'person',
                     strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            [project],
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
    let read = event(
        "range_read",
        json!({"range_id": range, "complete": true, "activation": approved}),
    );
    for (position, issue) in [(0, 5), (1, 6)] {
        w.conn()
            .execute(
                "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                                               admitted)
                 VALUES (?1, ?2, ?3, ?4, 't', '', 1)",
                params![range, read, position, issue],
            )
            .unwrap();
    }
    // The run that takes the range's one place.
    w.upsert_run(&RunUpsert {
        task_id: "r-taken",
        project_slug: "p",
        title: Some("T"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute(
            "UPDATE runs SET range_id = ?1 WHERE task_id = 'r-taken'",
            [range],
        )
        .unwrap();

    // Spend: the place is taken and the budget keeps #5 out; the stop is asked.
    let dispatched = w.transaction(|w| fill(w, "fake")).unwrap();
    assert!(dispatched.is_empty(), "{dispatched:?}");
    let first = budget_stops(&w, range);
    assert_eq!(first.len(), 1, "the spent budget is asked: {first:?}");
    assert_eq!(first[0].1, "escalated", "{first:?}");
    let first_id = first[0].0;

    // Abandon the run with no landing, then spend again: #5 takes the place back, #6 is left.
    w.conn()
        .execute(
            "UPDATE runs SET status = 'abandoned' WHERE task_id = 'r-taken'",
            [],
        )
        .unwrap();
    let dispatched = w.transaction(|w| fill(w, "fake")).unwrap();
    assert_eq!(dispatched, vec![format!("r{range}-5")]);
    let again = budget_stops(&w, range);
    assert_eq!(
        again.len(),
        2,
        "the budget spent again is asked again: {again:?}"
    );
    assert_eq!(
        again[0],
        (
            first_id,
            "withdrawn".to_string(),
            Some("makibad".to_string())
        ),
        "the first stop is withdrawn as makibad's own"
    );
    assert!(again[1].0 > first_id, "{again:?}");
    assert_eq!(
        (again[1].1.as_str(), again[1].2.as_deref()),
        ("escalated", None),
        "a new entry asks again: {again:?}"
    );
    assert_eq!(escalated(&w), 1);

    // Once per budget: a later fill asks nothing more.
    let dispatched = w.transaction(|w| fill(w, "fake")).unwrap();
    assert!(dispatched.is_empty(), "{dispatched:?}");
    assert_eq!(budget_stops(&w, range), again);
    assert_eq!(escalated(&w), 1);
}
