//! Issue 941: the read surface shows the runs that count toward a range's `budget_tasks`
//! (`ranges[].used.counted`, the count of Issue 927), and the screen's "N of M tasks started"
//! reads it, so the shown count and the budget agree.
//!
//! The state is seeded through `StateWriter`: an `active` range with `budget_tasks` 2 and three
//! runs with its `range_id`: one of its own, one dispatched as a follow-up taken inside, and one
//! closed abandoned with no pull request landed. Only the first counts. The read surface is the
//! person's `status` through a door on the stand-in base, in this process; the screen is
//! `makiba::screen::model` of that status.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::Role;
use rusqlite::params;
use serde_json::json;
use std::sync::Arc;

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

/// The run `task` of range `range` in project `project`, with `status`, dispatched by the belt
/// for `issue` (`follow_up` as the dispatch marks a follow-up taken inside).
fn run(
    w: &StateWriter,
    project: i64,
    range: i64,
    task: &str,
    status: &str,
    issue: i64,
    follow_up: bool,
) {
    w.conn()
        .execute(
            "INSERT INTO runs (task_id, project_id, pattern, title, status, range_id)
             VALUES (?1, ?2, 'B', ?1, ?3, ?4)",
            params![task, project, status, range],
        )
        .unwrap();
    let mut payload = json!({"range_id": range, "issue": issue, "task_id": task,
                             "design_only": false});
    if follow_up {
        payload["follow_up"] = json!(true);
    }
    w.append_event(&NewEvent {
        kind: "belt_dispatched",
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: Some(task),
        ..Default::default()
    })
    .unwrap();
}

#[test]
fn the_read_surface_and_the_screen_show_the_counted_tasks() {
    let tmp = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
    let project = w
        .ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                 proposed_by, status, approved_by, approved_at)
             VALUES (?1, '[1, 2, 3]', 1, 2, 'Do it.', 'secretary', 'active', 'person',
                     strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
            [project],
        )
        .unwrap();
    let id = w.conn().last_insert_rowid();
    run(&w, project, id, "own", "in_use", 1, false);
    run(&w, project, id, "follow", "in_use", 4, true);
    run(&w, project, id, "dropped", "abandoned", 2, false);

    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let status = door
        .handle(Some(&person), "status", json!({}), None, true)
        .unwrap_or_else(|e| panic!("status refused: {e:?}"));
    let range = status["ranges"]
        .as_array()
        .unwrap_or_else(|| panic!("status has no ranges[]: {status}"))
        .iter()
        .find(|r| r["id"] == json!(id))
        .cloned()
        .unwrap_or_else(|| panic!("range {id} not listed: {status}"));
    assert_eq!(
        range["used"]["tasks"],
        json!(3),
        "every run of the range: {range}"
    );
    assert_eq!(
        range["used"]["counted"],
        json!(1),
        "only the run that counts toward budget_tasks: {range}"
    );

    let m = screen::model(&status, NOW_MS, &Words::new("en"));
    let card = m["ranges"]
        .as_array()
        .unwrap_or_else(|| panic!("the model has no ranges[]: {m}"))
        .iter()
        .find(|r| r["id"] == json!(id))
        .cloned()
        .unwrap_or_else(|| panic!("range {id} not in the model: {m}"));
    assert_eq!(
        card["budget_words"],
        json!("1 of 2 tasks started"),
        "the range card: {card}"
    );
}
