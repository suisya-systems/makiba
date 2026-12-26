//! Issue 1681: one pull request waiting for the person is one card in the screen model. Of the
//! entries of one pull request (hand-merge requests, open merge entries and makibad's own gate and
//! tests stops) one is drawn, by rank: the hand-merge request, a refusal (`gate`, `gate_pass`,
//! `language`), the merge to approve, a stop about tests (`tests`, `test_files`), then
//! `gate_read`; the newest id within a rank. The number counts the pull request once.
//!
//! The model is a pure function of one status read, so the entries are written here in the shape
//! `makiba status --json` prints them; no state, daemon or clock.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

/// 2030-01-01T00:00:00Z in milliseconds.
const NOW_MS: i64 = 1_893_456_000_000;
const AT: &str = "2029-12-31T00:00:00Z";
const LANGS: [&str; 2] = ["en", "ja"];

/// makibad's own stop `case` about `pr` (`owner/name#number`), of task `task`.
fn stop(id: i64, task: &str, case: &str, pr: &str) -> Value {
    json!({"id": id, "task_id": task, "kind": "question", "status": "escalated",
           "question": "q", "created_at": AT, "context": {}, "merge": null,
           "plain": {"fixed": {"case": case, "n": null, "pr": pr, "id": id},
                     "tests": ["tests/a.rs"], "shown": []}})
}

/// A merge to approve of `repo#pr`.
fn approval(id: i64, task: &str, repo: &str, pr: i64) -> Value {
    json!({"id": id, "task_id": task, "kind": "merge", "status": "open", "question": "q",
           "created_at": AT, "context": {}, "plain": null,
           "merge": {"repo": repo, "pr": pr, "warnings": []}})
}

/// A hand-merge request of `repo#pr`.
fn by_hand(id: i64, task: &str, repo: &str, pr: i64) -> Value {
    json!({"id": id, "task_id": task, "kind": "merge", "status": "escalated", "question": "q",
           "created_at": AT, "context": {}, "plain": null,
           "merge": {"repo": repo, "pr": pr, "warnings": [], "hand": true, "cause": "no_test"}})
}

/// A question an agent put to the person about task `task`.
fn asked(id: i64, task: &str) -> Value {
    json!({"id": id, "task_id": task, "kind": "question", "status": "escalated",
           "question": "q", "created_at": AT, "context": {}, "merge": null, "plain": null})
}

/// Tasks t1 of project one and t2 of project two, and the entries `pending`.
fn status(pending: &[Value]) -> Value {
    json!({
        "makibad": {"running": true, "heartbeat_at": AT},
        "projects": [{"slug": "one", "repo": "o/r"}, {"slug": "two", "repo": "o/r"}],
        "runs": [{"task_id": "t1", "project": "one", "status": "review"},
                 {"task_id": "t2", "project": "two", "status": "review"}],
        "anomalies": [{"rule": "worker_still", "task_id": "t1", "since": AT, "notice": null}],
        "terminals": [], "ranges": [], "pull_requests": [], "pending": pending,
    })
}

fn ids(list: &Value) -> Vec<i64> {
    list.as_array()
        .map(|a| a.iter().filter_map(|e| e["id"].as_i64()).collect())
        .unwrap_or_default()
}

/// Every `pending_id` a control under `v` names.
fn named(v: &Value, out: &mut Vec<i64>) {
    match v {
        Value::Object(m) => {
            out.extend(m.get("pending_id").and_then(Value::as_i64));
            m.values().for_each(|v| named(v, out));
        }
        Value::Array(a) => a.iter().for_each(|v| named(v, out)),
        _ => {}
    }
}

