//! Issue 1492: the count of each project in the left column ("N need you": `state_words` and
//! `line` of an entry of the model's `projects`) takes in the project's proposed ranges and merges
//! to approve, by the rule of the top number, in both languages. A pull request is counted once in
//! a project. A range's own line is unchanged.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;
const AT: &str = "2026-11-24T09:00:00.000Z";

fn range(id: i64, project: &str, status: &str) -> Value {
    json!({"id": id, "project": project, "status": status, "items": [], "places": {},
           "read_id": 70, "read_at": AT, "read_complete": true, "approves_under": "human",
           "approved_at": null, "candidates": [],
           "budget": {"tasks": 4, "fixes": 3}, "used": {"tasks": 0, "counted": 0}})
}

/// Task `<project>-t` is the one run of each project.
fn entry(id: i64, project: &str, kind: &str, status: &str, merge: Value) -> Value {
    json!({"id": id, "task_id": format!("{project}-t"), "kind": kind, "question": "Go on?",
           "status": status, "created_at": AT, "context": {}, "stop_line": null,
           "range_id": null, "merge": merge})
}

fn question(id: i64, project: &str, status: &str) -> Value {
    entry(id, project, "question", status, Value::Null)
}

/// A merge of pull request `pr` of `repo`, asked of the person in `project`'s task: to approve,
/// or by hand.
fn merge(id: i64, project: &str, repo: &str, pr: i64, hand: bool) -> Value {
    let status = if hand { "escalated" } else { "open" };
    let m = json!({"repo": repo, "pr": pr, "head": "a".repeat(40), "hand": hand});
    entry(id, project, "merge", status, m)
}

fn status(ranges: Vec<Value>, pending: Vec<Value>) -> Value {
    let run = |p: &str| {
        json!({"task_id": format!("{p}-t"), "kind": "code", "project": p, "status": "review",
               "stage": "verified", "title": "T", "since": AT, "issue": null, "range_id": null})
    };
    json!({
        "makibad": {"pid": 4242, "heartbeat_at": AT, "subscribed": true, "running": true},
        "organization": "makiba",
        "projects": [{"slug": "harbor", "repo": "o/harbor"}, {"slug": "loom", "repo": "o/loom"}],
        "runs": [run("harbor"), run("loom")],
        "terminals": [], "anomalies": [], "pull_requests": [],
        "ranges": ranges, "pending": pending, "next_work": null,
    })
}

/// In both languages: the counts of harbor and loom, and the top number.
fn check(s: &Value, harbor: usize, loom: usize, top: usize) {
    for lang in ["en", "ja"] {
        let w = Words::new(lang);
        let m = screen::model(s, NOW_MS, &w);
        assert_eq!(m["top"]["needs_you"], json!(top), "{lang}: {}", m["top"]);
        for (i, (slug, count)) in [("harbor", harbor), ("loom", loom)].into_iter().enumerate() {
            let p = &m["projects"][i];
            assert_eq!(p["slug"], slug);
            if count == 0 {
                assert_eq!(p["state_words"], Value::Null, "{lang}: {p}");
                assert_ne!(p["line"]["state"], "needs_you", "{lang}: {p}");
                continue;
            }
            let words = w.fill("tab.mark_needs_you", &[("n", count.to_string())]);
            assert_eq!(p["state_words"], json!(words), "{lang}: {p}");
            let l = &p["line"];
            assert_eq!(
                json!([l["name"], l["count"], l["state"], l["state_words"]]),
                json!([slug, count, "needs_you", words]),
                "{lang}: {p}"
            );
        }
    }
}

#[test]
fn a_merge_to_approve_is_in_its_projects_count() {
    check(
        &status(vec![], vec![merge(1, "loom", "o/loom", 7, false)]),
        0,
        1,
        1,
    );
}

/// Alone, and beside the active range it would replace, which the entry shows instead.
#[test]
fn a_proposed_range_is_in_its_projects_count() {
    check(&status(vec![range(2, "loom", "proposed")], vec![]), 0, 1, 1);
    let both = vec![range(1, "loom", "active"), range(2, "loom", "proposed")];
    check(&status(both, vec![]), 0, 1, 1);
}

/// Every kind of wait together, each in its own project; a question left with the secretary and
/// ranges of another status do not count.
#[test]
fn the_projects_add_up_to_the_top_number() {
    let s = status(
        vec![
            range(1, "harbor", "active"),
            range(2, "harbor", "proposed"),
            range(3, "loom", "paused"),
            range(4, "loom", "ended"),
        ],
        vec![
            question(1, "harbor", "escalated"),
            question(2, "harbor", "open"),
            merge(3, "harbor", "o/harbor", 7, false),
            merge(4, "loom", "o/loom", 7, false),
            merge(5, "loom", "o/loom", 8, true),
        ],
    );
    check(&s, 3, 2, 5);
}

/// A pull request to approve and to merge by hand is one, whatever the case of its repository.
#[test]
fn a_pull_request_asked_for_both_ways_is_one_in_its_project() {
    let s = status(
        vec![],
        vec![
            merge(1, "loom", "O/Loom", 7, false),
            merge(2, "loom", "o/loom", 7, true),
        ],
    );
    check(&s, 0, 1, 1);
}

/// Two projects' tasks on one pull request: one in each project, as the top number's places name
/// both, and one in the top number.
#[test]
fn a_pull_request_of_two_projects_is_one_in_each() {
    let s = status(
        vec![],
        vec![
            merge(1, "harbor", "o/loom", 7, false),
            merge(2, "loom", "o/loom", 7, true),
        ],
    );
    check(&s, 1, 1, 1);
}

/// A failure still leads the line; the words beside it hold both counts.
#[test]
fn a_failure_still_leads_the_line() {
    let mut s = status(
        vec![range(2, "loom", "proposed")],
        vec![merge(1, "loom", "o/loom", 7, false)],
    );
    s["anomalies"] = json!([{"task_id": "loom-t", "rule": "no_status", "since": AT,
                             "notice": null}]);
    for lang in ["en", "ja"] {
        let w = Words::new(lang);
        let m = screen::model(&s, NOW_MS, &w);
        let p = &m["projects"][1];
        let failed = w.fill("tab.mark_failed", &[("n", "1".into())]);
        let needs = w.fill("tab.mark_needs_you", &[("n", "2".into())]);
        assert_eq!(
            p["state_words"],
            json!(format!("{needs} \u{b7} {failed}")),
            "{lang}"
        );
        let l = &p["line"];
        assert_eq!(
            json!([l["name"], l["count"], l["state"], l["state_words"]]),
            json!(["loom", 1, "failed", failed]),
            "{lang}"
        );
    }
}

/// A proposed range's own line still says that it needs the person's approval.
#[test]
fn a_ranges_own_line_is_unchanged() {
    let s = status(vec![range(2, "loom", "proposed")], vec![]);
    for lang in ["en", "ja"] {
        let w = Words::new(lang);
        let line = &screen::model(&s, NOW_MS, &w)["ranges"][0]["line"];
        assert_eq!(line["count"], 0, "{lang}: {line}");
        assert_eq!(line["state"], "proposed", "{lang}: {line}");
        assert_eq!(
            line["state_words"],
            json!(w.get("range.proposed")),
            "{lang}: {line}"
        );
    }
}
