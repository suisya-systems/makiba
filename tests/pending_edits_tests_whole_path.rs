//! Issue 868: `pending add` accepts a path of `edits_tests` only when the question's first line
//! holds it as a whole path: a line that names the path only inside a longer one, with more
//! path before it (`x/tests/a.py`) or after it (`tests/a.py.bak`), is refused, and nothing is
//! recorded.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

const PATH: &str = "tests/a.py";

struct Case {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    secretary: String,
}

impl Case {
    fn new() -> Case {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        Case {
            _tmp: tmp,
            db,
            door,
            secretary,
        }
    }

    /// The secretary's `pending add` of a design stop of t1 with this question, naming `PATH`
    /// in `edits_tests`.
    fn add(&self, question: &str) -> Result<Value, makiba::spec::DoorError> {
        self.door.handle(
            Some(&self.secretary),
            "pending",
            json!({"action": "add", "task": "t1", "question": question,
                   "stop_kind": "design", "edits_tests": [PATH]}),
            None,
            false,
        )
    }

    fn entries(&self) -> i64 {
        Connection::open(&self.db)
            .unwrap()
            .query_row("SELECT count(*) FROM pending", [], |r| r.get(0))
            .unwrap()
    }

    fn assert_refused(&self, question: &str) {
        let e = self
            .add(question)
            .expect_err("the first line holds the path only inside a longer one");
        assert_eq!(e.kind.as_str(), "usage", "{question}: {e:?}");
        assert!(e.message.contains(PATH), "{question}: {e:?}");
        assert_eq!(self.entries(), 0, "{question}: nothing is recorded");
    }
}

#[test]
fn a_longer_path_after_the_name_is_refused() {
    let c = Case::new();
    c.assert_refused("Is the design approved? It edits tests/a.py.bak.");
    c.assert_refused("Is the design approved? It edits tests/a.py_old and tests/a.pyc.");
    c.assert_refused("Is the design approved? It edits tests/a.py/b.py.");
    c.assert_refused("Is the design approved? It edits tests/a.py+backup and tests/a.py~");
    c.assert_refused("Is the design approved? It edits `tests/a.py#1` and tests/a.py..bak");
}

#[test]
fn a_longer_path_before_the_name_is_refused() {
    let c = Case::new();
    c.assert_refused("Is the design approved? It edits x/tests/a.py.");
    c.assert_refused("Is the design approved? It edits old_tests/a.py and mytests/a.py");
    c.assert_refused("Is the design approved? It edits backup+tests/a.py and ~tests/a.py");
}

#[test]
fn the_whole_path_is_accepted_beside_a_longer_one() {
    let c = Case::new();
    let v = c
        .add("Is the design approved? It edits x/tests/a.py, tests/a.py.bak and `tests/a.py`.")
        .unwrap_or_else(|e| panic!("a whole path on the first line: {e:?}"));
    assert!(v["id"].as_i64().is_some(), "{v}");
    assert_eq!(c.entries(), 1);
}

#[test]
fn the_whole_path_at_the_line_end_or_before_a_full_stop_is_accepted() {
    for question in [
        "Is the design approved? It edits tests/a.py",
        "Is the design approved? It edits tests/a.py.",
        "tests/a.py: is the design approved?",
        "Is the design approved? It edits (tests/a.py) and \"tests/a.py\"",
    ] {
        let c = Case::new();
        c.add(question)
            .unwrap_or_else(|e| panic!("{question}: {e:?}"));
        assert_eq!(c.entries(), 1, "{question}");
    }
}
