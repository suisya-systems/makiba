//! Issue 2397, after the diff review: an Issue that needs the person is listed for it also when
//! another reason (an open dependency, a `Test only:` line, a blocked label) would leave it out,
//! and one Issue of a repository shared by two projects is one in the screen model's count.

use makiba::screen::{self, Words};
use makiba::work_discovery::{self as wd, Bundle, ScanConfig};
use serde_json::{Value, json};

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

fn issue(n: i64, lines: &[&str], labels: &[&str]) -> Value {
    let labels: Vec<Value> = labels.iter().map(|l| json!({"name": l})).collect();
    json!({
        "number": n,
        "title": format!("issue {n}"),
        "body": format!("What was seen.\n\n{}\n", lines.join("\n")),
        "labels": labels,
        "updatedAt": "2026-11-30T00:00:00Z",
    })
}

#[test]
fn another_reason_does_not_hide_that_the_issue_needs_the_person() {
    let need = "Needs the person: a capture";
    let bundles = vec![Bundle {
        repo: Some("o/r".into()),
        issues: vec![
            issue(1, &[], &[]),
            issue(2, &[need, "Depends on #1"], &[]),
            issue(3, &[need, "Test only: waits"], &[]),
            issue(4, &[need], &["blocked"]),
        ],
        ..Bundle::default()
    }];
    let config = ScanConfig {
        top_n: -1,
        ..ScanConfig::default()
    };
    let s = wd::scan_repos(&bundles, &config, None, None, None, None);
    let mut listed: Vec<i64> = s["excluded_needs_person"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["issue"].as_i64().unwrap())
        .collect();
    listed.sort();
    assert_eq!(listed, vec![2, 3, 4], "{s:#}");
}

#[test]
fn an_issue_of_a_shared_repository_is_counted_once() {
    let entry = |project: &str| {
        json!({"project": project, "repo": "o/shared", "issue": 7, "title": "Capture",
               "kind": "needs_person", "reason": "waits for the person: a capture",
               "what": "a capture"})
    };
    let status = json!({
        "makibad": {"pid": 4242, "heartbeat_at": "2026-11-24T09:59:57.000Z",
                    "subscribed": true, "running": true},
        "merge_approval_mode": "human", "merge_approval_mode_here": "human",
        "organization": "makiba", "projects": [], "runs": [], "terminals": [], "anomalies": [],
        "pending": [], "pr_watches": [], "pull_requests": [], "ranges": [], "belt": [],
        "next_work": {"scan_id": 1, "scanned_at": "2026-11-24T09:40:00.000Z",
                      "trigger": "run_closed", "status": "no_candidates", "error": null,
                      "candidate_count": 0, "input_truncated": "", "candidates": [],
                      "candidates_not_recorded": 0,
                      "left_out": [entry("beta"), entry("alpha")], "left_out_not_recorded": 0}
    });
    let ready = screen::model(&status, NOW_MS, &Words::new("en"))["ready"].clone();
    assert_eq!(ready["needs_person_count"], json!(1), "{ready:#}");
    let row = &ready["needs_person"][0];
    assert_eq!(row["projects"], json!(["alpha", "beta"]));
    assert_eq!(row["ref"], json!("alpha#7"));
    assert_eq!(row["what"], json!("a capture"));
}