/// The cards drawn for `pending` (answers, merges, hand merges) and the number.
#[track_caller]
fn drawn(pending: &[Value], answers: &[i64], merges: &[i64], hand: &[i64], needs_you: i64) {
    for lang in LANGS {
        let m = screen::model(&status(pending), NOW_MS, &Words::new(lang));
        assert_eq!(ids(&m["answers"]["entries"]), answers, "{lang} answers");
        assert_eq!(ids(&m["merges"]), merges, "{lang} merges");
        assert_eq!(ids(&m["hand_merges"]), hand, "{lang} hand merges");
        assert_eq!(m["top"]["needs_you"], json!(needs_you), "{lang} number");
        // A control never names an entry that has no card.
        let mut shown = Vec::new();
        named(&m["band"], &mut shown);
        named(&m["failures"], &mut shown);
        for id in shown {
            assert!(
                answers.contains(&id) || hand.contains(&id),
                "{lang}: a control names entry {id}"
            );
        }
    }
}

#[test]
fn the_merge_to_approve_stands_for_a_stop_about_its_tests() {
    for case in ["tests", "test_files"] {
        let pending = [stop(1, "t1", case, "o/r#7"), approval(2, "t1", "o/r", 7)];
        drawn(&pending, &[], &[2], &[], 1);
    }
}

#[test]
fn a_refusal_stands_for_the_merge_to_approve_and_the_tests_stop() {
    for case in ["gate", "gate_pass", "gate_pass_asks", "language"] {
        let pending = [
            stop(1, "t1", "test_files", "o/r#7"),
            approval(2, "t1", "o/r", 7),
            stop(3, "t1", case, "o/r#7"),
        ];
        drawn(&pending, &[3], &[], &[], 1);
    }
}

#[test]
fn a_hand_merge_request_stands_for_every_other_entry() {
    let pending = [
        stop(1, "t1", "test_files", "o/r#7"),
        approval(2, "t1", "o/r", 7),
        by_hand(3, "t1", "o/r", 7),
        stop(4, "t1", "gate", "o/r#7"),
    ];
    drawn(&pending, &[], &[], &[3], 1);
}

#[test]
fn the_next_by_rank_is_drawn_once_the_drawn_one_is_gone() {
    let mut pending = vec![
        stop(1, "t1", "gate_read", "o/r#7"),
        stop(2, "t1", "tests", "o/r#7"),
        approval(3, "t1", "o/r", 7),
        stop(4, "t1", "gate", "o/r#7"),
    ];
    drawn(&pending, &[4], &[], &[], 1);
    pending.pop();
    drawn(&pending, &[], &[3], &[], 1);
    pending.pop();
    drawn(&pending, &[2], &[], &[], 1);
    pending.pop();
    drawn(&pending, &[1], &[], &[], 1);
}

#[test]
fn the_newest_of_one_rank_is_drawn_whatever_the_case_of_the_repository() {
    let pending = [
        stop(1, "t1", "gate", "o/r#7"),
        stop(2, "t1", "language", "o/r#7"),
    ];
    drawn(&pending, &[2], &[], &[], 1);
    let pending = [approval(1, "t1", "O/R", 7), approval(2, "t1", "o/r", 7)];
    drawn(&pending, &[], &[2], &[], 1);
    let pending = [stop(1, "t1", "tests", "o/r#7"), approval(2, "t1", "O/R", 7)];
    drawn(&pending, &[], &[2], &[], 1);
}

#[test]
fn other_pull_requests_and_other_questions_are_drawn_as_before() {
    let pending = [
        stop(1, "t1", "tests", "o/r#7"),
        approval(2, "t1", "o/r", 7),
        approval(3, "t2", "o/r", 8),
        asked(4, "t1"),
        stop(5, "t1", "fixes", "o/r#7"),
    ];
    drawn(&pending, &[4, 5], &[2, 3], &[], 4);
}

#[test]
fn a_pull_request_of_two_projects_is_one_card_and_names_both() {
    let pending = [stop(1, "t1", "tests", "o/r#7"), approval(2, "t2", "o/r", 7)];
    drawn(&pending, &[], &[2], &[], 1);
    let m = screen::model(&status(&pending), NOW_MS, &Words::new("en"));
    assert_eq!(
        m["top"]["needs_you_in"],
        json!(["one", "two"]),
        "{}",
        m["top"]
    );
}
