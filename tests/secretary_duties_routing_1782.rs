//! Issue 1782: the duty to pass an answer on to the worker follows the door's routing and the
//! ledger's order.
//!
//! - An answer the door gives the secretary on purpose (a step auto mode refused, a stop of a
//!   range makibad wrote) is the secretary's to act on: it is no duty to send it to the worker.
//! - What ends the duty is a message to the worker recorded after the answer's own record
//!   (`design_approved`, or the door's answer message), by event order, not by the clock: a
//!   message written before the answer in the same millisecond ends nothing, and one written after
//!   it ends it even when the clock went back.

use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::params;
use serde_json::{Value, json};

const AT: &str = "2026-12-09T10:00:00.000Z";
const EARLIER: &str = "2026-12-09T09:00:00.000Z";

fn org(dir: &std::path::Path) -> StateWriter {
    let w = StateWriter::open(&dir.join("state.db")).unwrap();
    w.ensure_project("p", None, None).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t1",
        project_slug: "p",
        title: Some("A task"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    w
}

fn run(w: &StateWriter) -> i64 {
    w.conn()
        .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
        .unwrap()
}

/// An entry of t1 answered `answer` by `by` at `AT`, with `context`.
fn answered(w: &StateWriter, by: &str, answer: &str, context: Value) -> i64 {
    w.conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, context_json, status, answer,
                                  answered_by, answered_at)
             VALUES (?1, 'question', 'Q?', ?2, 'answered', ?3, ?4, ?5)",
            params![run(w), context.to_string(), answer, by, AT],
        )
        .unwrap();
    w.conn().last_insert_rowid()
}

/// A message stored at `at`, as the door stores one.
fn message(w: &StateWriter, sender: &str, recipient: &str, body: &str, at: &str) {
    let event = w
        .append_event(&NewEvent {
            kind: "message_sent",
            actor: Some(sender),
            run_task_id: Some("t1"),
            occurred_at: Some(at),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO messages (event_id, sender, recipient, kind, run_id, body)
             VALUES (?1, ?2, ?3, 'message', ?4, ?5)",
            params![event, sender, recipient, run(w), body],
        )
        .unwrap();
}

fn approved(w: &StateWriter, id: i64) {
    w.append_event(&NewEvent {
        kind: "design_approved",
        actor: Some("makibad"),
        payload: Some(&json!({"pending_id": id, "task_id": "t1"})),
        run_task_id: Some("t1"),
        occurred_at: Some(AT),
        ..Default::default()
    })
    .unwrap();
}

fn answer_duties(w: &StateWriter) -> Vec<makiba::daemon::duties::Duty> {
    makiba::daemon::duties::read(w.conn())
        .unwrap()
        .into_iter()
        .filter(|d| d.kind == "answer_not_passed")
        .collect()
}

#[test]
fn an_answer_the_door_gives_the_secretary_on_purpose_is_no_duty_to_send_on() {
    let tmp = tempfile::tempdir().unwrap();
    let w = org(tmp.path());
    // A step auto mode refused, of a range task: its yes to ending the task is kept from the worker.
    let ends = answered(
        &w,
        "person",
        "yes",
        json!({"by": "makibad", "range_id": 1, "stop_line": "auto_mode", "again": 1}),
    );
    message(
        &w,
        "person",
        "secretary",
        &format!("Answer to pending entry {ends} (quoted below): yes"),
        AT,
    );
    // A stop of a range makibad wrote, answered to the secretary, who acts on it.
    let stop = answered(
        &w,
        "person",
        "no",
        json!({"by": "makibad", "range_id": 1, "stop_line": "budget"}),
    );
    message(
        &w,
        "person",
        "secretary",
        &format!("Answer to pending entry {stop} (quoted below): no"),
        AT,
    );
    assert_eq!(answer_duties(&w), Vec::new());
}

#[test]
fn a_message_to_the_worker_before_the_answer_in_the_same_millisecond_ends_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let w = org(tmp.path());
    let id = answered(&w, "makibad", "yes", json!({"kind": "design"}));
    message(&w, "secretary", "w-t1", "Unrelated word.", AT);
    approved(&w, id);
    let owed = answer_duties(&w);
    assert_eq!(owed.len(), 1, "{owed:?}");
    assert!(!owed[0].judgment, "{owed:?}");
}

#[test]
fn a_message_to_the_worker_after_the_answer_ends_it_even_when_the_clock_went_back() {
    let tmp = tempfile::tempdir().unwrap();
    let w = org(tmp.path());
    let id = answered(&w, "makibad", "yes", json!({"kind": "design"}));
    approved(&w, id);
    message(&w, "secretary", "w-t1", "The design is approved.", EARLIER);
    assert_eq!(answer_duties(&w), Vec::new());
}
