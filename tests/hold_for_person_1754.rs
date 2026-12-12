//! Issue 1754: a hold for the person's answer carries its own question.
//!
//! `merge` `hold` with `for_person` true takes the question's parts itself and makes the escalated
//! pending entry of the task in the same call; without them it is refused and nothing is written.
//! The person's yes to that entry lifts that hold, the no keeps it, and `merge lift` does not lift
//! it. The entry and the hold go together: a withdrawal or a close of the run ends both. An
//! ordinary hold beside it stands on its own. The range card names the question of each held
//! pull request an item waits for.
//!
//! The door is called in process on a fresh state.db; no makibad loop runs. Every hold names its
//! task, so no pull request or git repository is needed.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::{DoorError, ErrorKind, Role};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

const Q1: &str = "Land PR 11 once you have checked it on your machine?";
const Q3: &str = "Land PR 13 once the host check passed?";

struct Org {
    _dir: tempfile::TempDir,
    db: PathBuf,
    door: Arc<Door>,
    secretary: String,
    person: String,
}

impl Org {
    /// Project `p`; one-off task `t9`; range 1 active, whose `r1-1` (#1) and `r1-3` (#3) are at
    /// work and whose `r1-2` (#2) was dispatched for its design only, waiting for #1 and #3 and
    /// having reported its design; range 2 proposed, whose candidate #4 waits for #1 and #3.
    fn new() -> Org {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        w.conn()
            .execute_batch(
                "INSERT INTO ranges (id, project_id, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approved_by, approved_at, design_ahead)
                 VALUES (1, (SELECT id FROM projects WHERE slug = 'p'), 3, 9, 'h', 'secretary',
                         'active', 'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'), 1);
                 INSERT INTO ranges (id, project_id, at_once, budget_tasks, brief_head,
                                     proposed_by, status, design_ahead)
                 VALUES (2, (SELECT id FROM projects WHERE slug = 'p'), 3, 9, 'h', 'secretary',
                         'proposed', 1);",
            )
            .unwrap();
        for task in ["t9", "r1-1", "r1-2", "r1-3"] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                title: Some("T"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        }
        for (task, issue) in [("r1-1", 1), ("r1-2", 2), ("r1-3", 3)] {
            w.conn()
                .execute(
                    "UPDATE runs SET range_id = 1, issue_refs = ?2 WHERE task_id = ?1",
                    params![task, json!([format!("p#{issue}")]).to_string()],
                )
                .unwrap();
            let mut p = json!({"range_id": 1, "issue": issue, "task_id": task,
                               "design_only": task == "r1-2"});
            if task == "r1-2" {
                p["waits_for"] = json!([1, 3]);
                p["waits_tasks"] = json!(["r1-1", "r1-3"]);
            }
            ev(&w, "belt_dispatched", Some(task), p);
        }
        ev(
            &w,
            "design_reported",
            Some("r1-2"),
            json!({"task_id": "r1-2"}),
        );
        let read = ev(
            &w,
            "range_read",
            None,
            json!({"range_id": 2, "complete": true, "through": 0, "repo": "o/p"}),
        );
        w.conn()
            .execute(
                "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                                               admitted, waits_json)
                 VALUES (2, ?1, 0, 4, 'Four', '', 1, '[1,3]')",
                [read],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        Org {
            _dir: dir,
            db,
            door,
            secretary,
            person,
        }
    }

    fn secretary(&self, verb: &str, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.secretary), verb, args, None, true)
    }

    fn person(&self, verb: &str, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.person), verb, args, None, false)
    }

    /// The hold for the person of `task` asking `question`, with every part of its question.
    fn hold_for_person(&self, task: &str, question: &str) -> Result<Value, DoorError> {
        let mut args = json!({"action": "hold", "task": task, "for_person": true,
            "reason": question, "background": "The pull request is ready.",
            "if_yes": "makibad asks for its merge.", "if_no": "It stays held.",
            "recommend": "Yes.", "why": "The check passed."});
        if task.starts_with("r1-") {
            args["stop_kind"] = json!("other");
            args["recommend_answer"] = json!("yes");
        }
        self.secretary("merge", args)
    }

    fn lift(&self, task: &str) -> Result<Value, DoorError> {
        self.secretary("merge", json!({"action": "lift", "task": task}))
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn status_of(&self, id: i64) -> String {
        self.conn()
            .query_row("SELECT status FROM pending WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    }

    fn status(&self) -> Value {
        makiba::status_local::read(&self.db).unwrap()
    }
}

fn ev(w: &StateWriter, kind: &str, task: Option<&str>, payload: Value) -> i64 {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: task,
        ..Default::default()
    })
    .unwrap()
}

