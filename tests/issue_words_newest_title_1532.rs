//! Issue 1532 (diff review): an Issue's recorded title, by which `range` `words` says what is
//! `missing`, is the one read last, by a triage scan or by the read of a range.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, StateWriter};
use makiba::spec::Role;
use rusqlite::params;
use serde_json::{Value, json};
use std::sync::Arc;

#[test]
fn the_title_read_last_is_the_one_missing_names() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    let project = w
        .ensure_project("acme", None, Some("https://github.com/Acme/Widget"))
        .unwrap();
    let event = |kind: &str, payload: Value| {
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            ..Default::default()
        })
        .unwrap()
    };
    event(
        "config_set",
        json!({"project": "", "key": "conversation_language", "value": "ja"}),
    );
    let scan = |title: &str| {
        event(
            "work_discovery_scanned",
            json!({"candidates": [{"repo": "acme/widget", "issue": 1, "title": title}]}),
        );
    };
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let of_door = StateWriter::open(&db).unwrap();
    let door = Door::new(of_door, Arc::new(Stub::new()), "fake".into());
    let missing = || {
        let args = json!({"action": "words", "project": "acme", "words": []});
        door.handle(Some(&secretary), "range", args, None, true)
            .unwrap()["missing"]
            .clone()
    };

    scan("Old");
    let c = w.conn();
    c.execute(
        "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                             proposed_by)
         VALUES (?1, '[1]', 1, 1, 'Do it.', 'secretary')",
        [project],
    )
    .unwrap();
    let range = c.last_insert_rowid();
    let read = event("range_read", json!({"range_id": range, "complete": true}));
    c.execute(
        "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body, admitted)
         VALUES (?1, ?2, 0, 1, 'New', '', 1)",
        params![range, read],
    )
    .unwrap();
    assert_eq!(missing(), json!([{"issue": 1, "title": "New"}]));
    scan("Newer");
    assert_eq!(missing(), json!([{"issue": 1, "title": "Newer"}]));
}
