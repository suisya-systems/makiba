//! Issue 1023 (a follow-up of Issue 542): a design-only wait extended after a re-cut to an Issue
//! that no run names tells the secretary once, with what the run waits for
//! (docs/design/spec.md section 5.8).
//!
//! A range `1` of project `p` with design ahead: `r1-1` (#1) at work with a pull request, and
//! `r1-2` (#2) dispatched for its design only, waiting for #1, with its design reported. A range
//! read then holds #2's dependency lines rewritten to `Depends on #3`, with #3 a follow-up of #1.
//! `settle` (src/daemon/ahead.rs) extends the wait to #3 (`ahead_extended`).
//!
//! - `an_extension_to_an_issue_no_run_names_tells_the_secretary_once`: no run names #3. The pass
//!   that extends the wait writes one notice of makibad to the secretary, tied to `r1-2`, naming
//!   #3, the Issue it follows up (#1) and what `r1-2` waits for (#1 and #3); a later pass writes
//!   none.
//! - `an_extension_to_an_issue_a_run_names_tells_no_one`: a run at work names #3: the wait is
//!   extended and no one is told.
//!
//! The records are written through the library and `settle` is called in a transaction as the
//! belt's pass calls it: no daemon, no terminal, no wall clock.

use makiba::daemon::ahead;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};

fn ev(w: &StateWriter, kind: &str, task: Option<&str>, payload: Value) {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: task,
        ..Default::default()
    })
    .unwrap();
}

fn run(w: &StateWriter, task: &str, status: &str, refs: &[&str]) {
    w.upsert_run(&RunUpsert {
        task_id: task,
        project_slug: "p",
        title: Some("T"),
        status: Some(status),
        issue_refs: Some(refs),
        ..Default::default()
    })
    .unwrap();
}

/// The range, `r1-1` at work on #1 with its pull request, and `r1-2` design-only, waiting for #1,
/// its design reported and parked; then the read holding #2's rewritten line `Depends on #3`
/// (#3 `Follow-up of #1`).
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
    run(&w, "r1-1", "in_use", &["p#1"]);
    run(&w, "r1-2", "in_use", &["p#2"]);
    w.conn()
        .execute(
            "UPDATE runs SET range_id = 1 WHERE task_id IN ('r1-1', 'r1-2')",
            [],
        )
        .unwrap();
    ev(
        &w,
        "belt_dispatched",
        Some("r1-1"),
        json!({"range_id": 1, "issue": 1, "task_id": "r1-1", "design_only": false}),
    );
    w.conn()
        .execute(
            "INSERT INTO pr_watches (repo, pr, head_oid, run_id)
             VALUES ('o/p', 11, 'aaaa', (SELECT id FROM runs WHERE task_id = 'r1-1'))",
            [],
        )
        .unwrap();
    ev(
        &w,
        "belt_dispatched",
        Some("r1-2"),
        json!({"range_id": 1, "issue": 2, "task_id": "r1-2", "design_only": true,
               "waits_for": [1], "waits_tasks": ["r1-1"]}),
    );
    let ahead::Report::Design(_, wait) = ahead::report(w.conn(), "r1-2", "blocked").unwrap() else {
        panic!("r1-2's blocked report is not its design");
    };
    ahead::design_reported(&w, "r1-2", &wait).unwrap();
    w.conn()
        .execute(
            "UPDATE runs SET status = 'parked' WHERE task_id = 'r1-2'",
            [],
        )
        .unwrap();
    (dir, w)
}

/// The range read holding #2's rewritten dependency line.
fn read_recut(w: &StateWriter) {
    ev(
        w,
        "range_read",
        None,
        json!({"range_id": 1, "complete": true, "through": 1_000_000, "repo": "o/p",
               "design_waits": {"2": {"depends_on": [3], "complete": true}},
               "follow_up_of": {"3": [1]}}),
    );
}

fn pass(w: &StateWriter) {
    w.transaction(ahead::settle).unwrap();
}

fn extended_to_3(w: &StateWriter) -> i64 {
    w.conn()
        .query_row(
            "SELECT count(*) FROM events WHERE kind = 'ahead_extended'
               AND json_extract(payload_json, '$.task_id') = 'r1-2'
               AND json_extract(payload_json, '$.issue') = 3
               AND json_extract(payload_json, '$.of') = 1",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

/// The bodies of the messages to the secretary, with sender, kind and the task they are tied to.
fn to_secretary(w: &StateWriter) -> Vec<(String, String, Option<String>, String)> {
    let mut q = w
        .conn()
        .prepare(
            "SELECT m.sender, m.kind, r.task_id, m.body FROM messages m
             LEFT JOIN runs r ON r.id = m.run_id
             WHERE m.recipient = 'secretary' ORDER BY m.id",
        )
        .unwrap();
    q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn an_extension_to_an_issue_no_run_names_tells_the_secretary_once() {
    let (_d, w) = org();
    read_recut(&w);
    pass(&w);
    assert_eq!(extended_to_3(&w), 1, "the wait is extended to #3");
    let told = to_secretary(&w);
    assert_eq!(told.len(), 1, "one notice to the secretary: {told:?}");
    let (sender, kind, task, body) = &told[0];
    assert_eq!(sender, "makibad");
    assert_eq!(kind, "notice");
    assert_eq!(task.as_deref(), Some("r1-2"), "tied to the waiting task");
    for part in [
        "r1-2",
        "#3",
        "follow-up of #1",
        "no run names #3",
        "#1, #3 to land",
    ] {
        assert!(body.contains(part), "the notice names {part:?}: {body}");
    }
    pass(&w);
    pass(&w);
    assert_eq!(extended_to_3(&w), 1);
    let again = to_secretary(&w);
    assert_eq!(again.len(), 1, "told once, not each pass: {again:?}");
}

#[test]
fn an_extension_to_an_issue_a_run_names_tells_no_one() {
    let (_d, w) = org();
    run(&w, "r1-3", "in_use", &["p#3"]);
    read_recut(&w);
    pass(&w);
    assert_eq!(extended_to_3(&w), 1, "the wait is extended to #3");
    let told = to_secretary(&w);
    assert!(told.is_empty(), "a run names #3: {told:?}");
}
