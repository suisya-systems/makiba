//! Issue 2122: open pending entries follow a change of conversation_language.
//!
//! An entry's plain words carry the language they were written in. In another conversation
//! language no view shows them (the English question is shown) until the secretary adds them again,
//! and the notice of the change names the entries. The door runs in this process and
//! `makiba status` reads `state.db` by itself, so no socket is needed.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

/// 2026-12-07T00:00:00Z in milliseconds.
const NOW_MS: i64 = 1_796_601_600_000;
const OLD: &str = "May t1 do the first thing?";
const NEW: &str = "May t1 do the second thing?";

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    door: Door,
    secretary: String,
    person: String,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir_all(root.join("state")).unwrap();
        let w = StateWriter::open(&root.join("state/state.db")).unwrap();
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
            root,
            door,
            secretary,
            person,
        }
    }

    fn call(&self, key: &str, verb: &str, args: Value) -> Value {
        // The person's own command reaches the door with `false`, an agent's call with `true`.
        self.door
            .handle(Some(key), verb, args, None, key != self.person)
            .unwrap_or_else(|e| panic!("{verb}: {e:?}"))
    }

    fn language(&self, code: &str) {
        let args = json!({"action": "set", "key": "conversation_language", "value": code});
        self.call(&self.person, "config", args);
    }

    /// `pending add` of `question` with its five parts and plain words that each read `words`.
    fn add(&self, question: &str, words: &str) -> i64 {
        let plain = json!({"question": words, "if_yes": words, "if_no": words,
            "recommend": words, "why": words});
        let args = json!({"action": "add", "task": "t1", "question": question,
            "background": "asked background", "if_yes": "asked yes", "if_no": "asked no",
            "recommend": "asked recommend", "why": "asked why", "plain": plain});
        self.call(&self.secretary, "pending", args)["id"]
            .as_i64()
            .unwrap()
    }

    fn escalate(&self, id: i64) {
        self.call(
            &self.secretary,
            "pending",
            json!({"action": "escalate", "id": id}),
        );
    }

    fn status(&self) -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["status", "--json"])
            .env("MAKIBA_STATE_DIR", self.root.join("state"))
            .env("MAKIBA_PERSON_KEY", self.root.join("person.key"))
            .env("MAKIBA_GATE_KEY", self.root.join("gate.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// The question of the entry `id` on the screen.
    fn shown(&self, id: i64) -> String {
        let m = screen::model(&self.status(), NOW_MS, &Words::new("en"));
        m["answers"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == id)
            .unwrap_or_else(|| panic!("no entry {id}: {m}"))["question"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.root.join("state/state.db")).unwrap()
    }

    /// The text of the newest notice of a change of the conversation language.
    fn notice(&self) -> String {
        self.db()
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

#[test]
fn words_in_the_language_left_are_not_shown_until_they_are_added_again() {
    let org = Org::new();
    org.language("en");
    let new = org.add(NEW, "english words");
    org.escalate(new);
    org.language("ja");
    // Words written under ja; the sources are English, so an ASCII mark stands for them.
    let old = org.add(OLD, "ja words");
    org.escalate(old);
    assert_eq!(org.shown(old), "ja words");

    org.language("en");
    assert_eq!(org.shown(old), OLD);
    assert_eq!(org.shown(new), "english words");
    let notice = org.notice();
    assert!(notice.contains(&format!("#{old} (task t1)")), "{notice}");
    assert!(!notice.contains(&format!("#{new} (task t1)")), "{notice}");

    // The escalated entry takes the words again; no second entry is made.
    assert_eq!(org.add(OLD, "renewed words"), old);
    assert_eq!(org.shown(old), "renewed words");
    assert_eq!(org.shown(new), "english words");
    let entries: i64 = org
        .db()
        .query_row("SELECT COUNT(*) FROM pending", [], |r| r.get(0))
        .unwrap();
    assert_eq!(entries, 2);
}

#[test]
fn words_recorded_without_a_language_are_of_the_one_in_force_when_the_entry_was_made() {
    let org = Org::new();
    org.language("ja");
    let old = org.add(OLD, "ja words");
    org.escalate(old);
    org.db()
        .execute(
            "UPDATE pending SET context_json = json_remove(context_json, '$.plain.language')",
            [],
        )
        .unwrap();
    // Entries are dated to the millisecond: the change comes after the entry.
    std::thread::sleep(std::time::Duration::from_millis(5));
    assert_eq!(org.shown(old), "ja words");

    org.language("en");
    assert_eq!(org.shown(old), OLD);
}
