//! Issue 2029: a question whose pending entry was added in the same turn is not reported as
//! unasked, and an anomaly already raised is cleared by naming the turn on the entry that holds
//! the question.
//!
//! The turn is bounded by the previous turn's end, so a message that reaches the secretary during
//! its turn (a prompt line in the conversation) does not move the entries added before it out of
//! the turn. After an `unasked_question` is raised, `pending escalate` (by the entry's number) or
//! `add` (with the same question, or one of the same stop) with `covers` naming the turn links the
//! entry to it and clears the anomaly, instead of refusing or making a second entry.
//!
//! No makibad runs: the passes are called in this process on a scratch `state.db`, the door is
//! called as the secretary's tool, and the conversation is a transcript file this test writes in
//! Claude Code's form, read by `claude_code::transcript_lines`.

use makiba::agents::claude_code::transcript_lines;
use makiba::base::stub::Stub;
use makiba::daemon::anomalies::Anomalies;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::unasked::SecretaryTurns;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const SPAWN: &str = "sp1";
const QUESTION: &str = "Shall I merge #12?";

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// `ms` as the database and Claude Code write a time.
fn iso(ms: i64) -> String {
    rusqlite::Connection::open_in_memory()
        .unwrap()
        .query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%S', ?1 / 1000, 'unixepoch') || printf('.%03dZ', ?1 % 1000)",
            [ms],
            |r| r.get(0),
        )
        .unwrap()
}

struct Org {
    _tmp: tempfile::TempDir,
    transcript: PathBuf,
    w: StateWriter,
    door: Door,
    key: String,
    turns: SecretaryTurns,
    anomalies: Anomalies,
}

impl Org {
    /// Run `t1` in use, the secretary's key (its terminal `SPAWN`, launched a minute ago), and an
    /// empty transcript.
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let transcript = tmp.path().join("conversation.jsonl");
        std::fs::write(&transcript, "").unwrap();
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let key = issue_key(&w, Role::Secretary, "secretary", None, Some(SPAWN)).unwrap();
        w.conn()
            .execute(
                "UPDATE agents SET created_at = ?1 WHERE spawn_id = ?2",
                rusqlite::params![iso(now_ms() - 60_000), SPAWN],
            )
            .unwrap();
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        let path = transcript.clone();
        let session = makiba::agents::session_id(SPAWN);
        let turns = SecretaryTurns::with_reader(
            tmp.path().join("secretary"),
            Box::new(move |_: &Path, s: &str| {
                (s == session).then(|| transcript_lines(&path)).flatten()
            }),
        );
        Org {
            _tmp: tmp,
            transcript,
            w,
            door,
            key,
            turns,
            anomalies: Anomalies::new(),
        }
    }

    fn call(&self, args: Value) -> Response {
        self.door
            .handle(Some(&self.key), "pending", args, None, true)
    }

    fn add_args(question: &str) -> Value {
        json!({"action": "add", "task": "t1", "question": question, "background": "b",
               "if_yes": "y", "if_no": "n", "recommend": "r", "why": "w"})
    }

    /// Add an entry asking `question` and escalate it; its number.
    fn put(&self, args: Value) -> i64 {
        let id = self.call(args).unwrap()["id"].as_i64().unwrap();
        self.call(json!({"action": "escalate", "id": id})).unwrap();
        id
    }

    /// A line of the secretary's conversation: a prompt (also a message that reaches it during a
    /// turn) or its own words.
    fn say(&self, at: i64, prompt: bool, text: &str) {
        let v = if prompt {
            json!({"type": "user", "timestamp": iso(at),
                   "message": {"role": "user", "content": text}})
        } else {
            json!({"type": "assistant", "timestamp": iso(at),
                   "message": {"content": [{"type": "text", "text": text}]}})
        };
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.transcript)
            .unwrap();
        writeln!(f, "{v}").unwrap();
    }

    fn turn_end(&self, turn: i64, at: i64) {
        self.w
            .append_event(&NewEvent {
                kind: "terminal_turn",
                actor: Some("makibad"),
                payload: Some(
                    &json!({"role": "secretary", "spawn_id": SPAWN, "turn": turn,
                                      "task_id": null}),
                ),
                occurred_at: Some(&iso(at)),
                ..Default::default()
            })
            .unwrap();
    }

    fn pass(&mut self) {
        self.turns.pass(&self.w).unwrap();
        self.anomalies.pass_at(&self.w, &iso(now_ms())).unwrap();
    }

    /// How many `kind` events the rule `unasked_question` has.
    fn events(&self, kind: &str) -> usize {
        let n: i64 = self
            .w
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM events WHERE kind = ?1
                   AND json_extract(payload_json, '$.rule') = 'unasked_question'",
                [kind],
                |r| r.get(0),
            )
            .unwrap();
        n as usize
    }

    fn entries(&self) -> i64 {
        self.w
            .conn()
            .query_row("SELECT COUNT(*) FROM pending", [], |r| r.get(0))
            .unwrap()
    }

    /// Turn 1 asks `QUESTION` with no pending call, and its anomaly is raised.
    fn raise(&mut self) {
        let t = now_ms();
        self.say(t - 4000, true, "Is #12 ready");
        self.say(t - 1000, false, QUESTION);
        self.turn_end(1, t - 500);
        self.pass();
        assert_eq!(self.events("anomaly_raised"), 1);
        assert_eq!(self.events("anomaly_cleared"), 0);
    }

    /// The next pass clears the raised anomaly.
    fn cleared(&mut self) {
        self.pass();
        assert_eq!(self.events("anomaly_cleared"), 1);
        assert_eq!(self.events("anomaly_raised"), 1);
    }
}

