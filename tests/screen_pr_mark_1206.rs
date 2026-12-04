//! Issue 1206: the pull requests view's failed mark leaves out an open pull request whose head is
//! its branch's declared test commit (`pull_requests[].at_test_commit`) and whose CI failed there,
//! the expected failure before the fix; a failure at a later head still counts. The mark is worded
//! apart from the top line's "Failed" (`tab.mark_checks_failed`, the owner's words, pending entry
//! 382), and the top line's count and the failures view are unchanged.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

/// The owner's Japanese for one pull request (ja.tsv `tab.mark_checks_failed` at 1), as escapes:
/// tools/check_language.py allows no Japanese under tests/.
const JA_ONE: &str = "CI \u{5931}\u{6557} 1";

fn pr(nr: i64, head: char, at_test_commit: bool) -> Value {
    json!({"repo": "example-org/loom", "pr": nr, "task_id": format!("t{nr}"),
           "title": format!("PR {nr}"), "head_oid": head.to_string().repeat(40),
           "ci": "failed", "state": "open", "merged_via": null, "merged_by": null,
           "merge_state": null, "merge_order": [], "at_test_commit": at_test_commit})
}

fn status(prs: Vec<Value>) -> Value {
    json!({"makibad": {"running": true, "heartbeat_at": "2026-11-24T09:59:57.000Z"},
           "projects": [{"slug": "loom", "repo": "example-org/loom"}],
           "runs": [], "terminals": [], "anomalies": [], "pending": [],
           "pull_requests": prs, "next_work": null, "ranges": []})
}

fn model(prs: Vec<Value>, lang: &str) -> Value {
    screen::model(&status(prs), NOW_MS, &Words::new(lang))
}

#[test]
fn a_failure_at_the_test_commit_is_not_marked_and_the_top_line_is_unchanged() {
    for lang in ["en", "ja"] {
        let m = model(vec![pr(7, 'a', true)], lang);
        let v = &m["views"]["pull_requests"];
        assert_eq!(v["count"], 1, "{lang}: still listed: {v}");
        assert_eq!(v["mark"], Value::Null, "{lang}: {v}");
        assert_eq!(v["mark_words"], Value::Null, "{lang}: {v}");
        assert_eq!(m["top"]["failed"], 0, "{lang}: {}", m["top"]);
        assert_eq!(m["views"]["failures"]["count"], 0, "{lang}");
    }
}

#[test]
fn a_failure_at_a_later_head_is_marked_in_words_apart_from_failed() {
    let words = [("en", "checks failed: 1"), ("ja", JA_ONE)];
    for (lang, want) in words {
        let m = model(vec![pr(7, 'a', true), pr(8, 'b', false)], lang);
        let v = &m["views"]["pull_requests"];
        assert_eq!(v["count"], 2, "{lang}: {v}");
        assert_eq!(v["mark"], "failed", "{lang}: {v}");
        assert_eq!(v["mark_words"], want, "{lang}: {v}");
        assert_eq!(
            v["mark_words"],
            Words::new(lang).fill("tab.mark_checks_failed", &[("n", "1".into())]),
            "{lang}"
        );
        // The top line's Failed counts failure rows only, as before.
        assert_eq!(m["top"]["failed"], 0, "{lang}: {}", m["top"]);
        assert_ne!(
            v["mark_words"], m["top"]["words"]["failed"],
            "{lang}: the mark must not read as the top line's Failed"
        );
    }
}
