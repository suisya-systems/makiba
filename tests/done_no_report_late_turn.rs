//! Issue 1124: `done_no_report` places a report in a turn by when each was recorded as happening
//! (`occurred_at`), not by insertion order.
//!
//! The monitor writes a terminal's records with the time they arrived, sometimes seconds after a
//! report the door wrote at once. Three runs on 2026-12-01 (r61-1093, r61-1095, r61-1098) each made
//! a second report in a short turn and were raised `done_no_report`: the end of the turn before it
//! was inserted after that report, so by event id the report fell into the earlier turn. The
//! scenes below are those runs' events, inserted in the exported insertion order with the exported
//! times. A turn that truly ends with no report still raises (G7). Same in-database style as
//! `tests/done_no_report_turn.rs`: `Anomalies::pass_at` at an explicit `now`.

use makiba::daemon::anomalies::Anomalies;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};

const SPAWN: &str = "spawn-t1";

/// `hms` (`HH:MM:SS.mmm`) on the day of the Issue, as the database writes a time.
fn ts(hms: &str) -> String {
    format!("2026-12-01T{hms}Z")
}

fn event(w: &StateWriter, kind: &str, at: &str, payload: Value) -> i64 {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        occurred_at: Some(&ts(at)),
        run_task_id: Some("t1"),
        ..Default::default()
    })
    .unwrap()
}

