//! Declared test of Issue 2397: an Issue with a line `Needs the person: <what>` waits for an input
//! only the person can give. The triage scan leaves it out of the candidates and lists it in
//! `excluded_needs_person` with what it waits for, and the screen model counts the Issues the
//! newest scan recorded as left out for it (project, Issue, what is needed), until the line is
//! removed.
//!
//! The scan is a pure call of `scan_repos`; the screen model is built from a status, as
//! `tests/screen_ready_why_1540.rs` does.

use makiba::screen::{self, Words};
use makiba::work_discovery::{self as wd, Bundle, ScanConfig};
use serde_json::{Value, json};

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

const WHAT: &str = "a capture made on the host where makiba runs, with a comma, and more";

fn issue(n: i64, lines: &[&str]) -> Value {
    json!({
        "number": n,
        "title": format!("issue {n}"),
        "body": format!("What was seen.\n\n{}\n", lines.join("\n")),
        "labels": [],
        "updatedAt": "2026-11-30T00:00:00Z",
    })
}

fn scan(issues: Vec<Value>) -> Value {
    let bundles = vec![Bundle {
        repo: Some("o/r".into()),
        issues,
        ..Bundle::default()
    }];
    let config = ScanConfig {
        top_n: -1,
        ..ScanConfig::default()
    };
    wd::scan_repos(&bundles, &config, None, None, None, None)
}

fn numbers(list: &Value) -> Vec<i64> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|c| c["issue"].as_i64().unwrap())
        .collect()
}

#[test]
fn the_scan_leaves_out_an_issue_that_needs_the_person_with_what_it_waits_for() {
    let line = format!("Needs the person: {WHAT}");
    let s = scan(vec![issue(1, &[&line]), issue(2, &[])]);
    assert_eq!(numbers(&s["candidates"]), vec![2], "{s:#}");
    let left = s["excluded_needs_person"]
        .as_array()
        .unwrap_or_else(|| panic!("no excluded_needs_person list in the scan: {s:#}"));
    assert_eq!(left.len(), 1, "{left:#?}");
    assert_eq!(left[0]["issue"], json!(1));
    assert_eq!(left[0]["title"], json!("issue 1"));
    assert_eq!(left[0]["line"], json!(WHAT));

    // The line removed once the input is handed over: it is taken in its order.
    let s = scan(vec![issue(1, &[]), issue(2, &[])]);
    assert_eq!(numbers(&s["candidates"]), vec![1, 2], "{s:#}");
    assert!(s["excluded_needs_person"].as_array().unwrap().is_empty());
}

fn model_of(left_out: Value) -> Value {
    let status = json!({
        "makibad": {"pid": 4242, "heartbeat_at": "2026-11-24T09:59:57.000Z",
                    "subscribed": true, "running": true},
        "merge_approval_mode": "human", "merge_approval_mode_here": "human",
        "organization": "makiba", "projects": [], "runs": [], "terminals": [], "anomalies": [],
        "pending": [], "pr_watches": [], "pull_requests": [], "ranges": [], "belt": [],
        "next_work": {"scan_id": 1, "scanned_at": "2026-11-24T09:40:00.000Z",
                      "trigger": "run_closed", "status": "no_candidates", "error": null,
                      "candidate_count": 0, "input_truncated": "", "candidates": [],
                      "candidates_not_recorded": 0, "left_out": left_out,
                      "left_out_not_recorded": 0}
    });
    screen::model(&status, NOW_MS, &Words::new("en"))["ready"].clone()
}

#[test]
fn the_screen_model_counts_the_issues_that_need_the_person_while_the_line_stands() {
    let ready = model_of(json!([
        {"project": "kureha", "repo": "o/kureha", "issue": 22, "title": "Capture",
         "kind": "needs_person", "reason": format!("waits for the person: {WHAT}"),
         "what": WHAT},
        {"project": "kureha", "repo": "o/kureha", "issue": 30, "title": "Held",
         "kind": "blocked", "reason": "held by #29"},
    ]));
    assert_eq!(ready["needs_person_count"], json!(1), "{ready:#}");
    let rows = ready["needs_person"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_eq!(rows[0]["project"], json!("kureha"));
    assert_eq!(rows[0]["issue"], json!(22));
    assert_eq!(rows[0]["ref"], json!("kureha#22"));
    assert_eq!(rows[0]["what"], json!(WHAT));
    // It is not also a row of the Issues not ready yet.
    assert_eq!(numbers(&ready["not_ready"]), vec![30], "{ready:#}");

    // The line removed: the next scan records nothing for it, and the count is gone.
    let ready = model_of(json!([]));
    assert_eq!(ready["needs_person_count"], json!(0), "{ready:#}");
    assert!(ready["needs_person"].as_array().unwrap().is_empty());
}
