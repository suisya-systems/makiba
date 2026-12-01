//! Issue 1193: the startup folder-trust dialog's status raises no `blocked_permission`.
//!
//! The folder-trust dialog is shown with status `blocked`, kind `permission`, message "trust this
//! folder", and the base reports no status once it is passed (spec section 7). When the monitor
//! writes the later records late, or a launch is verified by a turn alone, that record stays the
//! newest status of the run while the worker works or sits idle with no prompt on its screen. The
//! anomaly pass reads no screen: its scene is the records, so each case here is the recorded scene
//! that raised the anomaly on range 80 (the run moved to `review` by its report done, its newest
//! launch not yet verified or verified by a turn, its newest status the dialog's). A real prompt
//! after the launch's first turn still raises at once.
//!
//! No daemon, no base and no real clock: times are seconds after `T0`, and `Anomalies::pass_at`
//! is called with an explicit `now`.

use makiba::daemon::anomalies::Anomalies;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};
use tempfile::TempDir;

const SPAWN: &str = "spawn-t1";

struct Db {
    w: StateWriter,
    _dir: TempDir,
}

/// `T0 + secs`, as the database writes a time.
fn ts(secs: i64) -> String {
    let s = 10 * 3600 + secs;
    format!(
        "2026-12-01T{:02}:{:02}:{:02}.000Z",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

fn event(w: &StateWriter, kind: &str, at: i64, payload: Value) -> i64 {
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

/// A run at `review` (as a report done leaves it), launched at `T0` with its launch at `stage`,
/// and the folder-trust dialog's status recorded at `T0 + 1`.
fn scene(stage: &str) -> Db {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t1",
        project_slug: "p",
        status: Some("review"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, created_at)
             VALUES ((SELECT id FROM runs WHERE task_id = 't1'), ?1, 'fake', 'b', '/w', ?2, ?3)",
            rusqlite::params![SPAWN, stage, ts(0)],
        )
        .unwrap();
    status(
        &w,
        1,
        "blocked",
        Some("permission"),
        Some("trust this folder"),
    );
    Db { w, _dir: dir }
}

fn status(w: &StateWriter, at: i64, state: &str, kind: Option<&str>, msg: Option<&str>) -> i64 {
    let p = json!({"task_id": "t1", "role": "worker", "spawn_id": SPAWN,
                   "state": state, "kind": kind, "msg": msg});
    event(w, "terminal_status", at, p)
}

fn turn(w: &StateWriter, at: i64, n: u64) -> i64 {
    let p = json!({"task_id": "t1", "role": "worker", "spawn_id": SPAWN, "turn": n});
    event(w, "terminal_turn", at, p)
}

/// The launch verified at `at` by the record `by`, as verify.rs writes it.
fn verified(w: &StateWriter, at: i64, by: i64) {
    event(
        w,
        "worker_spawn_verified",
        at,
        json!({"task_id": "t1", "spawn_id": SPAWN, "event_id": by}),
    );
    w.conn()
        .execute(
            "UPDATE run_launch SET stage = 'verified', verified_at = ?1",
            [ts(at)],
        )
        .unwrap();
}

/// The rules raised so far, as `<task>:<rule>`, and the number of messages queued.
fn raised(w: &StateWriter) -> (Vec<String>, i64) {
    let mut q = w
        .conn()
        .prepare("SELECT payload_json FROM events WHERE kind = 'anomaly_raised' ORDER BY id")
        .unwrap();
    let rules = q
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|p| {
            let p: Value = serde_json::from_str(&p.unwrap()).unwrap();
            format!(
                "{}:{}",
                p["task_id"].as_str().unwrap_or("-"),
                p["rule"].as_str().unwrap()
            )
        })
        .collect();
    let messages = w
        .conn()
        .query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))
        .unwrap();
    (rules, messages)
}

fn pass(a: &mut Anomalies, w: &StateWriter, at: i64) {
    a.pass_at(w, &ts(at)).unwrap();
}

/// A launch still at its startup stages: its only status is the dialog's, at once and after the
/// 60 s of `blocked_question`, while the worker reports from a screen with no prompt.
#[test]
fn the_dialog_status_of_a_launch_not_yet_verified_raises_nothing() {
    for stage in ["launched", "dialog_passed"] {
        let d = scene(stage);
        let mut a = Anomalies::new();
        pass(&mut a, &d.w, 2);
        pass(&mut a, &d.w, 120);
        assert_eq!(raised(&d.w), (Vec::<String>::new(), 0), "stage {stage}");
    }
}

/// A launch verified by a turn alone keeps the dialog's status as its newest: still nothing.
#[test]
fn the_dialog_status_left_newest_after_a_turn_verified_the_launch_raises_nothing() {
    let d = scene("dialog_passed");
    let t = turn(&d.w, 30, 1);
    verified(&d.w, 31, t);
    let mut a = Anomalies::new();
    pass(&mut a, &d.w, 32);
    pass(&mut a, &d.w, 120);
    assert_eq!(raised(&d.w), (Vec::<String>::new(), 0));
}

/// A launch verified by its working status, the late records written after the dialog's: nothing;
/// then a real permission prompt in its turn raises at once, once, with its notice.
#[test]
fn a_permission_prompt_after_the_first_turn_still_raises_at_once() {
    let d = scene("dialog_passed");
    status(&d.w, 20, "idle", None, None);
    let working = status(&d.w, 21, "working", None, None);
    verified(&d.w, 22, working);
    let mut a = Anomalies::new();
    pass(&mut a, &d.w, 23);
    assert_eq!(raised(&d.w), (Vec::<String>::new(), 0));

    status(&d.w, 40, "blocked", Some("permission"), Some("Bash"));
    pass(&mut a, &d.w, 41);
    pass(&mut a, &d.w, 42);
    assert_eq!(raised(&d.w), (vec!["t1:blocked_permission".to_string()], 1));
}
