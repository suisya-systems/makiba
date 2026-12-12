//! Issue 2057: a worker's blocked report written while an entry of the same stop waits for its
//! answer owes the secretary nothing, also after that entry is answered or withdrawn. A stop is
//! the worker's blocked reports with no other report between them; its entry is one added after
//! the first of them.
//!
//! No daemon and no socket: every request goes through the door (`Door::handle`).

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::sync::Arc;

struct Org {
    _tmp: tempfile::TempDir,
    w: StateWriter,
    door: Door,
    worker: String,
    secretary: String,
    person: String,
}

fn org() -> Org {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.ensure_project("p", None, None).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t1",
        project_slug: "p",
        title: Some("A task"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    let run: i64 = w
        .conn()
        .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
        .unwrap();
    let worker = issue_key(&w, Role::Worker, "w-t1", Some(run), Some("spawn-t1")).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    Org {
        _tmp: tmp,
        w,
        door,
        worker,
        secretary,
        person,
    }
}

impl Org {
    fn call(&self, key: &str, verb: &str, args: Value) -> Value {
        self.door
            .handle(Some(key), verb, args, None, true)
            .unwrap_or_else(|e| panic!("{verb}: {e:?}"))
    }

    fn report(&self, state: &str) {
        self.call(
            &self.worker,
            "report",
            json!({"state": state, "task": "t1", "text": "A report."}),
        );
    }

    /// The secretary adds a question of t1, escalates it and writes to the worker.
    fn ask(&self) -> i64 {
        let id = self.call(
            &self.secretary,
            "pending",
            json!({"action": "add", "task": "t1", "question": "May the worker go on?",
                   "background": "b", "if_yes": "y", "if_no": "n", "recommend": "r", "why": "w"}),
        )["id"]
            .as_i64()
            .unwrap();
        self.call(
            &self.secretary,
            "pending",
            json!({"action": "escalate", "id": id}),
        );
        self.call(
            &self.secretary,
            "send",
            json!({"to": "w-t1", "text": "The person is asked; wait."}),
        );
        id
    }

    /// The kinds of the duties of t1.
    fn owed(&self) -> Vec<&'static str> {
        makiba::daemon::duties::read(self.w.conn())
            .unwrap()
            .iter()
            .filter(|d| d.task == "t1")
            .map(|d| d.kind)
            .collect()
    }
}

const NOTHING: [&str; 0] = [];

#[test]
fn a_second_blocked_report_of_a_stop_with_an_open_entry_owes_nothing_after_a_withdrawal_either() {
    let o = org();
    o.report("blocked");
    assert_eq!(o.owed(), ["stop_unanswered"]);
    let id = o.ask();
    o.report("blocked");
    assert_eq!(o.owed(), NOTHING);
    o.report("blocked");
    assert_eq!(o.owed(), NOTHING);
    o.call(
        &o.secretary,
        "pending",
        json!({"action": "withdraw", "id": id}),
    );
    assert_eq!(o.owed(), NOTHING);
    // The entry is closed: a report written now is owed again.
    o.report("blocked");
    assert_eq!(o.owed(), ["stop_unanswered"]);
}

#[test]
fn the_persons_answer_changes_nothing_of_the_second_report() {
    let o = org();
    o.report("blocked");
    let id = o.ask();
    o.report("blocked");
    assert_eq!(o.owed(), NOTHING);
    o.call(&o.person, "answer", json!({"id": id, "answer": "yes"}));
    assert_eq!(o.owed(), NOTHING);
    o.report("blocked");
    assert_eq!(o.owed(), ["stop_unanswered"]);
}

#[test]
fn an_open_entry_of_an_earlier_stop_does_not_meet_a_new_one() {
    let o = org();
    o.report("blocked");
    o.ask();
    o.report("start");
    o.report("blocked");
    assert_eq!(o.owed(), ["stop_unanswered"]);
    o.report("blocked");
    assert_eq!(o.owed(), ["stop_unanswered"]);
}
