//! Issue 2692: a run whose pull request the person merged by hand at a red head is reported done
//! and closed as completed, and the record still says which checks were red at the landed head.
//! Before the landing its done report is refused (Issue 1908).
//!
//! In process: the PR watch and the required-checks read write what they read from a `gh`
//! stand-in, and the door judges the report and the close.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::prwatch::{self, PrWatch};
use makiba::daemon::required_checks::RequiredChecks;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};

const HEAD: &str = "1111111111111111111111111111111111111111";
const PR: i64 = 7;

/// `gh`: each answer is a file of the folder; no file, a failed call.
const STAND_IN: &str = r#"#!/bin/sh
dir="$FAKE_GH_DIR"
case "$*" in
  *isRequired*) cat "$dir/required" 2>/dev/null || exit 1 ;;
  *protection/required_status_checks*) cat "$dir/protection" 2>/dev/null || exit 1 ;;
  *rules/branches/*) cat "$dir/rules" ;;
  *check-runs*) cat "$dir/checks" ;;
  *actions/runs*|*/status*) ;;
  "pr view"*) cat "$dir/state" ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
"#;

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let cap = Instant::now() + Duration::from_secs(60);
    while !done() {
        assert!(Instant::now() < cap, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn state(state: &str) -> Value {
    json!({"state": state, "mergedAt": "2026-12-22T00:00:00Z", "mergedBy": {"login": "p"},
           "headRefOid": HEAD, "mergeCommit": {"oid": "2".repeat(40)}, "title": "T",
           "mergeable": "MERGEABLE", "mergeStateStatus": "CLEAN", "isDraft": false,
           "baseRefName": "main"})
}

#[test]
fn a_run_merged_by_hand_at_a_red_head_is_reported_done_and_closed() {
    let home = tempfile::tempdir().unwrap();
    let gh = home.path();
    let script = gh.join("gh");
    common::exe::write(&script, STAND_IN);
    for d in ["repos", "workers", "knowledge"] {
        std::fs::create_dir_all(gh.join(d)).unwrap();
    }
    // SAFETY: the one test of this file; set before anything reads the environment.
    unsafe {
        std::env::set_var("MAKIBA_GH", &script);
        std::env::set_var("FAKE_GH_DIR", gh);
        std::env::set_var("MAKIBA_REPOS_DIR", gh.join("repos"));
        std::env::set_var("MAKIBA_WORKERS_DIR", gh.join("workers"));
        std::env::set_var("MAKIBA_KNOWLEDGE_DIR", gh.join("knowledge"));
        std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "20");
        std::env::set_var("MAKIBA_PRWATCH_BUDGET_MS", "600");
        std::env::set_var("MAKIBA_REQUIRED_CHECKS_INTERVAL_MS", "0");
    }
    let answer = |file: &str, text: String| {
        // Put in place whole: a poller may be reading it.
        let new = gh.join(format!("{file}.new"));
        std::fs::write(&new, format!("{text}\n")).unwrap();
        std::fs::rename(&new, gh.join(file)).unwrap();
    };

    let db = gh.join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, 's1', 'code', 'fake', '', '/nonexistent/t1', 'verified')",
            [run],
        )
        .unwrap();
    let worker = issue_key(&w, Role::Worker, "w-t1", Some(run), None).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    let report = || -> Response {
        let args = json!({"task": "t1", "state": "done",
                          "text": format!("Done: the change is committed at {HEAD}"),
                          "lessons": "Lessons: none matched"});
        door.handle(Some(&worker), "report", args, None, true)
    };
    let close = || -> Response {
        door.handle(
            Some(&secretary),
            "close",
            json!({"task_id": "t1"}),
            None,
            false,
        )
    };
    let text = |sql: &str| -> String { w.conn().query_row(sql, [], |r| r.get(0)).unwrap() };
    let status = || text("SELECT status FROM runs WHERE task_id = 't1'");
    let count = |sql: &str| -> i64 { w.conn().query_row(sql, [], |r| r.get(0)).unwrap() };

    let check = |name: &str, conclusion: &str| {
        json!({"name": name, "status": "completed", "conclusion": conclusion, "id": 2,
               "node": format!("CR_{name}"), "app": "other-ci",
               "url": format!("https://ci.example.com/{name}"), "suite": 1})
        .to_string()
    };
    answer(
        "checks",
        format!(
            "{}\n{}",
            check("lint", "success"),
            check("macos", "failure")
        ),
    );
    answer("state", state("OPEN").to_string());
    answer("rules", json!([{"type": "merge_queue"}]).to_string());
    answer(
        "protection",
        json!({"contexts": ["lint"], "checks": []}).to_string(),
    );
    // Required, so that nothing but the landing lets the report in.
    answer(
        "required",
        json!({"data": {"repository": {
            "pullRequest": {"baseRefName": "main"},
            "object": {"statusCheckRollup": {"contexts": {
                "pageInfo": {"hasNextPage": false}, "nodes": [
                    {"__typename": "CheckRun", "id": "CR_macos", "name": "macos",
                     "isRequired": true}]}}}}}})
        .to_string(),
    );

    // The done report that the red result then sends the run back from.
    prwatch::register(&w, "pr_opened", "t1", "o/p", PR, HEAD).unwrap();
    report().unwrap();
    assert_eq!(status(), "review");
    let mut required = RequiredChecks::from_env();
    until("the read of the required checks", || {
        required.pass(&w).unwrap();
        count("SELECT count(*) FROM events WHERE kind = 'required_checks_read'") > 0
    });
    let mut watch = PrWatch::from_env();
    until("the red result", || {
        watch.pass(&w).unwrap();
        count("SELECT count(*) FROM events WHERE kind = 'ci_completed'") > 0
    });
    assert_eq!(status(), "in_use");

    // Before the landing: neither a done report nor a close.
    let e = report().unwrap_err();
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    assert!(e.message.contains("CI failed"), "{e:?}");
    let e = close().unwrap_err();
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");

    // The person merges it by hand.
    answer("state", state("MERGED").to_string());
    until("the landing", || {
        watch.pass(&w).unwrap();
        count("SELECT count(*) FROM events WHERE kind = 'pr_merged'") > 0
    });
    assert_eq!(
        count("SELECT count(*) FROM events WHERE kind = 'merge_attempted'"),
        0
    );

    report().unwrap();
    close().unwrap();
    assert_eq!(status(), "completed");

    // The record: the landed head, its red result and the red check.
    assert_eq!(
        text(
            "SELECT json_extract(c.payload_json, '$.failed_checks.checks[0].name')
             FROM events m JOIN events c ON c.kind = 'ci_completed'
               AND json_extract(c.payload_json, '$.head_oid')
                 = json_extract(m.payload_json, '$.head_oid')
             WHERE m.kind = 'pr_merged'
               AND json_extract(c.payload_json, '$.status') = 'failed'"
        ),
        "macos"
    );
}
