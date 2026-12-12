//! Issue 2029: a pending merge already asks the person, so `pending escalate` with `covers` of a
//! raised `unasked_question` links it, and leaves it open for the person's key. Without a raised
//! one the merge entry is refused as before.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use serde_json::json;
use std::sync::Arc;

#[test]
fn escalate_with_covers_links_a_merge_entry_only_for_a_raised_question() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t1",
        project_slug: "p",
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    let key = issue_key(&w, Role::Secretary, "secretary", None, Some("sp1")).unwrap();
    w.conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, context_json)
             VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 'merge', 'Merge #12?', '{}')",
            [],
        )
        .unwrap();
    let id = w.conn().last_insert_rowid();
    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    let escalate = json!({"action": "escalate", "id": id, "covers": "sp1#1"});
    let call = || door.handle(Some(&key), "pending", escalate.clone(), None, true);

    assert_eq!(call().unwrap_err().kind, ErrorKind::Denied);

    w.append_event(&NewEvent {
        kind: "anomaly_raised",
        actor: Some("makibad"),
        payload: Some(&json!({"rule": "unasked_question", "turn_key": "sp1#1"})),
        ..Default::default()
    })
    .unwrap();
    let got = call().unwrap();
    assert_eq!(got["id"], id, "{got}");
    assert_eq!(got["status"], "open", "{got}");
    assert_eq!(got["covers"], "sp1#1", "{got}");
}
