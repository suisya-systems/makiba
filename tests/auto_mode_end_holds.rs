//! Issue 1500 (diff review): once the person said yes to ending a task whose step auto mode
//! refused again, no other refusal's entry sends its worker back.
//!
//! The entries are rows as makibad's pass writes them (tests/auto_mode_refused_again.rs drives the
//! pass itself); the answers go through a `Door` in this process.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::park;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::params;
use serde_json::json;
use std::sync::Arc;

struct Org {
    _tmp: tempfile::TempDir,
    w: StateWriter,
    door: Door,
    person: String,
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
            person,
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
        park::settle(&self.w).unwrap();
    }

    /// The run's status, and how many messages reached its worker.
    fn state(&self) -> (String, i64) {
        self.w
            .conn()
            .query_row(
                "SELECT status, (SELECT count(*) FROM messages WHERE recipient = 'w-t')
                 FROM runs WHERE task_id = 't'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }
}

#[test]
fn a_yes_to_another_step_does_not_wake_a_task_the_person_ended() {
    for other_is_newer in [true, false] {
        let org = Org::new();
        let (end, other) = if other_is_newer {
            (org.entry(true), org.entry(false))
        } else {
            let other = org.entry(false);
            (org.entry(true), other)
        };
        org.yes(end);
        assert_eq!(org.state(), ("parked".into(), 0));
        org.yes(other);
        assert_eq!(org.state(), ("parked".into(), 0), "{other_is_newer}");
    }
}

/// Without that yes, the yes to another step sends the worker back, as before.
#[test]
fn a_yes_to_another_step_wakes_a_task_the_person_has_not_ended() {
    let org = Org::new();
    let (_, other) = (org.entry(true), org.entry(false));
    org.yes(other);
    assert_eq!(org.state(), ("suspended".into(), 1));
}
