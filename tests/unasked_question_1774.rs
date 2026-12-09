//! Issue 1774: a question put to the person without a pending entry is caught outside the
//! secretary.
//!
//! makibad reads, once per secretary turn, the final words of the turn from its conversation
//! (`unasked::SecretaryTurns`), and raises `unasked_question` (`Anomalies`) when they ask and no
//! pending entry was added or escalated in the turn. `status` lists the open anomaly with the turn
//! and the question's first line, the screen model carries it, and the secretary is told to add the
//! entry. It clears only when a later pending call covers it (an add or escalate, or a
//! `not_pending`, naming the turn's key), and reads back the same after a restart.
//!
//! No makibad runs: the passes are called in this process on a scratch `state.db`, the door is
//! called as the secretary's tool, and the conversation is a transcript file this test writes in
//! Claude Code's form, read by `claude_code::transcript_lines`. Times are around the real clock,
//! since the door records its calls at the real time.

use makiba::agents::claude_code::transcript_lines;
use makiba::base::stub::Stub;
use makiba::daemon::anomalies::Anomalies;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::unasked::SecretaryTurns;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const SPAWN: &str = "sp1";
const QUESTION: &str = "Shall I merge #12?";
const WORDS_EN: &str = "The secretary asked you something with no question card";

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

/// What a transcript line says.
enum Line<'a> {
    Prompt(&'a str),
    Text(&'a str),
    Tool,
}

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    transcript: PathBuf,
    w: StateWriter,
    door: Door,
    key: String,
    turns: SecretaryTurns,
    anomalies: Anomalies,
}

/// A reader of the transcript at `path`, for the secretary's conversation of `SPAWN` only.
fn reader(path: &Path) -> makiba::daemon::unasked::Reader {
    let path = path.to_path_buf();
    let session = makiba::agents::session_id(SPAWN);
    Box::new(move |_folder: &Path, s: &str| {
        if s == session {
            transcript_lines(&path)
        } else {
            None
        }
    })
}

