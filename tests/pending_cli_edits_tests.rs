//! Issue 862: the person's `makiba pending add` takes `--edits-tests`, once per path, and sends
//! the paths as the door's `edits_tests` array (Issue 843), which the door records in the
//! entry's context.

use clap::Parser;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::sync::Arc;

const QUESTION: &str = "Is the design approved? It edits tests/a.py and tests/b.rs.";

/// The request `makiba pending add ... --edits-tests tests/a.py --edits-tests tests/b.rs`
/// makes: its verb and arguments.
fn cli_add() -> (&'static str, Value) {
    let m = makiba::cli::Makiba::try_parse_from([
        "makiba",
        "pending",
        "add",
        "--task",
        "t1",
        "--question",
        QUESTION,
        "--edits-tests",
        "tests/a.py",
        "--edits-tests",
        "tests/b.rs",
    ])
    .unwrap_or_else(|e| panic!("makiba pending add does not take --edits-tests: {e}"));
    makiba::cli::request(m.verb).unwrap()
}

#[test]
fn the_persons_pending_add_sends_edits_tests() {
    let (verb, args) = cli_add();
    assert_eq!(verb, "pending");
    assert_eq!(
        args,
        json!({"action": "add", "task": "t1", "question": QUESTION,
               "edits_tests": ["tests/a.py", "tests/b.rs"]})
    );
}

#[test]
fn the_cli_args_record_edits_tests_through_the_door() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t1",
        project_slug: "p",
        title: Some("T"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());

    let (verb, args) = cli_add();
    let v = door
        .handle(Some(&person), verb, args, None, false)
        .unwrap_or_else(|e| panic!("the person's pending add with edits_tests: {e:?}"));
    let id = v["id"].as_i64().unwrap_or_else(|| panic!("no id: {v}"));

    let recorded: String = Connection::open(&db)
        .unwrap()
        .query_row(
            "SELECT json_extract(context_json, '$.edits_tests') FROM pending WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    let recorded: Value = serde_json::from_str(&recorded).unwrap();
    assert_eq!(recorded, json!(["tests/a.py", "tests/b.rs"]));
}
