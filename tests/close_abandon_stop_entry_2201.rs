//! Issue 2201: a yes to the abandon entry makibad makes for a stopped task lets the secretary
//! close the task as abandoned with that entry, as its if_yes promises, whatever one-line reason
//! the secretary gives (the entry's own why is long and made by makibad).

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::json;
use std::sync::Arc;

#[test]
fn a_yes_to_makibads_own_stop_entry_closes_the_task_as_abandoned() {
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
    issue_key(&w, Role::Worker, "w-t1", Some(run), None).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let why = "a Bash call changed what git tracks past the worktree: a stop; a.txt";
    let ctx = json!({
        "by": "makibad", "to": "person", "stop_line": "tracked_write", "stop_id": "s1",
        "owner": true, "why": why, "background": "b", "if_yes": "y", "if_no": "n",
    });
    let id = {
        let c = Connection::open(&db).unwrap();
        c.execute(
            "INSERT INTO pending (run_id, kind, question, context_json, status)
             VALUES (?1, 'question', 'Abandon t1 and close it as abandoned', ?2, 'escalated')",
            rusqlite::params![run, ctx.to_string()],
        )
        .unwrap();
        c.last_insert_rowid()
    };
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    door.handle(
        Some(&person),
        "answer",
        json!({"id": id, "answer": "yes"}),
        None,
        false,
    )
    .unwrap();
    door.handle(
        Some(&secretary),
        "close",
        json!({"task_id": "t1", "abandon": true,
               "reason": "the run is stopped; abandoning it", "pending": id}),
        None,
        false,
    )
    .unwrap();
    let status: String = Connection::open(&db)
        .unwrap()
        .query_row("SELECT status FROM runs WHERE task_id = 't1'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_ne!(status, "in_use");
}
