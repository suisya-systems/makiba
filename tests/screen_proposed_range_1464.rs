//! Issue 1464: a range that waits for the person's approval, on the screen model. Its `proposal`
//! says in the person's language how many Issues it would start (`would_start_words`), and it is
//! counted in the top "needs your answer" number beside the escalated entries. The words and the
//! count are the owner's (pending entry 626).

use makiba::screen::{self, Words};
use serde_json::{Value, json};

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;
const AT: &str = "2026-11-24T09:00:00.000Z";

/// The Japanese as escapes: tools/check_language.py allows no Japanese under tests/.
const JA_WOULD_START: &str = "\u{7740}\u{624b}\u{4e88}\u{5b9a}\u{306e} Issue {n} \u{4ef6}";
const JA_NEEDS_YOU: &str = "\u{5224}\u{65ad}\u{5f85}\u{3061} {n}";

/// (language, the words for how many would start, the words of the top number).
const LANGS: [(&str, &str, &str); 2] = [
    ("en", "Issues it would start: {n}", "Needs you {n}"),
    ("ja", JA_WOULD_START, JA_NEEDS_YOU),
];

fn filled(template: &str, n: usize) -> Value {
    json!(template.replace("{n}", &n.to_string()))
}

fn range(id: i64, project: &str, status: &str, read_id: Value, candidates: Value) -> Value {
    json!({"id": id, "project": project, "status": status, "items": [], "places": {},
           "read_id": read_id, "read_at": AT, "read_complete": true, "approves_under": "human",
           "approved_at": null, "candidates": candidates,
           "budget": {"tasks": 4, "fixes": 3}, "used": {"tasks": 0, "counted": 0}})
}

fn candidate(issue: i64, admitted: bool, waits: Value) -> Value {
    json!({"issue": issue, "title": format!("Issue {issue}"), "admitted": admitted,
           "left_out_why": if admitted { Value::Null } else { json!("label") },
           "design_only_waits": waits})
}

fn status(ranges: Vec<Value>, pending: Vec<Value>) -> Value {
    json!({
        "makibad": {"pid": 4242, "heartbeat_at": AT, "subscribed": true, "running": true},
        "organization": "makiba",
        "projects": [{"slug": "harbor", "repo": "example-org/harbor"},
                     {"slug": "loom", "repo": "example-org/loom"},
                     {"slug": "weft", "repo": "example-org/weft"}],
        "runs": [], "terminals": [], "anomalies": [], "pull_requests": [],
        "ranges": ranges, "pending": pending, "next_work": null,
    })
}

/// An entry of a whole range of `loom` (range 1), in `state`.
fn entry(id: i64, state: &str) -> Value {
    json!({"id": id, "task_id": null, "kind": "question", "question": "Go on?", "status": state,
           "created_at": AT, "context": {}, "stop_line": "budget", "range_id": 1})
}

fn proposal_words(status: &Value, lang: &str, id: i64) -> Value {
    let m = screen::model(status, NOW_MS, &Words::new(lang));
    let r = m["ranges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .unwrap_or_else(|| panic!("no range {id}"));
    r["proposal"]["would_start_words"].clone()
}

#[test]
fn t1_the_words_count_the_admitted_issues() {
    let s = status(
        vec![
            // Two admitted, one of them for its design only, and one left out.
            range(
                2,
                "loom",
                "proposed",
                json!(70),
                json!([
                    candidate(5, true, Value::Null),
                    candidate(6, true, json!([5])),
                    candidate(7, false, Value::Null)
                ]),
            ),
            // Read, and nothing admitted.
            range(
                3,
                "harbor",
                "proposed",
                json!(71),
                json!([candidate(8, false, Value::Null)]),
            ),
        ],
        vec![],
    );
    for (lang, would_start, _) in LANGS {
        assert_eq!(
            proposal_words(&s, lang, 2),
            filled(would_start, 2),
            "{lang}"
        );
        assert_eq!(
            proposal_words(&s, lang, 3),
            filled(would_start, 0),
            "{lang}"
        );
    }
}

/// Before its first complete read a range's count is not known: no words, not 0.
#[test]
fn t2_a_range_not_read_yet_has_no_count() {
    let mut unread = range(2, "loom", "proposed", Value::Null, json!([]));
    unread["read_at"] = Value::Null;
    unread["read_complete"] = Value::Null;
    let s = status(vec![unread], vec![]);
    for (lang, _, _) in LANGS {
        let m = screen::model(&s, NOW_MS, &Words::new(lang));
        let p = m["ranges"][0]["proposal"].as_object().unwrap();
        assert_eq!(p.get("would_start_words"), Some(&Value::Null), "{lang}");
    }
}

fn check_top(s: &Value, count: usize, places: &[&str]) {
    for (lang, _, needs_you) in LANGS {
        let m = screen::model(s, NOW_MS, &Words::new(lang));
        let top = &m["top"];
        assert_eq!(top["needs_you"], count, "{lang}: {top}");
        assert_eq!(top["needs_you_in"], json!(places), "{lang}: {top}");
        assert_eq!(
            top["words"]["needs_you"],
            filled(needs_you, count),
            "{lang}: {top}"
        );
        assert_eq!(top["tiles"][0]["key"], "needs_you", "{lang}: {top}");
        assert_eq!(top["tiles"][0]["count"], count, "{lang}: {top}");
    }
}

/// The case seen: one range waits for approval and nothing else waits.
#[test]
fn t3_a_proposed_range_alone_is_counted() {
    let s = status(
        vec![range(118, "loom", "proposed", json!(70), json!([]))],
        vec![],
    );
    check_top(&s, 1, &["loom"]);
}

/// Proposed ranges count beside the escalated entries; a range of another status and an entry
/// still with the secretary do not.
#[test]
fn t4_proposed_ranges_count_beside_the_escalated_entries() {
    let s = status(
        vec![
            range(1, "loom", "active", json!(69), json!([])),
            range(2, "loom", "proposed", json!(70), json!([])),
            range(3, "harbor", "proposed", Value::Null, json!([])),
            range(4, "weft", "paused", json!(72), json!([])),
            range(5, "weft", "ended", json!(73), json!([])),
        ],
        vec![entry(9, "escalated"), entry(10, "open")],
    );
    check_top(&s, 3, &["harbor", "loom"]);
}
