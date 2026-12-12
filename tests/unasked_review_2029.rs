//! Issue 2029, the cases of the diff review.
//!
//! A pending merge already asks the person, so `pending escalate` with `covers` of a raised
//! `unasked_question` links it and leaves it open for the person's key. Linking an entry with an
//! add that says the decision is the owner's keeps that mark. A turn end recorded after the next
//! turn's words does not let the first turn's entry cover the second turn's question.

use makiba::agents::claude_code::transcript_lines;
use makiba::base::stub::Stub;
use makiba::daemon::anomalies::Anomalies;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::unasked::SecretaryTurns;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

struct Org {
    tmp: tempfile::TempDir,
    w: StateWriter,
    door: Door,
    key: String,
}

impl Org {
    /// Run `t1` in use and the secretary's key, its terminal `sp1` launched a minute ago.
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let key = issue_key(&w, Role::Secretary, "secretary", None, Some("sp1")).unwrap();
        w.conn()
            .execute(
                "UPDATE agents SET created_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-60 seconds')",
                [],
            )
            .unwrap();
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        Org { tmp, w, door, key }
    }

    fn call(&self, args: Value) -> Response {
        self.door
            .handle(Some(&self.key), "pending", args, None, true)
    }

    fn raise_event(&self) {
        self.w
            .append_event(&NewEvent {
                kind: "anomaly_raised",
                actor: Some("makibad"),
                payload: Some(&json!({"rule": "unasked_question", "turn_key": "sp1#1"})),
                ..Default::default()
            })
            .unwrap();
    }

    /// The time `seconds` from now, as the database and Claude Code write it.
    fn at(&self, seconds: i64) -> String {
        self.w
            .conn()
            .query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1 || ' seconds')",
                [seconds],
                |r| r.get(0),
            )
            .unwrap()
    }
}

fn add(question: &str) -> Value {
    json!({"action": "add", "task": "t1", "question": question, "background": "b",
           "if_yes": "y", "if_no": "n", "recommend": "r", "why": "w"})
}

#[test]
fn escalate_with_covers_links_a_merge_entry_only_for_a_raised_question() {
    let o = Org::new();
    o.w.conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, context_json)
             VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 'merge', 'Merge #12?', '{}')",
            [],
        )
        .unwrap();
    let id = o.w.conn().last_insert_rowid();
    let escalate = json!({"action": "escalate", "id": id, "covers": "sp1#1"});

    assert_eq!(
        o.call(escalate.clone()).unwrap_err().kind,
        ErrorKind::Denied
    );

    o.raise_event();
    let got = o.call(escalate).unwrap();
    assert_eq!(got["id"], id, "{got}");
    assert_eq!(got["status"], "open", "{got}");
    assert_eq!(got["covers"], "sp1#1", "{got}");
}

#[test]
fn an_add_that_links_an_entry_keeps_the_owners_mark() {
    for (first, again) in [("Design A?", "Design A?"), ("Design A?", "Design B?")] {
        let o = Org::new();
        let mut args = add(first);
        args["stop_line"] = json!("budget");
        let id = o.call(args).unwrap()["id"].as_i64().unwrap();
        o.call(json!({"action": "escalate", "id": id})).unwrap();
        o.raise_event();
        let mut args = add(again);
        args["stop_line"] = json!("budget");
        args["covers"] = json!("sp1#1");
        args["owner"] = json!(true);

        assert_eq!(o.call(args).unwrap()["id"], id, "{again}");
        let owner: bool =
            o.w.conn()
                .query_row(
                    "SELECT COALESCE(json_extract(context_json, '$.owner'), 0)
                     FROM pending WHERE id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .unwrap();
        assert!(owner, "{again}");
    }
}

#[test]
fn a_late_end_of_a_turn_with_an_entry_leaves_the_next_turns_question_uncovered() {
    let o = Org::new();
    let prompt = |s, text: &str| {
        json!({"type": "user", "timestamp": o.at(s),
               "message": {"role": "user", "content": text}})
    };
    let words = |s, text: &str| {
        json!({"type": "assistant", "timestamp": o.at(s),
               "message": {"content": [{"type": "text", "text": text}]}})
    };
    let first = prompt(-4, "Is #11 ready");
    // Turn 1 adds its entry now; turn 2 begins before turn 1's end is recorded.
    let id = o.call(add("Merge #11?")).unwrap()["id"].clone();
    o.call(json!({"action": "escalate", "id": id})).unwrap();
    let lines = [
        first,
        words(1, "Asked about #11."),
        prompt(2, "And #12"),
        words(3, "Shall I merge #12?"),
    ];
    let transcript = o.tmp.path().join("conversation.jsonl");
    std::fs::write(&transcript, lines.map(|l| format!("{l}\n")).concat()).unwrap();
    o.w.append_event(&NewEvent {
        kind: "terminal_turn",
        actor: Some("makibad"),
        payload: Some(&json!({"role": "secretary", "spawn_id": "sp1", "turn": 1})),
        occurred_at: Some(&o.at(4)),
        ..Default::default()
    })
    .unwrap();

    let mut turns = SecretaryTurns::with_reader(
        o.tmp.path().join("secretary"),
        Box::new(move |_: &Path, _: &str| transcript_lines(&transcript)),
    );
    turns.pass(&o.w).unwrap();
    Anomalies::new().pass_at(&o.w, &o.at(5)).unwrap();

    let raised: i64 =
        o.w.conn()
            .query_row(
                "SELECT COUNT(*) FROM events WHERE kind = 'anomaly_raised'
                   AND json_extract(payload_json, '$.rule') = 'unasked_question'",
                [],
                |r| r.get(0),
            )
            .unwrap();
    assert_eq!(raised, 1);
}
