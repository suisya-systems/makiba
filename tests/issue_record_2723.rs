//! Issue 2723: the record of an `issue` call holds no string private to the person's machine that
//! came by another way than its arguments: its `idem`, what GitHub answered, what gh said. The
//! caller still gets the whole answer, and the record still says what the call came to.
//!
//! The door is called in this process on the stand-in base. `gh` is a stand-in (`MAKIBA_GH`):
//! Issue 1 holds a private string, reading Issue 2 fails with one, and so does the answer of a
//! comment on Issue 1.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::hooks::private_strings::{self, Kind, Known};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::sync::Arc;

const SECRET: &str = "quiet-otter-host-77";

const STAND_IN: &str = r##"#!/bin/sh
case "$*" in
  # 4,096 bytes that end like a status, then the call's own.
  *"--method POST"*issues/4/comments*) printf 'gh: %4081s(HTTP 422) (HTTP 502)\n' "" >&2; exit 1 ;;
  *issues/4) echo '{"number":4,"html_url":"https://github.com/o/p/issues/4","title":"T","state":"open"}' ;;
  *"--method POST"*issues/3/comments*) echo "gh: upstream said HTTP 422 at quiet-otter-host-77 (HTTP 502)" >&2; exit 1 ;;
  *issues/3) echo '{"number":3,"html_url":"https://github.com/o/p/issues/3","title":"T","state":"open"}' ;;
  *"--method POST"*) echo "gh: broken pipe at quiet-otter-host-77" >&2; exit 1 ;;
  *issues/1) echo '{"number":1,"html_url":"https://github.com/o/p/issues/1","title":"T","state":"open","comments":0,"labels":[],"user":{"login":"someone"},"body":"Seen on quiet-otter-host-77."}' ;;
  *) echo "gh: no file /at/quiet-otter-host-77" >&2; exit 1 ;;
esac
"##;

#[test]
fn no_private_string_reaches_the_record_by_the_token_or_the_answer() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = std::fs::canonicalize(tmp.path()).unwrap();
    let script = dir.join("gh");
    common::exe::write(&script, STAND_IN);
    // SAFETY: the one test of this file, before it starts a thread.
    unsafe { std::env::set_var("MAKIBA_GH", &script) };
    let known = Known {
        kind: Kind::Host,
        value: SECRET.into(),
    };
    private_strings::write(&dir.join("git-hooks"), &[known]).unwrap();
    let db = dir.join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let worker = issue_key(&w, Role::Worker, "w-t1", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let ask = |key: &str, args: Value, idem: &str| {
        let mut all = json!({"repo": "o/p"});
        for (k, v) in args.as_object().unwrap() {
            all[k] = v.clone();
        }
        door.handle(Some(key), "issue", all, Some(idem), true)
    };
    let rows = || -> Vec<(String, String)> {
        let c = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mut s = c
            .prepare(
                "SELECT status, COALESCE(idem, '') || args_json || COALESCE(result_json, '')
                 FROM commands WHERE verb = 'issue' ORDER BY id",
            )
            .unwrap();
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let view = |n: i64| json!({"action": "view", "number": n});

    // The token: refused before anything is recorded; a denied caller's is left out.
    let e = ask(&secretary, view(1), SECRET).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    assert_eq!(rows(), []);
    let e = ask(&worker, view(1), SECRET).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Denied, "{e:?}");
    assert_eq!(rows().len(), 1);

    // What GitHub answered: whole to the caller, not in the record.
    let v = ask(&secretary, view(1), "a").unwrap();
    assert_eq!(
        v["from_github"]["body"],
        json!(format!("Seen on {SECRET}."))
    );
    let again = ask(&secretary, view(1), "a").unwrap();
    assert_eq!(again["number"], json!(1), "{again}");
    assert!(again["withheld"].is_string(), "{again}");

    // What gh said, of a read and of a write whose outcome is not known.
    let e = ask(&secretary, view(2), "b").unwrap_err();
    assert!(e.message.contains(SECRET), "{e:?}");
    let comment = json!({"action": "comment", "number": 1, "body": "Hello."});
    let e = ask(&secretary, comment.clone(), "c").unwrap_err();
    assert!(e.message.contains(SECRET), "{e:?}");
    let e = ask(&secretary, comment, "c").unwrap_err();
    assert_eq!(e.kind, ErrorKind::Unavailable, "{e:?}");
    assert!(e.message.contains("it may have been written"), "{e:?}");

    // A status inside what gh says is not the status of the call: the outcome is not known.
    // Neither is one that stands where what is kept of gh's words was cut.
    for (n, idem) in [(3, "d"), (3, "d"), (4, "e"), (4, "e")] {
        let comment = json!({"action": "comment", "number": n, "body": "Hello."});
        let e = ask(&secretary, comment, idem).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Unavailable, "{n}: {}", e.message.trim());
        assert!(e.message.contains("it may have been written"), "{n}");
        assert!(!e.message.contains("nothing was written"), "{n}");
    }

    let all = rows();
    let states: Vec<&str> = all.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(
        states,
        ["rejected", "done", "failed", "failed", "failed", "failed"],
        "{all:?}"
    );
    assert!(!format!("{all:?}").contains(SECRET), "{all:?}");
}
