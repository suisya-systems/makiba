//! Issue 2157: a turn opened by a channel notice counts its own pending calls, not those of the
//! turns before it.
//!
//! Claude Code writes such a notice as an `isMeta` user line. It starts a turn as a typed prompt
//! does, so the last typed prompt before it does not start the turn's calls.
//!
//! No makibad runs: the passes are called in this process on a scratch `state.db`, the door is
//! called as the secretary's tool, and the conversation is a transcript file this test writes in
//! Claude Code's form, read by `claude_code::transcript_lines`.

use makiba::agents::Said;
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

    /// A prompt the person typed.
    fn prompt(&self, at: i64, text: &str) {
        self.line(json!({"type": "user", "timestamp": iso(at),
                         "message": {"role": "user", "content": text}}));
    }

    /// A channel notice that reaches the secretary, or another `isMeta` user line.
    fn notice(&self, at: i64) {
        self.line(json!({"type": "user", "isMeta": true, "timestamp": iso(at),
                         "message": {"role": "user", "content": "<channel>a report</channel>"}}));
    }

    /// The secretary's own words.
    fn say(&self, at: i64, text: &str) {
        self.line(json!({"type": "assistant", "timestamp": iso(at),
                         "message": {"content": [{"type": "text", "text": text}]}}));
    }

    /// A tool call of the secretary's and its result.
    fn tool(&self, at: i64) {
        self.line(json!({"type": "assistant", "timestamp": iso(at),
                         "message": {"content": [{"type": "tool_use", "id": "u",
                                                  "name": "pending", "input": {}}]}}));
        self.line(json!({"type": "user", "timestamp": iso(at),
                         "message": {"role": "user",
                                     "content": [{"type": "tool_result", "tool_use_id": "u",
                                                  "content": "ok"}]}}));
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
}

/// A typed prompt, then two turns that notices open: the first has its pending calls, the second
/// asks with none.
#[test]
fn a_question_of_a_notice_turn_with_no_call_is_reported_after_a_turn_that_had_one() {
    let mut o = Org::new();
    let t = now_ms();
    o.prompt(t - 8000, "Watch the workers");
    o.say(t - 7000, "Watching.");
    o.turn_end(1, t - 6000);
    o.notice(t - 4000);
    o.tool(t - 3000);
    o.put("Merge #12?");
    o.say(t + 1000, "Shall I merge #12?");
    o.turn_end(2, t + 1500);
    assert_eq!(o.raised(), Vec::<String>::new());
    o.notice(t + 2000);
    o.say(t + 3000, "Shall I also close #13?");
    o.turn_end(3, t + 3500);

    assert_eq!(o.raised(), ["Shall I also close #13?"]);
}

/// The turn before ended on a tool call, with no words of its own.
#[test]
fn a_notice_turn_does_not_count_the_call_of_a_turn_that_ended_on_a_tool() {
    let mut o = Org::new();
    let t = now_ms();
    o.prompt(t - 8000, "Watch the workers");
    o.put("Merge #12?");
    o.tool(t - 3000);
    o.turn_end(1, t + 1500);
    o.notice(t + 2000);
    o.say(t + 3000, "Shall I also close #13?");
    o.turn_end(2, t + 3500);

    assert_eq!(o.raised(), ["Shall I also close #13?"]);
}

/// The end of the turn before is recorded late, after this turn's call: the call is still this
/// turn's.
#[test]
fn a_notice_turn_counts_its_call_made_before_a_late_end_of_the_turn_before() {
    let mut o = Org::new();
    let t = now_ms();
    o.notice(t - 6000);
    o.say(t - 5000, "Noted.");
    o.notice(t - 4000);
    o.tool(t - 3000);
    o.put("Merge #12?");
    o.turn_end(1, t + 1000);
    o.say(t + 2000, "Shall I merge #12?");
    o.turn_end(2, t + 2500);

    assert_eq!(o.raised(), Vec::<String>::new());
}

/// A notice that reaches the secretary during its turn, after a call: the call is the turn's.
#[test]
fn an_entry_added_before_a_notice_that_reached_the_turn_counts_for_it() {
    let mut o = Org::new();
    let t = now_ms();
    o.prompt(t - 4000, "Is #12 ready");
    o.put("Merge #12?");
    o.tool(t - 3000);
    o.notice(t + 2000);
    o.say(t + 3000, "Shall I merge #12?");
    o.turn_end(1, t + 3500);

    assert_eq!(o.raised(), Vec::<String>::new());
}

/// An `isMeta` line written right after a prompt (what a typed prompt attaches) is part of that
/// prompt: the words of the turn are still closed by the next turn's prompt, not by it.
#[test]
fn a_meta_line_right_after_a_prompt_is_part_of_it() {
    let o = Org::new();
    let t = now_ms();
    o.prompt(t, "Look at this picture");
    o.notice(t);
    o.say(t + 1000, "Seen.");

    let lines = transcript_lines(&o.transcript).unwrap();
    let what: Vec<Said> = lines.into_iter().map(|l| l.what).collect();
    assert_eq!(what, [Said::Prompt, Said::Text("Seen.".into())]);
}
