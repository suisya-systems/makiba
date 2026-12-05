//! Issue 1253: makibad's pass `prepare::suite_markers` removes the full-suite markers the ledger
//! does not name before it writes the holders' markers, and tries every marker: one marker that
//! cannot be written (here a directory at a holder's marker path) neither keeps an ended grant's
//! marker allowing the suite, nor leaves another holder's marker unwritten. A stray that cannot be
//! removed (a directory) stops neither. Every failure is still returned, so the caller logs it.

use makiba::base::BaseDenies;
use makiba::daemon::prepare::{Places, Prepare};
use makiba::daemon::suite;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::json;
use std::path::{Path, PathBuf};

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

#[test]
fn a_marker_that_cannot_be_written_stops_no_other_marker() {
    let (_tmp, dir, w) = state(&["later", "blocked", "ended"]);
    // `granted` lists the newest grant first: `blocked` is the first holder the pass writes.
    let later = grant(&w, "later");
    grant(&w, "blocked");
    let markers = suite::marker_dir(&dir);
    // A non-file at `blocked`'s marker path: its marker cannot be written.
    std::fs::create_dir_all(markers.join("blocked")).unwrap();
    // The marker of a grant the ledger no longer names.
    suite::write_marker(&markers, "ended", 7).unwrap();

    let r = prepare(&dir).suite_markers(&w);

    assert!(
        !markers.join("ended").exists(),
        "a marker that could not be written kept the ended grant's marker (stray) in the pass"
    );
    assert_eq!(
        std::fs::read_to_string(markers.join("later")).ok(),
        Some(format!("{later}\n")),
        "a marker that could not be written left another holder's marker unwritten"
    );
    let e = r.expect_err("the pass hid the marker it could not write");
    assert!(
        e.contains("blocked"),
        "the pass's error does not name the marker it could not write: {e}"
    );
}

#[test]
fn a_stray_that_cannot_be_removed_stops_no_other_marker() {
    let (_tmp, dir, w) = state(&["later", "blocked"]);
    let later = grant(&w, "later");
    grant(&w, "blocked");
    let markers = suite::marker_dir(&dir);
    // A stray the pass cannot remove as a file, and a holder's marker it cannot write.
    std::fs::create_dir_all(markers.join("stuck")).unwrap();
    std::fs::create_dir_all(markers.join("blocked")).unwrap();
    suite::write_marker(&markers, "ended", 7).unwrap();

    let r = prepare(&dir).suite_markers(&w);

    assert!(
        !markers.join("ended").exists(),
        "a stray that could not be removed kept another stray's marker"
    );
    assert_eq!(
        std::fs::read_to_string(markers.join("later")).ok(),
        Some(format!("{later}\n")),
        "a stray that could not be removed left a holder's marker unwritten"
    );
    let e = r.expect_err("the pass hid the stray it could not remove");
    assert!(
        e.contains("stuck") && e.contains("blocked"),
        "the pass's error does not name every marker it failed on: {e}"
    );
}
