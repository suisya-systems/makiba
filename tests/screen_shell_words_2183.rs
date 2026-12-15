//! Declared test of Issue 2183: the words for a shell step's copy button and its after-entry
//! line are sent in `answers.card_words`, in English and in Japanese. Non-ASCII is written as
//! escapes: tools/check_language.py allows no Japanese under tests/.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

/// 2026-12-15T00:00:00Z in milliseconds.
const NOW_MS: i64 = 1_797_292_800_000;

fn card_words(lang: &str) -> Value {
    let status = json!({
        "makibad": {"pid": 1, "heartbeat_at": "2026-12-15T00:00:00.000Z",
                    "subscribed": true, "running": true},
        "organization": "makiba",
        "projects": [], "runs": [], "terminals": [], "anomalies": [], "pending": [],
        "pr_watches": [], "pull_requests": [], "ranges": [], "belt": [], "next_work": null
    });
    screen::model(&status, NOW_MS, &Words::new(lang))["answers"]["card_words"].clone()
}

#[test]
fn the_copy_button_and_the_after_entry_line_have_english_words() {
    let w = card_words("en");
    assert_eq!(w["copy"], json!("Copy"), "{w}");
    assert_eq!(w["after_entry"], json!("Comes after entry {n}"), "{w}");
}

#[test]
fn the_copy_button_and_the_after_entry_line_have_japanese_words() {
    let w = card_words("ja");
    assert_eq!(w["copy"], json!("\u{30b3}\u{30d4}\u{30fc}"), "{w}");
    assert_eq!(
        w["after_entry"],
        json!("\u{9805}\u{76ee} {n} \u{306e}\u{5f8c}\u{306b}\u{884c}\u{3044}\u{307e}\u{3059}"),
        "{w}"
    );
}
