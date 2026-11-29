//! Issue 619: a door request whose `BEGIN IMMEDIATE` cannot get the write lock answers as before
//! (`internal`, SQLite's own text), and makibad's log now has one line for it:
//! `door <verb>: the write lock was not had in <secs> s (<file>:<line>)`, the site being the
//! door's begin. The lines are read through `with_hold_log`, where makibad's go to its stderr
//! (makibad.log).
//!
//! Another connection holds the write lock, and the door's connection waits 0 s for it, so the
//! begin fails at once.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::{ErrorKind, Role};
use rusqlite::Connection;
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PREFIX: &str = "door inbox: the write lock was not had in ";

#[test]
fn a_busy_door_begin_answers_internal_and_is_logged_once() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("state.db");
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&lines);
    let w = StateWriter::open(&path)
        .unwrap()
        .with_hold_log(move |line| sink.lock().unwrap().push(line.to_string()));
    let key = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    w.conn().busy_timeout(Duration::ZERO).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), String::new());

    let other = Connection::open(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();

    let r = door.handle(Some(&key), "inbox", json!({}), None, true);
    other.execute_batch("ROLLBACK").unwrap();

    let e = r.expect_err("the door answered while the lock was held");
    assert_eq!(e.kind, ErrorKind::Internal, "{e:?}");
    assert!(e.message.contains("database is locked"), "{e:?}");

    let lines = lines.lock().unwrap().clone();
    assert_eq!(lines.len(), 1, "lines: {lines:?}");
    let line = &lines[0];
    let rest = line
        .strip_prefix(PREFIX)
        .unwrap_or_else(|| panic!("no prefix {PREFIX:?}: {line:?}"));
    let (secs, site) = rest
        .split_once(" s (")
        .unwrap_or_else(|| panic!("no seconds and site: {line:?}"));
    let secs: f64 = secs
        .parse()
        .unwrap_or_else(|_| panic!("seconds {secs:?}: {line:?}"));
    assert!((0.0..1.0).contains(&secs), "{line:?}");
    let site = site
        .strip_suffix(')')
        .unwrap_or_else(|| panic!("no closing parenthesis: {line:?}"));
    let lineno = site
        .strip_prefix("src/daemon/door.rs:")
        .unwrap_or_else(|| panic!("the site is not the door's: {line:?}"));
    assert!(
        !lineno.is_empty() && lineno.bytes().all(|b| b.is_ascii_digit()),
        "{line:?}"
    );
}
