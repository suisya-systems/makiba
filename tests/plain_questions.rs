//! Issue 1529: a question to the person in plain words.
//!
//! The secretary's `pending add` takes `plain`, the question once more in the person's language;
//! `makiba status` and the screen's model show it first and keep the question as it was asked one
//! step away, and the existing tests a yes lets a design edit stay in view. Once the organization
//! has set a conversation language, the secretary's escalate needs it. What an answer says to the
//! worker is the question as it was asked. The door runs in this process and `makiba status`
//! reads `state.db` by itself, so no socket is needed.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::{DoorError, ErrorKind, Role};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

const ASKED: &str = "May t1 edit tests/old.rs as report 12 designs?";
const FILE: &str = "tests/old.rs";
/// 2026-12-07T00:00:00Z in milliseconds.
const NOW_MS: i64 = 1_796_601_600_000;

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    door: Door,
    secretary: String,
    person: String,
}

impl Org {
    /// Run `t1` in use, and the secretary's and the person's keys; with the organization's
    /// conversation language set when `language`.
    fn new(language: bool) -> Org {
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
        if language {
            w.append_event(&NewEvent {
                kind: "config_set",
                actor: Some("person"),
                payload: Some(
                    &json!({"project": "", "key": "conversation_language", "value": "en"}),
                ),
                ..Default::default()
            })
            .unwrap();
        }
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

    /// `pending add` of `ASKED` with its five parts and `more`.
    fn add(&self, more: Value) -> Result<i64, DoorError> {
        let mut args = json!({"action": "add", "task": "t1", "question": ASKED,
            "background": "asked background", "if_yes": "asked yes", "if_no": "asked no",
            "recommend": "asked recommend", "why": "asked why"});
        for (k, v) in more.as_object().unwrap() {
            args[k] = v.clone();
        }
        self.door
            .handle(Some(&self.secretary), "pending", args, None, true)
            .map(|r| r["id"].as_i64().unwrap())
    }

    fn escalate(&self, key: &str, id: i64) -> Result<Value, DoorError> {
        let args = json!({"action": "escalate", "id": id});
        self.door.handle(Some(key), "pending", args, None, true)
    }

    fn cli(&self, args: &[&str]) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(args)
            .env("MAKIBA_STATE_DIR", self.root.join("state"))
            .env("MAKIBA_PERSON_KEY", self.root.join("person.key"))
            .env("MAKIBA_GATE_KEY", self.root.join("gate.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    fn status(&self) -> Value {
        serde_json::from_str(&self.cli(&["status", "--json"])).unwrap()
    }

    fn one<T: rusqlite::types::FromSql>(&self, sql: &str) -> T {
        rusqlite::Connection::open(self.root.join("state/state.db"))
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }

    fn entry_status(&self) -> String {
        self.one("SELECT status FROM pending")
    }
}

fn plain() -> Value {
    json!({"question": "plain question", "if_yes": "plain yes", "if_no": "plain no",
           "recommend": "plain recommend", "why": "plain why"})
}

/// The lines of the status text about pending entries, from the entry's own line on.
fn lines(text: &str) -> Vec<&str> {
    let at = text
        .lines()
        .position(|l| l.starts_with("  #"))
        .unwrap_or_else(|| panic!("no entry: {text}"));
    let all: Vec<&str> = text.lines().skip(at).collect();
    let end = all
        .iter()
        .skip(1)
        .position(|l| !l.starts_with("    "))
        .map_or(all.len(), |n| n + 1);
    all[..end].to_vec()
}

fn model_entry(status: &Value) -> Value {
    let m = screen::model(status, NOW_MS, &Words::new("en"));
    m["answers"]["entries"][0].clone()
}

/// The five parts as they were asked.
fn asked_context() -> Value {
    json!({"background": "asked background", "if_yes": "asked yes", "if_no": "asked no",
           "recommend": "asked recommend", "why": "asked why"})
}

#[test]
fn the_plain_words_are_shown_first_and_the_question_stays_one_step_away() {
    let org = Org::new(false);
    let id = org.add(json!({"plain": plain()})).unwrap();
    org.escalate(&org.secretary, id).unwrap();

    let s = org.status();
    let p = &s["pending"][0];
    assert_eq!(p["question"], json!(ASKED), "{p}");
    assert_eq!(p["context"], asked_context(), "{p}");
    let mut want = plain();
    want["tests"] = json!([]);
    assert_eq!(p["plain"], want, "{p}");

    let text = org.cli(&["status"]);
    assert_eq!(
        lines(&text),
        [
            format!("  #{id} escalated (task t1): plain question").as_str(),
            &format!("    background: {ASKED}"),
            "    if yes: plain yes",
            "    if no: plain no",
            "    recommend: plain recommend - plain why",
        ],
        "{text}"
    );

    let e = model_entry(&s);
    assert_eq!(e["question"], json!("plain question"), "{e}");
    assert_eq!(
        e["background"],
        json!(format!("{ASKED}\nasked background")),
        "{e}"
    );
    for part in ["if_yes", "if_no", "recommend", "why"] {
        assert_eq!(e[part], plain()[part], "{part}: {e}");
    }
}

#[test]
fn the_tests_a_yes_lets_be_edited_stay_in_view() {
    let org = Org::new(false);
    let id = org
        .add(json!({"plain": plain(), "edits_tests": [FILE]}))
        .unwrap();
    org.escalate(&org.secretary, id).unwrap();
    let s = org.status();
    assert_eq!(s["pending"][0]["plain"]["tests"], json!([FILE]), "{s}");
    let text = org.cli(&["status"]);
    assert_eq!(
        lines(&text)[..2],
        [
            format!("  #{id} escalated (task t1): plain question"),
            format!("    {FILE}"),
        ],
        "{text}"
    );
    let e = model_entry(&s);
    assert_eq!(e["question"], json!(format!("plain question\n{FILE}")));
}

/// A control: what holds before the change too.
#[test]
fn an_entry_without_plain_words_is_shown_as_it_was_asked() {
    let org = Org::new(false);
    let id = org.add(json!({})).unwrap();
    org.escalate(&org.secretary, id).unwrap();
    let s = org.status();
    assert_eq!(s["pending"][0]["plain"], Value::Null);
    let text = org.cli(&["status"]);
    assert_eq!(
        lines(&text),
        [
            format!("  #{id} escalated (task t1): {ASKED}").as_str(),
            "    background: asked background",
            "    if yes: asked yes",
            "    if no: asked no",
            "    recommend: asked recommend - asked why",
        ],
        "{text}"
    );
    let e = model_entry(&s);
    assert_eq!(e["question"], json!(ASKED));
    for part in ["background", "if_yes", "if_no", "recommend", "why"] {
        assert_eq!(e[part], asked_context()[part], "{part}: {e}");
    }
}

#[test]
fn with_a_conversation_language_the_secretary_escalates_only_with_plain_words() {
    let org = Org::new(true);
    let id = org.add(json!({})).unwrap();
    let e = org
        .escalate(&org.secretary, id)
        .expect_err("escalated without plain words");
    assert_eq!(e.kind, ErrorKind::Usage, "{e:?}");
    assert!(e.message.contains("plain words"), "{e:?}");
    assert_eq!(org.entry_status(), "open");
    // The words added to the same open question: the same entry, and it goes.
    assert_eq!(org.add(json!({"plain": plain()})).unwrap(), id);
    org.escalate(&org.secretary, id).unwrap();
    assert_eq!(org.entry_status(), "escalated");
}

/// The person's own command has no way to give plain words.
#[test]
fn the_persons_own_escalate_needs_no_plain_words() {
    let org = Org::new(true);
    let id = org.add(json!({})).unwrap();
    org.escalate(&org.person, id).unwrap();
    assert_eq!(org.entry_status(), "escalated");
}

#[test]
fn plain_words_are_five_texts_or_nothing_is_added() {
    let org = Org::new(false);
    let mut bad = vec![json!("plain question"), json!([])];
    for part in ["question", "if_yes", "if_no", "recommend", "why"] {
        for v in [Value::Null, json!("  "), json!(1)] {
            let mut p = plain();
            p[part] = v;
            bad.push(p);
        }
    }
    for p in bad {
        let e = org
            .add(json!({"plain": p.clone()}))
            .expect_err(&format!("added with {p}"));
        assert_eq!(e.kind, ErrorKind::Usage, "{p}: {e:?}");
    }
    assert_eq!(org.one::<i64>("SELECT count(*) FROM pending"), 0);
}

/// A control: what holds before the change too.
#[test]
fn the_worker_is_answered_with_the_question_as_it_was_asked() {
    let org = Org::new(false);
    let id = org.add(json!({"plain": plain()})).unwrap();
    org.escalate(&org.secretary, id).unwrap();
    let args = json!({"id": id, "answer": "yes", "decided_by": "secretary"});
    org.door
        .handle(Some(&org.secretary), "answer", args, None, true)
        .unwrap();
    let body: String = org.one("SELECT body FROM messages WHERE recipient = 'w-t1'");
    assert_eq!(body, format!("Answer to pending entry {id} ({ASKED}): yes"));
}
