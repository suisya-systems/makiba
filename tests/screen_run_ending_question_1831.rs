//! Issue 1831: a "no" of the person tells a run's ending only when it answered the design or a
//! question of no kind. A "no" about a name or another matter does not end a run, which then
//! keeps the words it had. The entries are written as `pending add` records them: `stop_kind` as
//! the context's `kind`.

use makiba::base::stub::Stub;
use makiba::daemon::belt::read_ranges;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::sync::Arc;

/// `ranges[].items[0].ended` of a completed run whose person-answered entry has `context`.
fn ended_after_a_no(context: Value) -> Value {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let id = door
        .handle(
            Some(&secretary),
            "range",
            json!({"action": "propose", "project": "p", "issues": [1], "at_once": 1,
                   "budget_tasks": 1, "brief_head": "h"}),
            None,
            true,
        )
        .unwrap_or_else(|e| panic!("range propose refused: {e:?}"))["id"]
        .as_i64()
        .unwrap();
    let w = StateWriter::open(&db).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "r1-1",
        project_slug: "p",
        title: Some("the task"),
        status: Some("completed"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute("UPDATE runs SET range_id = ?1", [id])
        .unwrap();
    w.append_event(&NewEvent {
        kind: "belt_dispatched",
        actor: Some("makibad"),
        payload: Some(&json!({"range_id": id, "issue": 1, "task_id": "r1-1"})),
        run_task_id: Some("r1-1"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, context_json, status, answer,
                                  answered_by, answered_at)
             SELECT id, 'question', 'This one?', ?1, 'answered', 'no', 'person',
                    strftime('%Y-%m-%dT%H:%M:%fZ','now') FROM runs",
            params![context.to_string()],
        )
        .unwrap();
    let c = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    read_ranges(&c).unwrap()[0]["items"][0]["ended"].clone()
}

#[test]
fn only_a_no_to_the_design_or_the_question_reads_as_declined() {
    for context in [
        json!({"kind": "design", "stop_line": "decision"}),
        json!({}),
    ] {
        assert_eq!(
            ended_after_a_no(context.clone()),
            json!("declined"),
            "{context}"
        );
    }
    for context in [
        json!({"kind": "naming", "stop_line": "decision"}),
        json!({"kind": "scope"}),
        json!({"kind": "order"}),
        json!({"kind": "other"}),
        json!({"stop_line": "auto_mode"}),
    ] {
        assert_eq!(ended_after_a_no(context.clone()), Value::Null, "{context}");
    }
}
