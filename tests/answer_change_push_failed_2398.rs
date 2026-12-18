//! Issue 2398, diff review round 1: a push of the person's answer that fails may still have
//! reached the worker, so the person's different second answer no longer replaces it.
//!
//! As tests/answer_change_2398.rs: the door runs in this process on a temporary `state.db` with
//! the stand-in base, and a `Delivery` pushes through a channel that records what it is handed,
//! here and then answers that the push failed.

use makiba::base::stub::Stub;
use makiba::daemon::delivery::{Channel, Delivery};
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const TASK: &str = "t1";

/// A channel that reaches the worker, records each text, and says the push failed.
struct Lost(Arc<Mutex<Vec<String>>>);

impl Channel for Lost {
    fn reaches(&self, recipient: &str) -> bool {
        recipient == format!("w-{TASK}")
    }
    fn push(&self, _recipient: &str, text: &str) -> Result<(), String> {
        self.0.lock().unwrap().push(text.to_string());
        Err("the connection dropped after the write".into())
    }
}

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    w: StateWriter,
    door: Door,
    person: String,
    secretary: String,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let run = w
            .upsert_run(&RunUpsert {
                task_id: TASK,
                project_slug: "p",
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        issue_key(&w, Role::Worker, &format!("w-{TASK}"), Some(run), None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        Org {
            _tmp: tmp,
            db,
            w,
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
}

#[test]
fn an_answer_whose_push_failed_may_have_reached_the_worker_and_is_not_replaced() {
    let org = Org::new();
    let id = org.asked();
    org.ask(&org.person, "answer", json!({"id": id, "answer": "yes"}))
        .unwrap();
    let texts = Arc::new(Mutex::new(Vec::new()));
    Delivery::new(Box::new(Lost(texts.clone())))
        .pass(&org.w)
        .unwrap();
    let handed = texts.lock().unwrap().clone();
    assert!(
        handed.iter().any(|t| t.contains("): yes")),
        "the yes was handed to the channel: {handed:?}"
    );
    let e = org
        .ask(&org.person, "answer", json!({"id": id, "answer": "no"}))
        .expect_err("the yes may have reached the worker");
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    let answer: String = Connection::open_with_flags(&org.db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap()
        .query_row("SELECT answer FROM pending WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(answer, "yes");
}
