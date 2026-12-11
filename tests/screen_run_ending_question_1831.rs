//! Issue 1831: a "no" of the person tells a run's ending only when it answered the design or a
//! plain question. A "no" about a name, a stop line or another matter does not end a run, which
//! then keeps the words it had. The entry is made by `pending add`; the keys that only makibad
//! writes are set on its context.

use makiba::base::stub::Stub;
use makiba::daemon::belt::read_ranges;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A range of project `p` with its completed run `r1-1`: the folder, the database and the
/// secretary's key.
fn completed_run() -> (tempfile::TempDir, PathBuf, String) {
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
    (tmp, db, secretary)
}

fn ended(db: &Path) -> Value {
    let c = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    read_ranges(&c).unwrap()[0]["items"][0]["ended"].clone()
}

/// `ranges[].items[0].ended` of a completed run after the person's "no" to a question added with
/// the arguments `asked`, then given the context keys `written`.
fn ended_after_a_no(asked: Value, written: Value) -> Value {
    let (_tmp, db, secretary) = completed_run();
    let w = StateWriter::open(&db).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let mut args = json!({"action": "add", "task": "r1-1", "question": "This one?"});
    args.as_object_mut()
        .unwrap()
        .extend(asked.as_object().unwrap().clone());
    door.handle(Some(&secretary), "pending", args, None, true)
        .unwrap_or_else(|e| panic!("pending add refused: {e:?}"));
    let w = StateWriter::open(&db).unwrap();
    let n = w
        .conn()
        .execute(
            "UPDATE pending SET status = 'answered', answer = 'no', answered_by = 'person',
               answered_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
               context_json = json_patch(context_json, ?1)",
            params![written.to_string()],
        )
        .unwrap();
    assert_eq!(n, 1);
    ended(&db)
}

#[test]
fn only_a_no_to_the_design_or_the_question_reads_as_declined() {
    for (asked, written) in [
        (
            json!({"stop_kind": "design"}),
            json!({"stop_line": "decision"}),
        ),
        (json!({}), json!({})),
        (json!({"stop_line": "own"}), json!({})),
    ] {
        assert_eq!(
            ended_after_a_no(asked.clone(), written.clone()),
            json!("declined"),
            "{asked} {written}"
        );
    }
    for (asked, written) in [
        (json!({"stop_kind": "naming"}), json!({})),
        (json!({"stop_kind": "scope"}), json!({})),
        (json!({"stop_kind": "order"}), json!({})),
        (json!({"stop_kind": "other"}), json!({})),
        (json!({"stop_line": "budget"}), json!({})),
        (json!({"stop_line": "tests"}), json!({})),
        (json!({"stop_line": "gate"}), json!({})),
        (json!({}), json!({"stop_line": "auto_mode"})),
        (json!({}), json!({"review_rounds": 8})),
        (json!({}), json!({"hold": 1})),
        (json!({}), json!({"by": "makibad"})),
    ] {
        assert_eq!(
            ended_after_a_no(asked.clone(), written.clone()),
            Value::Null,
            "{asked} {written}"
        );
    }
}

#[test]
fn only_a_scan_that_read_the_issues_after_the_close_tells_the_backlog() {
    let (_tmp, db, _) = completed_run();
    let w = StateWriter::open(&db).unwrap();
    let event = |kind: &str, run: Option<&str>, payload: Value| {
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            run_task_id: run,
            ..Default::default()
        })
        .unwrap()
    };
    let close = event("run_closed", Some("r1-1"), json!({"status": "completed"}));
    let scan = |status: &str, through: Option<i64>| {
        let refs = if status == "error" {
            json!([])
        } else {
            json!(["o/p#1"])
        };
        event(
            "work_discovery_scanned",
            None,
            json!({"status": status, "through_close_id": through, "backlog_refs": refs}),
        );
    };
    // Under way at the close, with no close before it or an earlier one.
    scan("ok", None);
    scan("ok", Some(close - 1));
    assert_eq!(ended(&db), Value::Null);
    // Failed scans, however many, leave the next one to tell.
    for _ in 0..9 {
        scan("error", Some(close));
    }
    assert_eq!(ended(&db), Value::Null);
    scan("ok", Some(close));
    assert_eq!(ended(&db), json!("backlog"));
}
