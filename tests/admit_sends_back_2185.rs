//! Issue 2185, diff review round 1: the person's yes to an admit sends the work back to the
//! worker. A run that waits in review (its worker reported, for example blocked on the refused
//! files) is in use again once it is told to report done again, as for any message sent back to
//! a worker; with no range and with one, whose answer goes to the secretary.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::json;
use std::sync::Arc;

/// A run of `task` in review, with a push of it refused for one file, and the secretary's and the
/// person's keys; in a range when `range` is set.
fn org(range: bool) -> (tempfile::TempDir, StateWriter, Door, String, String) {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    let project = w.ensure_project("p", None, None).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t1",
        project_slug: "p",
        status: Some("review"),
        ..Default::default()
    })
    .unwrap();
    if range {
        w.conn()
            .execute(
                "INSERT INTO ranges (id, project_id, issues_json, at_once, budget_tasks,
                                     brief_head, proposed_by, status, approved_by, approved_at)
                 VALUES (1, ?1, '[5]', 1, 1, 'Brief head.', 'secretary', 'active', 'person',
                         '2026-12-07T00:00:00.000Z')",
                [project],
            )
            .unwrap();
        w.conn()
            .execute("UPDATE runs SET range_id = 1 WHERE task_id = 't1'", [])
            .unwrap();
    }
    w.append_event(&NewEvent {
        kind: "push_content_refused",
        actor: Some("makibad"),
        payload: Some(&json!({
            "task_id": "t1", "command_id": 1, "head": "h".repeat(40), "base": "b".repeat(40),
            "files": [{"path": "out/case.stl", "blob": "a".repeat(40), "size": 3,
                       "commit": "c".repeat(40)}],
        })),
        run_task_id: Some("t1"),
        ..Default::default()
    })
    .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    (tmp, w, door, secretary, person)
}

#[test]
fn the_persons_yes_puts_a_run_in_review_back_in_use() {
    for range in [false, true] {
        let (_tmp, w, door, secretary, person) = org(range);
        let r = door.handle(
            Some(&secretary),
            "admit",
            json!({"task": "t1", "reason": "released models"}),
            None,
            true,
        );
        let id = r.unwrap()["pending_id"].as_i64().unwrap();
        let r = door.handle(
            Some(&person),
            "answer",
            json!({"id": id, "answer": "yes"}),
            None,
            false,
        );
        assert!(r.is_ok(), "range {range}: {r:?}");
        let status: String = w
            .conn()
            .query_row("SELECT status FROM runs WHERE task_id = 't1'", [], |q| {
                q.get(0)
            })
            .unwrap();
        assert_eq!(status, "in_use", "range {range}");
        let admitted: i64 = w
            .conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'files_admitted'",
                [],
                |q| q.get(0),
            )
            .unwrap();
        assert_eq!(admitted, 1, "range {range}");
    }
}
