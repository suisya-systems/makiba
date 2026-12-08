//! Issue 751 (follow-up of Issue 516): a `codex_round_cap_changed` row written before the row
//! carried `mode` (PR 741) is read as a diff allowance. It raises the diff allowance only, and the
//! design allowance stays at its default.
//!
//! The door runs in this process on the stand-in base and is called as a tool, as the
//! secretary's MCP call is. The secretary's allowance call records the allowance it replaces as
//! `previous`, which is what the door reads for that kind.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

const TASK: &str = "ra1";

/// The payloads of the task's `codex_round_cap_changed` rows, oldest first.
fn cap_rows(db: &Path) -> Vec<Value> {
    let w = StateWriter::open(db).unwrap();
    let mut q = w
        .conn()
        .prepare(
            "SELECT payload_json FROM events WHERE kind = 'codex_round_cap_changed'
             AND json_extract(payload_json, '$.task') = ?1 ORDER BY id",
        )
        .unwrap();
    q.query_map([TASK], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|s| serde_json::from_str(&s.unwrap()).unwrap())
        .collect()
}

#[test]
fn an_old_cap_row_without_mode_raises_only_the_diff_allowance() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: TASK,
        project_slug: "p",
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();

    // The row as it was written before it carried `mode`.
    let old = json!({"task": TASK, "allowed": 5, "previous": 3, "reason": "an old row"});
    w.append_event(&NewEvent {
        kind: "codex_round_cap_changed",
        actor: Some("secretary"),
        payload: Some(&old),
        run_task_id: Some(TASK),
        ..Default::default()
    })
    .unwrap();

    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    let set = |kind: &str, allowed: i64| {
        door.handle(
            Some(&secretary),
            "review",
            json!({"task": TASK, "kind": kind, "allowed": allowed, "reason": "one more"}),
            None,
            true,
        )
        .unwrap()
    };

    // The design allowance is still its default of 3: the old row did not set it.
    let v = set("design", 2);
    assert_eq!(v["kind"], "design", "{v}");
    let rows = cap_rows(&db);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[1]["mode"], "design", "{rows:?}");
    assert_eq!(rows[1]["previous"], 3, "{rows:?}");

    // The diff allowance is the old row's 5, not the default 3.
    let v = set("diff", 4);
    assert_eq!(v["kind"], "diff", "{v}");
    let rows = cap_rows(&db);
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[2]["mode"], "diff", "{rows:?}");
    assert_eq!(rows[2]["previous"], 5, "{rows:?}");
}
