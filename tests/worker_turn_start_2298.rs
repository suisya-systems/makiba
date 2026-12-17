//! Issue 2298 leaves pushes to a worker as they were: a turn start of the launch the push went to
//! confirms it, and one of another launch does not. The cases that checked that rule end to end
//! were the secretary's, which now confirms by evidence; these keep it checked for a worker.
//!
//! No daemon and no base: the records are written into a fresh database, and delivery gets a
//! channel that accepts every push.

use makiba::daemon::delivery::{Channel, Delivery};
use makiba::db::writer::{NewEvent, StateWriter};
use serde_json::json;

struct Accepting;

impl Channel for Accepting {
    fn reaches(&self, _recipient: &str) -> bool {
        true
    }
    fn push(&self, _recipient: &str, _text: &str) -> Result<(), String> {
        Ok(())
    }
}

/// A worker `w-t1` whose key row is launch `spawn`, that is `idle`, and one message to it.
fn worker_with_a_message(w: &StateWriter, spawn: &str) -> i64 {
    w.conn()
        .execute(
            "INSERT INTO agents (agent_id, role, key_sha256, spawn_id)
             VALUES ('w-t1', 'worker', 'key-w', ?1)",
            [spawn],
        )
        .unwrap();
    worker_is(w, spawn, "idle");
    let sent = w
        .append_event(&NewEvent {
            kind: "message_sent",
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO messages (event_id, sender, recipient, kind, body)
             VALUES (?1, 'secretary', 'w-t1', 'message', 'x')",
            [sent],
        )
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO event_deliveries (source_event_id, recipient) VALUES (?1, 'w-t1')",
            [sent],
        )
        .unwrap();
    sent
}

fn worker_is(w: &StateWriter, spawn: &str, state: &str) {
    let payload = json!({"role": "worker", "task_id": "t1", "spawn_id": spawn, "state": state});
    w.append_event(&NewEvent {
        kind: "terminal_status",
        actor: Some("makibad"),
        payload: Some(&payload),
        ..Default::default()
    })
    .unwrap();
}

fn status(w: &StateWriter, sent: i64) -> String {
    w.conn()
        .query_row(
            "SELECT status FROM event_deliveries WHERE source_event_id = ?1",
            [sent],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn a_push_to_an_idle_worker_is_confirmed_by_a_turn_start_of_its_launch() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    let sent = worker_with_a_message(&w, "s1");
    let mut d = Delivery::new(Box::new(Accepting));
    d.pass(&w).unwrap();
    assert_eq!(status(&w, sent), "pending");
    worker_is(&w, "s1", "working");
    d.pass(&w).unwrap();
    assert_eq!(status(&w, sent), "delivered");
}

#[test]
fn a_push_to_a_worker_is_not_confirmed_by_a_turn_start_of_another_launch() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    let sent = worker_with_a_message(&w, "s1");
    let mut d = Delivery::new(Box::new(Accepting));
    d.pass(&w).unwrap();
    worker_is(&w, "old", "working");
    d.pass(&w).unwrap();
    assert_eq!(
        status(&w, sent),
        "pending",
        "the push was confirmed by another launch"
    );
}