fn kind(r: &Result<Value, DoorError>) -> Option<ErrorKind> {
    r.as_ref().err().map(|e| e.kind)
}

fn pending_id(r: &Result<Value, DoorError>) -> i64 {
    r.as_ref()
        .unwrap_or_else(|e| panic!("refused: {e:?}"))
        .get("pending_id")
        .and_then(Value::as_i64)
        .unwrap_or_else(|| panic!("no pending_id in {r:?}"))
}

#[test]
fn a_hold_for_the_person_without_its_question_is_refused_and_writes_nothing() {
    let org = Org::new();
    let r = org.secretary(
        "merge",
        json!({"action": "hold", "task": "t9", "for_person": true,
               "reason": "Land it once you checked it?"}),
    );
    assert_eq!(kind(&r), Some(ErrorKind::Usage), "{r:?}");
    let msg = r.unwrap_err().message;
    for part in ["background", "if_yes", "if_no", "recommend", "why"] {
        assert!(msg.contains(part), "the refusal names {part}: {msg}");
    }
    assert_eq!(
        org.count("SELECT count(*) FROM events WHERE kind = 'merge_held'"),
        0
    );
    assert_eq!(org.count("SELECT count(*) FROM pending"), 0);
    // An ordinary hold needs no question, as before.
    let r = org.secretary(
        "merge",
        json!({"action": "hold", "task": "t9", "reason": "land #5 first"}),
    );
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(org.count("SELECT count(*) FROM pending"), 0);
}

