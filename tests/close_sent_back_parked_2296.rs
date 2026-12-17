//! Issue 2296: a run sent back after a done report stays refused `close` when it has been parked
//! or unparked since (status `parked`, `suspended`), until its next done report.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use serde_json::json;
use std::sync::Arc;

#[test]
fn a_sent_back_run_that_was_parked_or_unparked_is_still_refused_close() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
    let worker = issue_key(&w, Role::Worker, "w-t1", Some(run), None).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let ask = |key: &str, verb: &str, args| door.handle(Some(key), verb, args, None, false);
    let set = |status: &str| {
        StateWriter::open(&db)
            .unwrap()
            .conn()
            .execute("UPDATE runs SET status = ?1 WHERE task_id = 't1'", [status])
            .unwrap();
    };

    ask(
        &worker,
        "report",
        json!({"state": "done", "task": "t1", "text": "finished"}),
    )
    .unwrap();
    ask(
        &secretary,
        "send",
        json!({"to": "w-t1", "text": "one more thing"}),
    )
    .unwrap();
    for status in ["parked", "suspended"] {
        set(status);
        let e = ask(&secretary, "close", json!({"task_id": "t1"})).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Conflict, "{status}: {e:?}");
    }

    ask(
        &worker,
        "report",
        json!({"state": "done", "task": "t1", "text": "finished again"}),
    )
    .unwrap();
    ask(&secretary, "close", json!({"task_id": "t1"})).unwrap();
}
