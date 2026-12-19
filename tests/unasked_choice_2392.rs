//! Issue 2392: a choice put to the person in prose, with no question mark, is caught outside the
//! secretary the same way a question is (Issue 1774).
//!
//! makibad reads, once per secretary turn, the final words of the turn from its conversation
//! (`unasked::SecretaryTurns`), and raises `unasked_question` (`Anomalies`) when they put
//! something to the person and no pending entry was added or escalated in the turn. A turn whose
//! final words offer two options as statements is such a turn; a turn that only reports is not.
//! The flag reaches `status` and the screen model as an unasked question does, and clears the
//! same way: a pending add that covers the turn.
//!
//! No makibad runs: the passes are called in this process on a scratch `state.db`, the door is
//! called as the secretary's tool, and the conversation is a transcript file this test writes in
//! Claude Code's form, read by `claude_code::transcript_lines`.

use makiba::agents::claude_code::transcript_lines;
use makiba::base::stub::Stub;
use makiba::daemon::anomalies::Anomalies;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::unasked::{SecretaryTurns, question};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const SPAWN: &str = "sp1";
/// The choice of the Issue's day, offered as statements: no question mark.
const CHOICE: &str = "I can draft a kureha range, or turn kureha's triage_lane on.";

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

    fn call(&self, verb: &str, args: Value) -> Response {
        self.door.handle(Some(&self.key), verb, args, None, true)
    }

    /// One turn: a prompt, a tool's line, then `words` as the final words; it ends now.
    fn turn(&self, n: i64, words: &str) {
        let t = now_ms();
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.transcript)
            .unwrap();
        for v in [
            json!({"type": "user", "timestamp": iso(t - 3000),
                   "message": {"role": "user", "content": "Filed the plan"}}),
            json!({"type": "assistant", "timestamp": iso(t - 2000),
                   "message": {"content": [{"type": "tool_use", "id": "x",
                                            "name": "Bash", "input": {}}]}}),
            json!({"type": "assistant", "timestamp": iso(t - 1000),
                   "message": {"content": [{"type": "text", "text": words}]}}),
        ] {
            writeln!(f, "{v}").unwrap();
        }
        self.w
            .append_event(&NewEvent {
                kind: "terminal_turn",
                actor: Some("makibad"),
                payload: Some(&json!({"role": "secretary", "spawn_id": SPAWN, "turn": n,
                                      "task_id": null})),
                occurred_at: Some(&iso(t - 500)),
                ..Default::default()
            })
            .unwrap();
    }

    fn pass(&mut self) {
        self.turns.pass(&self.w).unwrap();
        self.anomalies.pass_at(&self.w, &iso(now_ms())).unwrap();
    }

    fn events(&self, kind: &str) -> Vec<Value> {
        let mut q = self
            .w
            .conn()
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        q.query_map([kind], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str::<Value>(&p.unwrap()).unwrap())
            .filter(|p| kind == "secretary_turn_read" || p["rule"] == "unasked_question")
            .collect()
    }

    fn status(&self) -> Value {
        makiba::status_local::read(&self.db).unwrap()
    }

    fn listed(&self) -> Vec<Value> {
        self.status()["anomalies"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|a| a["rule"] == "unasked_question")
            .collect()
    }

    fn screen_rows(&self) -> Vec<Value> {
        let m = screen::model(&self.status(), now_ms(), &Words::new("en"));
        let mut out = Vec::new();
        collect_rows(&m, &mut out);
        out
    }
}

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

#[test]
fn a_choice_offered_as_statements_raises_the_flag_and_a_covering_add_clears_it() {
    let mut o = Org::new();
    o.turn(
        1,
        &format!("Filed #1 to #4.\n{CHOICE}\nIt waits for your word."),
    );
    o.pass();

    let raised = o.events("anomaly_raised");
    assert_eq!(
        raised.len(),
        1,
        "{raised:?} {:?}",
        o.events("secretary_turn_read")
    );
    assert_eq!(raised[0]["turn_key"], "sp1#1", "{raised:?}");
    assert_eq!(raised[0]["about"]["question"], CHOICE, "{raised:?}");

    let listed = o.listed();
    assert_eq!(listed.len(), 1, "{}", o.status());
    assert_eq!(listed[0]["question"], CHOICE, "{listed:?}");
    let rows = o.screen_rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["reason"], CHOICE, "{rows:?}");

    // Cleared as an unasked question is: a pending add that covers the turn.
    o.call(
        "pending",
        json!({"action": "add", "task": "t1", "question": "Draft a kureha range",
               "background": "b", "if_yes": "y", "if_no": "n", "recommend": "r",
               "why": "w", "covers": "sp1#1"}),
    )
    .unwrap();
    o.pass();
    assert!(o.listed().is_empty(), "{}", o.status());
    assert!(o.screen_rows().is_empty());
    assert_eq!(o.events("anomaly_cleared").len(), 1);
}

#[test]
fn a_turn_that_only_reports_raises_nothing() {
    let mut o = Org::new();
    o.turn(
        1,
        "Merged #12, which closes #9. Worker r5 runs; CI passes or fails within the hour.\n\
         I can see #13 is done, so I closed it.",
    );
    o.pass();

    assert_eq!(o.events("anomaly_raised"), Vec::<Value>::new());
    assert!(o.listed().is_empty(), "{}", o.status());
    let reads = o.events("secretary_turn_read");
    assert_eq!(reads.len(), 1, "{reads:?}");
    assert_eq!(reads[0]["question"], Value::Null, "{reads:?}");
}

#[test]
fn prose_that_offers_a_choice_asks_and_a_report_does_not() {
    for offer in [
        "Shall I merge #12 now.",
        "Tell me which one you prefer: the range or the lane.",
        "We could wait for CI or merge on your word.",
        "Either I draft the range or I turn the lane on; your call.",
        "If you want, I can file the follow-up.",
        "Let me know whether to close #13.",
    ] {
        assert_eq!(question(offer).as_deref(), Some(offer), "{offer}");
    }
    for report in [
        "Merged #12, which closes #9.",
        "CI passes or fails within the hour.",
        "I can see that #13 merged.",
        "Run `shall I` in code is not read.",
        "Done; nothing is open.",
    ] {
        assert_eq!(question(report), None, "{report}");
    }
}
