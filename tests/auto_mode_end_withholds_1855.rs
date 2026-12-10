//! Issue 1855: a yes to try a refused step once more, queued to the worker before the person said
//! yes to ending the task, is not delivered after that yes: neither pushed through the channel nor
//! given by the box.
//!
//! The entries are rows as makibad's pass writes them (as in `auto_mode_end_holds.rs`); the answers
//! and the box go through a `Door` in this process, and the push through a `Delivery` whose channel
//! records what it is handed.

use makiba::base::stub::Stub;
use makiba::daemon::delivery::{Channel, Delivery};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::params;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// A channel that reaches the worker and records each text it is handed.
struct Rec(Arc<Mutex<Vec<String>>>);

impl Channel for Rec {
    fn reaches(&self, recipient: &str) -> bool {
        recipient == "w-t"
    }
    fn push(&self, _recipient: &str, text: &str) -> Result<(), String> {
        self.0.lock().unwrap().push(text.to_string());
        Ok(())
    }
}

struct Org {
    _tmp: tempfile::TempDir,
    w: StateWriter,
    door: Door,
    person: String,
    worker: String,
}

impl Org {
    /// One parked run `t` of a range.
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t",
            project_slug: "p",
            title: Some("T"),
            status: Some("parked"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage,
                                         conversation_id, kind)
                 VALUES ((SELECT id FROM runs WHERE task_id = 't'), 's1', 'fake', 'b', '/w',
                         'verified', 'c1', 'code')",
                [],
            )
            .unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs", [], |r| r.get(0))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let worker = issue_key(&w, Role::Worker, "w-t", Some(run), None).unwrap();
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        Org {
            _tmp: tmp,
            w,
            door,
            person,
            worker,
        }
    }

    /// The entry of a refused step of `t`; `again` when it asks whether to end the task.
    fn entry(&self, again: bool) -> i64 {
        let mut context = json!({"stop_line": "auto_mode", "range_id": 1, "to": "person",
            "by": "makibad", "owner": true});
        if again {
            context["again"] = json!(true);
        }
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json, status)
                 VALUES ((SELECT id FROM runs WHERE task_id = 't'), 'question', 'Q?', ?1,
                         'escalated')",
                params![context.to_string()],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    fn yes(&self, id: i64) {
        let args = json!({"id": id, "answer": "yes"});
        self.door
            .handle(Some(&self.person), "answer", args, None, true)
            .map_err(|e| e.message)
            .unwrap();
    }

    /// A retry yes queued to the worker, then, when `end`, the yes to ending the task.
    fn queued(end: bool) -> (Org, String) {
        let org = Org::new();
        let (retry, ends) = (org.entry(false), org.entry(true));
        org.yes(retry);
        let queued: i64 = org
            .w
            .conn()
            .query_row(
                "SELECT count(*) FROM messages WHERE recipient = 'w-t'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(queued, 1, "the retry yes is queued to the worker");
        if end {
            org.yes(ends);
        }
        (org, format!("Answer to pending entry {retry} "))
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

#[test]
fn a_retry_yes_queued_before_the_end_yes_is_not_pushed_after_it() {
    let (org, retry) = Org::queued(true);
    let pushed = org.pushed();
    assert!(
        !pushed.iter().any(|t| t.contains(&retry)),
        "{retry}: {pushed:?}"
    );
}

#[test]
fn a_retry_yes_queued_before_the_end_yes_is_not_in_the_box_after_it() {
    let (org, retry) = Org::queued(true);
    let boxed = org.boxed();
    assert!(
        !boxed.iter().any(|t| t.contains(&retry)),
        "{retry}: {boxed:?}"
    );
}

/// Without the end yes, the retry yes reaches the worker both ways, as before.
#[test]
fn without_the_end_yes_the_retry_yes_is_pushed_and_in_the_box() {
    let (org, retry) = Org::queued(false);
    let pushed = org.pushed();
    assert!(pushed.iter().any(|t| t.contains(&retry)), "{pushed:?}");
    let (org, retry) = Org::queued(false);
    let boxed = org.boxed();
    assert!(boxed.iter().any(|t| t.contains(&retry)), "{boxed:?}");
}
