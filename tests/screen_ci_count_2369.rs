//! Issue 2369: the pull requests view's red "checks failed" mark counts only the open pull requests
//! whose failed CI asks something of the person, and names them. A failure at the branch's test
//! commit (the expected step), one the person is already asked about as a merge to approve (it is
//! counted under "needs you"), and one under a hold need nothing and do not show as a red mark.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

/// 2026-12-18T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_797_588_000_000;

fn pr(nr: i64, head: char, at_test_commit: bool, hold: Value) -> Value {
    json!({"repo": "example-org/loom", "pr": nr, "task_id": format!("t{nr}"),
           "title": format!("PR {nr}"), "head_oid": head.to_string().repeat(40),
           "ci": "failed", "state": "open", "merged_via": null, "merged_by": null,
           "merge_state": null, "merge_order": [], "at_test_commit": at_test_commit,
           "hold": hold})
}

/// A merge the person is asked to approve for pull request `nr` (a yes lands it).
fn merge_entry(nr: i64) -> Value {
    json!({"id": 40 + nr, "kind": "merge", "status": "open", "task_id": format!("t{nr}"),
           "created_at": "2026-12-18T09:00:00.000Z",
           "merge": {"repo": "example-org/loom", "pr": nr, "title": format!("PR {nr}"),
                     "verdict": "ok", "test_commit": null, "ci_head": "failed",
                     "ci_test_commit": null, "review": {"state": "passed"}, "warnings": []}})
}

fn model(prs: Vec<Value>, pending: Vec<Value>, lang: &str) -> Value {
    let status = json!({
        "makibad": {"running": true, "heartbeat_at": "2026-12-18T09:59:57.000Z"},
        "projects": [{"slug": "loom", "repo": "example-org/loom"}],
        "runs": [], "terminals": [], "anomalies": [], "pending": pending,
        "pull_requests": prs, "next_work": null, "ranges": []});
    screen::model(&status, NOW_MS, &Words::new(lang))
}

/// The three states of the report: a failure at the test commit, one the person is asked to
/// approve, and one that nothing else covers.
fn three() -> (Vec<Value>, Vec<Value>) {
    (
        vec![
            pr(1, 'a', true, Value::Null),
            pr(2, 'b', false, Value::Null),
            pr(3, 'c', false, Value::Null),
        ],
        vec![merge_entry(2)],
    )
}

#[test]
fn the_mark_counts_only_the_failure_that_needs_the_person_and_names_it() {
    for lang in ["en", "ja"] {
        let (prs, pending) = three();
        let m = model(prs, pending, lang);
        let v = &m["views"]["pull_requests"];
        assert_eq!(v["count"], 3, "{lang}: all three still listed: {v}");
        assert_eq!(v["mark"], "failed", "{lang}: {v}");
        assert_eq!(
            v["mark_words"],
            Words::new(lang).fill("tab.mark_checks_failed", &[("n", "1".into())]),
            "{lang}: one counted: {v}"
        );
        assert_eq!(
            v["mark_names"],
            json!(["example-org/loom#3"]),
            "{lang}: it names the one it counts: {v}"
        );
    }
}

#[test]
fn without_the_one_that_needs_the_person_there_is_no_red_mark() {
    for lang in ["en", "ja"] {
        let (mut prs, pending) = three();
        prs.pop();
        let m = model(prs, pending, lang);
        let v = &m["views"]["pull_requests"];
        assert_eq!(v["count"], 2, "{lang}: {v}");
        assert_eq!(v["mark"], Value::Null, "{lang}: {v}");
        assert_eq!(v["mark_words"], Value::Null, "{lang}: {v}");
        assert_eq!(v["mark_names"], json!([]), "{lang}: {v}");
    }
}

#[test]
fn a_held_pull_request_is_not_counted() {
    let hold =
        json!({"event_id": 9, "by": "secretary", "reason": "wait", "ends": {"kind": "lift"}});
    let m = model(vec![pr(5, 'e', false, hold)], vec![], "en");
    let v = &m["views"]["pull_requests"];
    assert_eq!(v["mark"], Value::Null, "{v}");
    assert_eq!(v["mark_names"], json!([]), "{v}");
}
