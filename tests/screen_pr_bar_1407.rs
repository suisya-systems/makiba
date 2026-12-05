//! Issue 1407: `makiba screen model` gives each `pull_requests[]` entry a `row.bar`, the history
//! of its checks and state: one state key per change, oldest first (checks running ->
//! `in_progress`, passed -> `checks_passed`, failed -> `checks_failed`, merged -> `merged`, closed
//! unmerged -> `ended`), its last cell equal to `row.state`; at most 16 cells, the newest kept,
//! with `row.bar_more_words` (the model's words) when cells are left out, null otherwise; and
//! `row.bar` null when nothing is recorded.
//!
//! No `makibad` runs here: the ledger is written with `StateWriter` and the real binary prints
//! the model, as tests/screen_verb.rs does.

use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::Words;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const REPO: &str = "acme/widget";

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Org {
    fn new() -> (Org, StateWriter) {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for d in ["state", "config"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let w = StateWriter::open(&root.join("state/state.db")).unwrap();
        w.ensure_project("acme", None, Some("https://github.com/acme/widget"))
            .unwrap();
        (Org { _tmp: tmp, root }, w)
    }

    /// The model `makiba screen model --lang <lang>` prints.
    fn model(&self, lang: &str) -> Value {
        let out = Command::new(MAKIBA)
            .args(["screen", "model", "--lang", lang])
            .env("MAKIBA_STATE_DIR", self.root.join("state"))
            .env("MAKIBA_PERSON_KEY", self.root.join("config/person.key"))
            .env("MAKIBA_GATE_KEY", self.root.join("config/gate.key"))
            .env("MAKIBA_APPROVAL_KEY", self.root.join("config/approval.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .env("LANG", "C")
            .env_remove("LC_ALL")
            .env_remove("LC_MESSAGES")
            .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "makiba screen model failed: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        v["model"].clone()
    }
}

/// A run of its own for the pull request `pr`, registered with `pr_opened` at a head.
fn opened(w: &StateWriter, pr: i64) -> String {
    let task = format!("t-{pr}");
    w.upsert_run(&RunUpsert {
        task_id: &task,
        project_slug: "acme",
        title: Some("Pull request history"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    event(
        w,
        &task,
        "pr_opened",
        json!({"repo": REPO, "pr": pr, "head_oid": head(pr)}),
        None,
    );
    task
}

fn head(pr: i64) -> String {
    format!("{pr:040}")
}

fn event(w: &StateWriter, task: &str, kind: &str, payload: Value, at: Option<&str>) {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        occurred_at: at,
        run_task_id: Some(task),
        ..Default::default()
    })
    .unwrap();
}

fn watch(w: &StateWriter, task: &str, pr: i64, at: Option<&str>) {
    event(
        w,
        task,
        "ci_watch_started",
        json!({"repo": REPO, "pr": pr, "head_oid": head(pr)}),
        at,
    );
}

fn ci(w: &StateWriter, task: &str, pr: i64, status: &str, at: Option<&str>) {
    event(
        w,
        task,
        "ci_completed",
        json!({"repo": REPO, "pr": pr, "head_oid": head(pr), "status": status,
               "fail_count": 0, "pending_count": 0, "total_checks": 1}),
        at,
    );
}

/// The row of the pull request `pr` in `model`.
fn row(model: &Value, pr: i64) -> Value {
    model["pull_requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["pr"] == json!(pr))
        .unwrap_or_else(|| panic!("no pull request {pr}: {}", model["pull_requests"]))["row"]
        .clone()
}

/// The last cell of a bar equals the row's state.
fn ends_in_state(r: &Value) {
    let cells = r["bar"].as_array().unwrap_or_else(|| panic!("no bar: {r}"));
    assert_eq!(cells.last(), Some(&r["state"]), "{r}");
}

#[test]
fn checks_that_failed_and_then_passed_show_both_cells_in_that_order() {
    let (org, w) = Org::new();
    let t = opened(&w, 7);
    watch(&w, &t, 7, None);
    ci(&w, &t, 7, "failed", None);
    watch(&w, &t, 7, None);
    ci(&w, &t, 7, "passed", None);
    drop(w);
    let r = row(&org.model("en"), 7);
    assert_eq!(
        r["bar"],
        json!([
            "in_progress",
            "checks_failed",
            "in_progress",
            "checks_passed"
        ]),
        "{r}"
    );
    assert_eq!(r["state"], "checks_passed");
    ends_in_state(&r);
    assert_eq!(r["bar_more_words"], Value::Null, "{r}");
}

#[test]
fn twenty_changes_show_the_newest_sixteen_and_words_for_the_rest() {
    let (org, w) = Org::new();
    let t = opened(&w, 8);
    let mut all = Vec::new();
    for i in 0..20 {
        let status = if i % 2 == 0 { "failed" } else { "passed" };
        ci(&w, &t, 8, status, None);
        all.push(json!(format!("checks_{status}")));
    }
    drop(w);
    for lang in ["en", "ja"] {
        let r = row(&org.model(lang), 8);
        let cells = r["bar"].as_array().unwrap_or_else(|| panic!("no bar: {r}"));
        assert_eq!(cells.len(), 16, "{lang}: {r}");
        assert_eq!(
            cells[..],
            all[4..],
            "{lang}: the newest sixteen, oldest first"
        );
        ends_in_state(&r);
        assert_eq!(
            r["bar_more_words"],
            json!(Words::new(lang).fill("list.more", &[("n", "4".to_string())])),
            "{lang}: {r}"
        );
    }
    assert_ne!(
        Words::new("ja").get("list.more"),
        Words::new("en").get("list.more")
    );
}

#[test]
fn the_cells_follow_the_time_recorded_then_the_order_written() {
    let (org, w) = Org::new();
    let t = opened(&w, 9);
    // Written first, recorded last: the close.
    event(
        &w,
        &t,
        "pr_closed",
        json!({"repo": REPO, "pr": 9, "title": "x", "task_id": t}),
        Some("2026-12-01T12:00:00.000Z"),
    );
    // The same time recorded for both: the order written.
    watch(&w, &t, 9, Some("2026-12-01T10:00:00.000Z"));
    ci(&w, &t, 9, "failed", Some("2026-12-01T10:00:00.000Z"));
    drop(w);
    let r = row(&org.model("en"), 9);
    assert_eq!(r["state"], "ended", "{r}");
    assert_eq!(
        r["bar"],
        json!(["in_progress", "checks_failed", "ended"]),
        "{r}"
    );
}

#[test]
fn a_repeated_state_is_one_cell_and_a_reopen_shows() {
    let (org, w) = Org::new();
    let t = opened(&w, 10);
    ci(&w, &t, 10, "passed", None);
    ci(&w, &t, 10, "passed", None);
    event(
        &w,
        &t,
        "pr_closed",
        json!({"repo": REPO, "pr": 10, "title": "x", "task_id": t}),
        None,
    );
    event(
        &w,
        &t,
        "pr_reopened",
        json!({"repo": REPO, "pr": 10, "task_id": t}),
        None,
    );
    drop(w);
    let r = row(&org.model("en"), 10);
    assert_eq!(
        r["bar"],
        json!(["checks_passed", "ended", "in_review"]),
        "{r}"
    );
    ends_in_state(&r);
}

#[test]
fn the_state_now_closes_the_bar_and_nothing_recorded_is_null() {
    let (org, w) = Org::new();
    // Checks began and no result was recorded: the row's state is the last cell.
    let t = opened(&w, 11);
    watch(&w, &t, 11, None);
    // A merge after checks passed.
    let t2 = opened(&w, 12);
    watch(&w, &t2, 12, None);
    ci(&w, &t2, 12, "passed", None);
    event(
        &w,
        &t2,
        "pr_merged",
        json!({"repo": REPO, "pr": 12, "head_oid": head(12), "merged_via": "gate",
               "task_id": t2}),
        None,
    );
    // Only registered: nothing of its checks or state is recorded.
    opened(&w, 13);
    drop(w);
    let m = org.model("en");
    let r = row(&m, 11);
    assert_eq!(r["bar"], json!(["in_progress", r["state"]]), "{r}");
    assert_ne!(r["state"], "in_progress", "{r}");
    let r = row(&m, 12);
    assert_eq!(
        r["bar"],
        json!(["in_progress", "checks_passed", "merged"]),
        "{r}"
    );
    ends_in_state(&r);
    let r = row(&m, 13);
    assert_eq!(r["bar"], Value::Null, "{r}");
    assert_eq!(r["bar_more_words"], Value::Null, "{r}");
}
