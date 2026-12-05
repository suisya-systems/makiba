//! Issue 1021: a design-only wait's freshness gate (Issue 542) reads only a range that is still
//! read, resolved through the replacement chain. When the waiting run's range is replaced, the
//! ended range's last read is no longer the read the gate goes by: until the range that replaced
//! it reads the waiting Issue whole after the landing, the wait does not settle.
//!
//! The state is written straight into a fresh state.db and `ahead::settle` is called in a
//! transaction, as makibad's belt pass does.

use makiba::daemon::ahead::settle;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};

fn ev(w: &StateWriter, kind: &str, task: Option<&str>, payload: Value) -> i64 {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: task,
        ..Default::default()
    })
    .unwrap()
}

fn n(w: &StateWriter, sql: &str) -> i64 {
    w.conn().query_row(sql, [], |r| r.get(0)).unwrap()
}

/// Project `p`, range 1 active with design ahead: `r1-1` builds #1, `r1-2` is dispatched for
/// its design only, waiting for #1.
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
        Some("r1-1"),
        json!({"range_id": 1, "issue": 1, "task_id": "r1-1", "design_only": false}),
    );
    // `r1-1`'s current pull request, and `r1-2`'s launch.
    w.conn()
        .execute_batch(
            "INSERT INTO pr_watches (repo, pr, head_oid, run_id)
             VALUES ('o/p', 11, 'aaaa', (SELECT id FROM runs WHERE task_id = 'r1-1'));
             INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage,
                                     conversation_id)
             VALUES ((SELECT id FROM runs WHERE task_id = 'r1-2'), 's2', 'fake', 'b', '/w',
                     'verified', 'c2');",
        )
        .unwrap();
    ev(
        &w,
        "belt_dispatched",
        Some("r1-2"),
        json!({"range_id": 1, "issue": 2, "task_id": "r1-2", "design_only": true,
               "waits_for": [1], "waits_tasks": ["r1-1"]}),
    );
    (dir, w)
}

/// A complete read of range `range` started at `through`, holding `waits`.
fn read(w: &StateWriter, range: i64, through: i64, waits: Value) {
    ev(
        w,
        "range_read",
        None,
        json!({"range_id": range, "complete": true, "through": through, "repo": "o/p",
               "design_waits": waits, "follow_up_of": {}}),
    );
}

/// `r1-1` closed `completed`, its pull request merged and the merge in the clone.
fn land_first(w: &StateWriter) {
    w.conn()
        .execute(
            "UPDATE runs SET status = 'completed' WHERE task_id = 'r1-1'",
            [],
        )
        .unwrap();
    ev(
        w,
        "pr_merged",
        Some("r1-1"),
        json!({"repo": "o/p", "pr": 11, "merge_commit": "m1", "task_id": "r1-1"}),
    );
    ev(
        w,
        "landed_in_clone",
        Some("r1-1"),
        json!({"task_id": "r1-1", "merge_commit": "m1", "base": "main", "base_head": "h9"}),
    );
}

fn settled(w: &StateWriter) -> i64 {
    w.transaction(settle).unwrap();
    n(
        w,
        "SELECT count(*) FROM events WHERE kind = 'ahead_settled'",
    )
}

#[test]
fn a_wait_whose_range_was_replaced_settles_only_on_the_replacing_ranges_read() {
    let (_d, w) = org();
    // Range 1's last read holds #2, read whole; it was started long after any landing to come,
    // so on its own it would let the wait settle.
    read(
        &w,
        1,
        1_000_000,
        json!({"2": {"depends_on": [1], "complete": true}}),
    );
    // Range 2 replaces range 1: proposed and read while range 1 was still active (its read does
    // not hold #2), then approved, which ends range 1 as `replaced`.
    w.conn()
        .execute(
            "INSERT INTO ranges (id, project_id, at_once, budget_tasks, brief_head, proposed_by,
                                 status, approved_by, approved_at, design_ahead, replaces)
             VALUES (2, (SELECT id FROM projects WHERE slug = 'p'), 2, 9, 'h', 'secretary',
                     'proposed', NULL, NULL, 1, 1)",
            [],
        )
        .unwrap();
    read(&w, 2, 0, json!({}));
    w.conn()
        .execute_batch(
            "UPDATE ranges SET status = 'active', approved_by = 'person',
                    approved_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = 2;
             UPDATE ranges SET status = 'ended', ended_reason = 'replaced',
                    ended_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = 1;",
        )
        .unwrap();
    ev(
        &w,
        "range_approved",
        None,
        json!({"range_id": 2, "replaced": [1]}),
    );
    land_first(&w);
    assert_eq!(
        settled(&w),
        0,
        "range 1 ended: its read is not the gate's; range 2 has not read #2 yet"
    );
    read(
        &w,
        2,
        1_000_000,
        json!({"2": {"depends_on": [1], "complete": false}}),
    );
    assert_eq!(
        settled(&w),
        0,
        "range 2's read did not read #2's chains whole"
    );
    read(
        &w,
        2,
        1_000_000,
        json!({"2": {"depends_on": [1], "complete": true}}),
    );
    assert_eq!(settled(&w), 1, "range 2 read #2 whole after the landing");
}
