//! Issue 2472: the state a close records of its pull request is read from any run that
//! registered, closed or reopened that pull request, as the close's own refusal of a dropped
//! pull request reads it.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prwatch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::sync::Arc;

const HEAD: &str = "1111111111111111111111111111111111111111";
const SLUG: &str = "p2472b";

/// The state recorded by the completed close of task `open` (pull request 9), after another
/// task's run recorded `others`, in order, of the same pull request.
fn close_state(others: &[&str]) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.ensure_project(SLUG, None, Some(&format!("https://github.com/o/{SLUG}")))
        .unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    let run = w
        .upsert_run(&RunUpsert {
            task_id: "open",
            project_slug: SLUG,
            title: Some("open"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
    let key = issue_key(&w, Role::Worker, "w-open", Some(run), None).unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, 's-open', 'code', 'fake', '', ?2, 'verified')",
            rusqlite::params![run, tmp.path().join("work").to_str().unwrap()],
        )
        .unwrap();
    door.handle(
        Some(&key),
        "report",
        json!({"task": "open", "state": "done", "text": "finished",
               "lessons": "Lessons: none matched"}),
        None,
        true,
    )
    .unwrap();
    prwatch::register(&w, "pr_opened", "open", &format!("o/{SLUG}"), 9, HEAD).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "other",
        project_slug: SLUG,
        title: Some("other"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    for kind in others {
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&json!({"repo": format!("o/{SLUG}"), "pr": 9, "task_id": "other"})),
            run_task_id: Some("other"),
            ..Default::default()
        })
        .unwrap();
    }
    door.handle(
        Some(&person),
        "close",
        json!({"task_id": "open", "abandon": true, "reason": "r"}),
        None,
        true,
    )
    .unwrap();
    let p: String = w
        .conn()
        .query_row(
            "SELECT payload_json FROM events WHERE run_id = ?1 AND kind = 'run_closed'",
            [run],
            |r| r.get(0),
        )
        .unwrap();
    let landing = serde_json::from_str::<Value>(&p).unwrap()["landing"].clone();
    landing["state"].as_str().unwrap().to_string()
}

#[test]
fn a_closure_recorded_on_another_run_is_seen() {
    assert_eq!(close_state(&["pr_closed"]), "closed");
}

#[test]
fn a_reopening_recorded_on_another_run_after_it_is_seen() {
    assert_eq!(close_state(&["pr_closed", "pr_reopened"]), "open");
}

#[test]
fn with_nothing_recorded_on_another_run_the_pull_request_is_open() {
    assert_eq!(close_state(&[]), "open");
}
