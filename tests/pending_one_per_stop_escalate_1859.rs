//! Issue 1859: two drafts added before either reached the person are not both escalated, and the
//! refusal is the secretary's: the person's own `pending add` is never refused for a stop.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    secretary: String,
    person: String,
}

impl Org {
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
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        Org {
            _tmp: tmp,
            db,
            door,
            secretary,
            person,
        }
    }

    fn pending(&self, key: &str, args: Value) -> Response {
        self.door.handle(Some(key), "pending", args, None, false)
    }

    fn add(&self, key: &str, question: &str, more: Value) -> Response {
        let mut args = json!({"action": "add", "task": "t1", "question": question,
                              "background": "b", "if_yes": "y", "if_no": "n", "recommend": "r",
                              "why": "w"});
        for (k, v) in more.as_object().unwrap() {
            args[k] = v.clone();
        }
        self.pending(key, args)
    }

    fn added(&self, key: &str, question: &str, more: Value) -> i64 {
        self.add(key, question, more).unwrap()["id"]
            .as_i64()
            .unwrap()
    }

    fn escalate(&self, id: i64) -> Response {
        self.pending(&self.secretary, json!({"action": "escalate", "id": id}))
    }
}

fn refused_naming(r: Response, id: i64) {
    let e = r.expect_err("refused");
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    assert!(
        e.message.contains(&format!("pending entry {id} ")),
        "names the entry: {e:?}"
    );
}

#[test]
fn a_second_draft_of_the_same_stop_is_not_escalated() {
    for more in [
        json!({"stop_kind": "design"}),
        json!({"review_rounds": 6}),
        json!({"stop_line": "budget"}),
    ] {
        let o = Org::new();
        let first = o.added(&o.secretary, "Question 6, first?", more.clone());
        let second = o.added(&o.secretary, "Question 6, second?", more);
        o.escalate(first).unwrap();
        refused_naming(o.escalate(second), first);
    }
}

#[test]
fn the_persons_own_add_is_not_refused_for_a_stop() {
    let o = Org::new();
    let design = json!({"stop_kind": "design"});
    let first = o.added(&o.secretary, "Is the design right?", design.clone());
    o.escalate(first).unwrap();
    refused_naming(
        o.add(&o.secretary, "May it be built?", design.clone()),
        first,
    );
    o.add(&o.person, "May it be built?", design).unwrap();
}

#[test]
fn a_stop_line_alone_does_not_join_decisions_of_different_kinds() {
    let diff = json!({"stop_line": "budget", "review_rounds": 6});
    for (first, second) in [
        (
            diff.clone(),
            json!({"stop_line": "budget", "review_rounds": 4, "review_kind": "design"}),
        ),
        (
            json!({"stop_line": "budget"}),
            json!({"stop_line": "budget", "stop_kind": "design"}),
        ),
        (
            json!({"stop_line": "budget", "stop_kind": "design"}),
            json!({"stop_line": "budget"}),
        ),
    ] {
        let o = Org::new();
        let a = o.added(&o.secretary, "Question 6 or 4 design rounds, first?", first);
        o.escalate(a).unwrap();
        let b = o.added(
            &o.secretary,
            "Question 6 or 4 design rounds, second?",
            second,
        );
        o.escalate(b).unwrap();
    }
}

#[test]
fn a_budget_question_and_a_review_round_question_do_not_block_each_other() {
    let budget = json!({"stop_line": "budget"});
    let rounds = json!({"stop_line": "budget", "review_rounds": 6});
    for (first, second) in [(budget.clone(), rounds.clone()), (rounds, budget)] {
        let o = Org::new();
        let a = o.added(&o.secretary, "Question 6, first?", first);
        o.escalate(a).unwrap();
        let b = o.added(&o.secretary, "Question 6, second?", second);
        o.escalate(b).unwrap();
    }
}

#[test]
fn a_hand_merge_request_does_not_block_a_design_or_review_round_question() {
    let o = Org::new();
    Connection::open(&o.db)
        .unwrap()
        .execute(
            "INSERT INTO pending (run_id, kind, question, context_json, status)
             VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 'merge', 'Merge it yourself.',
                     '{\"hand\":true}', 'escalated')",
            [],
        )
        .unwrap();
    for more in [
        json!({"stop_line": "tests", "stop_kind": "design"}),
        json!({"stop_line": "gate", "review_rounds": 6}),
    ] {
        let id = o.added(&o.secretary, "Question 6, of the design?", more);
        o.escalate(id).unwrap();
        o.pending(&o.secretary, json!({"action": "withdraw", "id": id}))
            .unwrap();
    }
}
