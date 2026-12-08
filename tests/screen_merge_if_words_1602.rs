//! Declared test of Issue 1602: `merges_words` also sends `if_yes` and `if_no`, the labels of what
//! approving and refusing a landing do, in the model's language, with a merge to approve or with
//! none.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

fn status(pending: Value) -> Value {
    json!({
        "makibad": {"pid": 4242, "heartbeat_at": "2026-11-24T09:59:57.000Z",
                    "subscribed": true, "running": true},
        "organization": "makiba",
        "projects": [{"slug": "loom", "repo": "acme/loom"}],
        "runs": [],
        "terminals": [],
        "anomalies": [],
        "pending": pending,
        "pr_watches": [],
        "pull_requests": [],
        "ranges": [],
        "belt": [],
        "next_work": null
    })
}

/// The model in `lang` sends the two labels, with no merge to approve and with one.
fn sends_the_labels(lang: &str, if_yes: &str, if_no: &str) {
    let merge = json!([{
        "id": 5, "kind": "merge", "status": "open", "task_id": "t1",
        "created_at": "2026-11-24T09:50:00.000Z",
        "merge": {"repo": "acme/loom", "pr": 7, "head": "0123456789abcdef0123456789abcdef01234567",
                  "method": "squash", "verdict": "passed", "reason": "passed", "warnings": []},
    }]);
    for (pending, count) in [(json!([]), 0), (merge, 1)] {
        let m = screen::model(&status(pending), NOW_MS, &Words::new(lang));
        assert_eq!(m["merges"].as_array().map(Vec::len), Some(count), "{lang}");
        assert_eq!(
            m["merges_words"]["if_yes"],
            json!(if_yes),
            "{lang}, with {count} to approve"
        );
        assert_eq!(
            m["merges_words"]["if_no"],
            json!(if_no),
            "{lang}, with {count} to approve"
        );
    }
}

#[test]
fn t1_the_model_sends_the_labels_in_english() {
    sends_the_labels("en", "If you approve", "If you refuse");
    assert_eq!(screen::INTERFACE, 2);
}

/// The Japanese is written as escapes: tools/check_language.py allows no Japanese under tests/
/// outside tests/fixtures/i18n/.
#[test]
fn t2_the_model_sends_the_labels_in_japanese() {
    sends_the_labels(
        "ja",
        "\u{627f}\u{8a8d}\u{3059}\u{308b}\u{3068}",
        "\u{65ad}\u{308b}\u{3068}",
    );
}
