//! Issue 1775: a pending entry that an entry the person already answered decides is refused when
//! the secretary adds it. The answered entry decides the same question, or a step that only carries
//! out its answer (its `if_yes` for a yes, its `if_no` for a no), for the same task or for a task
//! of the same Issue. The refusal names that entry and its answer. A different question of the
//! same task, and an entry of another task and Issue, are added as before.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::Connection;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;

const STEP: &str = "Write G1 into the Goal clause of tier-yomi#5";

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    secretary: String,
    person: String,
}

impl Org {
    /// Runs `t1` and `t2` of Issue p#1, `t3` of Issue p#2 and `t4` with no Issue.
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        for (task, refs) in [
            ("t1", Some(&["p#1"][..])),
            ("t2", Some(&["p#1"][..])),
            ("t3", Some(&["p#2"][..])),
            ("t4", None),
        ] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                status: Some("in_use"),
                issue_refs: refs,
                ..Default::default()
            })
            .unwrap();
        }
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

    /// The secretary's `pending add` of `q` for `task`, whose yes leads to `if_yes`.
    fn add(&self, task: &str, q: &str, if_yes: &str) -> Response {
        self.door.handle(
            Some(&self.secretary),
            "pending",
            json!({"action": "add", "task": task, "question": q, "background": "b",
                   "if_yes": if_yes, "if_no": "nothing changes", "recommend": "r", "why": "w"}),
            None,
            true,
        )
    }

    fn added(&self, task: &str, q: &str, if_yes: &str) -> i64 {
        let v = self
            .add(task, q, if_yes)
            .unwrap_or_else(|e| panic!("pending add {q:?} for {task}: {e:?}"));
        v["id"].as_i64().unwrap()
    }

    fn answer(&self, key: &str, id: i64, answer: &str) {
        self.door
            .handle(
                Some(key),
                "answer",
                json!({"id": id, "answer": answer}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("answer {id}: {e:?}"));
    }

    fn entries(&self) -> i64 {
        Connection::open(&self.db)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM pending", [], |r| r.get(0))
            .unwrap()
    }
}

/// The add was refused as a conflict whose message names entry `id` and its answer `answer`.
fn refused_naming(r: Response, id: i64, answer: &str) {
    let e = r.expect_err("the add is refused");
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    assert!(
        e.message.contains(&format!("pending entry {id} ")),
        "names the entry: {e:?}"
    );
    assert!(
        e.message.contains(&format!("{answer:?}")),
        "names its answer: {e:?}"
    );
}

#[test]
fn a_repeat_of_an_answered_question_is_refused_naming_the_entry_and_its_answer() {
    let org = Org::new();
    let asked = org.added("t1", "Go on with makiba#1761?", "the run goes on");
    org.answer(&org.person, asked, "no");
    let before = org.entries();

    refused_naming(
        org.add("t1", "Go on with makiba#1761?", "the run goes on"),
        asked,
        "no",
    );
    // The same words, spaced and cased otherwise.
    refused_naming(
        org.add("t1", "  go on with   MAKIBA#1761 ? ", "the run goes on"),
        asked,
        "no",
    );
    // Another task of the same Issue.
    refused_naming(
        org.add("t2", "Go on with makiba#1761?", "the run goes on"),
        asked,
        "no",
    );
    assert_eq!(org.entries(), before, "no entry was added");
}

#[test]
fn a_step_that_only_carries_out_an_answered_entry_is_refused() {
    let org = Org::new();
    let asked = org.added("t1", "Take G1 as the goal of tier-yomi#5?", STEP);
    org.answer(&org.person, asked, "yes");
    let before = org.entries();

    refused_naming(org.add("t1", &format!("{STEP}?"), "done"), asked, "yes");
    refused_naming(org.add("t2", STEP, "done"), asked, "yes");
    assert_eq!(org.entries(), before, "no entry was added");

    // The step of the answer not given decides nothing: a no's step is `if_no`.
    let other = org.added("t3", "Take G2 as the goal of tier-yomi#6?", "write G2");
    org.answer(&org.person, other, "no");
    let new = org.added("t3", "Write G2?", "done");
    assert!(new > other, "{new}");
}

#[test]
fn a_different_question_of_the_same_task_is_accepted() {
    let org = Org::new();
    let asked = org.added("t1", "Go on with makiba#1761?", "the run goes on");
    org.answer(&org.person, asked, "no");
    let other = org.added(
        "t1",
        "Close makiba#1761 as not planned?",
        "the Issue closes",
    );
    assert!(other > asked, "{other}");
    let r = org.add("t2", "Keep the branch of t2?", "the branch stays");
    assert!(r.is_ok(), "{r:?}");
}

#[test]
fn an_entry_of_another_task_or_issue_is_not_matched() {
    let org = Org::new();
    let asked = org.added("t1", "Go on with makiba#1761?", STEP);
    org.answer(&org.person, asked, "yes");
    for task in ["t3", "t4"] {
        let r = org.add(task, "Go on with makiba#1761?", STEP);
        assert!(r.is_ok(), "{task}: {r:?}");
        let r = org.add(task, STEP, "done");
        assert!(r.is_ok(), "{task}: {r:?}");
    }
}

/// Only the person's answer decides: a yes the secretary entered leaves the question to be asked
/// of the person, as the gates that count only the person's yes need.
#[test]
fn an_answer_the_secretary_entered_decides_nothing() {
    let org = Org::new();
    let asked = org.added("t1", "Go on with makiba#1761?", STEP);
    org.answer(&org.secretary, asked, "yes");
    let again = org.added("t1", "Go on with makiba#1761?", STEP);
    assert!(again > asked, "{again}");
}
