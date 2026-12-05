//! Issue 1406: `makiba screen model` gives each task entry (`ranges[].items[]` entries with a
//! task, and `one_off[]`) a `row.bar`: one state key per change of state, oldest first, from the
//! events `makiba screen history` reads, its last cell the row's own state; at most 16 cells, the
//! newest kept, with `row.bar_more_words` (the model's words, en and ja) for the cells left out,
//! null otherwise; and a null bar, never `[]`, when nothing is recorded.
//!
//! The model is `screen::model` of the status read (`status_local::read`), as `makiba screen
//! model` prints it. No daemon: the range is proposed through the door in this process, and the
//! runs, events and the pending entry are written with `StateWriter`.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    range: i64,
}

impl Org {
    /// Project `p` (repository `o/p`) with a proposed range for Issues 1 and 2.
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let range = door
            .handle(
                Some(&secretary),
                "range",
                json!({"action": "propose", "project": "p", "issues": [1, 2],
                       "at_once": 2, "budget_tasks": 2, "brief_head": "h"}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("range propose refused: {e:?}"))["id"]
            .as_i64()
            .unwrap();
        Org {
            _tmp: tmp,
            db,
            range,
        }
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
        let at = format!(
            "2026-11-24T{:02}:{:02}:00.000Z",
            8 + minute / 60,
            minute % 60
        );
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

fn started(task: &str) -> Value {
    json!({"task_id": task, "brief": "b"})
}

fn opened(task: &str) -> Value {
    json!({"task_id": task, "repo": "o/p", "pr": 7})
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

fn keys(v: &[&str]) -> Value {
    json!(v)
}

#[test]
fn three_changes_show_three_cells_in_the_order_they_happened() {
    let org = Org::new();
    org.one_off("ta");
    // makibad writes a delegate_sent beside its belt_dispatched: one start, one cell.
    org.event("ta", "delegate_sent", 1, started("ta"));
    org.event(
        "ta",
        "belt_dispatched",
        2,
        json!({"task_id": "ta", "issue": 9}),
    );
    // Written before the pull request's record, but it happened after it: the time decides.
    org.event(
        "ta",
        "belt_stopped",
        30,
        json!({"task_id": "ta", "range_id": 1, "line": "decision", "reason": "go on?"}),
    );
    org.event("ta", "pr_opened", 20, opened("ta"));
    // An event that changes no state.
    org.event(
        "ta",
        "worker_reported",
        25,
        json!({"state": "start", "text": "plan"}),
    );
    // The stop waits for the person: the row's own state is needs_you.
    org.writer()
        .conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, context_json, status)
             VALUES ((SELECT id FROM runs WHERE task_id = 'ta'), 'question', 'Go on?', '{}',
                     'escalated')",
            [],
        )
        .unwrap();
    for lang in ["en", "ja"] {
        let m = org.model(lang);
        let row = one_off_row(&m, "ta");
        assert_eq!(row["state"], json!("needs_you"), "{lang}: {row}");
        assert_eq!(
            row["bar"],
            keys(&["in_progress", "in_review", "needs_you"]),
            "{lang}: {row}"
        );
        assert_eq!(row["bar_more_words"], Value::Null, "{lang}: {row}");
    }
}

#[test]
fn twenty_changes_keep_the_newest_sixteen_and_name_the_rest() {
    let org = Org::new();
    org.one_off("tb");
    let mut expected = Vec::new();
    // 20 changes, the last a start again: the row's own state (in progress) ends the bar.
    for i in 0..20u32 {
        if i % 2 == 0 {
            org.event("tb", "pr_opened", i + 1, opened("tb"));
            expected.push("in_review");
        } else {
            org.event("tb", "delegate_sent", i + 1, started("tb"));
            expected.push("in_progress");
        }
    }
    let mut words = Vec::new();
    for lang in ["en", "ja"] {
        let m = org.model(lang);
        let row = one_off_row(&m, "tb");
        assert_eq!(row["state"], json!("in_progress"), "{lang}: {row}");
        assert_eq!(row["bar"], keys(&expected[4..]), "{lang}: {row}");
        let more = row["bar_more_words"]
            .as_str()
            .unwrap_or_else(|| panic!("{lang}: no bar_more_words: {row}"));
        assert!(more.contains('4'), "{lang}: {more}");
        words.push(more.to_string());
    }
    assert_ne!(words[0], words[1], "the words follow the language");
}

#[test]
fn the_rows_own_state_is_appended_before_the_cap() {
    let org = Org::new();
    org.one_off("td");
    // 16 changes ending in review, while the row shows in progress: 17 cells, one left out.
    let mut expected = Vec::new();
    for i in 0..16u32 {
        if i % 2 == 0 {
            org.event("td", "delegate_sent", i + 1, started("td"));
            expected.push("in_progress");
        } else {
            org.event("td", "pr_opened", i + 1, opened("td"));
            expected.push("in_review");
        }
    }
    expected.push("in_progress");
    let m = org.model("en");
    let row = one_off_row(&m, "td");
    assert_eq!(row["state"], json!("in_progress"), "{row}");
    assert_eq!(row["bar"], keys(&expected[1..]), "{row}");
    assert!(row["bar_more_words"].is_string(), "{row}");
}

#[test]
fn a_task_with_nothing_recorded_has_a_null_bar() {
    let org = Org::new();
    org.one_off("tc");
    org.event(
        "tc",
        "worker_reported",
        1,
        json!({"state": "start", "text": "plan"}),
    );
    let m = org.model("en");
    let row = one_off_row(&m, "tc");
    assert_eq!(row["bar"], Value::Null, "{row}");
    assert_eq!(row["bar_more_words"], Value::Null, "{row}");
}

#[test]
fn a_closed_range_task_gets_its_history_through_the_status_read() {
    let org = Org::new();
    let w = org.writer();
    w.upsert_run(&RunUpsert {
        task_id: "tr",
        project_slug: "p",
        title: Some("tr"),
        status: Some("completed"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute(
            "UPDATE runs SET range_id = ?1, dispatched_at = '2026-11-24T08:00:00.000Z'
             WHERE task_id = 'tr'",
            rusqlite::params![org.range],
        )
        .unwrap();
    drop(w);
    org.event(
        "tr",
        "belt_dispatched",
        1,
        json!({"range_id": org.range, "issue": 1, "task_id": "tr", "design_only": false}),
    );
    org.event("tr", "pr_opened", 2, opened("tr"));
    org.event(
        "tr",
        "ci_completed",
        3,
        json!({"repo": "o/p", "pr": 7, "status": "failed"}),
    );
    org.event(
        "tr",
        "ci_completed",
        4,
        json!({"repo": "o/p", "pr": 7, "status": "passed"}),
    );
    org.event("tr", "pr_merged", 5, json!({"repo": "o/p", "pr": 7}));
    let status = makiba::status_local::read(&org.db).unwrap();
    assert!(
        status["runs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["task_id"] != json!("tr")),
        "a closed run is not in runs[]: {}",
        status["runs"]
    );
    let m = org.model("en");
    let items = m["ranges"][0]["items"].as_array().expect("items");
    let item = items
        .iter()
        .find(|i| i["task_id"] == json!("tr"))
        .unwrap_or_else(|| panic!("no item of tr: {}", m["ranges"]));
    let row = &item["row"];
    let bar = row["bar"].as_array().unwrap_or_else(|| panic!("{row}"));
    assert_eq!(
        &bar[..4],
        keys(&["in_progress", "in_review", "failed", "merged"])
            .as_array()
            .unwrap()
            .as_slice(),
        "{row}"
    );
    assert_eq!(bar.last(), Some(&row["state"]), "{row}");
    assert_eq!(row["bar_more_words"], Value::Null, "{row}");
    // The other item has no task: no bar.
    for i in items.iter().filter(|i| i["task_id"].is_null()) {
        assert_eq!(i["row"]["bar"], Value::Null, "{i}");
    }
}
