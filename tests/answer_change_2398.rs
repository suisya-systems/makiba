//! Issue 2398: a person's answer names the path it came by and the control pressed, and the
//! person's different second answer replaces their first while nothing has acted on it.
//!
//! The door runs in this process on a temporary `state.db` with the stand-in base, as in
//! tests/close_abandon_yes_then_no_2045.rs; the worker's message is pushed, when a case needs it,
//! by a `Delivery` whose channel records what it is handed, as in
//! tests/auto_mode_end_withholds_1855.rs.

use clap::Parser;
use makiba::answer_walk::traced;
use makiba::base::stub::Stub;
use makiba::cli::{Makiba, request};
use makiba::daemon::delivery::{Channel, Delivery};
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const TASK: &str = "t1";

/// A channel that reaches the worker and records each text it is handed.
struct Rec(Arc<Mutex<Vec<String>>>);

impl Channel for Rec {
    fn reaches(&self, recipient: &str) -> bool {
        recipient == format!("w-{TASK}")
    }
    fn push(&self, _recipient: &str, text: &str) -> Result<(), String> {
        self.0.lock().unwrap().push(text.to_string());
        Ok(())
    }
}

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    w: StateWriter,
    door: Door,
    person: String,
    secretary: String,
    worker: String,
}

impl Org {
    /// One `in_use` run of `TASK`, with a worker key, and the person's and the secretary's.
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
        let worker = issue_key(&w, Role::Worker, &format!("w-{TASK}"), Some(run), None).unwrap();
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
            worker,
        }
    }

    fn ask(&self, key: &str, verb: &str, args: Value) -> Response {
        self.door.handle(Some(key), verb, args, None, false)
    }

    /// The secretary's escalated question to the person for `TASK`; its id.
    fn asked(&self) -> i64 {
        let v = self
            .ask(
                &self.secretary,
                "pending",
                json!({"action": "add", "task": TASK,
                       "question": "Provide a capture now, or wait for the other Issue?",
                       "background": "the worker needs a capture to go on",
                       "if_yes": "the worker asks for the capture",
                       "if_no": "the worker waits for the other Issue",
                       "recommend": "no", "why": "the other Issue brings it"}),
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

    fn read(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    /// The entry's status and answer.
    fn entry(&self, id: i64) -> (String, String) {
        self.read()
            .query_row(
                "SELECT status, answer FROM pending WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    /// The `pending_answer_changed` events, as their payloads.
    fn changes(&self) -> Vec<Value> {
        let c = self.read();
        let mut q = c
            .prepare(
                "SELECT payload_json FROM events WHERE kind = 'pending_answer_changed' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str(&p.unwrap()).unwrap())
            .collect()
    }

    /// The texts a delivery pass pushes to the worker.
    fn pushed(&self) -> Vec<String> {
        let texts = Arc::new(Mutex::new(Vec::new()));
        Delivery::new(Box::new(Rec(texts.clone())))
            .pass(&self.w)
            .unwrap();
        texts.lock().unwrap().clone()
    }

    /// The texts the worker's box gives.
    fn boxed(&self) -> Vec<String> {
        let got = self
            .door
            .handle(Some(&self.worker), "inbox", json!({}), None, true)
            .map_err(|e| e.message)
            .unwrap();
        let got: Value = serde_json::to_value(got).unwrap();
        got["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["text"].as_str().unwrap().to_string())
            .collect()
    }
}

fn answers_of(texts: &[String], id: i64) -> Vec<String> {
    let head = format!("Answer to pending entry {id} ");
    texts
        .iter()
        .filter(|t| t.contains(&head))
        .cloned()
        .collect()
}

#[test]
fn the_persons_different_second_answer_replaces_an_unpushed_first_and_is_recorded_as_a_change() {
    let org = Org::new();
    let id = org.asked();
    org.ask(&org.person, "answer", json!({"id": id, "answer": "yes"}))
        .unwrap();
    // The person meant no: the no replaces the yes, which never reached the worker.
    let v = org
        .ask(
            &org.person,
            "answer",
            json!({"id": id, "answer": "no", "via": "shell", "control": "no"}),
        )
        .expect("a different answer of the person replaces one nothing acted on");
    assert_eq!(v["status"], "answered", "{v}");
    assert_eq!(org.entry(id), ("answered".to_string(), "no".to_string()));
    let changes = org.changes();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0]["pending_id"], id);
    assert_eq!(changes[0]["from"], "yes");
    assert_eq!(changes[0]["to"], "no");
    assert_eq!(changes[0]["via"], "shell");
    assert_eq!(changes[0]["control"], "no");
    // Only the no reaches the worker, by a push or by its box.
    let pushed = answers_of(&org.pushed(), id);
    assert_eq!(pushed.len(), 1, "{pushed:?}");
    assert!(pushed[0].contains("): no"), "{pushed:?}");
    assert!(!pushed[0].contains("): yes"), "{pushed:?}");
    let boxed = answers_of(&org.boxed(), id);
    assert!(boxed.iter().all(|t| !t.contains("): yes")), "{boxed:?}");
    // The entry keeps both answers, in order, with who gave each.
    let context: String = org
        .read()
        .query_row(
            "SELECT context_json FROM pending WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    let context: Value = serde_json::from_str(&context).unwrap();
    let answers = context["answers"].as_array().unwrap();
    let got: Vec<(&str, &str)> = answers
        .iter()
        .map(|a| (a["answer"].as_str().unwrap(), a["by"].as_str().unwrap()))
        .collect();
    assert_eq!(got, vec![("yes", "person"), ("no", "person")]);
}

#[test]
fn an_answer_already_pushed_to_the_worker_is_not_replaced() {
    let org = Org::new();
    let id = org.asked();
    org.ask(&org.person, "answer", json!({"id": id, "answer": "yes"}))
        .unwrap();
    assert_eq!(answers_of(&org.pushed(), id).len(), 1);
    let e = org
        .ask(&org.person, "answer", json!({"id": id, "answer": "no"}))
        .expect_err("the worker may have acted on the yes");
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    assert_eq!(org.entry(id), ("answered".to_string(), "yes".to_string()));
    assert!(org.changes().is_empty());
}

#[test]
fn the_same_answer_again_or_anothers_answer_does_not_replace_the_persons() {
    let org = Org::new();
    let id = org.asked();
    org.ask(&org.person, "answer", json!({"id": id, "answer": "yes"}))
        .unwrap();
    let e = org
        .ask(&org.person, "answer", json!({"id": id, "answer": "yes"}))
        .expect_err("the same answer changes nothing");
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    let e = org
        .ask(
            &org.secretary,
            "answer",
            json!({"id": id, "answer": "no", "decided_by": "person"}),
        )
        .expect_err("only the person's own act changes the person's answer");
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    assert_eq!(org.entry(id), ("answered".to_string(), "yes".to_string()));
    assert!(org.changes().is_empty());
}

#[test]
fn each_answer_names_the_path_and_the_control_it_came_by() {
    let org = Org::new();
    let id = org.asked();
    let e = org
        .ask(
            &org.person,
            "answer",
            json!({"id": id, "answer": "yes", "via": "pigeon"}),
        )
        .expect_err("a path makiba does not know");
    assert_eq!(e.kind, ErrorKind::Usage, "{e:?}");
    org.ask(
        &org.person,
        "answer",
        json!({"id": id, "answer": "yes", "via": "screen", "control": "button:yes"}),
    )
    .unwrap();
    // The record of the request names them.
    let args: String = org
        .read()
        .query_row(
            "SELECT args_json FROM commands WHERE verb = 'answer' AND status = 'done'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let args: Value = serde_json::from_str(&args).unwrap();
    assert_eq!(args["via"], "screen");
    assert_eq!(args["control"], "button:yes");
    // So does the entry.
    let context: String = org
        .read()
        .query_row(
            "SELECT context_json FROM pending WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    let context: Value = serde_json::from_str(&context).unwrap();
    assert_eq!(context["answers"][0]["via"], "screen", "{context}");
    assert_eq!(context["answers"][0]["control"], "button:yes", "{context}");
}

#[test]
fn the_shell_line_names_its_path_only_when_given_and_the_walk_names_its_key() {
    let line = |args: &[&str]| {
        Makiba::try_parse_from(std::iter::once("makiba").chain(args.iter().copied()))
            .unwrap()
            .verb
    };
    let phone = ["answer", "7", "no", "--via", "phone"];
    let (verb, args) = request(line(&[&phone[..], &["--control", "tap:no"]].concat())).unwrap();
    assert_eq!(verb, "answer");
    assert_eq!(args["via"], "phone");
    assert_eq!(args["control"], "tap:no");
    // A bare line's request is as it was.
    let (_, args) = request(line(&["answer", "7", "no"])).unwrap();
    assert_eq!(args.get("via"), None, "{args}");
    assert_eq!(args.get("control"), None, "{args}");
    // The walk's yes names the walk and the key pressed.
    let (_, args) = request(traced(line(&["answer", "7", "yes"]))).unwrap();
    assert_eq!(args["via"], "walk");
    assert_eq!(args["control"], "y");
    let (_, args) = request(traced(line(&["answer", "7", "no"]))).unwrap();
    assert_eq!(args["control"], "n");
}
