//! Issue 1728: a worker's question still open is given to the new secretary at a renewal.
//!
//! In process: reports and messages go through the door as the agents' do, `Delivery` pushes
//! them into a channel that records what it was handed, and the renewal is its `renew` row with
//! a verified launch, stepped by one `Secretary::pass`. The new secretary reads with `inbox`.

use makiba::agents::Seen;
use makiba::base::stub::Stub;
use makiba::daemon::delivery::{Channel, Delivery, SeenReader};
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::inbox::inbox;
use makiba::daemon::secretary::Secretary;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::params;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// A secretary channel that records every text it takes.
#[derive(Clone, Default)]
struct Taken(Arc<Mutex<Vec<String>>>);

impl Channel for Taken {
    fn reaches(&self, recipient: &str) -> bool {
        recipient == "secretary"
    }
    fn push(&self, _recipient: &str, text: &str) -> Result<(), String> {
        self.0.lock().unwrap().push(text.to_string());
        Ok(())
    }
}

struct Org {
    dir: tempfile::TempDir,
    w: StateWriter,
    door: Door,
    secretary: String,
    /// Issue 2298: what the old secretary's conversation shows.
    shown: Arc<Mutex<Vec<Seen>>>,
}

impl Org {
    fn new() -> Org {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let secretary = issue_key(
            &w,
            Role::Secretary,
            "secretary",
            None,
            Some("old-secretary"),
        )
        .unwrap();
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        Org {
            dir,
            w,
            door,
            secretary,
            shown: Arc::default(),
        }
    }

    /// Issue 2298: the reader of the secretary's conversation, which shows what `show` wrote for
    /// the old secretary's launch only.
    fn seen(&self) -> SeenReader {
        let shown = Arc::clone(&self.shown);
        Box::new(move |spawn| {
            (spawn == Some("old-secretary")).then(|| shown.lock().unwrap().clone())
        })
    }

    /// Issue 2298: the old secretary's conversation shows message `id`, written now.
    fn show(&self, id: i64) {
        let at: String = self
            .w
            .conn()
            .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| {
                r.get(0)
            })
            .unwrap();
        self.shown.lock().unwrap().push(Seen { id, at });
    }

    /// A run at work, and its worker's key.
    fn run(&self, task: &str) -> String {
        let run = self
            .w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                pattern: Some("B"),
                title: Some(task),
                status: Some("in_use"),
                branch: None,
                pr_url: None,
                pr_state: None,
                issue_refs: None,
                verification: None,
                worker_dir_abs_path: None,
                commit_short: None,
                commit_full: None,
                outcome_note: None,
                workstream_slug: None,
            })
            .unwrap();
        issue_key(&self.w, Role::Worker, &format!("w-{task}"), Some(run), None).unwrap()
    }

    fn call(&self, key: &str, verb: &str, args: Value) -> Value {
        self.door
            .handle(Some(key), verb, args, None, true)
            .unwrap_or_else(|e| panic!("{verb}: {e:?}"))
    }

    /// The id of the report.
    fn report(&self, key: &str, task: &str, state: &str) -> i64 {
        self.call(
            key,
            "report",
            json!({"state": state, "task": task, "text": format!("{state} of {task}")}),
        )["id"]
            .as_i64()
            .unwrap()
    }

    /// A `pending` entry of `task` with the person, answered when `answered`.
    fn entry(&self, task: &str, answered: bool) {
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, status, answer, answered_at)
                 SELECT id, 'question', 'q',
                        CASE WHEN ?2 THEN 'answered' ELSE 'escalated' END,
                        CASE WHEN ?2 THEN 'yes' END,
                        CASE WHEN ?2 THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') END
                 FROM runs WHERE task_id = ?1",
                params![task, answered],
            )
            .unwrap();
    }

    /// What the monitor records of the old secretary's terminal.
    fn old_secretary_is(&self, state: &str) {
        let payload = json!({"role": "secretary", "spawn_id": "old-secretary", "state": state});
        self.w
            .append_event(&NewEvent {
                kind: "terminal_status",
                payload: Some(&payload),
                ..Default::default()
            })
            .unwrap();
    }

    /// Every message waiting for the secretary is read, as the old one did.
    fn read_all(&self) {
        while inbox(&self.w, "secretary").unwrap().more {}
    }

    /// A renewal whose new secretary is verified, taken up by one pass.
    fn renew(&self) {
        let c = self.w.conn();
        c.execute(
            "INSERT INTO run_launch (run_id, role, spawn_id, agent, brief, worktree, stage,
                                     verified_at)
             VALUES (NULL, 'secretary', 'new-secretary', 'fake', 'b', 'f', 'verified',
                     strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO commands (actor, verb, args_json, result_json)
             VALUES ('secretary', 'renew', ?1, ?2)",
            [
                json!({"handover": "h"}).to_string(),
                json!({"ok": true, "result": {"old": "old-secretary", "new": "new-secretary"}})
                    .to_string(),
            ],
        )
        .unwrap();
        Secretary::from_env(self.dir.path())
            .pass(&self.w, &Stub::new())
            .unwrap();
        let status: String = c
            .query_row(
                "SELECT status FROM commands WHERE verb = 'renew'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(status, "done", "the renewal did not finish");
    }

    /// The ids the new secretary finds in its box.
    fn new_box(&self) -> Vec<i64> {
        inbox(&self.w, "secretary")
            .unwrap()
            .messages
            .iter()
            .map(|m| m.id)
            .collect()
    }
}

