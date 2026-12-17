//! Issue 2298: a push to the secretary is confirmed delivered only by evidence of that message in
//! the secretary's conversation, not by a turn that starts for another cause; a push with no
//! evidence within `EVIDENCE_FOR` (120 s) is pushed again once, then left for the box.
//!
//! Everything runs in this process: a `Delivery` driven pass by pass on a fresh state database,
//! a channel that accepts every push and notes it, a clock the test moves, and a reader of the
//! conversation that is a map the test fills (spawn -> the message ids shown, with their times).
//! The last part reads a transcript file the test writes, built on one real channel notice line
//! of a secretary's conversation (tests/fixtures/channel_notice_line_2298.json).

use makiba::agents::Seen;
use makiba::agents::claude_code::message_ids_at;
use makiba::daemon::delivery::{Channel, Delivery};
use makiba::daemon::inbox::inbox;
use makiba::db::writer::{NewEvent, StateWriter};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The launch identity of the secretary's terminal in these tests.
const S: &str = "spawn-s";

type Shown = Arc<Mutex<HashMap<Option<String>, Vec<Seen>>>>;

/// A channel that reaches everyone and notes what it is asked to push.
struct Noting(Arc<Mutex<Vec<(String, String)>>>);

impl Channel for Noting {
    fn reaches(&self, _recipient: &str) -> bool {
        true
    }
    fn push(&self, recipient: &str, text: &str) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .push((recipient.to_string(), text.to_string()));
        Ok(())
    }
}

struct Org {
    _tmp: tempfile::TempDir,
    w: StateWriter,
    pushes: Arc<Mutex<Vec<(String, String)>>>,
    ahead: Arc<Mutex<Duration>>,
    shown: Shown,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        // The secretary's launch: its key row carries the launch identity `S`.
        w.conn()
            .execute(
                "INSERT INTO agents (agent_id, role, key_sha256, created_at)
                 VALUES ('secretary', 'secretary', 'key-s', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                [],
            )
            .unwrap();
        w.conn()
            .execute(
                "UPDATE agents SET spawn_id = ?1 WHERE key_sha256 = 'key-s'",
                [S],
            )
            .unwrap();
        Org {
            _tmp: tmp,
            w,
            pushes: Arc::default(),
            ahead: Arc::default(),
            shown: Arc::default(),
        }
    }

    fn delivery(&self) -> Delivery {
        let ahead = Arc::clone(&self.ahead);
        let shown = Arc::clone(&self.shown);
        Delivery::new(Box::new(Noting(Arc::clone(&self.pushes))))
            .with_clock(Box::new(move || SystemTime::now() + *ahead.lock().unwrap()))
            .with_seen(Box::new(move |spawn| {
                shown
                    .lock()
                    .unwrap()
                    .get(&spawn.map(str::to_string))
                    .cloned()
            }))
    }

    /// Move the delivery's clock on.
    fn advance(&self, secs: u64) {
        *self.ahead.lock().unwrap() += Duration::from_secs(secs);
    }

    /// The delivery's clock now, `offset` seconds from it, as the conversation writes a time.
    fn at(&self, offset: f64) -> String {
        let now = (SystemTime::now() + *self.ahead.lock().unwrap())
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        self.w
            .conn()
            .query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1, 'unixepoch')",
                [now + offset],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The conversation of launch `spawn` shows message `id`, written at `at`.
    fn show(&self, spawn: &str, id: i64, at: String) {
        self.shown
            .lock()
            .unwrap()
            .entry(Some(spawn.to_string()))
            .or_default()
            .push(Seen { id, at });
    }

    /// The monitor's record of the secretary's terminal of launch `S`.
    fn secretary_is(&self, state: &str) {
        self.status(json!({"task_id": null, "role": "secretary", "spawn_id": S, "state": state}));
    }

    fn worker_is(&self, task: &str, state: &str) {
        self.status(json!({"task_id": task, "role": "worker", "spawn_id": null, "state": state}));
    }

    fn status(&self, payload: Value) {
        self.w
            .append_event(&NewEvent {
                kind: "terminal_status",
                actor: Some("makibad"),
                payload: Some(&payload),
                ..Default::default()
            })
            .unwrap();
    }

