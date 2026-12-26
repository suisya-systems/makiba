//! Issue 1904: a one-off task on an Issue is shown with the person's words for that Issue, also
//! when the task's own title differs from the Issue's.
//!
//! The words are written for the Issue's title (the one the dispatch read, or one read later), so
//! the screen model matches them against that title and not against the run's.
//!
//! The door is called in this process on the stand-in base; `makibad` is not started. `gh` is a
//! stand-in script (`MAKIBA_GH`) that answers `issue view` from files, so no test reaches the
//! network.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::Role;
use makiba::status_local;
use rusqlite::params;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Once, OnceLock};

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;
/// What the secretary calls the task: not the Issue's title.
const TASK_TITLE: &str = "the secretary's own words";
const ISSUE_TITLE: &str = "Widgets lose their color";
/// The Issue's title after a rename, as a later scan reads it.
const RENAMED: &str = "Widgets lose their colour";
/// The title of the person's words.
const WORDS_TITLE: &str = "The person's words for the widgets";
const SUMMARY: &str = "What the person reads about it.";

const STAND_IN: &str = r#"#!/bin/sh
# gh issue view <n> ...: the file issue-<n>.json, else a failure.
[ "$1 $2" = "issue view" ] || { echo "unexpected call: $1 $2" >&2; exit 2; }
f="$FAKE_GH_DIR/issue-$3.json"
if [ -e "$f" ]; then cat "$f"; else echo "not found" >&2; exit 1; fi
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The `gh` stand-in (Issue 42 exists) and the folders a dispatch names.
fn init() {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(
            &script,
            common::issue_authors::answers(STAND_IN, common::issue_authors::Known::Flat),
        );
        for d in ["answers", "repos", "workers", "docs"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(
            root.join("answers/issue-42.json"),
            json!({"title": ISSUE_TITLE, "body": "The body.", "comments": []}).to_string(),
        )
        .unwrap();
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        }
    });
}

/// One organization with the project `acme` (GitHub `Acme/Widget`) and the one-off task `s-109`
/// on its Issue 42, dispatched through the door under a title of its own, with an escalated
/// question.
struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    question: i64,
}

impl Org {
    fn new() -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let db = std::fs::canonicalize(tmp.path()).unwrap().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("acme", None, Some("https://github.com/Acme/Widget"))
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let args = json!({"kind": "code", "task_id": "s-109", "title": TASK_TITLE,
                          "project": "acme", "issue": 42, "brief": "The brief."});
        let answer = door
            .handle(Some(&secretary), "dispatch", args, None, true)
            .unwrap_or_else(|e| panic!("dispatch refused: {e:?}"));
        assert_eq!(answer["issue_text"], json!("read"), "{answer}");
        let w = StateWriter::open(&db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, status, context_json)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'question', 'Go on?',
                         'escalated', '{}')",
                params!["s-109"],
            )
            .unwrap();
        let question = w.conn().last_insert_rowid();
        Org {
            _tmp: tmp,
            db,
            question,
        }
    }

    fn event(&self, kind: &str, payload: Value) {
        StateWriter::open(&self.db)
            .unwrap()
            .append_event(&NewEvent {
                kind,
                actor: Some("secretary"),
                payload: Some(&payload),
                ..Default::default()
            })
            .unwrap();
    }

    /// The person's words for Issue 42, written for `for_title`.
    fn words(&self, for_title: &str) {
        self.event(
            "issue_words_set",
            json!({"repo": "Acme/Widget", "issue": 42, "language": "ja", "for_title": for_title,
                   "title": WORDS_TITLE, "summary": SUMMARY}),
        );
    }

    fn model(&self) -> Value {
        let status = status_local::read(&self.db).unwrap();
        screen::model(&status, NOW_MS, &Words::new("ja"))
    }

    /// The task's row of `one_off` and its question's card both show the words.
    fn assert_words(&self) {
        let m = self.model();
        let row = &m["one_off"][0];
        assert_eq!(row["task_id"], json!("s-109"), "{m}");
        assert_eq!(row["title"], json!(WORDS_TITLE), "{row}");
        assert_eq!(row["summary"], json!(SUMMARY), "{row}");
        assert_eq!(row["original"], json!(TASK_TITLE), "{row}");
        let card = m["answers"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == json!(self.question))
            .unwrap_or_else(|| panic!("no card of the question: {m}"));
        assert!(card.to_string().contains(WORDS_TITLE), "{card}");
    }
}

#[test]
fn a_one_off_task_is_shown_with_its_issues_words() {
    let org = Org::new();
    org.words(ISSUE_TITLE);
    org.assert_words();
}

#[test]
fn words_for_a_title_read_after_the_dispatch_are_shown() {
    let org = Org::new();
    org.event(
        "work_discovery_scanned",
        json!({"candidates": [{"repo": "Acme/Widget", "issue": 42, "title": RENAMED}]}),
    );
    org.words(RENAMED);
    org.assert_words();
}

#[test]
fn words_for_another_title_are_not_shown() {
    let org = Org::new();
    org.words("Widgets are slow");
    let m = org.model();
    assert_eq!(m["one_off"][0]["title"], json!(TASK_TITLE), "{m}");
    assert_eq!(m["one_off"][0].get("summary"), None, "{m}");
}
