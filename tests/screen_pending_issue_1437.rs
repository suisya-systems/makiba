//! Issue 1437: a pending entry names the Issue of its task.
//!
//! `status --json` gives `pending[].issue` (`repo`, `number` and the Issue's `title` as recorded at
//! dispatch, or null), and the screen model copies it to `issue` of the entry's row in
//! `answers.entries[]` and `merges[]`. A row without an Issue has no such key.
//!
//! The door is called in this process on the stand-in base; `makibad` is not started. `gh` is a
//! stand-in script (`MAKIBA_GH`) that answers `issue view` from files, so no test reaches the
//! network.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::Role;
use makiba::status_local;
use rusqlite::params;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Once, OnceLock};

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;
/// What the secretary calls a one-off task: never the Issue's title.
const TASK_TITLE: &str = "the secretary's own words";
const ISSUE_TITLE: &str = "Widgets lose their color";
const RANGE_TITLE: &str = "Widgets are slow";

const STAND_IN: &str = r#"#!/bin/sh
# gh issue view <n> ...: the file issue-<n>.json, else a failure.
[ "$1 $2" = "issue view" ] || { echo "unexpected call: $1 $2" >&2; exit 2; }
f="$FAKE_GH_DIR/issue-$3.json"
if [ -e "$f" ]; then cat "$f"; else echo "not found" >&2; exit 1; fi
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The `gh` stand-in (Issue 42 exists, no other does) and the folders a dispatch names.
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

/// One organization with the project `acme` (GitHub `Acme/Widget`).
struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    secretary: String,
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
        Org {
            _tmp: tmp,
            db,
            door,
            secretary,
        }
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.db).unwrap()
    }

    /// A one-off task, dispatched through the door.
    fn one_off(&self, task: &str, issue: Option<i64>) -> Value {
        let mut args = json!({"kind": "code", "task_id": task, "title": TASK_TITLE,
                              "project": "acme", "brief": "The brief."});
        if let Some(n) = issue {
            args["issue"] = json!(n);
        }
        self.door
            .handle(Some(&self.secretary), "dispatch", args.clone(), None, true)
            .unwrap_or_else(|e| panic!("dispatch {args} refused: {e:?}"))
    }

    /// A range's task of Issue `n`, as the belt writes it: the run's title is the Issue's.
    fn range_task(&self, task: &str, n: i64) {
        let w = self.writer();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status)
                 VALUES ((SELECT id FROM projects WHERE slug = 'acme'), ?1, 1, 1, 'h',
                         'secretary', 'active')",
                [json!([n]).to_string()],
            )
            .unwrap();
        let range = w.conn().last_insert_rowid();
        let issue = makiba::daemon::belt::issue_ref("acme", n);
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "acme",
            title: Some(RANGE_TITLE),
            status: Some("in_use"),
            issue_refs: Some(&[issue.as_str()]),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "UPDATE runs SET range_id = ?2 WHERE task_id = ?1",
                params![task, range],
            )
            .unwrap();
    }

    /// An escalated question and an open merge entry of `task` (of no task when it is None).
    fn entries(&self, task: Option<&str>) -> (i64, i64) {
        let w = self.writer();
        let add = |kind: &str, status: &str, context: Value| {
            w.conn()
                .execute(
                    "INSERT INTO pending (run_id, kind, question, status, context_json)
                     VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, 'Go on?', ?3, ?4)",
                    params![task, kind, status, context.to_string()],
                )
                .unwrap();
            w.conn().last_insert_rowid()
        };
        let question = add("question", "escalated", json!({}));
        (
            question,
            add(
                "merge",
                "open",
                // A pull request of its own: the entries of one are one card (Issue 1681).
                json!({"repo": "acme/widget", "pr": question, "head": "a".repeat(40),
                       "method": "squash", "reason": "passed", "warnings": []}),
            ),
        )
    }

    fn status(&self) -> Value {
        status_local::read(&self.db).unwrap()
    }
}

fn model(status: &Value) -> Value {
    screen::model(status, NOW_MS, &Words::new("en"))
}

fn by_id(rows: &Value, id: i64) -> &Value {
    rows.as_array()
        .unwrap_or_else(|| panic!("not a list: {rows}"))
        .iter()
        .find(|r| r["id"] == json!(id))
        .unwrap_or_else(|| panic!("no entry {id}: {rows}"))
}

