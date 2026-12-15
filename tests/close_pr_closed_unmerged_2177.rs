//! Issue 2177: a `close` of a task whose current pull request was closed without a merge is not
//! recorded as `completed`: it is refused (conflict), the answer says the pull request was closed
//! unmerged, and neither the run's status nor the ledger says completed.
//!
//! The door runs in this process on a temporary `state.db` with the stand-in base.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    secretary: String,
}

impl Org {
    /// One `in_use` run of `task` with a done report of its worker.
    fn new(task: &str) -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let run = w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        let worker = issue_key(&w, Role::Worker, &format!("w-{task}"), Some(run), None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        door.handle(
            Some(&worker),
            "report",
            json!({"state": "done", "task": task, "text": "finished"}),
            None,
            false,
        )
        .unwrap();
        Org {
            _tmp: tmp,
            db,
            door,
            secretary,
        }
    }

    fn event(&self, task: &str, kind: &str, pr: i64) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&json!({"repo": "o/p", "pr": pr, "head_oid": "a".repeat(40)})),
            run_task_id: Some(task),
            ..Default::default()
        })
        .unwrap();
    }

    fn close(&self, task: &str) -> Response {
        self.door.handle(
            Some(&self.secretary),
            "close",
            json!({"task_id": task}),
            None,
            false,
        )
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

    fn closed_payloads(&self, task: &str) -> Vec<Value> {
        let conn = self.conn();
        let mut q = conn
            .prepare(
                "SELECT e.payload_json FROM events e JOIN runs r ON r.id = e.run_id
                 WHERE e.kind = 'run_closed' AND r.task_id = ?1",
            )
            .unwrap();
        q.query_map([task], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str(&p.unwrap()).unwrap())
            .collect()
    }
}

#[test]
fn close_after_the_pull_request_was_closed_unmerged_is_refused_not_completed() {
    let org = Org::new("t1");
    org.event("t1", "pr_opened", 248);
    org.event("t1", "pr_closed", 248);
    let e = org.close("t1").unwrap_err();
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    let said = format!("{e:?}");
    assert!(
        said.contains("closed without a merge"),
        "the answer says why: {said}"
    );
    assert_ne!(org.status("t1"), "completed");
    assert!(org.closed_payloads("t1").is_empty());
}

#[test]
fn close_after_the_closed_pull_request_was_reopened_or_replaced_is_completed() {
    for again in ["pr_reopened", "pr_opened"] {
        let task = format!("t-{again}");
        let org = Org::new(&task);
        org.event(&task, "pr_opened", 248);
        org.event(&task, "pr_closed", 248);
        org.event(&task, again, 249);
        org.close(&task).unwrap();
        assert_eq!(org.status(&task), "completed", "{again}");
        assert_eq!(org.closed_payloads(&task)[0]["status"], "completed");
    }
}
