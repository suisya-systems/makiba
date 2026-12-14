//! Issue 2038: a turn opened by a channel notice is not read as asking the question of the turn
//! before it.
//!
//! Claude Code writes such a notice as an `isMeta` user line, which is not a prompt line, so no
//! prompt separates the final words of the turn before from this turn's. The words of a turn are
//! those written after the previous turn's end.
//!
//! No makibad runs: the passes are called in this process on a scratch `state.db`, the door is
//! called as the secretary's tool, and the conversation is a transcript file this test writes in
//! Claude Code's form, read by `claude_code::transcript_lines`.

use makiba::agents::claude_code::transcript_lines;
use makiba::base::stub::Stub;
use makiba::daemon::anomalies::Anomalies;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::unasked::SecretaryTurns;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const SPAWN: &str = "sp1";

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

    /// Add an entry asking `question` and escalate it.
    fn put(&self, question: &str) {
        let call = |args: Value| {
            self.door
                .handle(Some(&self.key), "pending", args, None, true)
                .unwrap()
        };
        let id = call(json!({"action": "add", "task": "t1", "question": question,
                             "background": "b", "if_yes": "y", "if_no": "n",
                             "recommend": "r", "why": "w"}))["id"]
            .as_i64()
            .unwrap();
        call(json!({"action": "escalate", "id": id}));
    }

    fn line(&self, v: Value) {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.transcript)
            .unwrap();
        writeln!(f, "{v}").unwrap();
    }

    /// A channel notice that reaches the secretary.
    fn notice(&self, at: i64) {
        self.line(json!({"type": "user", "isMeta": true, "timestamp": iso(at),
                         "message": {"role": "user", "content": "<channel>a report</channel>"}}));
    }

    /// The secretary's own words.
    fn say(&self, at: i64, text: &str) {
        self.line(json!({"type": "assistant", "timestamp": iso(at),
                         "message": {"content": [{"type": "text", "text": text}]}}));
    }

    fn turn_end(&mut self, turn: i64, at: i64) {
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
        self.turns.pass(&self.w).unwrap();
        self.anomalies.pass_at(&self.w, &iso(now_ms())).unwrap();
    }

    /// The questions of the raised `unasked_question` anomalies, oldest first.
    fn raised(&self) -> Vec<String> {
        self.w
            .conn()
            .prepare(
                "SELECT json_extract(payload_json, '$.about.question') FROM events
                 WHERE kind = 'anomaly_raised'
                   AND json_extract(payload_json, '$.rule') = 'unasked_question' ORDER BY id",
            )
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// Turn 1: a notice, a question with its entry added and escalated, and the final words that
    /// ask it. It ends at `t + 1500`.
    fn asked_with_an_entry(&mut self, t: i64) {
        self.notice(t - 4000);
        self.put("Merge #12?");
        self.say(t + 1000, "Shall I merge #12?");
        self.turn_end(1, t + 1500);
        assert_eq!(self.raised(), Vec::<String>::new());
    }
}

#[test]
fn a_turn_after_a_notice_does_not_ask_the_question_of_the_turn_before() {
    let mut o = Org::new();
    let t = now_ms();
    o.asked_with_an_entry(t);
    o.notice(t + 2000);
    o.say(t + 3000, "Noted. I wait for your answer.");
    o.turn_end(2, t + 3500);

    assert_eq!(o.raised(), Vec::<String>::new());
}

#[test]
fn a_turn_after_a_notice_is_reported_with_its_own_question() {
    let mut o = Org::new();
    let t = now_ms();
    o.asked_with_an_entry(t);
    o.notice(t + 2000);
    o.say(t + 3000, "Shall I also close #13?");
    o.turn_end(2, t + 3500);

    assert_eq!(o.raised(), ["Shall I also close #13?"]);
}