#[test]
fn an_entry_added_before_a_message_that_reached_the_turn_counts_for_it() {
    let mut o = Org::new();
    let t = now_ms();
    o.say(t - 4000, true, "Is #12 ready");
    o.put(Org::add_args("Merge #12?"));
    // The person's answer, or a notice of makibad's, reaches the secretary during its turn.
    o.say(t + 2000, true, "A notice for you");
    o.say(t + 3000, false, QUESTION);
    o.turn_end(1, t + 3500);
    o.pass();

    assert_eq!(o.events("anomaly_raised"), 0);
}

#[test]
fn an_entry_of_the_turn_before_does_not_count_for_a_turn() {
    let mut o = Org::new();
    let t = now_ms();
    o.say(t - 4000, true, "Is #11 ready");
    o.put(Org::add_args("Merge #11?"));
    o.say(t + 1000, false, "Asked about #11.");
    o.turn_end(1, t + 1500);
    o.pass();
    o.say(t + 2000, true, "And #12");
    o.say(t + 2500, true, "A notice for you");
    o.say(t + 3000, false, QUESTION);
    o.turn_end(2, t + 3500);
    o.pass();

    assert_eq!(o.events("anomaly_raised"), 1);
}

#[test]
fn escalate_with_covers_on_an_escalated_entry_clears_the_raised_anomaly() {
    let mut o = Org::new();
    o.raise();
    let id = o.put(Org::add_args("Merge #12?"));
    o.pass();
    assert_eq!(o.events("anomaly_cleared"), 0);

    let got = o
        .call(json!({"action": "escalate", "id": id, "covers": "sp1#1"}))
        .unwrap();
    assert_eq!(got["id"], id, "{got}");
    assert_eq!(got["status"], "escalated", "{got}");
    assert_eq!(o.entries(), 1);
    o.cleared();
}

#[test]
fn escalate_with_covers_on_an_answered_entry_clears_the_raised_anomaly() {
    let mut o = Org::new();
    o.raise();
    let id = o.put(Org::add_args("Merge #12?"));
    o.w.conn()
        .execute(
            "UPDATE pending SET status = 'answered', answer = 'yes' WHERE id = ?1",
            [id],
        )
        .unwrap();

    let got = o
        .call(json!({"action": "escalate", "id": id, "covers": "sp1#1"}))
        .unwrap();
    assert_eq!(got["status"], "answered", "{got}");
    o.cleared();
}

#[test]
fn add_with_covers_of_an_escalated_question_links_it_and_makes_no_entry() {
    let mut o = Org::new();
    o.raise();
    let id = o.put(Org::add_args("Merge #12?"));
    let mut args = Org::add_args("Merge #12?");
    args["covers"] = json!("sp1#1");

    let got = o.call(args).unwrap();
    assert_eq!(got["id"], id, "{got}");
    assert_eq!(got["status"], "escalated", "{got}");
    assert_eq!(o.entries(), 1);
    o.cleared();
}

#[test]
fn add_with_covers_of_the_same_stop_links_the_entry_instead_of_refusing() {
    let mut o = Org::new();
    o.raise();
    let mut first = Org::add_args("Design A?");
    first["stop_line"] = json!("budget");
    let id = o.put(first);
    let mut args = Org::add_args("Design A, asked again?");
    args["stop_line"] = json!("budget");
    // Without covers the person is still asked once.
    assert_eq!(o.call(args.clone()).unwrap_err().kind, ErrorKind::Conflict);
    args["covers"] = json!("sp1#1");

    let got = o.call(args).unwrap();
    assert_eq!(got["id"], id, "{got}");
    assert_eq!(o.entries(), 1);
    o.cleared();
}

#[test]
fn covers_links_nothing_without_a_raised_anomaly_or_on_a_withdrawn_entry() {
    let mut o = Org::new();
    let id = o.put(Org::add_args("Merge #12?"));
    let escalate = json!({"action": "escalate", "id": id, "covers": "sp1#1"});
    assert_eq!(
        o.call(escalate.clone()).unwrap_err().kind,
        ErrorKind::Conflict
    );

    o.raise();
    o.call(json!({"action": "withdraw", "id": id})).unwrap();
    assert_eq!(o.call(escalate).unwrap_err().kind, ErrorKind::Conflict);
    o.pass();
    assert_eq!(o.events("anomaly_cleared"), 0);
}