/// The open questions, delivered to the old secretary, are in the new one's box; nothing else is.
#[test]
fn only_the_open_questions_are_in_the_new_secretarys_box() {
    let org = Org::new();
    let open = org.run("open");
    let question = org.report(&open, "open", "blocked");

    // The newest of two blocked reports stands for the question.
    let again = org.run("again");
    org.report(&again, "again", "blocked");
    let newest = org.report(&again, "again", "blocked");

    // Answered before the question, so the question after it is open.
    let earlier = org.run("earlier");
    org.entry("earlier", true);
    org.w
        .conn()
        .execute(
            "UPDATE pending SET answered_at = '2000-01-01T00:00:00.000Z'",
            [],
        )
        .unwrap();
    let after_answer = org.report(&earlier, "earlier", "blocked");

    let sent = org.run("sent");
    org.report(&sent, "sent", "blocked");
    org.call(
        &org.secretary,
        "send",
        json!({"to": "w-sent", "text": "go on"}),
    );

    let went_on = org.run("went-on");
    org.report(&went_on, "went-on", "blocked");
    org.report(&went_on, "went-on", "start");

    let done = org.run("done");
    org.report(&done, "done", "done");

    let asked = org.run("asked");
    org.report(&asked, "asked", "blocked");
    org.entry("asked", false);

    let answered = org.run("answered");
    org.report(&answered, "answered", "blocked");
    org.entry("answered", true);

    let closed = org.run("closed");
    org.report(&closed, "closed", "blocked");
    org.w
        .conn()
        .execute(
            "UPDATE runs SET status = 'abandoned' WHERE task_id = 'closed'",
            [],
        )
        .unwrap();

    org.read_all();
    assert!(org.new_box().is_empty());
    org.renew();
    assert_eq!(org.new_box(), [question, newest, after_answer]);
}

/// The old secretary's last turn started on the question's push and it was replaced at once: the
/// question was confirmed as delivered, and is given again.
#[test]
fn a_question_the_replaced_secretarys_turn_confirmed_is_pushed_again() {
    let org = Org::new();
    let worker = org.run("t1");
    org.old_secretary_is("done");
    let question = org.report(&worker, "t1", "blocked");
    let taken = Taken::default();
    let mut delivery = Delivery::new(Box::new(taken.clone())).with_seen(org.seen());
    delivery.pass(&org.w).unwrap();
    org.old_secretary_is("working");
    // Issue 2298: its conversation shows the question.
    org.show(question);
    delivery.pass(&org.w).unwrap();
    assert!(org.new_box().is_empty(), "the push was not confirmed");

    org.renew();
    delivery.pass(&org.w).unwrap();
    let texts = taken.0.lock().unwrap().clone();
    assert_eq!(texts.len(), 2, "{texts:?}");
    assert!(
        texts[1].contains(&format!("id=\"{question}\"")),
        "{texts:?}"
    );
}

/// The same, with the confirmation still to be read when the renewal finishes: it does not take
/// the question from the new secretary.
#[test]
fn a_late_confirmation_of_the_replaced_secretary_does_not_take_the_question() {
    let org = Org::new();
    let worker = org.run("t1");
    org.old_secretary_is("done");
    let question = org.report(&worker, "t1", "blocked");
    let taken = Taken::default();
    let mut delivery = Delivery::new(Box::new(taken.clone())).with_seen(org.seen());
    delivery.pass(&org.w).unwrap();
    org.old_secretary_is("working");
    // Issue 2298: its conversation shows the question.
    org.show(question);

    org.renew();
    delivery.pass(&org.w).unwrap();
    // The pass after the second push: the replaced secretary's turn does not confirm that one.
    delivery.pass(&org.w).unwrap();
    let texts = taken.0.lock().unwrap().clone();
    assert_eq!(texts.len(), 2, "{texts:?}");
    assert!(
        texts[1].contains(&format!("id=\"{question}\"")),
        "{texts:?}"
    );
    assert_eq!(org.new_box(), [question]);
}
