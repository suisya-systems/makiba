//! Issue 2126: adding plain words again for an escalated entry always renews that entry.
//!
//! The words are recorded with the conversation language set when they are added, which is not
//! always the one they are written in: the secretary may add the words of one change only after the
//! person has changed the language again. So the entry is renewed whether or not its words look
//! stale.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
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

    fn pending(&self, args: Value) -> Value {
        self.door
            .handle(Some(&self.secretary), "pending", args, None, true)
            .unwrap_or_else(|e| panic!("pending: {e:?}"))
    }

    /// `pending add` of the question with its five parts, `more`, and plain words that each read
    /// `words` when it is given.
    fn add(&self, words: Option<&str>, more: Value) -> i64 {
        let mut args = json!({"action": "add", "task": "t1", "question": ASKED,
            "background": "asked background", "if_yes": "asked yes", "if_no": "asked no",
            "recommend": "asked recommend", "why": "asked why"});
        if let Some(words) = words {
            args["plain"] = json!({"question": words, "if_yes": words, "if_no": words,
                "recommend": words, "why": words});
        }
        for (k, v) in more.as_object().unwrap() {
            args[k] = v.clone();
        }
        self.pending(args)["id"].as_i64().unwrap()
    }

    /// Each entry's id, status, plain question and owner mark.
    fn entries(&self) -> Vec<(i64, String, Option<String>, bool)> {
        let c = rusqlite::Connection::open(&self.db).unwrap();
        let mut q = c
            .prepare(
                "SELECT id, status, json_extract(context_json, '$.plain.question'),
                        coalesce(json_extract(context_json, '$.owner'), 0)
                 FROM pending ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn escalated_in_ja() -> (Org, i64) {
        let org = Org::new();
        org.language("ja");
        let id = org.add(Some("ja: first"), json!({}));
        org.pending(json!({"action": "escalate", "id": id}));
        (org, id)
    }
}

/// The Issue's sequence, each add of a change arriving after the next change.
#[test]
fn every_add_renews_the_one_escalated_entry() {
    let (org, id) = Org::escalated_in_ja();

    org.language("en");
    // The words asked for by an earlier change, in ja, while en is set.
    assert_eq!(org.add(Some("ja: second"), json!({})), id);
    org.language("ja");
    // The words asked for in en, while ja is set: recorded as ja.
    assert_eq!(org.add(Some("en: third"), json!({})), id);
    assert_eq!(org.add(Some("ja: fourth"), json!({})), id);
    // As the Issue's fourth add was made, which was refused beside the second entry.
    assert_eq!(
        org.add(Some("ja: fifth"), json!({"stop_kind": "design"})),
        id
    );

    let escalated = "escalated".to_string();
    assert_eq!(
        org.entries(),
        [(id, escalated, Some("ja: fifth".to_string()), false)]
    );
}

/// The owner mark is only ever set, so the entry renewed takes it.
#[test]
fn a_renewal_keeps_the_owner_mark_it_gives() {
    let (org, id) = Org::escalated_in_ja();
    assert_eq!(org.add(Some("ja: again"), json!({"owner": true})), id);
    assert_eq!(org.add(Some("ja: once more"), json!({})), id);
    let escalated = "escalated".to_string();
    assert_eq!(
        org.entries(),
        [(id, escalated, Some("ja: once more".to_string()), true)]
    );
}

/// An entry of the question still open beside the escalated one has not reached the person: it
/// takes the words, so that it can be escalated with them.
#[test]
fn an_open_entry_of_the_question_takes_the_words_before_a_current_escalated_one() {
    let (org, id) = Org::escalated_in_ja();
    let open = org.add(None, json!({}));
    assert_ne!(open, id);
    assert_eq!(org.add(Some("ja: for the open one"), json!({})), open);
    assert_eq!(
        org.entries(),
        [
            (
                id,
                "escalated".to_string(),
                Some("ja: first".to_string()),
                false
            ),
            (
                open,
                "open".to_string(),
                Some("ja: for the open one".to_string()),
                false
            ),
        ]
    );
}
