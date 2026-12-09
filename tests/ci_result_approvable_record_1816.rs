//! Issue 1816: the record that a failed CI result is an approvable acceptance alone
//! (`acceptance_approvable`, Issue 1784) is written in the transaction of the result itself, so a
//! restart between the two cannot leave a failed head that nobody asks the merge for.
//!
//! Both sides: an approvable result leaves exactly one record beside its `ci_completed` event,
//! even when the same result is written again; a result that is not approvable, and a late one
//! of a superseded watch, leave none.

use makiba::daemon::prwatch::record_failed_result;
use makiba::db::writer::{RunUpsert, StateWriter};

const HEAD: &str = "dddddddddddddddddddddddddddddddddddddddd";

struct Case {
    _tmp: tempfile::TempDir,
    w: StateWriter,
    stamp: String,
}

impl Case {
    /// PR 5 of task `t`, watched at HEAD.
    fn new() -> Case {
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t",
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES ('o/r', 5, ?1, 1)",
                [HEAD],
            )
            .unwrap();
        let stamp: String = w
            .conn()
            .query_row("SELECT started_at FROM pr_watches", [], |r| r.get(0))
            .unwrap();
        Case {
            _tmp: tmp,
            w,
            stamp,
        }
    }

    fn count(&self, kind: &str) -> i64 {
        self.w
            .conn()
            .query_row("SELECT count(*) FROM events WHERE kind = ?1", [kind], |r| {
                r.get(0)
            })
            .unwrap()
    }
}

#[test]
fn an_approvable_result_is_recorded_once_with_the_result() {
    let c = Case::new();
    record_failed_result(&c.w, 1, &c.stamp, "o/r", 5, HEAD, true).unwrap();
    assert_eq!(c.count("ci_completed"), 1);
    assert_eq!(c.count("acceptance_approvable"), 1);
    let payload: String =
        c.w.conn()
            .query_row(
                "SELECT payload_json FROM events WHERE kind = 'acceptance_approvable'",
                [],
                |r| r.get(0),
            )
            .unwrap();
    let v: serde_json::Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(v["head_oid"], serde_json::json!(HEAD));
    assert_eq!(v["pr"], serde_json::json!(5));

    // The same result written again (a restart) concludes nothing and adds nothing.
    record_failed_result(&c.w, 1, &c.stamp, "o/r", 5, HEAD, true).unwrap();
    assert_eq!(c.count("ci_completed"), 1);
    assert_eq!(c.count("acceptance_approvable"), 1);
}

#[test]
fn a_result_that_is_not_approvable_leaves_no_record() {
    let c = Case::new();
    record_failed_result(&c.w, 1, &c.stamp, "o/r", 5, HEAD, false).unwrap();
    assert_eq!(c.count("ci_completed"), 1);
    assert_eq!(c.count("acceptance_approvable"), 0);
}

#[test]
fn a_late_result_of_a_superseded_watch_leaves_no_record() {
    let c = Case::new();
    record_failed_result(&c.w, 1, "an older start", "o/r", 5, HEAD, true).unwrap();
    assert_eq!(c.count("ci_completed"), 0);
    assert_eq!(c.count("acceptance_approvable"), 0);
}