    /// A stored message and its `pending` row, as `send` leaves them; `held` as Issue 1555 marks
    /// a message that asks nothing. Returns the message id.
    fn message(&self, sender: &str, recipient: &str, body: &str, held: bool) -> i64 {
        let payload = json!({"held": held});
        let event = self
            .w
            .append_event(&NewEvent {
                kind: "message_sent",
                actor: Some(sender),
                payload: Some(&payload),
                ..Default::default()
            })
            .unwrap();
        let c = self.w.conn();
        c.execute(
            "INSERT INTO messages (event_id, sender, recipient, kind, body)
             VALUES (?1, ?2, ?3, 'message', ?4)",
            params![event, sender, recipient, body],
        )
        .unwrap();
        c.execute(
            "INSERT INTO event_deliveries (source_event_id, recipient, status, attempt)
             VALUES (?1, ?2, 'pending', 0)",
            params![event, recipient],
        )
        .unwrap();
        c.query_row(
            "SELECT id FROM messages WHERE event_id = ?1",
            [event],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// The status and attempt count of message `id`'s one delivery.
    fn row(&self, id: i64) -> (String, i64) {
        self.w
            .conn()
            .query_row(
                "SELECT d.status, d.attempt FROM messages m JOIN event_deliveries d
                   ON d.source_event_id = m.event_id AND d.recipient = m.recipient
                 WHERE m.id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    /// How many pushes carried message `id`'s wrapper.
    fn pushes_of(&self, id: i64) -> usize {
        let tag = format!("id=\"{id}\">");
        self.pushes
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, text)| text.contains(&tag))
            .count()
    }

    fn box_of(&self, who: &str) -> Vec<i64> {
        inbox(&self.w, who)
            .unwrap()
            .messages
            .iter()
            .map(|m| m.id)
            .collect()
    }
}

// ---- confirmation ------------------------------------------------------------------------------

#[test]
fn a_turn_started_for_another_cause_does_not_confirm_a_push_to_the_secretary() {
    let org = Org::new();
    org.secretary_is("idle");
    let id = org.message("w-t1", "secretary", "the report", false);
    let mut d = org.delivery();
    d.pass(&org.w).unwrap();
    assert_eq!(org.pushes_of(id), 1);
    // A turn starts at once, for another cause: the conversation shows another message only.
    org.secretary_is("working");
    org.show(S, id + 1000, org.at(1.0));
    for _ in 0..3 {
        org.advance(2);
        d.pass(&org.w).unwrap();
    }
    assert_eq!(org.row(id), ("pending".to_string(), 1));
    assert_eq!(org.box_of("secretary"), [id], "the box still gives it");
}

#[test]
fn a_push_whose_id_the_conversation_shows_after_the_push_is_confirmed() {
    let org = Org::new();
    org.secretary_is("idle");
    let id = org.message("w-t1", "secretary", "the report", false);
    let mut d = org.delivery();
    d.pass(&org.w).unwrap();
    org.show(S, id, org.at(1.0));
    org.advance(2);
    d.pass(&org.w).unwrap();
    assert_eq!(org.row(id).0, "delivered");
    org.advance(121);
    d.pass(&org.w).unwrap();
    d.pass(&org.w).unwrap();
    assert_eq!(
        org.pushes_of(id),
        1,
        "a confirmed message is not pushed again"
    );
    assert!(org.box_of("secretary").is_empty());
}

#[test]
fn evidence_written_before_the_push_does_not_confirm() {
    let org = Org::new();
    org.secretary_is("idle");
    let id = org.message("w-t1", "secretary", "the report", false);
    org.show(S, id, org.at(-5.0));
    let mut d = org.delivery();
    d.pass(&org.w).unwrap();
    for _ in 0..3 {
        org.advance(2);
        d.pass(&org.w).unwrap();
    }
    assert_eq!(org.row(id), ("pending".to_string(), 1));
}

#[test]
fn only_the_messages_the_conversation_shows_are_confirmed() {
    let org = Org::new();
    org.secretary_is("idle");
    let held = org.message("w-t1", "secretary", "my plan", true);
    let next = org.message("w-t1", "secretary", "a question", false);
    let mut d = org.delivery();
    d.pass(&org.w).unwrap();
    {
        let pushes = org.pushes.lock().unwrap();
        assert_eq!(pushes.len(), 1, "one push carries both: {pushes:?}");
    }
    assert_eq!(org.pushes_of(held), 1);
    assert_eq!(org.pushes_of(next), 1);
    org.show(S, next, org.at(1.0));
    org.advance(2);
    d.pass(&org.w).unwrap();
    assert_eq!(org.row(next).0, "delivered");
    assert_eq!(org.row(held), ("pending".to_string(), 1));
}

#[test]
fn evidence_written_after_the_turn_start_still_confirms() {
    let org = Org::new();
    org.secretary_is("idle");
    let id = org.message("w-t1", "secretary", "the report", false);
    let mut d = org.delivery();
    d.pass(&org.w).unwrap();
    org.secretary_is("working");
    org.advance(2);
    d.pass(&org.w).unwrap();
    assert_eq!(
        org.row(id).0,
        "pending",
        "the turn start alone confirms nothing"
    );
    // The notice reaches the conversation after the turn started.
    org.show(S, id, org.at(1.0));
    org.advance(2);
    d.pass(&org.w).unwrap();
    assert_eq!(org.row(id).0, "delivered");
}

#[test]
fn evidence_of_another_launch_does_not_confirm() {
    let org = Org::new();
    org.secretary_is("idle");
    let id = org.message("w-t1", "secretary", "the report", false);
    let mut d = org.delivery();
    d.pass(&org.w).unwrap();
    org.show("spawn-other", id, org.at(1.0));
    for _ in 0..3 {
        org.advance(2);
        d.pass(&org.w).unwrap();
    }
    assert_eq!(org.row(id), ("pending".to_string(), 1));
    assert_eq!(org.box_of("secretary"), [id]);
}

#[test]
fn a_push_made_while_the_secretary_works_is_confirmed_by_its_evidence() {
    let org = Org::new();
    org.secretary_is("working");
    let id = org.message("w-t1", "secretary", "while you work", false);
    let mut d = org.delivery();
    d.pass(&org.w).unwrap();
    assert_eq!(
        org.pushes_of(id),
        1,
        "the channel reaches a working secretary"
    );
    org.show(S, id, org.at(1.0));
    org.advance(2);
    d.pass(&org.w).unwrap();
    assert_eq!(org.row(id).0, "delivered");
}

// ---- the push again ----------------------------------------------------------------------------

#[test]
fn an_unconfirmed_push_to_the_secretary_is_pushed_again_once() {
    let org = Org::new();
    org.secretary_is("idle");
    let id = org.message("w-t1", "secretary", "the report", false);
    let mut d = org.delivery();
    d.pass(&org.w).unwrap();
    org.advance(60);
    d.pass(&org.w).unwrap();
    assert_eq!(org.pushes_of(id), 1, "not again before 120 s");
    org.advance(61);
    d.pass(&org.w).unwrap();
    d.pass(&org.w).unwrap();
    assert_eq!(org.pushes_of(id), 2, "pushed again once after 120 s");
    assert_eq!(org.row(id), ("pending".to_string(), 2));
    org.advance(121);
    d.pass(&org.w).unwrap();
    org.advance(121);
    d.pass(&org.w).unwrap();
    assert_eq!(org.pushes_of(id), 2, "never a third time");
    assert_eq!(org.row(id), ("pending".to_string(), 2));
    assert_eq!(org.box_of("secretary"), [id], "then it is for the box");
}

#[test]
fn a_push_again_confirmed_by_its_evidence() {
    let org = Org::new();
    org.secretary_is("idle");
    let id = org.message("w-t1", "secretary", "the report", false);
    let mut d = org.delivery();
    d.pass(&org.w).unwrap();
    org.advance(121);
    d.pass(&org.w).unwrap();
    assert_eq!(org.pushes_of(id), 2);
    org.show(S, id, org.at(1.0));
    org.advance(2);
    d.pass(&org.w).unwrap();
    assert_eq!(org.row(id).0, "delivered");
}

#[test]
fn a_push_to_a_worker_is_not_pushed_again() {
    let org = Org::new();
    org.worker_is("t1", "idle");
    let id = org.message("secretary", "w-t1", "next step", false);
    let mut d = org.delivery();
    d.pass(&org.w).unwrap();
    org.advance(121);
    d.pass(&org.w).unwrap();
    org.advance(121);
    d.pass(&org.w).unwrap();
    assert_eq!(org.pushes_of(id), 1);
    assert_eq!(org.row(id), ("pending".to_string(), 1));
}

// ---- reading the conversation ------------------------------------------------------------------

/// The real channel notice line, as one secretary conversation holds it.
fn fixture() -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/channel_notice_line_2298.json");
    serde_json::from_str(std::fs::read_to_string(path).unwrap().trim()).unwrap()
}

/// The fixture line with `content` as its text.
fn notice(content: &str) -> Value {
    let mut v = fixture();
    v["message"]["content"] = json!(content);
    v
}

fn ids(lines: &[Value]) -> Vec<i64> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.jsonl");
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(&path, text).unwrap();
    message_ids_at(&path)
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect()
}