/// A run in review launched at `at`; with `resume`, its `worker_spawned` carries `prompt` `resume`.
fn run(w: &StateWriter, at: &str, resume: bool) {
    w.upsert_run(&RunUpsert {
        task_id: "t1",
        project_slug: "p",
        status: Some("review"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, created_at)
             VALUES ((SELECT id FROM runs WHERE task_id = 't1'), ?1, 'fake', 'b', '/w', ?2)",
            rusqlite::params![SPAWN, ts(at)],
        )
        .unwrap();
    let mut p = json!({"task_id": "t1", "spawn_id": SPAWN});
    if resume {
        p["prompt"] = "resume".into();
    }
    event(w, "worker_spawned", at, p);
}

fn status(w: &StateWriter, at: &str, state: &str) {
    let p = json!({"task_id": "t1", "role": "worker", "spawn_id": SPAWN,
                   "state": state, "kind": null, "msg": null});
    event(w, "terminal_status", at, p);
}

/// The end of turn `n` of the worker's terminal.
fn turn_end(w: &StateWriter, at: &str, n: u64) {
    let p = json!({"task_id": "t1", "role": "worker", "spawn_id": SPAWN, "turn": n});
    event(w, "terminal_turn", at, p);
}

/// A message of `kind` from `sender` to `recipient` about the run: the event and its row.
fn message(w: &StateWriter, at: &str, sender: &str, recipient: &str, kind: &str) {
    let id = event(w, "message_sent", at, json!({}));
    w.conn()
        .execute(
            "INSERT INTO messages (event_id, sender, recipient, kind, run_id, body)
             VALUES (?1, ?2, ?3, ?4, (SELECT id FROM runs WHERE task_id = 't1'), 'r')",
            rusqlite::params![id, sender, recipient, kind],
        )
        .unwrap();
}

fn report_done(w: &StateWriter, at: &str) {
    message(w, at, "w-t1", "secretary", "report_done");
}

/// Whether one pass at `now` over the scene `build` writes raises `done_no_report` for `t1`.
fn raises(build: impl Fn(&StateWriter), now: &str) -> bool {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    build(&w);
    Anomalies::new().pass_at(&w, &ts(now)).unwrap();
    let n: i64 = w
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM events WHERE kind = 'anomaly_raised'
               AND json_extract(payload_json, '$.task_id') = 't1'
               AND json_extract(payload_json, '$.rule') = 'done_no_report'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    n > 0
}

/// r61-1093, from the turn-1 end on; `second` says whether report 5891 of turn 3 is made.
fn r61_1093(w: &StateWriter, second: bool) {
    run(w, "18:00:00.000", false);
    status(w, "18:20:00.000", "done");
    turn_end(w, "18:20:00.000", 1);
    status(w, "18:26:09.524", "working");
    report_done(w, "18:26:39.022"); // 5888, turn 2
    message(w, "18:26:51.471", "makibad", "w-t1", "notice"); // 5890, starts turn 3
    if second {
        report_done(w, "18:26:56.664"); // 5891, turn 3
    }
    // The monitor's records of turns 2 and 3, inserted after the report of turn 3.
    status(w, "18:26:44.909", "done");
    turn_end(w, "18:26:44.910", 2);
    status(w, "18:26:51.373", "working");
    status(w, "18:26:58.303", "done");
    turn_end(w, "18:26:58.303", 3);
}

#[test]
fn r61_1093_a_report_inside_a_turn_whose_previous_end_was_written_late_raises_nothing() {
    let scene = |w: &StateWriter| r61_1093(w, true);
    // The anomaly was raised at 18:29:02.563.
    assert!(!raises(scene, "18:29:02.563"), "at the observed raise");
    assert!(!raises(scene, "18:36:58.303"), "at + 600 s");
}

#[test]
fn r61_1098_a_report_inside_a_turn_whose_previous_end_was_written_late_raises_nothing() {
    let scene = |w: &StateWriter| {
        run(w, "18:00:00.000", false);
        status(w, "18:20:00.000", "done");
        turn_end(w, "18:20:00.000", 1);
        status(w, "18:38:42.332", "working");
        report_done(w, "18:39:25.483"); // 5925, turn 2
        message(w, "18:39:40.922", "makibad", "w-t1", "notice"); // 5927, starts turn 3
        status(w, "18:39:32.176", "done");
        report_done(w, "18:39:45.648"); // 5928, turn 3
        turn_end(w, "18:39:32.177", 2);
        status(w, "18:39:40.788", "working");
        status(w, "18:39:48.177", "done");
        turn_end(w, "18:39:48.177", 3);
    };
    assert!(!raises(scene, "18:41:50.219"), "at the observed raise");
    assert!(!raises(scene, "18:49:48.177"), "at + 600 s");
}

#[test]
fn r61_1095_after_a_resume_a_report_inside_turn_two_raises_nothing() {
    let scene = |w: &StateWriter| {
        run(w, "17:51:09.779", true);
        status(w, "17:51:20.000", "working");
        report_done(w, "17:56:39.369"); // 5829, turn 1 of the resumed terminal
        message(w, "17:56:46.189", "makibad", "w-t1", "notice"); // 5830, starts turn 2
        report_done(w, "17:56:57.741"); // 5832, turn 2
        status(w, "17:56:45.510", "done");
        turn_end(w, "17:56:45.510", 1);
        status(w, "17:56:52.815", "working");
        status(w, "17:56:59.659", "done");
        turn_end(w, "17:56:59.660", 2);
    };
    assert!(!raises(scene, "17:59:01.363"), "at the observed raise");
    assert!(!raises(scene, "18:06:59.660"), "at + 600 s");
}

#[test]
fn a_silent_turn_still_raises_when_the_previous_end_was_written_late() {
    // r61-1093 without report 5891: report 5888 came before turn 2 ended and does not answer
    // turn 3, though it was inserted before turn 2's end as the late writes put it.
    let scene = |w: &StateWriter| r61_1093(w, false);
    assert!(!raises(scene, "18:28:58.302"), "before the wait");
    assert!(raises(scene, "18:28:58.303"), "after the wait");
}

#[test]
fn a_report_at_the_instant_the_turn_before_ended_belongs_to_that_turn() {
    let scene = |w: &StateWriter| {
        run(w, "18:00:00.000", false);
        status(w, "18:20:00.000", "done");
        turn_end(w, "18:20:00.000", 1);
        status(w, "18:26:09.524", "working");
        report_done(w, "18:26:44.910");
        status(w, "18:26:44.909", "done");
        turn_end(w, "18:26:44.910", 2);
        status(w, "18:26:51.373", "working");
        status(w, "18:26:58.303", "done");
        turn_end(w, "18:26:58.303", 3);
    };
    assert!(raises(scene, "18:28:58.303"));
}

#[test]
fn a_report_at_the_instant_of_the_launch_answers_turn_one() {
    let scene = |w: &StateWriter| {
        run(w, "18:00:00.000", false);
        report_done(w, "18:00:00.000");
        status(w, "18:00:30.000", "done");
        turn_end(w, "18:00:30.000", 1);
    };
    assert!(!raises(scene, "18:10:30.000"));
}
