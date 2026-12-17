//! Issue 2340: a range report counts a landing recorded before the range's end as reflected.
//!
//! A task closed `completed` while makibad's merge act on its pull request is done but its
//! `pr_merged` is not read yet (the PR watch follows a completed run of a range for exactly that
//! landing) is a landing already recorded by the act's outcome: the range that ends then reports
//! its Issue as landed, not as a change that ended without reaching the project.
//!
//! No daemon runs: the test seeds a state of its own and drives the door in this process.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::sync::Arc;

struct Org {
    _tmp: tempfile::TempDir,
    db: std::path::PathBuf,
    w: StateWriter,
    door: Door,
    person: String,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir_all(root.join("state")).unwrap();
        let db = root.join("state/state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let w = StateWriter::open(&db).unwrap();
        Org {
            _tmp: tmp,
            db,
            w,
            door,
            person,
        }
    }

    fn event(&self, task: Option<&str>, kind: &str, payload: Value) -> i64 {
        self.w
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: task,
                ..Default::default()
            })
            .unwrap()
    }

    /// An approved range of Issue 1 with its one run `t1` closed `completed` and its pull request
    /// o/p#11 registered.
    fn range_with_closed_run(&self) -> i64 {
        self.w
            .conn()
            .execute_batch(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approval_mode, approved_by, approved_at)
                 VALUES ((SELECT id FROM projects WHERE slug = 'p'), '[1]', 1, 1, 'Do it.',
                         'secretary', 'active', 'human', 'person',
                         strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            )
            .unwrap();
        let id = self.w.conn().last_insert_rowid();
        let read = self.event(
            None,
            "range_read",
            json!({"range_id": id, "complete": true, "through": 0}),
        );
        self.w
            .conn()
            .execute(
                "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                                               admitted) VALUES (?1, ?2, 0, 1, 'Landed', 'b', 1)",
                rusqlite::params![id, read],
            )
            .unwrap();
        self.w
            .upsert_run(&RunUpsert {
                task_id: "t1",
                project_slug: "p",
                title: Some("run title"),
                status: Some("completed"),
                ..Default::default()
            })
            .unwrap();
        self.w
            .conn()
            .execute("UPDATE runs SET range_id = ?1 WHERE task_id = 't1'", [id])
            .unwrap();
        self.event(
            None,
            "belt_dispatched",
            json!({"range_id": id, "issue": 1, "task_id": "t1"}),
        );
        self.event(
            Some("t1"),
            "pr_opened",
            json!({"repo": "o/p", "pr": 11, "head_oid": "aaaa"}),
        );
        id
    }

    /// makibad's merge act on o/p#11 that ended `merge_done`.
    fn merge_done(&self) {
        let attempt = self.event(
            Some("t1"),
            "merge_attempted",
            json!({"repo": "o/p", "pr": 11, "head": "aaaa"}),
        );
        self.event(
            Some("t1"),
            "merge_done",
            json!({"repo": "o/p", "pr": 11, "head": "aaaa", "attempt": attempt}),
        );
    }

    fn end_and_report(&self, id: i64) -> Value {
        self.door
            .handle(
                Some(&self.person),
                "range",
                json!({"action": "end", "id": id, "reason": "enough"}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("range end {id}: {e:?}"));
        let status = makiba::status_local::read(&self.db).unwrap();
        status["ranges"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == json!(id))
            .unwrap_or_else(|| panic!("range {id} not listed: {status}"))["report"]
            .clone()
    }
}

/// The merge act's `merge_done` is recorded before the range ends; the PR watch has not read the
/// merge yet, so no `pr_merged` exists: the report lists the Issue as landed.
#[test]
fn a_merge_done_before_the_range_end_is_reflected_in_its_report() {
    let org = Org::new();
    let id = org.range_with_closed_run();
    org.merge_done();
    let report = org.end_and_report(id);
    assert_eq!(report["trigger"], json!("ended"), "{report}");
    assert_eq!(
        report["landed"],
        json!([{"issue": 1, "pr": 11, "text": "Landed"}]),
        "{report}"
    );
    assert_eq!(report["unlanded"], json!([]), "{report}");
}

/// A completed run with no landing record of any kind stays unlanded.
#[test]
fn a_closed_run_with_no_landing_record_stays_unlanded() {
    let org = Org::new();
    let id = org.range_with_closed_run();
    let report = org.end_and_report(id);
    assert_eq!(report["landed"], json!([]), "{report}");
    assert_eq!(report["unlanded"][0]["issue"], json!(1), "{report}");
}
