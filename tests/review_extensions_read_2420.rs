//! Issue 2420: the status read lists `review_extensions[]` = [{task_id, count}] for each listed
//! task with at least one `review_round_extended` or `design_fix_unread` event (a task with
//! none, or whose run is closed, is not listed), both paths are in `spec::STATUS_FIELDS`, and the
//! screen model's task row carries `row.review_extensions` (0 when none) and
//! `row.review_extensions_words` (the model's words, en and ja; null when none).
//!
//! No daemon: runs and events are written with `StateWriter`, the read is
//! `status_local::read` and the model `screen::model`, as `makiba screen model` prints it.

use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use serde_json::{Value, json};
use std::path::PathBuf;

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        Org { _tmp: tmp, db }
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.db).unwrap()
    }

    /// A one-off run of `task`, in work.
    fn one_off(&self, task: &str) {
        self.writer()
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                title: Some(task),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
    }

    /// `kind` of `task` with `payload`, at `minute` past 2026-11-24T08:00Z.
    fn event(&self, task: &str, kind: &str, minute: u32, payload: Value) {
        let at = format!("2026-11-24T08:{minute:02}:00.000Z");
        self.writer()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                occurred_at: Some(&at),
                run_task_id: Some(task),
                ..Default::default()
            })
            .unwrap();
    }

    fn model(&self, lang: &str) -> Value {
        let status = makiba::status_local::read(&self.db).unwrap();
        screen::model(&status, NOW_MS, &Words::new(lang))
    }
}

/// The `row` of the `one_off[]` entry of `task`.
fn one_off_row<'a>(m: &'a Value, task: &str) -> &'a Value {
    &m["one_off"]
        .as_array()
        .expect("one_off")
        .iter()
        .find(|r| r["task_id"] == json!(task))
        .unwrap_or_else(|| panic!("no one-off row of {task}: {}", m["one_off"]))["row"]
}

fn extended(task: &str) -> Value {
    json!({"task": task, "round": 4, "form": "carried-findings", "carried": []})
}

/// `ta` has two extensions and one unread design fix, `tb` an unrelated event, `tc` none, and
/// `td` (a closed run) one extension.
fn org() -> Org {
    let org = Org::new();
    for t in ["ta", "tb", "tc"] {
        org.one_off(t);
    }
    org.event("ta", "review_round_extended", 1, extended("ta"));
    org.event(
        "ta",
        "design_fix_unread",
        2,
        json!({"task": "ta", "fixes": []}),
    );
    org.event("ta", "review_round_extended", 3, extended("ta"));
    org.event(
        "tb",
        "worker_reported",
        4,
        json!({"state": "start", "text": "plan"}),
    );
    org.one_off("td");
    org.event("td", "review_round_extended", 5, extended("td"));
    org.writer()
        .conn()
        .execute(
            "UPDATE runs SET status = 'completed' WHERE task_id = 'td'",
            [],
        )
        .unwrap();
    org
}

#[test]
fn the_status_read_counts_each_listed_task_with_an_extension() {
    let org = org();
    let status = makiba::status_local::read(&org.db).unwrap();
    assert_eq!(
        status["review_extensions"],
        json!([{"task_id": "ta", "count": 3}]),
        "{status}"
    );
    let listed: Vec<&str> = makiba::spec::STATUS_FIELDS
        .iter()
        .map(|(p, _)| *p)
        .collect();
    for path in ["review_extensions[].task_id", "review_extensions[].count"] {
        assert!(listed.contains(&path), "{path} is not in STATUS_FIELDS");
    }
}

#[test]
fn the_task_row_carries_the_count_and_its_words() {
    let org = org();
    let mut words = Vec::new();
    for lang in ["en", "ja"] {
        let m = org.model(lang);
        let row = one_off_row(&m, "ta");
        assert_eq!(row["review_extensions"], json!(3), "{lang}: {row}");
        let w = row["review_extensions_words"]
            .as_str()
            .unwrap_or_else(|| panic!("{lang}: no words: {row}"));
        assert!(w.contains('3'), "{lang}: {w}");
        words.push(w.to_string());
        for task in ["tb", "tc"] {
            let row = one_off_row(&m, task);
            assert_eq!(row["review_extensions"], json!(0), "{lang}: {row}");
            assert_eq!(row["review_extensions_words"], Value::Null, "{lang}: {row}");
        }
    }
    assert_ne!(words[0], words[1], "the words follow the language");
}
