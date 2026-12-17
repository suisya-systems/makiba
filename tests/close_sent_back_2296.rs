//! Issue 2296: a run sent back to work after a done report is refused `close` until it reports
//! done again.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use serde_json::json;
use std::sync::Arc;

#[test]
fn a_run_sent_back_after_done_closes_only_after_its_next_done() {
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
    let status = || -> String {
        StateWriter::open(&db)
            .unwrap()
            .conn()
            .query_row("SELECT status FROM runs WHERE task_id = 't1'", [], |r| {
                r.get(0)
            })
            .unwrap()
    };

    ask(
        &worker,
        "report",
        json!({"state": "done", "task": "t1", "text": "finished"}),
    )
    .unwrap();
    assert_eq!(status(), "review");

    // Sent back: the run is at work again, and its old done report no longer opens close.
    ask(
        &secretary,
        "send",
        json!({"to": "w-t1", "text": "one more thing"}),
    )
    .unwrap();
    assert_eq!(status(), "in_use");
    let e = ask(&secretary, "close", json!({"task_id": "t1"})).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    assert_eq!(status(), "in_use");

    // Its next done report opens it.
    ask(
        &worker,
        "report",
        json!({"state": "done", "task": "t1", "text": "finished again"}),
    )
    .unwrap();
    ask(&secretary, "close", json!({"task_id": "t1"})).unwrap();
    assert_eq!(status(), "completed");
}
