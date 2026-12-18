//! Issue 2398, diff review round 3: a changed answer is never typed into the worker's terminal,
//! since a typed answer reaches the terminal before its transaction, where a push of the earlier
//! answer made meanwhile would refuse the change too late. Sent without typed, it replaces.
//!
//! The door runs in this process with the stand-in base and a tagged worker terminal, as in
//! tests/close_abandon_yes_then_no_2045.rs.

use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec};
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

const TASK: &str = "t1";

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    person: String,
    secretary: String,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let base = Arc::new(Stub::new());
        let run = w
            .upsert_run(&RunUpsert {
                task_id: TASK,
                project_slug: "p",
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        issue_key(&w, Role::Worker, &format!("w-{TASK}"), Some(run), None).unwrap();
        base.launch(&LaunchSpec {
            argv: vec!["sleep".into(), "60".into()],
            cwd: "/".into(),
            name: format!("w-{TASK}"),
            tags: BTreeMap::from([
                ("makiba.role".to_string(), "worker".to_string()),
                ("makiba.task_id".to_string(), TASK.to_string()),
            ]),
            env: BTreeMap::new(),
            unset: vec![],
        })
        .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, base, "fake".into());
        Org {
            _tmp: tmp,
            db,
            door,
            person,
            secretary,
        }
    }

    fn ask(&self, key: &str, verb: &str, args: Value) -> Response {
        self.door.handle(Some(key), verb, args, None, false)
    }

    fn asked(&self) -> i64 {
        let v = self
            .ask(
                &self.secretary,
                "pending",
                json!({"action": "add", "task": TASK, "question": "Go on now?",
                       "background": "b", "if_yes": "y", "if_no": "n",
                       "recommend": "no", "why": "w"}),
            )
            .unwrap();
        let id = v["id"].as_i64().unwrap();
        self.ask(
            &self.secretary,
            "pending",
            json!({"action": "escalate", "id": id}),
        )
        .unwrap();
        id
    }

    fn answer(&self, id: i64) -> String {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap()
            .query_row("SELECT answer FROM pending WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// How many messages went to the worker typed.
    fn typed(&self) -> i64 {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap()
            .query_row(
                "SELECT count(*) FROM messages m JOIN events e ON e.id = m.event_id
                 WHERE m.recipient = ?1
                   AND COALESCE(json_extract(e.payload_json, '$.typed'), 0) != 0",
                [format!("w-{TASK}")],
                |r| r.get(0),
            )
            .unwrap()
    }
}

#[test]
fn a_changed_answer_is_not_typed_and_goes_as_a_stored_message() {
    let org = Org::new();
    let id = org.asked();
    org.ask(&org.person, "answer", json!({"id": id, "answer": "yes"}))
        .unwrap();
    let e = org
        .ask(
            &org.person,
            "answer",
            json!({"id": id, "answer": "no", "typed": true}),
        )
        .expect_err("a change is never typed");
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    assert_eq!(org.answer(id), "yes");
    assert_eq!(org.typed(), 0, "nothing was typed");
    org.ask(&org.person, "answer", json!({"id": id, "answer": "no"}))
        .expect("the same change, stored, replaces the yes");
    assert_eq!(org.answer(id), "no");
}
