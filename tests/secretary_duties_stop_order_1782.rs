//! Issue 1782: a worker's stop is met by a pending entry numbered after its blocked report (the
//! report's `pending_max`), not by the clock: an older entry whose time reads later meets nothing,
//! and a newer entry whose time reads earlier (the clock went back) meets it.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::json;
use std::sync::Arc;

struct Org {
    _tmp: tempfile::TempDir,
    w: StateWriter,
    door: Door,
    worker: String,
}

fn org() -> Org {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.ensure_project("p", None, None).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t1",
        project_slug: "p",
        title: Some("A task"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    let run: i64 = w
        .conn()
        .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
        .unwrap();
    let worker = issue_key(&w, Role::Worker, "w-t1", Some(run), Some("spawn-t1")).unwrap();
    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    Org {
        _tmp: tmp,
        w,
        door,
        worker,
    }
}

impl Org {
    fn blocked(&self) {
        self.door
            .handle(
                Some(&self.worker),
                "report",
                json!({"state": "blocked", "task": "t1", "text": "A question."}),
                None,
                true,
            )
            .unwrap();
    }

    /// A question of t1 whose `created_at` reads `when` (an SQLite time modifier from now).
    fn entry(&self, when: &str) {
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, created_at)
                 VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 'question', 'Q?',
                         strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1))",
                [when],
            )
            .unwrap();
    }

    fn stops(&self) -> usize {
        makiba::daemon::duties::read(self.w.conn())
            .unwrap()
            .iter()
            .filter(|d| d.kind == "stop_unanswered")
            .count()
    }
}

#[test]
fn an_older_entry_whose_time_reads_later_does_not_meet_a_new_stop() {
    let o = org();
    o.entry("+1 hour");
    o.blocked();
    assert_eq!(o.stops(), 1);
}

#[test]
fn a_newer_entry_whose_time_reads_earlier_meets_the_stop() {
    let o = org();
    o.blocked();
    assert_eq!(o.stops(), 1);
    o.entry("-1 hour");
    assert_eq!(o.stops(), 0);
}
