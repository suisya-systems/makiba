//! Issue 2129: plain words say which language they are written in, and words in another language
//! than the one the person reads are refused, naming the language to write.
//!
//! Without it, English words added while `ja` is set were recorded as `ja` and shown to the person
//! as the Japanese words.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{DoorError, ErrorKind, Role};
use serde_json::{Value, json};
use std::sync::Arc;

const ASKED: &str = "May t1 do the first thing?";

struct Org {
    _tmp: tempfile::TempDir,
    db: std::path::PathBuf,
    door: Door,
    secretary: String,
    person: String,
}

impl Org {
    fn new() -> Org {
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
        Org {
            _tmp: tmp,
            db,
            door,
            secretary,
            person,
        }
    }

    fn language(&self, code: &str) {
        let args = json!({"action": "set", "key": "conversation_language", "value": code});
        self.door
            .handle(Some(&self.person), "config", args, None, false)
            .unwrap();
    }

    fn pending(&self, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.secretary), "pending", args, None, true)
    }

    /// `pending add` of the question with its five parts and plain words that each read `words`,
    /// declared as written in `language` when it is given.
    fn add(&self, words: &str, language: Option<&str>) -> Result<Value, DoorError> {
        let mut plain = json!({"question": words, "if_yes": words, "if_no": words,
            "recommend": words, "why": words});
        if let Some(language) = language {
            plain["language"] = json!(language);
        }
        self.pending(json!({"action": "add", "task": "t1", "question": ASKED,
            "background": "asked background", "if_yes": "asked yes", "if_no": "asked no",
            "recommend": "asked recommend", "why": "asked why", "plain": plain}))
    }

    /// Each entry's plain question and its language.
    fn words(&self) -> Vec<(Option<String>, Option<String>)> {
        let c = rusqlite::Connection::open(&self.db).unwrap();
        let mut q = c
            .prepare(
                "SELECT json_extract(context_json, '$.plain.question'),
                        json_extract(context_json, '$.plain.language')
                 FROM pending ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The text of the newest notice of a change of the conversation language.
    fn notice(&self) -> String {
        rusqlite::Connection::open(&self.db)
            .unwrap()
            .query_row(
                "SELECT body FROM messages
                 WHERE body LIKE 'The person set conversation_language%'
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }
}

fn held(words: &str, language: &str) -> Vec<(Option<String>, Option<String>)> {
    vec![(Some(words.to_string()), Some(language.to_string()))]
}

/// The Issue's sequence: the words asked for in `en`, added once the person is back at `ja`.
#[test]
fn words_of_another_language_are_refused_naming_the_one_to_write() {
    let org = Org::new();
    org.language("ja");
    let id = org.add("ja: first", Some("ja")).unwrap()["id"]
        .as_i64()
        .unwrap();
    org.pending(json!({"action": "escalate", "id": id}))
        .unwrap();
    org.language("en");
    org.language("ja");

    let refused = org
        .add("en: words", Some("en"))
        .expect_err("words of en while ja is set");
    assert_eq!(refused.kind, ErrorKind::Usage, "{refused:?}");
    assert!(refused.message.contains("\"ja\""), "{refused:?}");
    assert_eq!(org.words(), held("ja: first", "ja"));

    // The entry still follows the next change.
    org.language("en");
    let notice = org.notice();
    assert!(notice.contains(&format!("#{id} (task t1)")), "{notice}");
}

#[test]
fn a_first_add_of_another_language_makes_no_entry() {
    let org = Org::new();
    org.language("ja");
    org.add("en: words", Some("en"))
        .expect_err("words of en while ja is set");
    assert_eq!(org.words(), []);
}

#[test]
fn words_of_the_language_set_are_recorded_however_it_is_written() {
    let org = Org::new();
    org.language("ja");
    org.add("ja: first", Some("ja_JP.UTF-8")).unwrap();
    assert_eq!(org.words(), held("ja: first", "ja"));
}

/// A caller that says no language has its words recorded in the one set, as before.
#[test]
fn words_that_say_no_language_are_of_the_one_set() {
    let org = Org::new();
    org.language("ja");
    org.add("ja: first", None).unwrap();
    assert_eq!(org.words(), held("ja: first", "ja"));
}
