//! Issue 2405: a path that only contains another run's worktree string, as a dotted sibling name
//! or as the tail of a longer path, is not a path inside that worktree and is sent.

mod common;

use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec, State};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;

const OTHER: &str = "/srv/wt/p/r2-20";

#[test]
fn lookalike_paths_are_sent_and_a_path_after_a_quote_is_refused() {
    for (text, sent) in [
        (format!("{OTHER}.backup/file"), true),
        (format!("/archive{OTHER}/file"), true),
        (format!("see `{OTHER}/x` or ({OTHER}/y)"), false),
        (format!("it is {OTHER}. Done"), false),
        (format!("{OTHER}+backup/file"), true),
        (format!("Read _{OTHER}/file_"), false),
        (format!("Read file={OTHER}/.makiba-keep/design.md"), false),
    ] {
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
                 VALUES (1, 's1', 'fake', 'b', '/srv/wt/p/r1-10', 'verified', 'c1');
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
        let door = Door::new(StateWriter::open(&db).unwrap(), stub.clone(), "fake".into());
        let r = door.handle(
            Some(&key),
            "send",
            json!({"to": "w-t", "text": text}),
            None,
            true,
        );
        assert_eq!(r.is_ok(), sent, "{text}: {r:?}");
    }
}
