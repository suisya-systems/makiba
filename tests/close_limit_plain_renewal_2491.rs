//! Issue 2491: plain words never reach an entry that accepts a known limit, even through the
//! renewal of an older escalated entry of the same question (`renewed_escalated`): with the limit
//! entry and a later ordinary entry of the same question both escalated, an add with plain words
//! would renew the oldest, which is the limit entry.

use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

const HEAD: &str = "77405f7aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const FINDING: &str = "src/a.rs: the hook reads a path twice";

#[test]
fn plain_words_do_not_renew_an_escalated_entry_that_accepts_a_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    let base = Arc::new(Stub::new());
    let run = w
        .upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
    issue_key(&w, Role::Worker, "w-t1", Some(run), None).unwrap();
    base.launch(&LaunchSpec {
        argv: vec!["sleep".into(), "60".into()],
        cwd: "/".into(),
        name: "w-t1".into(),
        tags: BTreeMap::from([
            ("makiba.role".to_string(), "worker".to_string()),
            ("makiba.task_id".to_string(), "t1".to_string()),
        ]),
        env: BTreeMap::new(),
        unset: vec![],
    })
    .unwrap();
    let sec = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(w, base.clone(), "fake".into());
    let q = format!(
        "Accept as a known limit of t1 and close it as completed once head {} lands by your \
         own merge: {FINDING}",
        &HEAD[..7]
    );
    let add = |more: Value| {
        let mut args = json!({"action": "add", "task": "t1", "question": q,
               "background": "b", "if_yes": "y", "if_no": "n", "recommend": "yes", "why": "w"});
        for (k, v) in more.as_object().unwrap() {
            args[k] = v.clone();
        }
        door.handle(Some(&sec), "pending", args, None, false)
    };
    let escalate = |id: i64| {
        door.handle(
            Some(&sec),
            "pending",
            json!({"action": "escalate", "id": id}),
            None,
            false,
        )
        .unwrap();
    };
    let limit = add(json!({"limit": FINDING, "head": HEAD})).unwrap()["id"]
        .as_i64()
        .unwrap();
    escalate(limit);
    let ordinary = add(json!({})).unwrap()["id"].as_i64().unwrap();
    assert_ne!(ordinary, limit);
    escalate(ordinary);
    let plain = json!({"question": "q", "if_yes": "y", "if_no": "n", "recommend": "r",
                       "why": "w", "language": "en"});
    let e = add(json!({"plain": plain})).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Usage, "{e:?}");
    let c = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let held: Option<String> = c
        .query_row(
            "SELECT json_extract(context_json, '$.plain') FROM pending WHERE id = ?1",
            [limit],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(held, None);
}
