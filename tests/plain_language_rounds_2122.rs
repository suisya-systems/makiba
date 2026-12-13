//! Issue 2122: plain words added again to an escalated entry name the review rounds that entry
//! holds, whatever rounds the call that adds them gives, since only the words are kept.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::sync::Arc;

const ASKED: &str = "May t1 have 20 diff rounds instead of 10?";

#[test]
fn renewed_words_name_the_rounds_the_entry_holds() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t1",
        project_slug: "acme",
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let language = |code: &str| {
        let args = json!({"action": "set", "key": "conversation_language", "value": code});
        door.handle(Some(&person), "config", args, None, false)
            .unwrap();
    };
    let pending = |args: Value| door.handle(Some(&secretary), "pending", args, None, true);
    let add = |rounds: u32, words: &str| {
        let plain = json!({"question": words, "if_yes": words, "if_no": words,
            "recommend": words, "why": words});
        pending(json!({"action": "add", "task": "t1", "question": ASKED,
            "background": "background", "if_yes": "yes", "if_no": "no",
            "recommend": "recommend", "why": "why", "owner": true,
            "review_rounds": rounds, "plain": plain}))
    };

    language("ja");
    let id = add(20, "ja: 20 rounds").unwrap()["id"].as_i64().unwrap();
    pending(json!({"action": "escalate", "id": id})).unwrap();
    language("en");

    add(10, "10 rounds").expect_err("words naming other rounds than the entry holds");
    assert_eq!(add(20, "20 rounds").unwrap()["id"], id);
    let held: (String, String) = rusqlite::Connection::open(&db)
        .unwrap()
        .query_row(
            "SELECT CAST(json_extract(context_json, '$.review_rounds') AS TEXT),
                    json_extract(context_json, '$.plain.question') FROM pending",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(held, ("20".to_string(), "20 rounds".to_string()));
}