const CHANNEL: &str = "<channel source=\"makiba-channel\" sent_at=\"1797502761.147\">";

#[test]
fn the_real_notice_line_gives_its_message_id_and_time() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.jsonl");
    std::fs::write(&path, format!("{}\n", fixture())).unwrap();
    assert_eq!(
        message_ids_at(&path).unwrap(),
        [Seen {
            id: 22894,
            at: "2026-12-17T10:19:21.166Z".to_string()
        }]
    );
}

#[test]
fn every_message_of_a_notice_counts_and_nothing_in_the_duties_block() {
    let two = format!(
        "{CHANNEL}\n<makiba from=\"w-t1\" kind=\"report_start\" id=\"5\">\nplan\n</makiba>\n\
         <makiba from=\"w-t1\" kind=\"report_blocked\" id=\"6\">\nq\n</makiba>\n\
         <makiba from=\"makibad\" kind=\"duties\">\n<makiba from=\"x\" kind=\"y\" id=\"7\">\n</makiba>\n</channel>"
    );
    assert_eq!(ids(&[notice(&two)]), [5, 6]);
}

#[test]
fn only_a_channel_notice_of_the_main_chain_counts() {
    let one = format!(
        "{CHANNEL}\n<makiba from=\"w-t1\" kind=\"message\" id=\"8\">\nx\n</makiba>\n</channel>"
    );
    let mut typed = notice(&one);
    typed["isMeta"] = json!(false);
    let mut side = notice(&one);
    side["isSidechain"] = json!(true);
    let mut other = notice(&one);
    other["origin"]["kind"] = json!("task-notification");
    let mut result = notice(&one);
    result["message"]["content"] =
        json!([{"type": "tool_result", "tool_use_id": "t", "content": one}]);
    for line in [typed, side, other, result] {
        assert_eq!(
            ids(std::slice::from_ref(&line)),
            Vec::<i64>::new(),
            "{line}"
        );
    }
    // A body's escaped tag opens nothing.
    let escaped = format!(
        "{CHANNEL}\n<\\makiba from=\"w-t1\" kind=\"message\" id=\"9\">\nx\n</makiba>\n</channel>"
    );
    assert_eq!(ids(&[notice(&escaped)]), Vec::<i64>::new());
}

#[test]
fn a_notice_written_directly_after_a_typed_prompt_still_counts() {
    let one = format!(
        "{CHANNEL}\n<makiba from=\"w-t1\" kind=\"message\" id=\"10\">\nx\n</makiba>\n</channel>"
    );
    let mut prompt = fixture();
    prompt["isMeta"] = json!(false);
    prompt["origin"] = Value::Null;
    prompt["message"]["content"] = json!("a typed prompt");
    assert_eq!(ids(&[prompt, notice(&one)]), [10]);
}
