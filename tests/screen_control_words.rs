//! Issue 1175: `makiba screen model` sends the words of the screen's discuss, change and sent
//! controls, so the screen (makiba-screen#6) shows words and not record names:
//! `answers.words.discuss` and `.discussing`, `ranges[].change` (a control with no line, on
//! every range that has not ended since Issue 1180), and `conv.words.sent_only`, `.sent`, `.sent_text` and `.send_failed`,
//! in both forms of the secretary's line. The texts are the tables' (the owner's Japanese of
//! Issue 169 and #1115, and the owner's `conv.sent_text` and `conv.send_failed` of 2026-12-01,
//! whose `{text}` the screen fills with the line it sent). Issue 1177: the owner's Japanese of
//! `conv.sent` (2026-12-01) reads apart from `conv.sent_only`.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

/// The keys with the English and the owner's Japanese. The Japanese is written as escapes:
/// tools/check_language.py allows no Japanese under tests/ outside tests/fixtures/i18n/.
const WORDS: [(&str, &str, &str); 7] = [
    (
        "answer.discuss",
        "Discuss it first",
        "\u{5148}\u{306b}\u{76f8}\u{8ac7}\u{3059}\u{308b}",
    ),
    (
        "answer.discussing",
        "Discussing",
        "\u{76f8}\u{8ac7}\u{4e2d}",
    ),
    (
        "range.change",
        "Ask to change it",
        "\u{5909}\u{66f4}\u{3092}\u{983c}\u{3080}",
    ),
    ("conv.sent_only", "Sent", "\u{9001}\u{4fe1}\u{6e08}\u{307f}"),
    (
        "conv.sent",
        "Sent \u{b7} the secretary is working",
        "\u{9001}\u{4fe1}\u{6e08}\u{307f}\u{30fb}\u{7a93}\u{53e3}\u{304c}\u{4f5c}\u{696d}\u{4e2d}",
    ),
    (
        "conv.sent_text",
        "Sent: {text}",
        "\u{9001}\u{308a}\u{307e}\u{3057}\u{305f}: {text}",
    ),
    (
        "conv.send_failed",
        "Not sent: {text}",
        "\u{9001}\u{308c}\u{307e}\u{305b}\u{3093}\u{3067}\u{3057}\u{305f}: {text}",
    ),
];

fn expected(lang: &str, key: &str) -> &'static str {
    let (_, en, ja) = WORDS
        .iter()
        .find(|(k, _, _)| *k == key)
        .unwrap_or_else(|| panic!("no word for {key}"));
    if lang == "ja" { ja } else { en }
}

fn range(id: i64, status: &str, read_id: Value, approves_under: Value) -> Value {
    json!({"id": id, "project": "loom", "status": status, "ended_reason": null,
           "issues": [], "takes": null, "brief_head": "Brief.", "at_once": 2,
           "approval_mode": "human", "approves_under": approves_under, "replaces": null,
           "follow_ups": "inside", "design_ahead": false,
           "budget": {"tasks": 10, "hours": null, "fixes": 3},
           "used": {"tasks": 0, "hours": 0.0}, "approved_by": null, "approved_at": null,
           "approved_read_at": null, "read_id": read_id,
           "read_at": "2026-11-24T09:30:00.000Z", "read_complete": true, "skipped": [],
           "candidates": [], "items": [], "places": {}, "stops": [], "stops_taken": {}})
}

/// A status with one escalated question, a proposed range that can be approved (41), a proposed
/// range with no read and no approval mode (42), an active range (43) and the secretary's row.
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
        "pending": [{"id": 27, "task_id": null, "kind": "question", "question": "Go on?",
                     "status": "escalated", "created_at": "2026-11-24T09:40:00.000Z",
                     "context": {"background": null, "if_yes": null, "if_no": null,
                                 "recommend": null, "why": null},
                     "stop_line": null, "range_id": null, "to": null}],
        "pr_watches": [],
        "pull_requests": [],
        "ranges": [
            range(41, "proposed", json!(71), json!("human")),
            range(42, "proposed", Value::Null, Value::Null),
            range(43, "active", json!(73), json!("human")),
        ],
        "belt": [],
        "next_work": null
    })
}

fn range_of(m: &Value, id: i64) -> &Value {
    m["ranges"]
        .as_array()
        .expect("ranges")
        .iter()
        .find(|r| r["id"] == id)
        .unwrap_or_else(|| panic!("no range {id} in {}", m["ranges"]))
}

fn check_word(lang: &str, key: &str, got: &Value) {
    let want = expected(lang, key);
    assert_eq!(got, &json!(want), "{lang} {key}");
    assert_eq!(Words::new(lang).get(key), want, "{lang} {key} in the table");
    assert_ne!(got, &json!(key), "{lang} {key} sent as its record name");
}

fn check_conv(lang: &str, conv: &Value) {
    let w = &conv["words"];
    check_word(lang, "conv.sent_only", &w["sent_only"]);
    check_word(lang, "conv.sent", &w["sent"]);
    assert_ne!(
        w["sent"], w["sent_only"],
        "{lang}: conv.sent reads as conv.sent_only"
    );
    check_word(lang, "conv.sent_text", &w["sent_text"]);
    check_word(lang, "conv.send_failed", &w["send_failed"]);
    // `{text}` is the one name the screen fills: the line it sent.
    let words = Words::new(lang);
    for key in ["conv.sent_text", "conv.send_failed"] {
        let filled = words.fill(key, &[("text", "makiba answer 27 yes".to_string())]);
        assert_eq!(
            filled,
            expected(lang, key).replace("{text}", "makiba answer 27 yes"),
            "{lang} {key}"
        );
        assert!(!filled.contains('{'), "{lang} {key}: {filled}");
    }
}

#[test]
fn the_model_sends_the_words_of_discuss_change_and_sent() {
    for lang in ["en", "ja"] {
        let w = Words::new(lang);
        let m = screen::model(&status(), NOW_MS, &w);

        let a = &m["answers"]["words"];
        check_word(lang, "answer.discuss", &a["discuss"]);
        check_word(lang, "answer.discussing", &a["discussing"]);

        // Every range that has not ended, the active range 43 too (Issue 1180).
        for id in [41, 42, 43] {
            let ch = &range_of(&m, id)["change"];
            assert_eq!(ch["key"], "range.change", "{lang} range {id}: {ch}");
            check_word(lang, "range.change", &ch["words"]);
            assert_eq!(ch["line"], Value::Null, "{lang} range {id}: no line");
            assert_eq!(ch["confirm"], Value::Null, "{lang} range {id}");
        }

        check_conv(lang, &m["conv"]);

        // The secretary's line with no terminal row of the secretary.
        let mut s = status();
        s["terminals"] = json!([]);
        let mn = screen::model(&s, NOW_MS, &w);
        assert_eq!(mn["conv"]["state"], "no_secretary");
        check_conv(lang, &mn["conv"]);

        // The answer card's words are there with no escalated entry too.
        let mut s = status();
        s["pending"] = json!([]);
        let me = screen::model(&s, NOW_MS, &w);
        assert_eq!(me["answers"]["entries"], json!([]));
        check_word(lang, "answer.discuss", &me["answers"]["words"]["discuss"]);
        check_word(
            lang,
            "answer.discussing",
            &me["answers"]["words"]["discussing"],
        );
    }
}
