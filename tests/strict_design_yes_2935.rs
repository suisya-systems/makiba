//! Issue 2935 (line L-K13): what counts as a yes to the design of a design-first task. While such a
//! task waits for that yes, only the person's side answers its design question, only once it is
//! escalated, and only when a yes to it does nothing else.

use makiba::base::BaseDenies;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::prepare::{DESIGN_WAIT, Places, Prepare};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

const DESIGN: &str = "Approve the design of t1?";

/// One `state.db` with run `t1`, dispatched design-first by hand, its door and three keys.
struct Case {
    door: Door,
    tmp: tempfile::TempDir,
    db: PathBuf,
    secretary: String,
    person: String,
    operator: String,
}

impl Case {
    fn new() -> Case {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.append_event(&NewEvent {
            kind: "delegate_sent",
            actor: Some("secretary"),
            payload: Some(&json!({"task_id": "t1", "design_first": true})),
            run_task_id: Some("t1"),
            ..Default::default()
        })
        .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let operator = issue_key(&w, Role::Person, "operator", None, None).unwrap();
        Case {
            door: Door::new(w, Arc::new(Stub::new()), "fake".into()),
            tmp,
            db,
            secretary,
            person,
            operator,
        }
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn ask(&self, key: &str, verb: &str, args: Value) -> Response {
        self.door.handle(Some(key), verb, args, None, false)
    }

    /// `pending add` by the secretary of `question` tagged as the design's, with `extra`.
    fn add(&self, question: &str, extra: Value) -> i64 {
        let mut args = json!({
            "action": "add", "task": "t1", "question": question, "background": "b",
            "if_yes": "y", "if_no": "n", "recommend": "yes", "why": "w",
            "stop_kind": "design", "recommend_answer": "yes",
        });
        for (k, v) in extra.as_object().unwrap() {
            args[k] = v.clone();
        }
        let r = self.ask(&self.secretary, "pending", args);
        r.unwrap_or_else(|e| panic!("add {question}: {e:?}"))["id"]
            .as_i64()
            .unwrap()
    }

    fn escalate(&self, id: i64) -> Response {
        let args = json!({"action": "escalate", "id": id});
        self.ask(&self.secretary, "pending", args)
    }

    fn escalated(&self, question: &str) -> i64 {
        let id = self.add(question, json!({}));
        self.escalate(id).unwrap();
        id
    }

    /// `merge hold` for the person's answer, its question of stop kind `kind`.
    fn hold(&self, kind: &str) -> Response {
        let args = json!({
            "action": "hold", "task": "t1", "for_person": true, "reason": DESIGN,
            "background": "b", "if_yes": "y", "if_no": "n", "recommend": "yes", "why": "w",
            "stop_kind": kind, "recommend_answer": "yes",
        });
        self.ask(&self.secretary, "merge", args)
    }

    fn answer(&self, key: &str, id: i64, answer: &str) -> Response {
        self.ask(key, "answer", json!({"id": id, "answer": answer}))
    }

    fn status(&self, id: i64) -> String {
        self.conn()
            .query_row("SELECT status FROM pending WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// The entry as an older makibad left it: `status`, and `key` of its context set to `value`.
    fn left(&self, id: i64, status: &str, key: &str, value: Value) {
        self.conn()
            .execute(
                "UPDATE pending SET status = ?2,
                   context_json = json_set(context_json, ?3, json(?4)) WHERE id = ?1",
                params![id, status, format!("$.{key}"), value.to_string()],
            )
            .unwrap();
    }

    /// Whether the design of `t1` still waits, as makibad's marker for the commit hook says.
    fn waits(&self) -> bool {
        let state = self.db.parent().unwrap();
        let places = Places {
            workers: self.tmp.path().join("workers"),
            docs: self.tmp.path().join("docs"),
            repos: self.tmp.path().join("repos"),
            settings: state.join("settings"),
            state_db: self.db.clone(),
        };
        let w = StateWriter::open(&self.db).unwrap();
        Prepare::new(places, BaseDenies::default())
            .design_markers(&w)
            .unwrap();
        state
            .join("git-hooks")
            .join(DESIGN_WAIT)
            .join("t1")
            .exists()
    }

    /// The answer was refused, and the entry and the hold are as they were.
    fn kept(&self, id: i64, status: &str, r: Response) {
        assert!(r.is_err(), "the answer was taken: {r:?}");
        assert_eq!(self.status(id), status);
        assert!(self.waits(), "the design counts as approved");
    }
}

/// Cases 1 and 2: a question whose yes does something else is not put to the person as the
/// design's, also when the tag and the other field came in two adds.
#[test]
fn a_question_that_asks_something_else_is_not_escalated_as_the_design() {
    let c = Case::new();
    let abandon = c.add("Abandon t1 and close it as abandoned", json!({}));
    let limit = c.add(
        "Accept as a known limit of t1 and close it as completed: it is slow",
        json!({}),
    );
    let language = c.add(
        "Approve the change to the language check of o/r#7: words.txt",
        json!({}),
    );
    let rounds = c.add(
        "Allow 9 diff review rounds for t1?",
        json!({"review_rounds": 9}),
    );
    let merged = c.add("Allow 8 diff review rounds for t1?", json!({}));
    let again = c.add(
        "Allow 8 diff review rounds for t1?",
        json!({"review_rounds": 8, "stop_kind": null}),
    );
    assert_eq!(merged, again, "two adds of one open question are one entry");
    for id in [abandon, limit, language, rounds, merged] {
        let r = c.escalate(id);
        assert!(r.is_err(), "entry {id} was escalated: {r:?}");
        assert_eq!(c.status(id), "open");
    }
    assert!(c.waits());
}

/// Case 1, an entry an older makibad escalated: the person's yes is refused, their no is taken.
#[test]
fn an_escalated_question_that_asks_something_else_takes_no_yes() {
    let c = Case::new();
    let id = c.escalated("Allow 9 diff review rounds for t1?");
    c.left(id, "escalated", "review_rounds", json!(9));
    c.kept(id, "escalated", c.answer(&c.person, id, "yes"));
    c.answer(&c.person, id, "no").unwrap();
    assert!(c.waits());
}

/// Case 3: a draft takes no answer; escalated, the same entry takes the person's yes.
#[test]
fn a_draft_of_the_design_question_takes_no_answer() {
    let c = Case::new();
    let id = c.add(DESIGN, json!({}));
    for key in [&c.person, &c.operator] {
        for answer in ["yes", "no"] {
            c.kept(id, "open", c.answer(key, id, answer));
        }
    }
    c.escalate(id).unwrap();
    c.answer(&c.person, id, "yes").unwrap();
    assert!(!c.waits(), "the person's yes opens the hold");
}

/// Case 3, across an upgrade: a no an older makibad took to a draft does not become a yes. The
/// person's no to an escalated question still does, while the worker has not received it.
#[test]
fn a_no_to_an_old_draft_does_not_become_a_yes() {
    let c = Case::new();
    // The tag is set after the answer, so that the answer is taken as an older makibad took it.
    let draft = c.add(DESIGN, json!({"stop_kind": "other"}));
    c.answer(&c.person, draft, "no").unwrap();
    c.left(draft, "answered", "kind", json!("design"));
    c.kept(draft, "answered", c.answer(&c.person, draft, "yes"));
    // An escalate that only links the answered entry to an unasked question escalates nothing.
    StateWriter::open(&c.db)
        .unwrap()
        .append_event(&NewEvent {
            kind: "anomaly_raised",
            actor: Some("makibad"),
            payload: Some(&json!({"rule": "unasked_question", "turn_key": "s#1"})),
            ..Default::default()
        })
        .unwrap();
    let link = json!({"action": "escalate", "id": draft, "covers": "s#1"});
    let r = c.ask(&c.secretary, "pending", link).unwrap();
    assert_eq!(r["status"], json!("answered"), "{r}");
    c.kept(draft, "answered", c.answer(&c.person, draft, "yes"));

    let asked = c.escalated("Approve the second design of t1?");
    c.answer(&c.person, asked, "no").unwrap();
    assert!(c.waits());
    c.answer(&c.person, asked, "yes").unwrap();
    assert!(!c.waits(), "the changed answer opens the hold");
}

/// Case 5: an answer that would not count is refused and the question stays with the person; the
/// operator's yes counts as before (Issue 1201). Once the design has its yes, a further design
/// question is answered as before.
#[test]
fn an_answer_that_does_not_count_leaves_the_question_to_the_person() {
    let c = Case::new();
    let id = c.escalated(DESIGN);
    for answer in ["yes", "no"] {
        c.kept(id, "escalated", c.answer(&c.secretary, id, answer));
    }
    c.answer(&c.operator, id, "yes").unwrap();
    assert!(!c.waits(), "the operator's yes opens the hold");
    let later = c.escalated("May the design of t1 also edit a second test?");
    c.answer(&c.secretary, later, "no").unwrap();
    assert_eq!(c.status(later), "answered");
}

/// Case 3, after the yes: a second draft takes no yes either, so once the first yes is changed to a
/// no, nothing else counts and the task waits again.
#[test]
fn a_yes_to_a_draft_never_stands_in_for_the_first() {
    let c = Case::new();
    let first = c.escalated(DESIGN);
    c.answer(&c.person, first, "yes").unwrap();
    let second = c.add("May the design of t1 also edit a second test?", json!({}));
    let r = c.answer(&c.operator, second, "yes");
    assert!(r.is_err(), "the draft's yes was taken: {r:?}");
    c.answer(&c.person, first, "no").unwrap();
    assert!(c.waits(), "the draft's yes counts for the design");
}

/// Case 6: the design that waits for its yes is not asked through a hold for the person.
#[test]
fn a_hold_for_the_person_does_not_ask_for_the_design() {
    let c = Case::new();
    let r = c.hold("design");
    assert!(r.is_err(), "the hold asked for the design: {r:?}");
    let made: i64 = c
        .conn()
        .query_row("SELECT count(*) FROM pending", [], |r| r.get(0))
        .unwrap();
    assert_eq!(made, 0, "a refused hold leaves no entry");
    c.hold("other").unwrap();
}

/// Case 6, across an upgrade: a hold's question an older makibad tagged as the design's takes no
/// yes, and an ordinary hold recorded before its withdrawal outlives the yes to the design.
#[test]
fn an_old_holds_design_question_takes_no_yes_and_the_task_can_stay_held() {
    let c = Case::new();
    let r = c.hold("other").unwrap();
    let id = r["pending_id"].as_i64().unwrap();
    c.left(id, "escalated", "kind", json!("design"));
    c.kept(id, "escalated", c.answer(&c.person, id, "yes"));

    let ordinary = json!({"action": "hold", "task": "t1", "reason": "the release waits"});
    c.ask(&c.secretary, "merge", ordinary).unwrap();
    let withdraw = json!({"action": "withdraw", "id": id});
    c.ask(&c.secretary, "pending", withdraw).unwrap();
    let design = c.escalated("Approve the design of t1, asked alone?");
    c.answer(&c.person, design, "yes").unwrap();
    assert!(!c.waits());
    let lifted: i64 = c
        .conn()
        .query_row(
            "SELECT count(*) FROM events WHERE kind = 'merge_hold_lifted'
               AND json_extract(payload_json, '$.pending_id') IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(lifted, 0, "the yes to the design lifted the ordinary hold");
}
