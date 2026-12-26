//! Issue 545: a worker's brief names the curated lessons index (docs/design/lessons.md 5.2).
//!
//! - A range task's brief, composed by `belt::brief`, ends with one line naming the index's
//!   absolute path, `<knowledge>/curated/INDEX.md`.
//! - A one-off dispatch that names an Issue carries the same line after the Issue's text, whether
//!   the Issue was read or could not be read.
//! - Both hold when the knowledge folder is fresh and has no index yet: the line names the path
//!   the curator's first cycle will write.
//!
//! No daemon: the range's rows are written as `makibad` writes them and `belt::fill` dispatches
//! its candidate; the door is called in this process on the stand-in base. `gh` is a stand-in
//! script (`MAKIBA_GH`) that answers `issue view` from files and refuses anything else, so no test
//! reaches the network. `MAKIBA_KNOWLEDGE_DIR` names an empty folder of this test process.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::belt::fill;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once, OnceLock};

const HEAD: &str = "Brief head of the range.";
const BRIEF: &str = "Secretary brief.";

const STAND_IN: &str = r#"#!/bin/sh
# gh issue view <n> --repo github.com/<o>/<n> ...: the file issue-<n>.json, else a failure.
[ "$1 $2" = "issue view" ] || { echo "unexpected call: $1 $2" >&2; exit 2; }
num=$3
f="$FAKE_GH_DIR/issue-$num.json"
if [ -e "$f" ]; then cat "$f"; else echo "not found" >&2; exit 1; fi
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The folder the tests share: the `gh` stand-in and its answers, repositories, workplaces and
/// the knowledge folder, which is made empty and stays so.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(
            &script,
            common::issue_authors::answers(STAND_IN, common::issue_authors::Known::Flat),
        );
        for d in ["answers", "repos", "workers", "docs", "knowledge"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(
            root.join("answers").join("issue-7.json"),
            json!({"title": "Seven", "body": "Body of seven.", "comments": []}).to_string(),
        )
        .unwrap();
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_KNOWLEDGE_DIR", root.join("knowledge"));
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

/// The index's absolute path in the fresh knowledge folder, and the line a brief ends with.
fn expected(root: &Path) -> (PathBuf, String) {
    let index = root.join("knowledge").join("curated").join("INDEX.md");
    assert!(index.is_absolute(), "{}", index.display());
    let line = format!(
        "Lessons index: {}. Select lessons from it as your rules say; a missing index means no lesson is curated yet.",
        index.display()
    );
    (index, line)
}

/// The brief of the task's first launch: what the worker's first prompt is made from.
fn brief(db: &Path, task: &str) -> String {
    Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap()
        .query_row(
            "SELECT l.brief FROM run_launch l JOIN runs r ON r.id = l.run_id
             WHERE r.task_id = ?1 ORDER BY l.id LIMIT 1",
            [task],
            |r| r.get(0),
        )
        .unwrap()
}

/// The brief ends with the index line, on a line of its own, and the index does not exist.
fn assert_ends_with_index_line(brief: &str, root: &Path) {
    let (index, line) = expected(root);
    assert!(!index.exists(), "the knowledge folder is fresh: no index");
    let last = brief.trim_end().lines().last().unwrap_or_default();
    assert_eq!(last, line, "the brief's last line: {brief}");
    assert!(
        brief.contains(&format!("\n{line}\n")),
        "the line stands on its own: {brief}"
    );
}

#[test]
fn a_range_brief_names_the_lessons_index() {
    let root = init();
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    let project = w
        .ensure_project("p545r", None, Some("https://github.com/o/p545r"))
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                 proposed_by, status, approved_by, approved_at)
             VALUES (?1, '[1]', 1, 1, ?2, 'secretary', 'active', 'person',
                     strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            params![project, HEAD],
        )
        .unwrap();
    let range = w.conn().last_insert_rowid();
    let event = |kind: &str, payload: Value| {
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            ..Default::default()
        })
        .unwrap()
    };
    let approved = event("range_approved", json!({"range_id": range}));
    let read = event(
        "range_read",
        json!({"range_id": range, "complete": true, "activation": approved}),
    );
    w.conn()
        .execute(
            "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                                           admitted)
             VALUES (?1, ?2, 0, 1, 'One', 'Body of one.', 1)",
            params![range, read],
        )
        .unwrap();
    let task = format!("r{range}-1");
    let dispatched = w.transaction(|w| fill(w, "fake")).unwrap();
    assert_eq!(dispatched, vec![task.clone()]);
    drop(w);

    let b = brief(&db, &task);
    assert!(b.starts_with(HEAD), "{b}");
    for part in ["Issue #1: One", "Body of one."] {
        assert!(b.contains(part), "{part:?} not in the brief: {b}");
    }
    assert_ends_with_index_line(&b, &root);
}

/// One organization with project `slug` (GitHub `o/<slug>`) and its door.
struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    secretary: String,
}

impl Org {
    fn new(slug: &str) -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        Org {
            _tmp: tmp,
            db,
            door,
            secretary,
        }
    }

    fn dispatch(&self, task: &str, project: &str, issue: i64) -> Value {
        let args = json!({"kind": "code", "task_id": task, "title": "fix",
                          "project": project, "brief": BRIEF, "issue": issue});
        self.door
            .handle(Some(&self.secretary), "dispatch", args.clone(), None, true)
            .unwrap_or_else(|e| panic!("dispatch {args} refused: {e:?}"))
    }
}

#[test]
fn a_one_off_brief_names_the_lessons_index_after_the_issue() {
    let root = init();
    let org = Org::new("p545a");
    let answer = org.dispatch("t7", "p545a", 7);
    assert_eq!(answer["issue_text"], json!("read"), "{answer}");
    let b = brief(&org.db, "t7");
    assert!(b.starts_with(BRIEF), "{b}");
    for part in ["Issue #7: Seven", "Body of seven."] {
        assert!(b.contains(part), "{part:?} not in the brief: {b}");
    }
    assert_ends_with_index_line(&b, &root);
}

#[test]
fn a_one_off_brief_names_the_lessons_index_when_the_issue_is_unreadable() {
    let root = init();
    let org = Org::new("p545b");
    let answer = org.dispatch("t8", "p545b", 8);
    assert!(
        answer["issue_text"]
            .as_str()
            .is_some_and(|s| s.starts_with("unreadable")),
        "{answer}"
    );
    let b = brief(&org.db, "t8");
    assert!(b.starts_with(BRIEF), "{b}");
    assert!(b.contains("could not read"), "{b}");
    assert_ends_with_index_line(&b, &root);
}