/// Both entries carry `want`: on the status, on the answer's row and on the merge's row.
fn assert_issue(org: &Org, (question, merge): (i64, i64), want: &Value) {
    let s = org.status();
    let m = model(&s);
    for id in [question, merge] {
        assert_eq!(by_id(&s["pending"], id)["issue"], *want, "{s}");
    }
    let answer = by_id(&m["answers"]["entries"], question);
    let row = by_id(&m["merges"], merge);
    for (k, v) in want.as_object().unwrap() {
        assert_eq!(answer["issue"].get(k), Some(v), "{k}: {answer}");
        assert_eq!(row["issue"].get(k), Some(v), "{k}: {row}");
    }
    // The merge row's own repository is still its pull request's.
    assert_eq!(row["repo"], json!("acme/widget"), "{row}");
}

/// Neither entry names an Issue: null on the status, no key on the rows.
fn assert_none(org: &Org, (question, merge): (i64, i64)) {
    let s = org.status();
    let m = model(&s);
    for id in [question, merge] {
        assert_eq!(
            by_id(&s["pending"], id).get("issue"),
            Some(&Value::Null),
            "{s}"
        );
    }
    let answer = by_id(&m["answers"]["entries"], question);
    assert_eq!(answer.get("issue"), None, "{answer}");
    let row = by_id(&m["merges"], merge);
    assert_eq!(row.get("issue"), None, "{row}");
}

#[test]
fn a1_a_ranges_task() {
    let org = Org::new();
    org.range_task("r1-7", 7);
    let e = org.entries(Some("r1-7"));
    assert_issue(
        &org,
        e,
        &json!({"repo": "Acme/Widget", "number": 7, "title": RANGE_TITLE}),
    );
}

#[test]
fn a2_a_one_off_task_shows_its_issues_title_not_its_own() {
    let org = Org::new();
    let answer = org.one_off("s-109", Some(42));
    assert_eq!(answer["issue_text"], json!("read"), "{answer}");
    let e = org.entries(Some("s-109"));
    assert_issue(
        &org,
        e,
        &json!({"repo": "Acme/Widget", "number": 42, "title": ISSUE_TITLE}),
    );
}

#[test]
fn a3_an_issue_not_read_at_dispatch_has_no_title() {
    let org = Org::new();
    let answer = org.one_off("s-110", Some(43));
    assert!(
        answer["issue_text"]
            .as_str()
            .is_some_and(|t| t.starts_with("unreadable: ")),
        "{answer}"
    );
    let e = org.entries(Some("s-110"));
    assert_issue(
        &org,
        e,
        &json!({"repo": "Acme/Widget", "number": 43, "title": null}),
    );
}

#[test]
fn a4_a_task_without_an_issue_and_an_entry_without_a_task() {
    let org = Org::new();
    org.one_off("s-111", None);
    let e = org.entries(Some("s-111"));
    assert_none(&org, e);
    let e = org.entries(None);
    assert_none(&org, e);
}

#[test]
fn a5_nothing_else_of_the_model_changes() {
    let org = Org::new();
    org.range_task("r1-7", 7);
    org.one_off("s-109", Some(42));
    org.one_off("s-111", None);
    for task in [Some("r1-7"), Some("s-109"), Some("s-111"), None] {
        org.entries(task);
    }
    let status = org.status();
    let mut with = model(&status);
    let mut before = status.clone();
    for p in before["pending"].as_array_mut().unwrap() {
        p.as_object_mut()
            .unwrap()
            .remove("issue")
            .unwrap_or_else(|| panic!("no issue on {p}"));
    }
    let mut removed = 0;
    for path in ["/answers/entries", "/merges"] {
        for row in with.pointer_mut(path).unwrap().as_array_mut().unwrap() {
            removed += usize::from(row.as_object_mut().unwrap().remove("issue").is_some());
        }
    }
    assert_eq!(removed, 4, "two entries of each task with an Issue");
    assert_eq!(with, model(&before));
    assert_eq!(screen::INTERFACE, 3);
}

#[test]
fn a6_an_entry_of_a_closed_run_still_names_its_issue() {
    let org = Org::new();
    org.one_off("s-109", Some(42));
    let e = org.entries(Some("s-109"));
    org.writer()
        .upsert_run(&RunUpsert {
            task_id: "s-109",
            project_slug: "acme",
            status: Some("completed"),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        org.status()["runs"],
        json!([]),
        "the run is no longer listed"
    );
    assert_issue(
        &org,
        e,
        &json!({"repo": "Acme/Widget", "number": 42, "title": ISSUE_TITLE}),
    );
}
