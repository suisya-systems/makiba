//! Issue 2177: a close of a task is refused too when only another run recorded the close of their
//! shared pull request (Issue 491), unless a registration or reopen of it came after.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use serde_json::json;
use std::sync::Arc;

fn event(w: &StateWriter, task: &str, kind: &str) {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&json!({"repo": "o/p", "pr": 9, "head_oid": "a".repeat(40)})),
        run_task_id: Some(task),
        ..Default::default()
    })
    .unwrap();
}

fn close_of_ta(reopened: bool) -> Result<serde_json::Value, makiba::spec::DoorError> {
    let tmp = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
    let mut worker = String::new();
    for task in ["ta", "tb"] {
        let run = w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        let key = issue_key(&w, Role::Worker, &format!("w-{task}"), Some(run), None).unwrap();
        if task == "ta" {
            worker = key;
        }
        event(&w, task, "pr_opened");
    }
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    event(&w, "tb", "pr_closed");
    if reopened {
        event(&w, "tb", "pr_reopened");
    }
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    door.handle(
        Some(&worker),
        "report",
        json!({"state": "done", "task": "ta", "text": "finished"}),
        None,
        false,
    )
    .unwrap();
    door.handle(
        Some(&secretary),
        "close",
        json!({"task_id": "ta"}),
        None,
        false,
    )
}

#[test]
fn a_close_another_run_recorded_of_the_shared_pull_request_refuses_the_close() {
    let e = close_of_ta(false).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    assert!(format!("{e:?}").contains("closed without a merge"), "{e:?}");
}

#[test]
fn a_reopen_after_that_close_lets_the_close_complete() {
    assert_eq!(close_of_ta(true).unwrap()["status"], "completed");
}
