//! Issue 1417: the screen model's count of entries with the secretary leaves out open pending
//! entries of kind `merge`, which wait for the person's `makiba merge approve` (spec.md section
//! 11, `secretary_still`), not for the secretary.
//!
//! The entries are written into a fresh `state.db` in the shape the door writes them, read with
//! `status_local::read`, and the model (`screen::model`) is built from that read. No `makibad`
//! runs.

use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use serde_json::{Value, json};
use tempfile::TempDir;

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

struct Org {
    dir: TempDir,
    w: StateWriter,
}

impl Org {
    fn new() -> Org {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            title: Some("Title words of the task"),
            status: Some("review"),
            ..Default::default()
        })
        .unwrap();
        Org { dir, w }
    }

    fn model(&self) -> Value {
        let status = makiba::status_local::read(&self.dir.path().join("state.db")).unwrap();
        screen::model(&status, NOW_MS, &Words::new("en"))
    }

    /// An open question entry of `t1`.
    fn question_entry(&self) -> i64 {
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question) VALUES
                 ((SELECT id FROM runs WHERE task_id = 't1'), 'question', 'Which one?')",
                [],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    /// An open merge entry of `t1` on o/r#7, with the gate's event its context names.
    fn merge_entry(&self) -> i64 {
        let payload = json!({"repo": "o/r", "pr": 7, "base": null, "head": HEAD,
                             "result": "passed", "reason": "passed", "mode": "human",
                             "allow": true, "verdict": "passed"});
        let gate = self
            .w
            .append_event(&NewEvent {
                kind: "acceptance_gate",
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some("t1"),
                ..Default::default()
            })
            .unwrap();
        let text = format!(
            "Merge pull request o/r#7\nTask: t1\nHead: {HEAD}\nMethod: squash\nGate: passed\nRequested by: secretary\n"
        );
        let context = json!({
            "repo": "o/r", "pr": 7, "head": HEAD, "method": "squash", "mode": "human",
            "gate_event": gate, "reason": "passed", "warnings": [],
            "requested_by": "secretary", "text_sum": "0".repeat(64), "text": text,
        });
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json)
                 VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 'merge', 'Merge?', ?1)",
                [context.to_string()],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }
}

#[test]
fn an_open_merge_entry_is_not_counted_with_the_secretary() {
    let org = Org::new();
    org.question_entry();
    let merge = org.merge_entry();
    let m = org.model();
    // One open question is with the secretary; the open merge entry is the person's.
    assert_eq!(m["answers"]["with_secretary"], json!(1), "{}", m["answers"]);
    let c = &m["conv"];
    assert_eq!(c["with_secretary"], json!(1), "{c}");
    assert_eq!(
        c["words"]["with_secretary"],
        json!(Words::new("en").fill("conv.with_secretary", &[("n", "1".to_string())])),
        "{c}"
    );
    // The merge entry is still listed for the person to approve.
    let merges = m["merges"].as_array().expect("merges[]");
    assert_eq!(merges.len(), 1, "{merges:?}");
    assert_eq!(merges[0]["id"], json!(merge), "{merges:?}");
}

#[test]
fn only_an_open_merge_entry_leaves_nothing_with_the_secretary() {
    let org = Org::new();
    org.merge_entry();
    let m = org.model();
    assert_eq!(m["answers"]["with_secretary"], json!(0), "{}", m["answers"]);
    assert_eq!(m["conv"]["with_secretary"], json!(0), "{}", m["conv"]);
    assert_eq!(
        m["conv"]["words"]["with_secretary"],
        Value::Null,
        "{}",
        m["conv"]
    );
}
