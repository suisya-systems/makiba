//! Issue 1945: the door refuses a call that carries an argument it does not know, naming it, and
//! changes nothing; the same call without that argument goes through as before. Both entrances
//! are shown: the person's socket (`tool` false) and the agents' MCP server (`tool` true).
//!
//! The door runs in this process on a scratch `state.db`, with the stand-in base.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

/// The number of rows in each table of `state.db`, by table name.
fn rows(db: &Path) -> Vec<(String, i64)> {
    let c = rusqlite::Connection::open(db).unwrap();
    let tables: Vec<String> = c
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    tables
        .into_iter()
        .map(|t| {
            let n = c
                .query_row(&format!("SELECT count(*) FROM \"{t}\""), [], |r| r.get(0))
                .unwrap();
            (t, n)
        })
        .collect()
}

struct Org {
    _tmp: tempfile::TempDir,
    db: std::path::PathBuf,
    door: Door,
    person: String,
    secretary: String,
}

fn org() -> Org {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    Org {
        _tmp: tmp,
        db,
        door,
        person,
        secretary,
    }
}

/// `call` with the unknown argument `name` is refused as usage, naming it, and leaves every table
/// as it was; `call` without it is answered.
fn refused_then_answered(o: &Org, key: &str, verb: &str, args: Value, name: &str, tool: bool) {
    let mut with = args.clone();
    with[name] = json!(true);
    let before = rows(&o.db);
    let e = o
        .door
        .handle(Some(key), verb, with, None, tool)
        .expect_err("a call with an unknown argument is refused");
    assert_eq!(e.kind, ErrorKind::Usage, "{verb}: {e:?}");
    assert!(
        e.message.contains(name),
        "{verb}: the refusal names the argument {name}: {e:?}"
    );
    assert_eq!(
        rows(&o.db),
        before,
        "{verb}: the refused call changed nothing"
    );
    let r = o.door.handle(Some(key), verb, args, None, tool);
    assert!(r.is_ok(), "{verb} without {name} goes through: {r:?}");
}

#[test]
fn the_persons_socket_refuses_an_unknown_argument_and_changes_nothing() {
    let o = org();
    let set = json!({"action": "set", "key": "allowed_repo_owners", "value": "acme"});
    refused_then_answered(&o, &o.person, "config", set, "if_unchanged", false);
    // The good call wrote its record: the count above could have seen a change.
    let set_again = json!({"action": "set", "key": "allowed_repo_owners", "value": "other"});
    let before = rows(&o.db);
    o.door
        .handle(Some(&o.person), "config", set_again, None, false)
        .unwrap();
    assert_ne!(rows(&o.db), before, "a set that goes through is recorded");
}

#[test]
fn the_agents_tool_refuses_an_unknown_argument_and_changes_nothing() {
    let o = org();
    let send = json!({"to": "secretary", "text": "hello"});
    refused_then_answered(&o, &o.secretary, "send", send, "stop_merging", true);
    refused_then_answered(&o, &o.secretary, "status", json!({}), "since", true);
}
