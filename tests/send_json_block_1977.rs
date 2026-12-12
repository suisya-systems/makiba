//! Issue 1977: the door refuses a secretary's `send` to a worker whose JSON block does not parse,
//! naming the position, before anything is stored or typed.
//!
//! The rule: a line that starts with `{`, ends with `}` and holds a double quote, and the body of
//! a fenced block marked `json`, are read as JSON. A prose line that starts with a bracket, a
//! placeholder line and other fenced blocks are not.

mod common;

use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec, State};
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

fn org() -> (tempfile::TempDir, PathBuf, Arc<Stub>, String) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t",
        project_slug: "p",
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute_batch(
            "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, conversation_id)
             VALUES (1, 's1', 'fake', 'b', '/w', 'verified', 'c1');",
        )
        .unwrap();
    issue_key(&w, Role::Worker, "w-t", Some(1), Some("s1")).unwrap();
    let key = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let stub = Arc::new(Stub::new());
    let t = stub
        .launch(&LaunchSpec {
            argv: vec![],
            cwd: "/".into(),
            name: "w-t".into(),
            tags: BTreeMap::from([
                ("makiba.spawn".to_string(), "s1".to_string()),
                ("makiba.org".to_string(), "/org".to_string()),
                ("makiba.task_id".to_string(), "t".to_string()),
                ("makiba.role".to_string(), "worker".to_string()),
            ]),
            env: BTreeMap::new(),
            unset: vec![],
        })
        .unwrap();
    stub.set_state(&t, State::Idle);
    (dir, db, stub, key)
}

fn send(door: &Door, key: &str, text: &str, typed: bool) -> Response {
    let args = if typed {
        json!({"to": "w-t", "text": text, "typed": true})
    } else {
        json!({"to": "w-t", "text": text})
    };
    door.handle(Some(key), "send", args, None, true)
}

fn stored(db: &std::path::Path) -> i64 {
    StateWriter::open(db)
        .unwrap()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE recipient = 'w-t'",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

fn door(db: &std::path::Path, stub: &Arc<Stub>) -> Door {
    Door::new(StateWriter::open(db).unwrap(), stub.clone(), "fake".into())
}

const VALID: &str =
    "Shape:\n{\"a\": [1, 2], \"b\": null}\n\nModel:\n```json\n[\n  {\"x\": 1}\n]\n```\n";
const BAD_INLINE: &str = "Shape:\n{\"a\": [1, 2],, \"b\": 1}\nend";
const BAD_FENCE: &str = "Model:\n```json\n{\n  \"a\": [\"x\"\",\n  \"b\": 1\n}\n```\n";
const NO_BLOCK: &str = "Write the fix.\n[note] this line starts with a bracket\n{task}\n```sh\n{ echo \"a\"; }\n```\n```json\n{ not closed";

#[test]
fn valid_json_and_text_with_no_block_are_delivered() {
    for typed in [false, true] {
        for text in [VALID, NO_BLOCK] {
            let (_d, db, stub, key) = org();
            let r = send(&door(&db, &stub), &key, text, typed);
            assert!(r.is_ok(), "typed={typed}: {r:?}");
            assert_eq!(stored(&db), 1);
        }
    }
}

#[test]
fn an_invalid_inline_line_is_refused_with_its_position() {
    for typed in [false, true] {
        let (_d, db, stub, key) = org();
        let e = send(&door(&db, &stub), &key, BAD_INLINE, typed).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Usage);
        assert!(
            e.message
                .starts_with("not sent: the JSON at line 2 of your message"),
            "{}",
            e.message
        );
        assert!(e.message.contains("at line 2 column 14"), "{}", e.message);
        assert!(e.hint.contains("fenced block marked json"), "{}", e.hint);
        assert_eq!(stored(&db), 0);
    }
}

#[test]
fn an_invalid_fenced_block_is_refused_with_its_position() {
    for typed in [false, true] {
        let (_d, db, stub, key) = org();
        let e = send(&door(&db, &stub), &key, BAD_FENCE, typed).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Usage);
        assert!(
            e.message
                .starts_with("not sent: the JSON at line 3 of your message"),
            "{}",
            e.message
        );
        assert!(e.message.contains("at line 4 column"), "{}", e.message);
        assert_eq!(stored(&db), 0);
    }
}
