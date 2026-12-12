//! Issue 2045: the secretary's `close` with `abandon` needs the person's recorded yes.
//!
//! L-N5 ("A worker ends only when the secretary has its report, or a person says so.") is held
//! for an abandon by the record the close verb already reads for an accepted limit: `pending`
//! names an entry of the task's run, asking `Abandon <task_id> and close it as abandoned` with the
//! close's reason as its `why`, that the person answered yes themself. Only the person answers
//! that entry (not the secretary, not the operator), and its answer goes to the secretary, so it
//! wakes no worker. The person's own abandon needs none of it.
//!
//! The door runs in this process on a temporary `state.db` with the stand-in base, as in
//! tests/close_gate.rs: each run has a worker terminal on the base and a worker key, so "nothing
//! is ended" can be looked at.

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
    base: Arc<Stub>,
    door: Door,
    person: String,
    operator: String,
    secretary: String,
}

impl Org {
    /// One `in_use` run per task, each with a worker key and a tagged terminal on the base.
    fn new(tasks: &[&str]) -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let base = Arc::new(Stub::new());
        for task in tasks {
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
        }
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let operator = issue_key(&w, Role::Person, "operator", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, base.clone(), "fake".into());
        Org {
            _tmp: tmp,
            db,
            base,
            door,
            person,
            operator,
            secretary,
        }
    }

    fn ask(&self, key: &str, verb: &str, args: Value) -> Response {
        self.door.handle(Some(key), verb, args, None, false)
    }

    /// The secretary's entry for `task` asking `question` with `why`, escalated; its id.
    fn entry(&self, task: &str, question: &str, why: &str) -> i64 {
        let v = self
            .ask(
                &self.secretary,
                "pending",
                json!({"action": "add", "task": task, "question": question,
                       "background": "the task is no longer needed",
                       "if_yes": "the run is closed as abandoned",
                       "if_no": "the run stays open",
                       "recommend": "yes", "why": why}),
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

    fn answer(&self, key: &str, id: i64, answer: &str) -> Response {
        self.ask(key, "answer", json!({"id": id, "answer": answer}))
    }

    /// The abandon question of `task` with `why`, answered `answer` by the person; its id.
    fn answered(&self, task: &str, why: &str, answer: &str) -> i64 {
        let id = self.entry(task, &abandon_question(task), why);
        self.answer(&self.person, id, answer).unwrap();
        id
    }

    fn abandon(&self, key: &str, task: &str, pending: Option<i64>) -> Response {
        let mut args = json!({"task_id": task, "abandon": true, "reason": REASON});
        if let Some(p) = pending {
            args["pending"] = p.into();
        }
        self.ask(key, "close", args)
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    fn status(&self, task: &str) -> String {
        self.conn()
            .query_row("SELECT status FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// Each `run_closed` of `task`: its actor and payload.
    fn closed(&self, task: &str) -> Vec<(Option<String>, Value)> {
        let conn = self.conn();
        let mut q = conn
            .prepare(
                "SELECT e.actor, e.payload_json FROM events e JOIN runs r ON r.id = e.run_id
                 WHERE e.kind = 'run_closed' AND r.task_id = ?1 ORDER BY e.id",
            )
            .unwrap();
        q.query_map([task], |r| {
            Ok((
                r.get(0)?,
                serde_json::from_str(&r.get::<_, String>(1)?).unwrap(),
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    fn terminal_listed(&self, task: &str) -> bool {
        self.base
            .list()
            .unwrap()
            .iter()
            .any(|t| t.tags.get("makiba.task_id").map(String::as_str) == Some(task))
    }

    fn key_revoked(&self, task: &str) -> bool {
        self.conn()
            .query_row(
                "SELECT revoked_at IS NOT NULL FROM agents WHERE agent_id = ?1",
                [format!("w-{task}")],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The run of `task` is open and nothing of it was ended.
    fn untouched(&self, task: &str) {
        assert_eq!(self.status(task), "in_use", "{task}");
        assert!(self.closed(task).is_empty(), "{task}");
        assert!(self.terminal_listed(task), "{task}");
        assert!(!self.key_revoked(task), "{task}");
    }

    fn entry_status(&self, id: i64) -> (String, Option<String>) {
        self.conn()
            .query_row(
                "SELECT status, answered_by FROM pending WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    fn count(&self, sql: &str, task: &str) -> i64 {
        self.conn().query_row(sql, [task], |r| r.get(0)).unwrap()
    }
}

fn abandon_question(task: &str) -> String {
    format!("Abandon {task} and close it as abandoned")
}

fn conflict(r: Response) {
    let e = r.expect_err("refused");
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
}

#[test]
fn the_secretarys_abandon_without_the_persons_yes_is_refused_and_nothing_is_ended() {
    let org = Org::new(&["t1", "other", "no", "open", "why"]);
    // No yes at all.
    conflict(org.abandon(&org.secretary, "t1", None));
    org.untouched("t1");

    // A yes that does not fit is no yes. (A task's question is asked once, so each case of the
    // task's own abandon question has a task of its own.)
    let no = org.answered("no", REASON, "no");
    let open = org.entry("open", &abandon_question("open"), REASON);
    let why = org.answered("why", "another reason", "yes");
    let other_task = org.answered("other", REASON, "yes");
    let limit = org.entry(
        "t1",
        "Accept as a known limit of t1 and close it as completed: a finding",
        REASON,
    );
    org.answer(&org.person, limit, "yes").unwrap();
    for (task, p) in [
        ("no", no),
        ("open", open),
        ("why", why),
        ("t1", other_task),
        ("t1", limit),
    ] {
        conflict(org.abandon(&org.secretary, task, Some(p)));
        org.untouched(task);
    }
    org.untouched("other");

    // The yes names its reason: a pending with no reason is not a request.
    let e = org
        .ask(
            &org.secretary,
            "close",
            json!({"task_id": "other", "abandon": true, "pending": other_task}),
        )
        .expect_err("abandon with pending and no reason");
    assert_eq!(e.kind, ErrorKind::Usage, "{e:?}");
    org.untouched("other");
}

#[test]
fn the_secretarys_abandon_with_the_persons_recorded_yes_closes_the_run_abandoned() {
    let org = Org::new(&["t2", "own"]);
    let yes = org.answered("t2", REASON, "yes");
    org.abandon(&org.secretary, "t2", Some(yes)).unwrap();
    assert_eq!(org.status("t2"), "abandoned");
    let closed = org.closed("t2");
    assert_eq!(closed.len(), 1, "{closed:?}");
    assert_eq!(closed[0].0.as_deref(), Some("secretary"));
    assert_eq!(closed[0].1["status"], "abandoned");
    assert_eq!(closed[0].1["reason"], REASON);

    // The person says so themself: no entry is needed.
    org.ask(
        &org.person,
        "close",
        json!({"task_id": "own", "abandon": true}),
    )
    .unwrap();
    assert_eq!(org.status("own"), "abandoned");
    assert_eq!(org.closed("own")[0].0.as_deref(), Some("person"));
}

#[test]
fn the_abandon_question_is_answered_by_the_person_alone_and_wakes_no_worker() {
    let org = Org::new(&["t3"]);
    let id = org.entry("t3", &abandon_question("t3"), REASON);
    for key in [&org.secretary, &org.operator] {
        let e = org
            .answer(key, id, "yes")
            .expect_err("only the person answers it");
        assert_eq!(e.kind, ErrorKind::Denied, "{e:?}");
        assert_eq!(org.entry_status(id), ("escalated".to_string(), None));
    }

    // A parked worker waiting on that entry is not woken by the person's yes: it is to be closed.
    {
        // Parked as tests/design_approved_told_1804.rs parks a run: with its verified launch, so
        // that `park::settle` could wake it.
        let w = Connection::open(&org.db).unwrap();
        w.execute_batch(
            "UPDATE runs SET status = 'parked' WHERE task_id = 't3';
             INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, conversation_id)
             VALUES ((SELECT id FROM runs WHERE task_id = 't3'), 's1', 'fake', 'b', '/w',
                     'verified', 'c1');",
        )
        .unwrap();
    }
    let to_worker = "SELECT count(*) FROM messages WHERE recipient = 'w-' || ?1";
    let to_secretary = "SELECT count(*) FROM messages m JOIN runs r ON r.id = m.run_id
                        WHERE m.recipient = 'secretary' AND m.sender = 'person'
                          AND r.task_id = ?1";
    let worker_before = org.count(to_worker, "t3");
    let secretary_before = org.count(to_secretary, "t3");
    org.answer(&org.person, id, "yes").unwrap();
    assert_eq!(
        org.entry_status(id),
        ("answered".to_string(), Some("person".to_string()))
    );
    assert_eq!(org.status("t3"), "parked");
    assert_eq!(
        org.count(
            "SELECT count(*) FROM events e JOIN runs r ON r.id = e.run_id
             WHERE e.kind = 'run_unparked' AND r.task_id = ?1",
            "t3"
        ),
        0
    );
    assert_eq!(org.count(to_worker, "t3"), worker_before);
    assert_eq!(org.count(to_secretary, "t3"), secretary_before + 1);
}
