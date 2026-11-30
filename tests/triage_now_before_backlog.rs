//! Issue 1087: the triage ranks `Triage: now` before `Triage: backlog`, and leaves out a
//! `Test only:` Issue.
//!
//! A triage notice proposed as its first candidates Issues whose body says `Triage: backlog`, and
//! for most `Test only: it waits for the owner's decision ...`, above an Issue marked
//! `Triage: now`. The scan read neither line. It ordered by the goal clause first, so a backlog
//! Issue naming G1 came before a `now` Issue naming G2. Now an Issue's `Triage:` line comes first
//! in the order: `now`, then an Issue with no such line, then `backlog`. Within one of these
//! three, the order is as before. An Issue with a `Test only:` line is no candidate while the
//! line stands, and the scan lists it in `excluded_test_only`.
//!
//! These are pure calls of `scan_repos`, the function the triage pass ranks with: no `gh`, no
//! daemon.

use makiba::work_discovery::{self as wd, Bundle, ScanConfig};
use serde_json::{Value, json};
use std::path::Path;

const LEDGER: &str = "# Goals\n\n## G1 It runs its own development\n- unmet if: nothing is proposed\n\n\
                      ## G2 The flow of work does not wait for the person's turn\n- unmet if: it waits\n";

const TEST_ONLY: &str = "Test only: it waits for the owner's decision on how test-only changes \
                         are taken up. It is not dispatched as a test-only pull request.";

fn issue(n: i64, clause: &str, lines: &[&str]) -> Value {
    let body = format!(
        "What was seen.\n\n{}\n\n## Goal clause\n\n- {clause} the clause\n",
        lines.join("\n")
    );
    json!({
        "number": n,
        "title": format!("issue {n}"),
        "body": body,
        "labels": [],
        "updatedAt": "2026-11-30T00:00:00Z",
    })
}

/// #1: G1, backlog. #2: G2, now. #3: G1, backlog and test only. #4: G1, no triage line.
fn bundles() -> Vec<Bundle> {
    vec![Bundle {
        repo: Some("o/r".into()),
        issues: vec![
            issue(
                1,
                "G1",
                &["Triage: backlog", "Taken up when: a second user asks"],
            ),
            issue(2, "G2", &["Triage: now"]),
            issue(
                3,
                "G1",
                &[
                    "Triage: backlog",
                    "Taken up when: the owner decides",
                    TEST_ONLY,
                ],
            ),
            issue(4, "G1", &[]),
        ],
        ..Bundle::default()
    }]
}

fn config() -> ScanConfig {
    ScanConfig {
        top_n: -1,
        ..ScanConfig::default()
    }
}

fn order(scan: &Value) -> Vec<i64> {
    scan["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["issue"].as_i64().unwrap())
        .collect()
}

fn left_out_test_only(scan: &Value) {
    let excluded = scan["excluded_test_only"]
        .as_array()
        .unwrap_or_else(|| panic!("no excluded_test_only list in the scan: {scan:#}"));
    assert_eq!(excluded.len(), 1, "{excluded:#?}");
    assert_eq!(excluded[0]["issue"], json!(3));
    assert_eq!(excluded[0]["title"], json!("issue 3"));
    assert_eq!(excluded[0]["line"], json!(TEST_ONLY));
}

fn ranked_with_goals(goals: &Path) -> Value {
    let ledger = goals.join("o/r.md");
    std::fs::create_dir_all(ledger.parent().unwrap()).unwrap();
    std::fs::write(&ledger, LEDGER).unwrap();
    wd::scan_repos(&bundles(), &config(), None, None, None, Some(goals))
}

#[test]
fn now_comes_before_backlog_whatever_clause_each_names() {
    let goals = tempfile::tempdir().unwrap();
    let scan = ranked_with_goals(goals.path());
    assert_eq!(scan["rank_mode"], json!("goal"));
    assert_eq!(order(&scan), vec![2, 4, 1], "{scan:#}");
    assert_eq!(scan["candidates"][0]["rank"], json!(1));
    assert_eq!(scan["recommendation"]["issue"], json!(2));
}

#[test]
fn a_test_only_issue_is_left_out_of_the_goal_ranking() {
    let goals = tempfile::tempdir().unwrap();
    left_out_test_only(&ranked_with_goals(goals.path()));
}

#[test]
fn the_ranking_with_no_goals_folder_reads_the_lines_the_same_way() {
    let scan = wd::scan_repos(&bundles(), &config(), None, None, None, None);
    assert_eq!(scan["rank_mode"], json!("legacy"));
    assert_eq!(order(&scan), vec![2, 4, 1], "{scan:#}");
    left_out_test_only(&scan);
}
