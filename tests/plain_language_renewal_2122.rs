//! Issue 2122, beside the declared test: what renewing plain words is checked against, and words
//! recorded without their language.
//!
//! Plain words added again to an escalated entry name the review rounds that entry holds, whatever
//! rounds the call that adds them gives, since only the words are kept. Words without a language
//! may have been replaced at any time since the entry was made, so a change of the conversation
//! language since then hides them.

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

#[test]
fn words_without_a_language_are_hidden_after_any_change_since_the_entry_was_made() {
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
        // Entries and changes are dated to the millisecond: keep them apart.
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    let conn = || rusqlite::Connection::open(&db).unwrap();

    language("en");
    let plain = json!({"question": "words", "if_yes": "words", "if_no": "words",
        "recommend": "words", "why": "words"});
    let args = json!({"action": "add", "task": "t1", "question": ASKED,
        "background": "background", "if_yes": "yes", "if_no": "no",
        "recommend": "recommend", "why": "why", "plain": plain});
    door.handle(Some(&secretary), "pending", args, None, true)
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    // As an add under ja before words carried a language left it.
    language("ja");
    conn()
        .execute(
            "UPDATE pending SET context_json = json_remove(context_json, '$.plain.language')",
            [],
        )
        .unwrap();
    language("en");

    let notice: String = conn()
        .query_row(
            "SELECT body FROM messages
             WHERE body LIKE 'The person set conversation_language%' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(notice.contains("#1 (task t1)"), "{notice}");
}

/// A change dated the same millisecond as the entry may have come after it.
#[test]
fn words_without_a_language_are_hidden_after_a_change_dated_as_the_entry_is() {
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
    let conn = || rusqlite::Connection::open(&db).unwrap();

    language("ja");
    let plain = json!({"question": "words", "if_yes": "words", "if_no": "words",
        "recommend": "words", "why": "words"});
    let args = json!({"action": "add", "task": "t1", "question": ASKED,
        "background": "background", "if_yes": "yes", "if_no": "no",
        "recommend": "recommend", "why": "why", "plain": plain});
    door.handle(Some(&secretary), "pending", args, None, true)
        .unwrap();
    language("en");
    let c = conn();
    c.execute_batch(
        "UPDATE pending SET context_json = json_remove(context_json, '$.plain.language'),
                            created_at = '2026-12-07T00:00:00.001Z';
         UPDATE events SET occurred_at = '2026-12-07T00:00:00.000Z'
           WHERE kind = 'config_set' AND json_extract(payload_json, '$.value') = 'ja';
         UPDATE events SET occurred_at = '2026-12-07T00:00:00.001Z'
           WHERE kind = 'config_set' AND json_extract(payload_json, '$.value') = 'en';",
    )
    .unwrap();
    // The same value again: the notice names what is stale now.
    language("en");

    let notice: String = conn()
        .query_row(
            "SELECT body FROM messages
             WHERE body LIKE 'The person set conversation_language%' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(notice.contains("#1 (task t1)"), "{notice}");
}
