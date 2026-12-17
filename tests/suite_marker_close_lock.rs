//! Issue 727: the full-suite grant's marker (`<state>/git-hooks/suite-grant/<task>`, Issue 667)
//! is reconciled by makibad's pass only under the write lock, and a run's close or abandon
//! removes the run's marker in the close's own transaction.
//!
//! - A pass of `prepare::suite_markers` that cannot take the write lock (another connection holds
//!   it past the busy timeout) returns without writing: a marker the ledger does not name is left
//!   where it is, and a marker the ledger names but that is absent is not written.
//! - The door's `close`, a completion or an abandon, removes the marker of the closed run at
//!   once, so that its hook refuses a suite before makibad's next pass.

use makiba::base::BaseDenies;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prepare::{Places, Prepare};
use makiba::daemon::suite;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A state folder of its own, with its database and the runs `tasks`, `in_use`.
fn state(tasks: &[&str]) -> (tempfile::TempDir, PathBuf, StateWriter) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = std::fs::canonicalize(tmp.path()).unwrap().join("state");
    std::fs::create_dir_all(&dir).unwrap();
    let w = StateWriter::open(&dir.join("state.db")).unwrap();
    for task in tasks {
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
    }
    (tmp, dir, w)
}

/// The id of a `suite_granted` recorded for `task` in the ledger.
fn grant(w: &StateWriter, task: &str) -> i64 {
    w.append_event(&NewEvent {
        kind: "suite_granted",
        actor: Some("makibad"),
        payload: Some(&json!({"task_id": task})),
        run_task_id: Some(task),
        ..Default::default()
    })
    .unwrap()
}

fn prepare(dir: &Path) -> Prepare {
    Prepare::new(
        Places {
            workers: dir.join("workers"),
            docs: dir.join("docs"),
            repos: dir.join("repos"),
            settings: dir.join("settings"),
            state_db: dir.join("state.db"),
        },
        BaseDenies::default(),
    )
}

fn marker(dir: &Path, task: &str) -> Option<String> {
    std::fs::read_to_string(suite::marker_dir(dir).join(task)).ok()
}

#[test]
fn a_pass_without_the_write_lock_writes_no_marker() {
    let (_tmp, dir, w) = state(&["held", "stray"]);
    let event = grant(&w, "held");
    let markers = suite::marker_dir(&dir);
    // A marker the ledger does not name: a pass under the lock would remove it.
    suite::write_marker(&markers, "stray", 7).unwrap();
    let p = prepare(&dir);

    // Another connection holds the write lock past the pass's busy timeout.
    let other = Connection::open(dir.join("state.db")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let _ = p.suite_markers(&w);
    other.execute_batch("ROLLBACK").unwrap();
    assert_eq!(
        marker(&dir, "stray").as_deref(),
        Some("7\n"),
        "a pass without the write lock removed a marker from a read that may be stale"
    );
    assert_eq!(
        marker(&dir, "held"),
        None,
        "a pass without the write lock wrote a marker from a read that may be stale"
    );

    // With the lock free, the pass makes the folder agree with the ledger.
    p.suite_markers(&w).unwrap();
    assert_eq!(marker(&dir, "held"), Some(format!("{event}\n")));
    assert_eq!(marker(&dir, "stray"), None);
}

fn close(door: &Door, key: &str, args: serde_json::Value) {
    let r = door.handle(Some(key), "close", args, None, true);
    assert!(r.is_ok(), "close: {r:?}");
}

#[test]
fn an_abandon_removes_the_runs_marker_at_once() {
    let (_tmp, dir, w) = state(&["gone", "other"]);
    let gone = grant(&w, "gone");
    let markers = suite::marker_dir(&dir);
    suite::write_marker(&markers, "gone", gone).unwrap();
    suite::write_marker(&markers, "other", 9).unwrap();
    // The person's own abandon (Issue 2045).
    let key = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());

    // The person's command comes over the socket, not as a tool.
    let r = door.handle(
        Some(&key),
        "close",
        json!({"task_id": "gone", "abandon": true, "reason": "not needed"}),
        None,
        false,
    );
    assert!(r.is_ok(), "close: {r:?}");
    assert_eq!(
        marker(&dir, "gone"),
        None,
        "the abandoned run's marker stays until makibad's next pass"
    );
    assert_eq!(
        marker(&dir, "other").as_deref(),
        Some("9\n"),
        "the close removed another run's marker"
    );
}

#[test]
fn a_completion_removes_the_runs_marker_at_once() {
    let (_tmp, dir, w) = state(&["done"]);
    let event = grant(&w, "done");
    let markers = suite::marker_dir(&dir);
    suite::write_marker(&markers, "done", event).unwrap();
    // The worker's done report, which a completion needs.
    let ev = w
        .append_event(&NewEvent {
            kind: "message_sent",
            actor: Some("worker-done"),
            run_task_id: Some("done"),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO messages (event_id, sender, recipient, kind, run_id, body)
             VALUES (?1, 'worker-done', 'secretary', 'report_done',
                     (SELECT id FROM runs WHERE task_id = 'done'), 'done')",
            [ev],
        )
        .unwrap();
    // A done report moves its run into review (one still `in_use` was sent back: Issue 2296).
    w.conn()
        .execute(
            "UPDATE runs SET status = 'review' WHERE task_id = 'done'",
            [],
        )
        .unwrap();
    let key = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());

    close(&door, &key, json!({"task_id": "done"}));
    assert_eq!(
        marker(&dir, "done"),
        None,
        "the completed run's marker stays until makibad's next pass"
    );
}
