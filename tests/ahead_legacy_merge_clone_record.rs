//! Issue 1022: the clone record of a landing is the one `landing()` chose.
//!
//! A design-only wait settles on a landing only after a range read started after the clone record
//! of that landing (`landed_in_clone`, Issue 542): the read's `through` must be at or after the
//! record's id. A merge recorded before Issue 284 names no merge commit (`pr_merged` without
//! `merge_commit`); its clone record is the newest of its repository and pull request, which a
//! record of the same commit written before Issue 345 (naming no pull request) is not. The id the
//! wait compares with the read must be the id of the record `landing()` chose, so a read older
//! than that record does not settle the wait, and a read after it does.
//!
//! No `makibad` runs here: the ledger is written with `StateWriter` and `ahead::settle` is called
//! as the belt calls it, in a transaction.

use makiba::daemon::ahead;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};

const REPO: &str = "o/p";

/// A range `1` of project `p`, its task `r1-1` (Issue 1) with the pull request `o/p#11`, and
/// `r1-2` (Issue 2) dispatched for its design only, waiting for #1, at work.
fn org() -> (tempfile::TempDir, StateWriter) {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    w.ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO ranges (id, project_id, at_once, budget_tasks, brief_head, proposed_by,
                                 status, approved_by, approved_at, design_ahead)
             VALUES (1, (SELECT id FROM projects WHERE slug = 'p'), 2, 9, 'h', 'secretary',
                     'active', 'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'), 1)",
            [],
        )
        .unwrap();
    for task in ["r1-1", "r1-2"] {
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute("UPDATE runs SET range_id = 1 WHERE task_id = ?1", [task])
            .unwrap();
    }
    ev(
        &w,
        "belt_dispatched",
        "r1-1",
        json!({"range_id": 1, "issue": 1, "task_id": "r1-1", "design_only": false}),
    );
    ev(
        &w,
        "pr_opened",
        "r1-1",
        json!({"repo": REPO, "pr": 11, "head_oid": "a".repeat(40), "task_id": "r1-1"}),
    );
    ev(
        &w,
        "belt_dispatched",
        "r1-2",
        json!({"range_id": 1, "issue": 2, "task_id": "r1-2", "design_only": true,
               "waits_for": [1], "waits_tasks": ["r1-1"]}),
    );
    (dir, w)
}

fn ev(w: &StateWriter, kind: &str, task: &str, payload: Value) -> i64 {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: Some(task),
        ..Default::default()
    })
    .unwrap()
}

/// A complete read of range 1 through the event `through`, holding #2's wait on #1 whole.
fn read(w: &StateWriter, through: i64) -> i64 {
    w.append_event(&NewEvent {
        kind: "range_read",
        actor: Some("makibad"),
        payload: Some(&json!({
            "range_id": 1, "complete": true, "through": through,
            "design_waits": {"2": {"depends_on": [1], "complete": true}},
            "follow_up_of": {}
        })),
        project_slug: Some("p"),
        ..Default::default()
    })
    .unwrap()
}

fn settled(w: &StateWriter) -> i64 {
    w.conn()
        .query_row(
            "SELECT count(*) FROM events e JOIN runs r ON r.id = e.run_id
             WHERE r.task_id = 'r1-2' AND e.kind = 'ahead_settled'",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

/// #1 lands by a merge recorded without a merge commit. The clone holds its commit since before
/// Issue 345: a record of that commit naming no pull request is older than the newest read, and
/// does not count for this merge. The clone check writes the record of this pull request after
/// the read, and `landing()` takes that one. The wait does not settle on the read before it, and
/// settles on the read after it.
#[test]
fn a_merge_recorded_without_a_commit_settles_only_after_a_read_after_its_clone_record() {
    let (_d, w) = org();
    let merge = "b".repeat(40);
    // The record of the commit written before Issue 345: no repository, no pull request.
    ev(
        &w,
        "landed_in_clone",
        "r1-1",
        json!({"merge_commit": merge, "base": "main", "base_head": merge, "task_id": "r1-1"}),
    );
    let merged = ev(
        &w,
        "pr_merged",
        "r1-1",
        json!({"repo": REPO, "pr": 11, "title": "T", "task_id": "r1-1"}),
    );
    w.conn()
        .execute(
            "UPDATE runs SET status = 'completed' WHERE task_id = 'r1-1'",
            [],
        )
        .unwrap();
    // A read started before the record of this pull request: it did not see the landing.
    read(&w, merged);
    let in_clone = ev(
        &w,
        "landed_in_clone",
        "r1-1",
        json!({"repo": REPO, "pr": 11, "merge_commit": merge, "base": "main",
               "base_head": merge, "task_id": "r1-1"}),
    );
    w.transaction(ahead::settle).unwrap();
    assert_eq!(
        settled(&w),
        0,
        "the wait settled on a read started before the clone record {in_clone} of the landing"
    );
    assert!(
        ahead::still_waits_for(w.conn(), "r1-2").unwrap().is_empty(),
        "#1 has landed: only the read is waited for"
    );
    // A read started after the record of this pull request settles it.
    read(&w, in_clone);
    w.transaction(ahead::settle).unwrap();
    assert_eq!(
        settled(&w),
        1,
        "a read after the clone record settles the wait"
    );
}
