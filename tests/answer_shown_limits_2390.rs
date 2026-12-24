//! Issue 2390, beside tests/answer_shown_version_2390.rs: the edges of `makiba answer --shown` that
//! docs/screen-model-fields.md states. An answered entry that takes a further answer compares the
//! version too, and a refusal leaves the earlier answer and its message as they were; a merge
//! refuses a yes as denied whatever version is named; and the head of a language check question's
//! pull request is read when the answer comes, not a part of the version.
//!
//! The door runs in process on a fresh state.db.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ANSWER_VERSION_NOT_OPEN, DoorError, ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

const OTHER: &str = "0000000000000000";

struct Org {
    _dir: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    secretary: String,
    person: String,
}

impl Org {
    /// Project `p` with the task `t9` at work.
    fn new() -> Org {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t9",
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        Org {
            _dir: dir,
            db,
            door,
            secretary,
            person,
        }
    }

    fn secretary(&self, args: Value) -> Value {
        self.door
            .handle(Some(&self.secretary), "pending", args, None, true)
            .unwrap_or_else(|e| panic!("refused: {e:?}"))
    }

    /// `question` of the task, put to the person; its id.
    fn asked(&self, question: &str) -> i64 {
        let id = self.secretary(json!({"action": "add", "task": "t9", "question": question,
            "background": "B.", "if_yes": "It is done.", "if_no": "It is left.",
            "recommend": "yes", "why": "W."}))["id"]
            .as_i64()
            .unwrap();
        self.secretary(json!({"action": "escalate", "id": id}));
        id
    }

    fn answer(&self, id: i64, answer: &str, shown: &str) -> Result<Value, DoorError> {
        let args = json!({"id": id, "answer": answer, "shown": shown});
        self.door
            .handle(Some(&self.person), "answer", args, None, false)
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    /// The version the status read gives the entry, which is open or escalated.
    fn version(&self, id: i64) -> String {
        let status = makiba::status_local::read(&self.db).unwrap();
        let entries = status["pending"].as_array().unwrap();
        let entry = entries.iter().find(|p| p["id"] == id);
        let entry = entry.unwrap_or_else(|| panic!("no entry {id} in {status}"));
        entry["version"].as_str().unwrap().to_string()
    }

    /// The entry's row and every message with the state of its delivery.
    fn kept(&self, id: i64) -> Vec<String> {
        let c = self.conn();
        let mut st = c
            .prepare(
                "SELECT status || '|' || coalesce(answer, '') || '|' || context_json
                 FROM pending WHERE id = ?1
                 UNION ALL
                 SELECT m.id || '|' || m.recipient || '|' || m.body || '|' ||
                        coalesce(d.status, '') || '|' || coalesce(d.attempt, '')
                 FROM messages m LEFT JOIN event_deliveries d
                   ON d.source_event_id = m.event_id AND d.recipient = m.recipient",
            )
            .unwrap();
        st.query_map([id], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn answered(&self, id: i64) -> (String, String) {
        self.conn()
            .query_row(
                "SELECT status, answer FROM pending WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    /// `first` is given at the open version; `then` at another version changes nothing, and at the
    /// open one it is taken.
    fn answered_twice(&self, id: i64, first: &str, then: &str) {
        let v = self.version(id);
        self.answer(id, first, &v).unwrap();
        let before = self.kept(id);
        assert!(before.len() > 1, "the first answer has its message");
        let e = self
            .answer(id, then, OTHER)
            .expect_err("another version than the entry's");
        assert_eq!(e.kind, ErrorKind::Stale, "{e:?}");
        assert!(e.message.starts_with(ANSWER_VERSION_NOT_OPEN), "{e:?}");
        assert_eq!(self.kept(id), before);
        self.answer(id, then, &v).unwrap();
        assert_eq!(self.answered(id), ("answered".into(), then.into()));
    }
}

#[test]
fn a_change_of_the_persons_own_answer_compares_the_version() {
    let org = Org::new();
    let id = org.asked("Rename the setting?");
    org.answered_twice(id, "yes", "no");
}

#[test]
fn a_yes_after_a_no_to_a_step_auto_mode_refused_compares_the_version() {
    let org = Org::new();
    let id = org.asked("Let the worker run the step?");
    org.conn()
        .execute(
            "UPDATE pending SET context_json = json_set(context_json, '$.stop_line', 'auto_mode')
             WHERE id = ?1",
            [id],
        )
        .unwrap();
    org.answered_twice(id, "no", "yes");
}

#[test]
fn a_merge_refuses_a_yes_as_denied_whatever_version_is_named_open_or_closed() {
    let org = Org::new();
    let c = org.conn();
    c.execute(
        "INSERT INTO pending (run_id, kind, question, context_json, status)
         VALUES (1, 'merge', 'Merge o/p#7?', '{\"repo\": \"o/p\", \"pr\": 7}', 'escalated')",
        [],
    )
    .unwrap();
    let id = c.last_insert_rowid();
    for status in ["escalated", "withdrawn"] {
        c.execute(
            "UPDATE pending SET status = ?2 WHERE id = ?1",
            rusqlite::params![id, status],
        )
        .unwrap();
        let e = org.answer(id, "yes", OTHER).expect_err("a merge");
        assert_eq!(e.kind, ErrorKind::Denied, "{status}: {e:?}");
    }
}

#[test]
fn a_push_keeps_the_version_of_a_language_check_question_and_its_yes_is_for_the_new_head() {
    let org = Org::new();
    let head = |kind: &str, oid: &str| {
        StateWriter::open(&org.db)
            .unwrap()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&json!({"repo": "o/p", "pr": 7, "head_oid": oid})),
                run_task_id: Some("t9"),
                ..Default::default()
            })
            .unwrap();
    };
    let (old, new) = ("a".repeat(40), "b".repeat(40));
    head("pr_opened", &old);
    let id = org
        .asked("Approve the change to the language check of o/p#7: tools/language-allowlist.txt");
    let v = org.version(id);
    head("fix_pushed", &new);
    assert_eq!(org.version(id), v);
    org.answer(id, "yes", &v).unwrap();
    let passed: String = org
        .conn()
        .query_row(
            "SELECT json_extract(payload_json, '$.case.head') FROM events
             WHERE kind = 'stop_passed'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(passed, new);
}
