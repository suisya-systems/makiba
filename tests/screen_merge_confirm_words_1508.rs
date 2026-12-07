//! Declared test of Issue 1508: the screen model sends the words of the merge confirmation, its
//! labels and buttons, as `merges_words` beside `merges`, in English and in Japanese, with a merge
//! to approve or with none.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

/// The eight words in `lang`. The Japanese is written as escapes: tools/check_language.py allows
/// no Japanese under tests/ outside tests/fixtures/i18n/.
fn words(lang: &str) -> Value {
    match lang {
        "en" => json!({
            "pull_request": "Pull request",
            "head": "Head",
            "method": "Method",
            "verdict": "Gate's verdict",
            "warnings": "Warnings",
            "no_warnings": "none",
            "cancel": "Cancel",
            "send": "Send approval",
        }),
        "ja" => json!({
            "pull_request": "\u{30d7}\u{30eb}\u{30ea}\u{30af}\u{30a8}\u{30b9}\u{30c8}",
            "head": "\u{5148}\u{982d}\u{306e}\u{30b3}\u{30df}\u{30c3}\u{30c8}",
            "method": "\u{30de}\u{30fc}\u{30b8}\u{65b9}\u{6cd5}",
            "verdict": "\u{30b2}\u{30fc}\u{30c8}\u{306e}\u{5224}\u{5b9a}",
            "warnings": "\u{8b66}\u{544a}",
            "no_warnings": "\u{306a}\u{3057}",
            "cancel": "\u{30ad}\u{30e3}\u{30f3}\u{30bb}\u{30eb}",
            "send": "\u{627f}\u{8a8d}\u{3092}\u{9001}\u{308b}",
        }),
        other => panic!("no words in {other}"),
    }
}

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

/// The model in `lang` sends the eight words, with no merge to approve and with one.
fn sends_the_words(lang: &str) {
    let merge = json!([{
        "id": 5, "kind": "merge", "status": "open", "task_id": "t1",
        "created_at": "2026-11-24T09:50:00.000Z",
        "merge": {"repo": "acme/loom", "pr": 7, "head": "0123456789abcdef0123456789abcdef01234567",
                  "method": "squash", "verdict": "passed", "reason": "passed", "warnings": []},
    }]);
    for (pending, count) in [(json!([]), 0), (merge, 1)] {
        let m = screen::model(&status(pending), NOW_MS, &Words::new(lang));
        assert_eq!(
            m["merges"].as_array().map(Vec::len),
            Some(count),
            "{lang}: {}",
            m["merges"]
        );
        // No key missing, no word of the other language.
        for (k, v) in words(lang).as_object().unwrap() {
            assert_eq!(
                m["merges_words"].get(k),
                Some(v),
                "{lang}, with {count} to approve: {k}"
            );
        }
    }
}

#[test]
fn t1_the_model_sends_the_confirmations_words_in_english() {
    sends_the_words("en");
    assert_eq!(screen::INTERFACE, 2);
}

#[test]
fn t2_the_model_sends_the_confirmations_words_in_japanese() {
    sends_the_words("ja");
}
