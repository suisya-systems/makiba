//! Issue 2177: the close of a pull request is read from any run that shares it (Issue 491): a
//! close of a task is refused when a run recorded the close of their shared pull request, unless
//! any run registered or reopened it after, or it merged.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, ErrorKind, Role};
use serde_json::{Value, json};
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

/// Runs `ta` (done) and `tb` both registered `o/p#9`; then `after` is recorded, as (task, kind);
/// then the secretary closes `ta`.
fn close_of_ta(after: &[(&str, &str)]) -> Result<Value, DoorError> {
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
    for (task, kind) in after {
        event(&w, task, kind);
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

fn refused(after: &[(&str, &str)]) {
    let e = close_of_ta(after).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    assert!(format!("{e:?}").contains("closed without a merge"), "{e:?}");
}

fn completed(after: &[(&str, &str)]) {
    assert_eq!(close_of_ta(after).unwrap()["status"], "completed");
}

#[test]
fn a_close_another_run_recorded_refuses_the_close() {
    refused(&[("tb", "pr_closed")]);
}

#[test]
fn a_close_of_its_own_stays_after_another_run_registered_nothing_new() {
    refused(&[("ta", "pr_closed")]);
}

#[test]
fn a_reopen_by_either_run_after_the_close_lets_the_close_complete() {
    completed(&[("tb", "pr_closed"), ("tb", "pr_reopened")]);
    completed(&[("ta", "pr_closed"), ("tb", "pr_reopened")]);
}

#[test]
fn a_merge_after_the_close_lets_the_close_complete() {
    completed(&[("tb", "pr_closed"), ("tb", "pr_merged")]);
    completed(&[("ta", "pr_closed"), ("tb", "pr_merged")]);
}
