//! Issue 1562: a yes or no to a permission prompt makiba does not recognize is refused, and its
//! card offers neither. Such an answer pressed nothing and closed the only entry of a request that
//! stayed on the worker's screen.
//!
//! The rows here have the shape `daemon::prompts` writes. The door runs in this process on the
//! stub base, and `makiba status` reads `state.db` by itself: no socket, no `makibad`, no wall
//! clock.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

/// 2026-12-08T00:00:00Z in milliseconds.
const NOW_MS: i64 = 1_796_688_000_000;
/// The owner's words for what yes and no do; the Japanese is written as escapes
/// (tools/check_language.py).
const IF_YES_EN: &str = "Not accepted: nothing is pressed or sent. This question stays until the worker no longer waits on the request.";
const IF_NO_EN: &str = "Not accepted, the same as yes.";
const IF_YES_JA: &str = "\u{53d7}\u{3051}\u{4ed8}\u{3051}\u{307e}\u{305b}\u{3093}\u{3002}\u{4f55}\u{3082}\u{62bc}\u{3055}\u{308c}\u{305a}\u{3001}\u{4f55}\u{3082}\u{9001}\u{3089}\u{308c}\u{307e}\u{305b}\u{3093}\u{3002}\u{3053}\u{306e}\u{8cea}\u{554f}\u{306f}\u{3001}\u{4f5c}\u{696d}\u{8005}\u{304c}\u{305d}\u{306e}\u{78ba}\u{8a8d}\u{3067}\u{5f85}\u{305f}\u{306a}\u{304f}\u{306a}\u{308b}\u{307e}\u{3067}\u{4e00}\u{89a7}\u{306b}\u{6b8b}\u{308a}\u{307e}\u{3059}\u{3002}";
const IF_NO_JA: &str = "\u{300c}\u{306f}\u{3044}\u{300d}\u{3068}\u{540c}\u{3058}\u{3067}\u{3001}\u{53d7}\u{3051}\u{4ed8}\u{3051}\u{307e}\u{305b}\u{3093}\u{3002}";

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    db: PathBuf,
    door: Door,
    keys: [String; 2],
}

impl Org {
    /// The run `t1`, the secretary's key and the person's.
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir_all(root.join("state")).unwrap();
        let db = root.join("state/state.db");
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let keys = [
            issue_key(&w, Role::Secretary, "secretary", None, None).unwrap(),
            issue_key(&w, Role::Person, "person", None, None).unwrap(),
        ];
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        Org {
            _tmp: tmp,
            root,
            db,
            door,
            keys,
        }
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    /// An entry of `t1`; `screen` is the `prompt_text` of one made from a prompt.
    fn entry(&self, kind: &str, status: &str, screen: Option<&str>, sum: Option<&str>) -> i64 {
        let c = self.conn();
        c.execute(
            "INSERT INTO pending (run_id, kind, question, prompt_text, prompt_sum, status)
             VALUES ((SELECT id FROM runs WHERE task_id = 't1'), ?1, 'w-t1 shows something', ?2,
                     ?3, ?4)",
            params![kind, screen, sum, status],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    fn row(&self, id: i64) -> (String, Option<String>) {
        self.conn()
            .query_row(
                "SELECT status, answer FROM pending WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    fn messages_to_the_worker(&self) -> i64 {
        self.conn()
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE recipient = 'w-t1'",
                [],
                |r| r.get(0),
            )
            .unwrap()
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
}

#[test]
fn a_yes_or_no_to_an_unrecognized_prompt_is_refused_and_leaves_the_entry() {
    let org = Org::new();
    for status in ["open", "escalated"] {
        let id = org.entry("question", status, Some("a screen"), None);
        for key in &org.keys {
            for answer in ["yes", "no"] {
                for typed in [false, true] {
                    let args = json!({"id": id, "answer": answer, "typed": typed});
                    let r = org.door.handle(Some(key), "answer", args, None, false);
                    let e = r.expect_err("the answer was taken");
                    assert_eq!(e.kind, ErrorKind::Denied, "{e:?}");
                    assert_eq!(
                        e.message,
                        format!(
                            "pending entry {id} is a permission prompt makiba does not recognize, \
                             so it takes no yes or no"
                        )
                    );
                    assert_eq!(org.row(id), (status.to_string(), None));
                }
            }
        }
    }
    assert_eq!(org.messages_to_the_worker(), 0);
}

/// Control: what holds before the change too.
#[test]
fn a_question_that_was_not_made_from_a_prompt_is_answered_as_before() {
    let org = Org::new();
    let id = org.entry("question", "escalated", None, None);
    let args = json!({"id": id, "answer": "yes"});
    let r = org
        .door
        .handle(Some(&org.keys[0]), "answer", args, None, false);
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(org.row(id), ("answered".to_string(), Some("yes".into())));
    assert_eq!(org.messages_to_the_worker(), 1);
}

#[test]
fn the_card_of_an_unrecognized_prompt_offers_no_yes_or_no() {
    let org = Org::new();
    let unknown = org.entry("question", "escalated", Some("a screen"), None);
    let known = org.entry("prompt", "escalated", Some("a prompt"), Some("sum"));
    let status = org.status();
    for (lang, if_yes, if_no) in [("en", IF_YES_EN, IF_NO_EN), ("ja", IF_YES_JA, IF_NO_JA)] {
        let model = screen::model(&status, NOW_MS, &Words::new(lang));
        let card = |id: i64| {
            model["answers"]["entries"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["id"] == id)
                .unwrap_or_else(|| panic!("no card {id}: {model}"))
                .clone()
        };
        let c = card(unknown);
        assert_eq!(c["lines"], json!({"yes": null, "no": null}), "{c}");
        assert_eq!(c["if_yes"], json!(if_yes), "{c}");
        assert_eq!(c["if_no"], json!(if_no), "{c}");
        let c = card(known);
        assert_eq!(
            c["lines"],
            json!({"yes": format!("makiba answer {known} yes"),
                   "no": format!("makiba answer {known} no")}),
            "{c}"
        );
    }
}
