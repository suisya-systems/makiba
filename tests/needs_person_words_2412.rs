//! Declared test of Issue 2412: the screen model of a scan with one Issue that needs the person
//! carries the heading and the line (project, Issue, what is needed) in the conversation language.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

const NOW_MS: i64 = 1_795_514_400_000;
const WHAT: &str = "a capture made on the host";

fn ready(lang: &str) -> Value {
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
                      "left_out": [{"project": "kureha", "repo": "o/kureha", "issue": 22,
                                    "title": "Capture", "kind": "needs_person",
                                    "reason": "waits for the person", "what": WHAT}],
                      "left_out_not_recorded": 0}
    });
    screen::model(&status, NOW_MS, &Words::new(lang))["ready"].clone()
}

#[test]
fn the_screen_model_carries_the_heading_and_the_line_in_the_conversation_language() {
    let en = ready("en");
    assert_eq!(en["heading_words"], json!("Waiting for you: 1"), "{en:#}");
    assert_eq!(
        en["needs_person"][0]["words"],
        json!(format!("kureha#22 needs: {WHAT}")),
        "{en:#}"
    );
    let ja = ready("ja");
    let heading = ja["heading_words"].as_str().unwrap_or_default();
    assert!(
        heading.contains('1') && !heading.contains("Waiting"),
        "{ja:#}"
    );
    let line = ja["needs_person"][0]["words"].as_str().unwrap_or_default();
    assert!(line.contains("kureha#22") && line.contains(WHAT), "{line}");
    assert!(!line.contains("needs"), "{line}");
}
