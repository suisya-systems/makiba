//! Issue 1743: the person's messages to the secretary keep their order when one of them is past the
//! ten minutes a message waits for the secretary's turn to end: a cancellation never overtakes the
//! instruction it cancels.

use makiba::daemon::delivery::{Channel, Delivery};
use makiba::db::writer::{NewEvent, StateWriter};
use rusqlite::params;
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Recording(Arc<Mutex<Vec<String>>>);

impl Channel for Recording {
    fn reaches(&self, _recipient: &str) -> bool {
        true
    }

    fn push(&self, _recipient: &str, text: &str) -> Result<(), String> {
        self.0.lock().unwrap().push(text.to_string());
        Ok(())
    }
}

#[test]
fn the_persons_messages_go_in_their_order_across_the_ten_minutes() {
    let tmp = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
    let is = |state: &str| {
        let payload = json!({"role": "secretary", "state": state});
        w.append_event(&NewEvent {
            kind: "terminal_status",
            payload: Some(&payload),
            ..Default::default()
        })
        .unwrap();
    };
    is("idle");
    for (sender, body, minutes) in [
        ("w-t1", "report", 12),
        ("person", "do it", 11),
        ("person", "do not", 1),
    ] {
        let event = w
            .append_event(&NewEvent {
                kind: "message_sent",
                actor: Some(sender),
                ..Default::default()
            })
            .unwrap();
        let c = w.conn();
        c.execute(
            "UPDATE events SET occurred_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?2)
             WHERE id = ?1",
            params![event, format!("-{minutes} minutes")],
        )
        .unwrap();
        c.execute(
            "INSERT INTO messages (event_id, sender, recipient, kind, body)
             VALUES (?1, ?2, 'secretary', 'message', ?3)",
            params![event, sender, body],
        )
        .unwrap();
        c.execute(
            "INSERT INTO event_deliveries (source_event_id, recipient, status, attempt)
             VALUES (?1, 'secretary', 'pending', 0)",
            [event],
        )
        .unwrap();
    }
    let pushes: Arc<Mutex<Vec<String>>> = Arc::default();
    let mut delivery = Delivery::new(Box::new(Recording(Arc::clone(&pushes))))
        .with_window(Duration::from_secs(600))
        .with_pass_budget(Duration::MAX);
    let mut pass = || {
        pushes.lock().unwrap().clear();
        delivery.pass(&w).unwrap();
        let texts = pushes.lock().unwrap();
        texts
            .iter()
            .map(|t| t.lines().nth(1).unwrap().to_string())
            .collect::<Vec<_>>()
    };
    // The older one goes first; the newer one waits for the turn it starts.
    assert_eq!(pass(), ["do it", "report"]);
    is("working");
    assert!(pass().is_empty());
    is("idle");
    assert_eq!(pass(), ["do not"]);
}
