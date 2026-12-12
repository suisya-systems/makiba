//! Issue 1104: the full-suite grant's marker (`<state>/git-hooks/suite-grant/<task>`, Issue 667)
//! agrees with the ledger at the two moments #727 left to makibad's next pass.
//!
//! - The anomaly `gone` turns a run `failed`, which ends its grant: its marker goes with that
//!   transaction, not at the next `prepare::suite_markers` pass.
//! - A close whose transaction is rolled back leaves the run open and its grant standing: its
//!   marker stays, so the run's hook still allows the suite it was granted.

use makiba::base::stub::Stub;
use makiba::daemon::anomalies::Anomalies;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::suite;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A state folder of its own, with its database and the runs `tasks`, `in_use`, each with a
/// verified launch at `ts(0)`.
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
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, created_at)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, 'fake', 'b', '/w',
                         'verified', ?3)",
                rusqlite::params![task, format!("spawn-{task}"), ts(0)],
            )
            .unwrap();
    }
    (tmp, dir, w)
}

/// `s` seconds after a fixed start, as the database writes times.
fn ts(s: i64) -> String {
    format!("2026-01-01T00:00:{s:02}.000Z")
}

/// A `suite_granted` of `task` in the ledger, and its marker written as the door writes it.
fn grant(w: &StateWriter, dir: &Path, task: &str) -> i64 {
    let event = w
        .append_event(&NewEvent {
            kind: "suite_granted",
            actor: Some("makibad"),
            payload: Some(&json!({"task_id": task})),
            run_task_id: Some(task),
            ..Default::default()
        })
        .unwrap();
    suite::write_marker(&suite::marker_dir(dir), task, event).unwrap();
    event
}

fn marker(dir: &Path, task: &str) -> Option<String> {
    std::fs::read_to_string(suite::marker_dir(dir).join(task)).ok()
}

fn status(w: &StateWriter, task: &str) -> String {
    w.conn()
        .query_row("SELECT status FROM runs WHERE task_id = ?1", [task], |r| {
            r.get(0)
        })
        .unwrap()
}

#[test]
fn a_run_failed_by_gone_loses_its_marker_at_once() {
    let (_tmp, dir, w) = state(&["gone", "other"]);
    grant(&w, &dir, "gone");
    suite::write_marker(&suite::marker_dir(&dir), "other", 9).unwrap();
    w.append_event(&NewEvent {
        kind: "terminal_gone",
        actor: Some("makibad"),
        payload: Some(&json!({
            "task_id": "gone", "role": "worker", "reason": "removed", "exit_code": null,
        })),
        occurred_at: Some(&ts(1)),
        run_task_id: Some("gone"),
        ..Default::default()
    })
    .unwrap();

    Anomalies::new().pass_at(&w, &ts(2)).unwrap();
    assert_eq!(
        status(&w, "gone"),
        "failed",
        "the anomaly gone did not fail the run"
    );
    assert_eq!(
        marker(&dir, "gone"),
        None,
        "the run failed by gone keeps its marker until makibad's next suite_markers pass"
    );
    assert_eq!(
        marker(&dir, "other").as_deref(),
        Some("9\n"),
        "the gone of one run removed another run's marker"
    );
}

#[test]
fn a_rolled_back_close_keeps_the_runs_marker() {
    let (_tmp, dir, w) = state(&["held"]);
    let event = grant(&w, &dir, "held");
    // The person's own abandon (Issue 2045), so that the close is refused by the trigger alone.
    let key = issue_key(&w, Role::Person, "person", None, None).unwrap();
    // The close's record cannot be written: the door rolls the whole close back.
    w.conn()
        .execute_batch(
            "CREATE TRIGGER refuse_close BEFORE INSERT ON commands
             WHEN NEW.verb = 'close'
             BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;",
        )
        .unwrap();
    let w2 = StateWriter::open(&dir.join("state.db")).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());

    let r = door.handle(
        Some(&key),
        "close",
        json!({"task_id": "held", "abandon": true, "reason": "not needed"}),
        None,
        false,
    );
    assert!(r.is_err(), "the close was not rolled back: {r:?}");
    assert_eq!(
        status(&w2, "held"),
        "in_use",
        "the rolled-back close closed the run"
    );
    let holders: Vec<String> = suite::granted(w2.conn())
        .unwrap()
        .into_iter()
        .map(|h| h.task)
        .collect();
    assert_eq!(
        holders,
        vec!["held".to_string()],
        "the grant does not stand"
    );
    assert_eq!(
        marker(&dir, "held"),
        Some(format!("{event}\n")),
        "a rolled-back close removed the marker of a grant that stands"
    );
}
