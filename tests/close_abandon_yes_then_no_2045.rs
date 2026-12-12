//! Issue 2045: a yes to a task's abandon question stops counting once the person answers the
//! same question, asked again for the run, other than yes.
//!
//! A yes does not keep its own question from being asked again, nor does an escalated entry, so
//! the person can answer yes and later no to the same abandon question, in either order of the
//! entries. The newer answer decides: the secretary's close that
//! names the older yes is refused, and `park::settle` no longer keeps the parked run asleep for
//! that yes. The door runs in this process on a temporary `state.db` with the stand-in base, as
//! in tests/close_abandon_yes_2045.rs.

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

const REASON: &str = "superseded by another task";

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    person: String,
    secretary: String,
}

impl Org {
    /// One `in_use` run of `task`, with a worker key and a tagged terminal on the base.
    fn new(task: &str) -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let base = Arc::new(Stub::new());
        let run = w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        issue_key(&w, Role::Worker, &format!("w-{task}"), Some(run), None).unwrap();
        base.launch(&LaunchSpec {
            argv: vec!["sleep".into(), "60".into()],
            cwd: "/".into(),
            name: format!("w-{task}"),
            tags: BTreeMap::from([
                ("makiba.role".to_string(), "worker".to_string()),
                ("makiba.task_id".to_string(), task.to_string()),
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

    /// The secretary's escalated entry asking `task`'s abandon question, answered `answer` by
    /// the person; its id.
    fn answered(&self, task: &str, answer: &str) -> i64 {
        let id = self.asked(task);
        self.answer(id, answer);
        id
    }

    fn answer(&self, id: i64, answer: &str) {
        self.ask(&self.person, "answer", json!({"id": id, "answer": answer}))
            .unwrap();
    }

    /// The secretary's escalated entry asking `task`'s abandon question; its id.
    fn asked(&self, task: &str) -> i64 {
        let v = self
            .ask(
                &self.secretary,
                "pending",
                json!({"action": "add", "task": task,
                       "question": format!("Abandon {task} and close it as abandoned"),
                       "background": "the task is no longer needed",
                       "if_yes": "the run is closed as abandoned",
                       "if_no": "the run stays open",
                       "recommend": "yes", "why": REASON}),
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

    fn status(&self, task: &str) -> String {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap()
            .query_row("SELECT status FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .unwrap()
    }
}

/// Parked as tests/close_abandon_yes_2045.rs parks a run: with its verified launch, so that
/// `park::settle` can wake it.
fn park(org: &Org, task: &str) {
    Connection::open(&org.db)
        .unwrap()
        .execute(
            "UPDATE runs SET status = 'parked' WHERE task_id = ?1",
            [task],
        )
        .unwrap();
    Connection::open(&org.db)
        .unwrap()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, conversation_id)
             VALUES ((SELECT id FROM runs WHERE task_id = ?1), 's1', 'fake', 'b', '/w',
                     'verified', 'c1')",
            [task],
        )
        .unwrap();
}

fn refused(org: &Org, task: &str, yes: i64) {
    let e = org
        .ask(
            &org.secretary,
            "close",
            json!({"task_id": task, "abandon": true, "reason": REASON, "pending": yes}),
        )
        .expect_err("the newer no decides");
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    assert_eq!(org.status(task), "in_use");
}

#[test]
fn a_yes_followed_by_the_persons_no_to_the_same_abandon_question_does_not_close_the_run() {
    let org = Org::new("t4");
    let yes = org.answered("t4", "yes");
    org.answered("t4", "no");
    refused(&org, "t4", yes);
}

#[test]
fn a_yes_to_the_newer_entry_followed_by_a_no_to_the_older_one_does_not_close_the_run() {
    // An escalated entry does not stop the same question being asked again, so two entries of it
    // are open at once and the person answers the newer one first.
    let org = Org::new("t6");
    let older = org.asked("t6");
    let newer = org.asked("t6");
    assert_ne!(older, newer);
    org.answer(newer, "yes");
    org.answer(older, "no");
    refused(&org, "t6", newer);
}

#[test]
fn a_parked_run_is_woken_by_the_persons_no_after_an_earlier_yes_to_its_abandon_question() {
    let org = Org::new("t5");
    org.answered("t5", "yes");
    park(&org, "t5");
    org.answered("t5", "no");
    assert_eq!(org.status("t5"), "suspended");
}

#[test]
fn a_parked_run_is_woken_by_the_persons_no_to_the_older_entry_after_a_yes_to_the_newer() {
    let org = Org::new("t7");
    let older = org.asked("t7");
    let newer = org.asked("t7");
    org.answer(newer, "yes");
    park(&org, "t7");
    org.answer(older, "no");
    assert_eq!(org.status("t7"), "suspended");
}