impl Org {
    /// Run `t1` in use, the secretary's key (its terminal `SPAWN`), and an empty transcript.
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
        // The secretary was launched a minute ago: its turns below come after its launch.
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
        let turns = SecretaryTurns::with_reader(tmp.path().join("secretary"), reader(&transcript));
        Org {
            _tmp: tmp,
            db,
            transcript,
            w,
            door,
            key,
            turns,
            anomalies: Anomalies::new(),
        }
    }

    /// As makibad after a restart: the passes' memory is gone.
    fn restart(&mut self) {
        self.turns = SecretaryTurns::with_reader(
            self._tmp.path().join("secretary"),
            reader(&self.transcript),
        );
        self.anomalies = Anomalies::new();
    }

    fn call(&self, verb: &str, args: Value) -> Response {
        self.door.handle(Some(&self.key), verb, args, None, true)
    }

    fn add(&self, question: &str, covers: Option<&str>) -> Value {
        let mut args = json!({"action": "add", "task": "t1", "question": question,
                              "background": "b", "if_yes": "y", "if_no": "n",
                              "recommend": "r", "why": "w"});
        if let Some(k) = covers {
            args["covers"] = json!(k);
        }
        self.call("pending", args).unwrap()
    }

    /// Lines of the secretary's conversation, written at the times given.
    fn say(&self, lines: &[(i64, Line)]) {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.transcript)
            .unwrap();
        for (at, line) in lines {
            let at = iso(*at);
            let v = match line {
                Line::Prompt(t) => json!({"type": "user", "timestamp": at,
                                          "message": {"role": "user", "content": t}}),
                Line::Text(t) => json!({"type": "assistant", "timestamp": at,
                                        "message": {"content": [{"type": "text", "text": t}]}}),
                Line::Tool => json!({"type": "assistant", "timestamp": at,
                                     "message": {"content": [{"type": "tool_use", "id": "x",
                                                              "name": "Bash", "input": {}}]}}),
            };
            writeln!(f, "{v}").unwrap();
        }
    }

    /// The end of the secretary's turn `turn`, as the monitor records it at `at`.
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

    /// One read pass and one anomaly pass, as one tick runs them.
    fn pass(&mut self) {
        self.turns.pass(&self.w).unwrap();
        self.anomalies.pass_at(&self.w, &iso(now_ms())).unwrap();
    }

    /// The payloads of the `kind` events of the rule `unasked_question`.
    fn events(&self, kind: &str) -> Vec<Value> {
        let mut q = self
            .w
            .conn()
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        q.query_map([kind], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str::<Value>(&p.unwrap()).unwrap())
            .filter(|p| p["rule"] == "unasked_question")
            .collect()
    }

    fn reads(&self) -> Vec<Value> {
        let mut q = self
            .w
            .conn()
            .prepare(
                "SELECT payload_json FROM events WHERE kind = 'secretary_turn_read' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str::<Value>(&p.unwrap()).unwrap())
            .collect()
    }

    /// The bodies of makibad's notices to the secretary.
    fn notices(&self) -> Vec<String> {
        let mut q = self
            .w
            .conn()
            .prepare(
                "SELECT body FROM messages WHERE recipient = 'secretary' AND kind = 'notice'
                 ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn status(&self) -> Value {
        makiba::status_local::read(&self.db).unwrap()
    }

    /// The open `unasked_question` entries of `status`.
    fn listed(&self) -> Vec<Value> {
        self.status()["anomalies"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|a| a["rule"] == "unasked_question")
            .collect()
    }

    /// The screen model's failure rows of kind `unasked_question`.
    fn screen_rows(&self) -> Vec<Value> {
        let m = screen::model(&self.status(), now_ms(), &Words::new("en"));
        let mut out = Vec::new();
        collect_rows(&m, &mut out);
        out
    }
}

/// Every object under `v` whose `kind` is `unasked_question` and that has a `reason`, once each
/// (a row is listed in `rows` and again in `shown`: only `rows` is taken).
fn collect_rows(v: &Value, out: &mut Vec<Value>) {
    match v {
        Value::Object(m) => {
            if m.get("kind") == Some(&json!("unasked_question")) && m.contains_key("reason") {
                if !out.contains(v) {
                    out.push(v.clone());
                }
                return;
            }
            for x in m.values() {
                collect_rows(x, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| collect_rows(x, out)),
        _ => {}
    }
}

/// Turn 1 asks `QUESTION` in its final words, with no pending call, and ends now.
fn asking_turn(o: &Org) -> i64 {
    let t = now_ms();
    o.say(&[
        (t - 4000, Line::Prompt("Is #12 ready")),
        (t - 3000, Line::Tool),
        (t - 2000, Line::Text("Merged #11.")),
        (
            t - 1000,
            Line::Text(&format!("{QUESTION}\nIt waits for you.")),
        ),
    ]);
    o.turn_end(1, t - 500);
    t
}

#[test]
fn a_question_with_no_pending_entry_raises_the_anomaly_that_status_and_the_screen_show() {
    let mut o = Org::new();
    asking_turn(&o);
    o.pass();

    let raised = o.events("anomaly_raised");
    assert_eq!(raised.len(), 1, "{raised:?} {:?}", o.reads());
    assert_eq!(raised[0]["turn_key"], "sp1#1", "{raised:?}");
    assert_eq!(raised[0]["about"]["question"], QUESTION, "{raised:?}");
    assert_eq!(raised[0]["about"]["turn"], 1, "{raised:?}");

    // The secretary is told, with the turn, the question and the call to make.
    let notices = o.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    for part in [
        "unasked_question",
        "sp1#1",
        QUESTION,
        "pending add",
        "not_pending",
    ] {
        assert!(notices[0].contains(part), "{part}: {}", notices[0]);
    }

    // status lists it with the turn and the question's first line.
    let listed = o.listed();
    assert_eq!(listed.len(), 1, "{}", o.status());
    assert_eq!(listed[0]["turn"], 1, "{listed:?}");
    assert_eq!(listed[0]["question"], QUESTION, "{listed:?}");
    assert!(listed[0]["turn_ended_at"].is_string(), "{listed:?}");
    assert_eq!(listed[0]["task_id"], Value::Null, "{listed:?}");

    // The screen model carries it as a failure with its words, the turn and the question.
    let rows = o.screen_rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["words"], WORDS_EN, "{rows:?}");
    assert_eq!(rows[0]["reason"], QUESTION, "{rows:?}");
    assert_eq!(rows[0]["turn"], 1, "{rows:?}");

    // Another pass changes nothing.
    o.pass();
    assert_eq!(o.events("anomaly_raised").len(), 1);
    assert_eq!(o.notices().len(), 1);
}

#[test]
fn the_same_turn_with_a_pending_add_and_escalate_raises_nothing() {
    let mut o = Org::new();
    let t = now_ms();
    o.say(&[(t - 4000, Line::Prompt("Is #12 ready"))]);
    let id = o.add("Merge #12?", None)["id"].clone();
    o.call("pending", json!({"action": "escalate", "id": id}))
        .unwrap();
    o.say(&[(t + 2000, Line::Tool), (t + 3000, Line::Text(QUESTION))]);
    o.turn_end(1, t + 3500);
    o.pass();

    assert_eq!(o.events("anomaly_raised"), Vec::<Value>::new());
    assert!(o.notices().is_empty(), "{:?}", o.notices());
    assert!(o.listed().is_empty(), "{}", o.status());
    let reads = o.reads();
    assert_eq!(reads.len(), 1, "{reads:?}");
    assert_eq!(reads[0]["question"], QUESTION, "{reads:?}");
    assert_eq!(reads[0]["pending_in_turn"], true, "{reads:?}");
}

#[test]
fn final_words_that_ask_nothing_raise_nothing() {
    let mut o = Org::new();
    let t = now_ms();
    o.say(&[
        (t - 3000, Line::Prompt("Merge #12")),
        (
            t - 1000,
            Line::Text("Merged #12. See https://x.example/a?b=1 and the flag `ok?`."),
        ),
    ]);
    o.turn_end(1, t - 500);
    o.pass();

    assert_eq!(o.events("anomaly_raised"), Vec::<Value>::new());
    assert!(o.listed().is_empty(), "{}", o.status());
    let reads = o.reads();
    assert_eq!(reads.len(), 1, "{reads:?}");
    assert_eq!(reads[0]["question"], Value::Null, "{reads:?}");
}

#[test]
fn an_open_anomaly_reads_back_the_same_after_a_restart() {
    let mut o = Org::new();
    let t = asking_turn(&o);
    o.pass();
    let before = o.listed();
    assert_eq!(before.len(), 1, "{}", o.status());

    // makibad restarts; the monitor records the current turn's end again.
    o.restart();
    o.turn_end(1, t + 1000);
    o.pass();
    assert_eq!(o.listed(), before, "{}", o.status());
    assert_eq!(o.events("anomaly_raised").len(), 1);
    assert_eq!(o.events("anomaly_cleared"), Vec::<Value>::new());
    assert_eq!(o.reads().len(), 1, "{:?}", o.reads());
    assert_eq!(o.notices().len(), 1, "{:?}", o.notices());
}

#[test]
fn a_record_of_the_turn_before_written_again_during_a_turn_does_not_move_its_start() {
    let mut o = Org::new();
    let t = now_ms();
    o.say(&[
        (t - 9000, Line::Prompt("Status")),
        (t - 8000, Line::Text("All quiet.")),
    ]);
    o.turn_end(1, t - 7000);
    o.pass();
    // Turn 2 starts; makibad restarts during it and the monitor records turn 1 again; the
    // secretary adds the entry in turn 2, after that record, and ends asking.
    o.say(&[(t - 5000, Line::Prompt("Is #12 ready"))]);
    o.restart();
    o.turn_end(1, t - 3000);
    o.pass();
    o.add("Merge #12?", None);
    o.say(&[(t + 2000, Line::Text(QUESTION))]);
    o.turn_end(2, t + 2500);
    o.pass();

    let reads = o.reads();
    assert_eq!(reads.len(), 2, "{reads:?}");
    assert_eq!(reads[1]["turn"], 2, "{reads:?}");
    assert_eq!(reads[1]["pending_in_turn"], true, "{reads:?}");
    assert_eq!(o.events("anomaly_raised"), Vec::<Value>::new());
}

#[test]
fn only_a_later_pending_call_that_names_the_turn_clears_it() {
    let mut o = Org::new();
    let t = asking_turn(&o);
    o.pass();
    assert_eq!(o.listed().len(), 1);

    // Turn 2 adds an entry about something else: the question stays open.
    o.say(&[(t + 1000, Line::Prompt("And #13"))]);
    o.add("Close #13?", None);
    o.say(&[(t + 3000, Line::Text("Asked about #13."))]);
    o.turn_end(2, t + 3500);
    o.pass();
    assert_eq!(o.listed().len(), 1, "{}", o.status());
    assert_eq!(o.screen_rows().len(), 1);

    // An add that covers the turn clears it, from status and the screen, also after a restart.
    o.add(QUESTION, Some("sp1#1"));
    o.pass();
    assert!(o.listed().is_empty(), "{}", o.status());
    assert!(o.screen_rows().is_empty());
    assert_eq!(o.events("anomaly_cleared").len(), 1);
    o.restart();
    o.pass();
    assert!(o.listed().is_empty(), "{}", o.status());
    assert_eq!(o.events("anomaly_raised").len(), 1);
}

#[test]
fn not_pending_clears_a_raised_question_and_only_a_raised_one() {
    let mut o = Org::new();
    asking_turn(&o);
    o.turns.pass(&o.w).unwrap();
    // Read, not yet raised: the door refuses, and the question is raised all the same.
    let early = o.call(
        "pending",
        json!({"action": "not_pending", "covers": "sp1#1", "why": "no_question"}),
    );
    assert_eq!(early.unwrap_err().kind, ErrorKind::NotFound);
    o.anomalies.pass_at(&o.w, &iso(now_ms())).unwrap();
    assert_eq!(o.listed().len(), 1, "{}", o.status());

    // A question no task can hold: recorded as such, and cleared.
    o.call(
        "pending",
        json!({"action": "not_pending", "covers": "sp1#1", "why": "no_task"}),
    )
    .unwrap();
    o.pass();
    assert!(o.listed().is_empty(), "{}", o.status());
    assert_eq!(o.events("anomaly_cleared").len(), 1);
}

#[test]
fn an_upgrade_reads_the_newest_turn_and_an_older_add_does_not_hide_its_question() {
    let mut o = Org::new();
    let t = now_ms();
    // Turn 1, before this makibad: an add in it.
    o.say(&[(t - 3000, Line::Prompt("Is #11 ready"))]);
    o.add("Merge #11?", None);
    o.say(&[(t + 1000, Line::Text("Asked about #11."))]);
    o.turn_end(1, t + 1500);
    // Turn 2 asks with no add; a row whose arguments are not JSON was received in it.
    o.say(&[(t + 2000, Line::Prompt("And #12"))]);
    malformed_command(&o, t + 2500);
    o.say(&[(t + 3000, Line::Text(QUESTION))]);
    o.turn_end(2, t + 3500);
    o.pass();

    let reads = o.reads();
    assert_eq!(reads.len(), 1, "{reads:?}");
    assert_eq!(reads[0]["turn"], 2, "{reads:?}");
    let raised = o.events("anomaly_raised");
    assert_eq!(raised.len(), 1, "{raised:?}");
    assert_eq!(raised[0]["turn_key"], "sp1#2", "{raised:?}");
    // A row that is not JSON after the read stops nothing either: the question stays raised.
    malformed_command(&o, now_ms());
    o.pass();
    assert_eq!(o.events("anomaly_raised").len(), 1);
    assert_eq!(o.events("anomaly_cleared"), Vec::<Value>::new());
}

/// A done `pending` row of the secretary whose arguments are not JSON, received at `at`.
fn malformed_command(o: &Org, at: i64) {
    o.w.conn()
        .execute(
            "INSERT INTO commands (actor, verb, args_json, status, received_at)
             VALUES ('secretary', 'pending', 'not json', 'done', ?1)",
            [iso(at)],
        )
        .unwrap();
    let id = o.w.conn().last_insert_rowid();
    o.w.append_event(&NewEvent {
        kind: "command_received",
        actor: Some("secretary"),
        payload: Some(
            &json!({"command_id": id, "verb": "pending", "status": "done",
                              "task_id": null}),
        ),
        occurred_at: Some(&iso(at)),
        ..Default::default()
    })
    .unwrap();
}

/// The VM steps of one pass of the turn reader with nothing new, after `n` worker turn ends.
fn idle_steps(n: usize) -> u64 {
    let tmp = tempfile::tempdir().unwrap();
    let transcript = tmp.path().join("conversation.jsonl");
    std::fs::write(&transcript, "").unwrap();
    let mut w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
    issue_key(&w, Role::Secretary, "secretary", None, Some(SPAWN)).unwrap();
    let mut turns = SecretaryTurns::with_reader(tmp.path().join("secretary"), reader(&transcript));
    let t = now_ms();
    w.append_event(&NewEvent {
        kind: "terminal_turn",
        actor: Some("makibad"),
        payload: Some(&json!({"role": "secretary", "spawn_id": SPAWN, "turn": 1})),
        occurred_at: Some(&iso(t)),
        ..Default::default()
    })
    .unwrap();
    turns.pass(&w).unwrap();
    for i in 0..n {
        w.append_event(&NewEvent {
            kind: "terminal_turn",
            actor: Some("makibad"),
            payload: Some(&json!({"role": "worker", "task_id": "w", "spawn_id": "w1",
                                  "turn": i + 1})),
            occurred_at: Some(&iso(t)),
            ..Default::default()
        })
        .unwrap();
    }
    turns.pass(&w).unwrap();
    let count = Arc::new(AtomicU64::new(0));
    let c = Arc::clone(&count);
    w.conn_mut()
        .progress_handler(
            1,
            Some(move || {
                c.fetch_add(1, Ordering::Relaxed);
                false
            }),
        )
        .unwrap();
    turns.pass(&w).unwrap();
    w.conn_mut()
        .progress_handler(1, None::<fn() -> bool>)
        .unwrap();
    count.load(Ordering::Relaxed)
}

#[test]
fn an_idle_read_pass_costs_the_same_whatever_the_workers_turns() {
    assert_eq!(idle_steps(100), idle_steps(5000));
}
