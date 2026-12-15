//! Issue 1834: the closed-task account says why a pull request left the merge queue.
//!
//! In process, as tests/closed_tasks_1576.rs: one fresh `Curator` and one pass, no clock.

use makiba::base::stub::Stub;
use makiba::daemon::curator::{ACCOUNT_FILE, Curator, TIMEOUT};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};

#[test]
fn each_exit_from_the_merge_queue_says_its_cause() {
    let knowledge = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(knowledge.path().join("raw")).unwrap();
    for i in 0..5 {
        std::fs::write(knowledge.path().join(format!("raw/n{i}.md")), "note").unwrap();
    }
    let db = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&db.path().join("state.db")).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t",
        project_slug: "p",
        status: Some("completed"),
        ..Default::default()
    })
    .unwrap();
    let event = |kind: &str, payload: Value| {
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            run_task_id: Some("t"),
            ..Default::default()
        })
        .unwrap();
    };
    // The payloads as `door::merge_dequeued_with` and `door::merge_dequeued_unmergeable` write them.
    for (why, reason, ahead) in [
        ("left the queue", json!("FAILED_CHECKS"), Value::Null),
        ("left the queue", Value::Null, Value::Null),
        ("unmergeable", Value::Null, json!([2, 3])),
        ("unmergeable", Value::Null, json!([])),
        ("head moved", Value::Null, Value::Null),
    ] {
        let mut payload = json!({"repo": "o/p", "pr": 4, "why": why, "reason": reason});
        if !ahead.is_null() {
            payload["ahead"] = ahead;
        }
        event("merge_dequeued", payload);
    }
    event("run_closed", json!({"task_id": "t"}));

    Curator::new("org", knowledge.path().into(), TIMEOUT, "fake".into())
        .pass(&w, &Stub::new())
        .unwrap();

    let account = std::fs::read_to_string(knowledge.path().join(ACCOUNT_FILE)).unwrap();
    let said: Vec<&str> = account
        .split("- merge_dequeued\n")
        .skip(1)
        .map(|entry| entry.lines().next().unwrap().trim())
        .collect();
    assert_eq!(
        said,
        [
            "left the queue: FAILED_CHECKS",
            "left the queue: no cause given",
            "unmergeable: GitHub marked its queue entry UNMERGEABLE, behind #2, #3",
            "unmergeable: GitHub marked its queue entry UNMERGEABLE",
            "head moved",
        ],
        "{account}"
    );
}
