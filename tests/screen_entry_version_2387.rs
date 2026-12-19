//! Declared test of Issue 2387: each entry of `answers.entries` and of the two pending-landing
//! lists (`merges`, `hand_merges`) carries `asked_at` (the time it was asked) and a `version` that
//! changes when the question changes: the same entry read twice keeps its version; an entry whose
//! question text changes gets a new one.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

fn model(question: &str) -> Value {
    let merge = json!({"repo": "o/p", "pr": 5, "head": "abc", "method": "squash",
                       "verdict": "ok", "reason": null, "warnings": [], "approval": null});
    let mut hand = merge.clone();
    hand["hand"] = json!(true);
    hand["pr"] = json!(6);
    let status = json!({
        "makibad": {"pid": 4242, "heartbeat_at": "2026-11-24T09:59:57.000Z",
                    "subscribed": true, "running": true},
        "merge_approval_mode": "human", "merge_approval_mode_here": "human",
        "organization": "makiba",
        "projects": [{"slug": "p", "repo": "o/p"}],
        "runs": [], "terminals": [], "anomalies": [],
        "pending": [
            {"id": 1, "kind": "question", "status": "escalated", "task_id": null,
             "question": question, "created_at": "2026-11-24T09:50:00.000Z", "context": {}},
            {"id": 2, "kind": "merge", "status": "open", "task_id": null,
             "question": question, "created_at": "2026-11-24T09:51:00.000Z", "context": {},
             "merge": merge},
            {"id": 3, "kind": "question", "status": "escalated", "task_id": null,
             "question": question, "created_at": "2026-11-24T09:52:00.000Z", "context": {},
             "merge": hand},
        ],
        "pr_watches": [], "pull_requests": [], "ranges": [], "belt": []
    });
    screen::model(&status, NOW_MS, &Words::new("en"))
}

fn entries(m: &Value) -> Vec<&Value> {
    let mut all: Vec<&Value> = vec![];
    for list in [&m["answers"]["entries"], &m["merges"], &m["hand_merges"]] {
        all.extend(list.as_array().unwrap_or_else(|| panic!("no list in {m}")));
    }
    all
}

#[test]
fn every_entry_carries_when_it_was_asked_and_a_version() {
    let m = model("Merge it?");
    let all = entries(&m);
    assert_eq!(all.len(), 3, "{m}");
    let times = [
        "2026-11-24T09:50:00.000Z",
        "2026-11-24T09:51:00.000Z",
        "2026-11-24T09:52:00.000Z",
    ];
    for (e, t) in all.iter().zip(times) {
        assert_eq!(e["asked_at"], t, "{e}");
        assert!(e["version"].as_str().is_some_and(|v| !v.is_empty()), "{e}");
    }
}

#[test]
fn the_same_entry_read_twice_keeps_its_version() {
    let (a, b) = (model("Merge it?"), model("Merge it?"));
    for (x, y) in entries(&a).iter().zip(entries(&b)) {
        assert!(x["version"].is_string(), "{x}");
        assert_eq!(x["version"], y["version"]);
    }
}

#[test]
fn an_entry_whose_question_changes_gets_a_new_version() {
    let (a, b) = (model("Merge it?"), model("Merge it now?"));
    for (x, y) in entries(&a).iter().zip(entries(&b)) {
        assert!(x["version"].is_string(), "{x}");
        assert_ne!(x["version"], y["version"], "{x}");
        assert_eq!(x["asked_at"], y["asked_at"]);
    }
}
