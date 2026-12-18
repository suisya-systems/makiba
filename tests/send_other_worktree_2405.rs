//! Issue 2405: the door refuses a secretary's `send` to a worker whose text names a path inside
//! another run's worktree (its kept folder included), with words naming `transfer`. The worker's
//! own worktree and a text with no path are sent.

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

const OWN: &str = "/srv/wt/p/r1-10";
const OTHER: &str = "/srv/wt/p/r2-20";

fn org() -> (tempfile::TempDir, PathBuf, Arc<Stub>, String) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    for t in ["t", "u"] {
        w.upsert_run(&RunUpsert {
            task_id: t,
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
    }
    w.conn()
        .execute_batch(&format!(
            "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, conversation_id)
             VALUES (1, 's1', 'fake', 'b', '{OWN}', 'verified', 'c1');
             INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, conversation_id)
             VALUES (2, 's2', 'fake', 'b', '{OTHER}', 'verified', 'c2');"
        ))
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

#[test]
fn a_path_in_another_runs_worktree_is_refused_naming_transfer() {
    for typed in [false, true] {
        for text in [
            format!("Read {OTHER}/.makiba-keep/design.md first."),
            format!("See {OTHER}."),
            format!("Files:\n- {OTHER}/src/lib.rs\n"),
        ] {
            let (_d, db, stub, key) = org();
            let e = send(&door(&db, &stub), &key, &text, typed).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Usage, "{text}");
            assert!(e.message.starts_with("not sent:"), "{}", e.message);
            let words = format!("{} {}", e.message, e.hint);
            assert!(words.contains("transfer"), "{words}");
            assert!(words.contains("r2-20"), "{words}");
            assert_eq!(stored(&db), 0);
        }
    }
}

#[test]
fn the_workers_own_worktree_and_text_with_no_path_are_sent() {
    for typed in [false, true] {
        for text in [
            format!("Your design is at {OWN}/.makiba-keep/design.md."),
            "Write the fix; no path here.".to_string(),
            // A longer name is another folder, not the other run's worktree.
            format!("{OTHER}0 is no run's worktree."),
        ] {
            let (_d, db, stub, key) = org();
            let r = send(&door(&db, &stub), &key, &text, typed);
            assert!(r.is_ok(), "typed={typed} {text}: {r:?}");
            assert_eq!(stored(&db), 1);
        }
    }
}