#[test]
fn the_persons_yes_lifts_the_hold_and_nothing_else_does() {
    let org = Org::new();
    let r = org.hold_for_person("t9", Q1);
    let id = pending_id(&r);
    let hold = r.as_ref().unwrap()["hold"].as_i64().unwrap();
    assert_eq!(org.status_of(id), "escalated");
    // The status shows the entry with its hold: one record.
    let st = org.status();
    let entry = st["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == json!(id))
        .unwrap_or_else(|| panic!("no entry {id} in {}", st["pending"]));
    assert_eq!(entry["hold"], json!(hold), "{entry}");
    assert_eq!(entry["question"], json!(Q1));
    assert_eq!(entry["status"], json!("escalated"));
    // No lift and no relayed answer ends it.
    let r = org.lift("t9");
    assert!(
        r.is_err(),
        "a lift of a hold for the person is refused: {r:?}"
    );
    assert_ne!(kind(&r), Some(ErrorKind::NotFound), "{r:?}");
    assert!(r.unwrap_err().message.contains(&id.to_string()));
    let r = org.secretary("answer", json!({"id": id, "answer": "yes"}));
    assert!(r.is_err(), "only the person answers it: {r:?}");
    assert_eq!(org.status_of(id), "escalated");
    assert_eq!(
        org.count("SELECT count(*) FROM events WHERE kind = 'merge_hold_lifted'"),
        0
    );
    // The person's yes lifts it.
    let r = org.person("answer", json!({"id": id, "answer": "yes"}));
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(org.status_of(id), "answered");
    assert_eq!(
        org.count(&format!(
            "SELECT count(*) FROM events WHERE kind = 'merge_hold_lifted'
               AND json_extract(payload_json, '$.pending_id') = {id}"
        )),
        1
    );
    assert_eq!(kind(&org.lift("t9")), Some(ErrorKind::NotFound));
}

#[test]
fn a_no_keeps_the_hold_and_a_withdrawal_ends_it() {
    let org = Org::new();
    let first = pending_id(&org.hold_for_person("t9", Q1));
    let r = org.person("answer", json!({"id": first, "answer": "no"}));
    assert!(r.is_ok(), "{r:?}");
    let r = org.lift("t9");
    assert!(r.is_err() && kind(&r) != Some(ErrorKind::NotFound), "{r:?}");
    // Asked again: a new entry; withdrawn, the hold goes with it.
    let second = pending_id(&org.hold_for_person("t9", Q3));
    assert_ne!(second, first);
    let r = org.secretary("pending", json!({"action": "withdraw", "id": second}));
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(kind(&org.lift("t9")), Some(ErrorKind::NotFound));
}

#[test]
fn an_ordinary_hold_beside_it_stands_on_its_own() {
    let org = Org::new();
    let r = org.secretary(
        "merge",
        json!({"action": "hold", "task": "t9", "reason": "land #5 first"}),
    );
    assert!(r.is_ok(), "{r:?}");
    let id = pending_id(&org.hold_for_person("t9", Q1));
    // The same question again is the same entry; another one is refused while it is open.
    assert_eq!(pending_id(&org.hold_for_person("t9", Q1)), id);
    assert_eq!(
        kind(&org.hold_for_person("t9", Q3)),
        Some(ErrorKind::Conflict)
    );
    assert_eq!(org.count("SELECT count(*) FROM pending"), 1);
    let r = org.person("answer", json!({"id": id, "answer": "yes"}));
    assert!(r.is_ok(), "{r:?}");
    // The ordinary hold still stands, and a lift ends it.
    let r = org.lift("t9");
    assert_eq!(
        r.as_ref().map(|v| v["status"].clone()).ok(),
        Some(json!("lifted")),
        "{r:?}"
    );
    assert_eq!(kind(&org.lift("t9")), Some(ErrorKind::NotFound));
}

#[test]
fn an_entry_withdrawn_by_any_writer_or_a_closed_run_leaves_no_hold() {
    let org = Org::new();
    let r = org.secretary(
        "merge",
        json!({"action": "hold", "task": "t9", "reason": "land #5 first"}),
    );
    assert!(r.is_ok(), "{r:?}");
    let id = pending_id(&org.hold_for_person("t9", Q1));
    assert!(org.lift("t9").is_ok());
    // Another writer withdraws the entry and writes no lift.
    org.conn()
        .execute(
            "UPDATE pending SET status = 'withdrawn' WHERE id = ?1",
            [id],
        )
        .unwrap();
    assert_eq!(kind(&org.lift("t9")), Some(ErrorKind::NotFound));
    // The close of a run withdraws its entry with it.
    let id = pending_id(&org.hold_for_person("t9", Q3));
    // The person's own abandon (Issue 2045).
    let r = org.person(
        "close",
        json!({"task_id": "t9", "abandon": true, "reason": "given up"}),
    );
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(org.status_of(id), "withdrawn");
}

#[test]
fn the_range_card_names_the_question_of_each_held_pull_request_an_item_waits_for() {
    let org = Org::new();
    let one = pending_id(&org.hold_for_person("r1-1", Q1));
    let three = pending_id(&org.hold_for_person("r1-3", Q3));
    let st = org.status();
    let range = |id: i64| -> Value {
        st["ranges"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == json!(id))
            .unwrap_or_else(|| panic!("no range {id}"))
            .clone()
    };
    let items = range(1)["items"].as_array().unwrap().clone();
    let item = |issue: i64| -> Value {
        items
            .iter()
            .find(|i| i["issue"] == json!(issue))
            .unwrap_or_else(|| panic!("no item #{issue} in {items:?}"))
            .clone()
    };
    // The held task's own item waits for the person, naming its question.
    assert_eq!(item(1)["place"], json!("waiting_person"));
    assert!(item(1)["why"].as_str().unwrap().contains(Q1), "{}", item(1));
    // The item that waits on both names both, in the order it waits for them.
    assert_eq!(
        item(2)["held"],
        json!([{"issue": 1, "pending_id": one, "question": Q1},
               {"issue": 3, "pending_id": three, "question": Q3}]),
        "{}",
        item(2)
    );
    assert_eq!(item(1)["held"], Value::Null);
    let cand = range(2)["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["issue"] == json!(4))
        .unwrap()
        .clone();
    assert_eq!(
        cand["held"],
        json!([{"issue": 1, "pending_id": one, "question": Q1},
               {"issue": 3, "pending_id": three, "question": Q3}]),
        "{cand}"
    );
    // The card's words, in every language: the questions after the wait, in order.
    for lang in ["en", "ja"] {
        let m = screen::model(&st, 0, &Words::new(lang));
        let card = |id: i64| -> Value {
            m["ranges"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == json!(id))
                .unwrap()
                .clone()
        };
        let shown = card(1)["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["issue"] == json!(2))
            .unwrap()["detail"]
            .to_string();
        let (a, b) = (shown.find(Q1), shown.find(Q3));
        assert!(a.is_some() && b.is_some() && a < b, "{lang}: {shown}");
        let proposed = card(2)["proposal"]["would_start"][0]["detail"].to_string();
        let (a, b) = (proposed.find(Q1), proposed.find(Q3));
        assert!(a.is_some() && b.is_some() && a < b, "{lang}: {proposed}");
    }
    // Answered yes, the question leaves the card.
    assert!(
        org.person("answer", json!({"id": one, "answer": "yes"}))
            .is_ok()
    );
    let st = org.status();
    let r1 = st["ranges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == json!(1))
        .unwrap()
        .clone();
    let two = r1["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["issue"] == json!(2))
        .unwrap()
        .clone();
    assert_eq!(
        two["held"],
        json!([{"issue": 3, "pending_id": three, "question": Q3}]),
        "{two}"
    );
}
