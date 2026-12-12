//! Issue 2011: `secretary_read_paths` is the organization's setting. A set or get naming a
//! project is refused, and a refused set leaves the listed paths as they were.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use serde_json::{Value, json};
use std::sync::Arc;

fn config(door: &Door, key: &str, action: &str, value: Option<&str>, project: Value) -> Response {
    let mut args = json!({"action": action, "key": "secretary_read_paths", "project": project});
    if let Some(v) = value {
        args["value"] = json!(v);
    }
    door.handle(Some(key), "config", args, None, false)
}

#[test]
fn a_project_named_with_secretary_read_paths_is_refused_and_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    drop(w);
    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    let set = config(&door, &person, "set", Some("/a"), Value::Null);
    assert!(set.is_ok(), "the person's set was refused: {set:?}");

    let by_project = config(&door, &person, "set", Some("/b"), json!("p"));
    assert!(
        by_project.is_err(),
        "a set naming a project was taken: {by_project:?}"
    );
    let get = config(&door, &person, "get", None, json!("p"));
    assert!(get.is_err(), "a get naming a project was taken: {get:?}");

    let now = config(&door, &person, "get", None, Value::Null).unwrap();
    assert_eq!(now["value"], json!("/a"), "{now}");
}
