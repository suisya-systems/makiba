//! Issue 1225: `makiba screen model` sends the conversation panel's words in `conv.words`
//! (`open`, `close`, `size_half`, `size_whole`, `in_terminal`), from their rows of
//! roles/locale/screen/{en,ja}.tsv, in both forms of the secretary's line (its terminal row
//! recorded, and none). Until then the screen showed the record names (`conv.close`, ...),
//! as screen.md 11 has it for a missing key.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

/// The keys the screen's conversation panel reads from `model.conv.words` (makiba-screen
/// conversation.js), each with its table key, English and Japanese. The Japanese is written as
/// escapes: tools/check_language.py allows no Japanese under tests/ outside tests/fixtures/i18n/.
const PANEL_KEYS: [(&str, &str, &str, &str); 5] = [
    (
        "open",
        "conv.open",
        "Open the conversation",
        "\u{4f1a}\u{8a71}\u{3092}\u{958b}\u{304f}",
    ),
    (
        "close",
        "conv.close",
        "Close the conversation",
        "\u{4f1a}\u{8a71}\u{3092}\u{9589}\u{3058}\u{308b}",
    ),
    (
        "size_half",
        "conv.size_half",
        "Half the column",
        "\u{5217}\u{306e}\u{534a}\u{5206}",
    ),
    (
        "size_whole",
        "conv.size_whole",
        "Whole column",
        "\u{5217}\u{5168}\u{4f53}",
    ),
    (
        "in_terminal",
        "conv.in_terminal",
        "The conversation is in the terminal",
        "\u{4f1a}\u{8a71}\u{306f}\u{7aef}\u{672b}\u{3067}",
    ),
];

/// A status with the secretary's terminal row and nothing else in work.
fn status() -> Value {
    json!({
        "makibad": {"pid": 4242, "heartbeat_at": "2026-11-24T09:59:57.000Z",
                    "subscribed": true, "running": true},
        "merge_approval_mode": "human",
        "merge_approval_mode_here": "human",
        "organization": "makiba",
        "projects": [{"slug": "loom", "repo": "acme/loom"}],
        "runs": [],
        "terminals": [{"role": "secretary", "name": "secretary", "state": "idle",
                       "since": "2026-11-24T09:58:00.000Z"}],
        "anomalies": [],
        "pending": [],
        "pr_watches": [],
        "pull_requests": [],
        "ranges": [],
        "belt": [],
        "next_work": null
    })
}

fn check_panel_words(lang: &str, form: &str, conv: &Value) {
    let words = Words::new(lang);
    let w = &conv["words"];
    for (name, key, en, ja) in PANEL_KEYS {
        let want = if lang == "ja" { ja } else { en };
        let got = &w[name];
        assert!(
            got.is_string(),
            "{lang} {form}: conv.words.{name} is not sent: {w}"
        );
        assert_eq!(got, &json!(want), "{lang} {form}: conv.words.{name}");
        assert_eq!(words.get(key), want, "{lang} {key} in the table");
        assert_ne!(
            got,
            &json!(key),
            "{lang} {form}: conv.words.{name} sent as its record name"
        );
    }
}

#[test]
fn the_model_sends_the_conversation_panels_words_in_both_forms() {
    for lang in ["en", "ja"] {
        let w = Words::new(lang);

        let m = screen::model(&status(), NOW_MS, &w);
        assert_ne!(m["conv"]["state"], "no_secretary", "{lang}: {}", m["conv"]);
        check_panel_words(lang, "with the secretary's row", &m["conv"]);

        let mut s = status();
        s["terminals"] = json!([]);
        let mn = screen::model(&s, NOW_MS, &w);
        assert_eq!(
            mn["conv"]["state"], "no_secretary",
            "{lang}: {}",
            mn["conv"]
        );
        check_panel_words(lang, "with no secretary's row", &mn["conv"]);
    }
}
