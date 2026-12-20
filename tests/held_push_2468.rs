//! Issue 2468: an accepted push that makibad itself holds (Issue 1845: another task's change under
//! `roles/` has not landed) opens no `unpushed_head` and no `done_not_pushed` duty while the hold
//! stands, nor while the released push runs; a push that has not gone a bound after the landing it
//! waited for is told as `unpushed_head` with its cause.
//!
//! No daemon, no base and no real clock: times are seconds after `T0`.

use makiba::daemon::anomalies::Anomalies;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};
use tempfile::TempDir;

const H1: &str = "1111111111111111111111111111111111111111";

fn ts(secs: i64) -> String {
    let s = 10 * 3600 + secs;
    format!(
        "2026-12-20T{:02}:{:02}:{:02}.000Z",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

fn event(w: &StateWriter, kind: &str, at: i64, payload: Value) {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        occurred_at: Some(&ts(at)),
        run_task_id: Some("t1"),
        ..Default::default()
    })
    .unwrap();
}

/// Run `t1` in review whose done report at 100 s names `H1`, and an accepted push of it that
/// makibad holds from 105 s.
fn scene() -> (StateWriter, TempDir, i64) {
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
            "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, created_at)
             VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 's', 'fake', 'b', '/w', ?1)",
            [ts(0)],
        )
        .unwrap();
    event(
        &w,
        "worker_reported",
        100,
        json!({"task": "t1", "state": "done", "review": null, "head": H1}),
    );
    w.conn()
        .execute(
            "INSERT INTO commands (actor, verb, status, args_json)
             VALUES ('makibad', 'push', 'accepted', ?1)",
            [json!({"task": "t1"}).to_string()],
        )
        .unwrap();
    let command = w.conn().last_insert_rowid();
    event(
        &w,
        "push_waits",
        105,
        json!({"command": command, "head": H1}),
    );
    (w, dir, command)
}

fn raised(w: &StateWriter) -> Vec<String> {
    let mut q = w
        .conn()
        .prepare("SELECT payload_json FROM events WHERE kind = 'anomaly_raised' ORDER BY id")
        .unwrap();
    q.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|p| serde_json::from_str::<Value>(&p.unwrap()).unwrap())
        .filter(|p| p["rule"] == "unpushed_head")
        .map(|p| p["head"].as_str().unwrap().to_string())
        .collect()
}

fn owed(w: &StateWriter) -> Vec<&'static str> {
    makiba::daemon::duties::read(w.conn())
        .unwrap()
        .into_iter()
        .map(|d| d.kind)
        .collect()
}

#[test]
fn a_held_push_opens_no_anomaly_and_no_duty_and_is_pushed_after_the_landing() {
    let (w, _dir, command) = scene();
    let mut a = Anomalies::new();
    // Well past the 10 minutes, while makibad holds the push.
    a.pass_at(&w, &ts(100 + 3000)).unwrap();
    assert_eq!(raised(&w), Vec::<String>::new());
    assert_eq!(owed(&w), Vec::<&str>::new());
    // The landing resumes it; within the bound the push runs and nothing opens.
    event(&w, "push_resumes", 3200, json!({"command": command}));
    a.pass_at(&w, &ts(3200 + 5)).unwrap();
    assert_eq!(raised(&w), Vec::<String>::new());
    assert_eq!(owed(&w), Vec::<&str>::new());
    // It goes.
    event(
        &w,
        "branch_pushed",
        3210,
        json!({"branch": "b", "head": H1}),
    );
    w.conn()
        .execute(
            "UPDATE commands SET status = 'done' WHERE id = ?1",
            [command],
        )
        .unwrap();
    a.pass_at(&w, &ts(3210 + 5000)).unwrap();
    assert_eq!(raised(&w), Vec::<String>::new());
    assert_eq!(owed(&w), Vec::<&str>::new());
}

#[test]
fn a_push_not_gone_a_bound_after_the_landing_is_told_with_its_cause() {
    let (w, _dir, command) = scene();
    let mut a = Anomalies::new();
    event(&w, "push_resumes", 3200, json!({"command": command}));
    a.pass_at(&w, &ts(3200 + 599)).unwrap();
    assert_eq!(raised(&w), Vec::<String>::new());
    a.pass_at(&w, &ts(3200 + 601)).unwrap();
    assert_eq!(raised(&w), [H1.to_string()]);
    let body: String = w
        .conn()
        .query_row(
            "SELECT body FROM messages WHERE body LIKE 'Anomaly unpushed_head%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(body.contains("held") && body.contains("landing"), "{body}");
}
