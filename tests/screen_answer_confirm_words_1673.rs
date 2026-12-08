//! Declared test of Issues 1673 and 1678: the screen model sends the words of an answer's
//! confirmation as `answers.confirm_words`, and `outcome_words`, in English and in Japanese.

use makiba::screen::{self, Words};
use serde_json::{Map, Value, json};

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

/// Each key with its English and Japanese. Non-ASCII is written as escapes:
/// tools/check_language.py allows no Japanese under tests/ outside tests/fixtures/i18n/.
const CONFIRM: [(&str, &str, &str); 16] = [
    (
        "line_yes",
        "Answer entry {id}: yes",
        "\u{5224}\u{65ad}\u{5f85}\u{3061} {id} \u{306b}\u{300c}\u{306f}\u{3044}\u{300d}\u{3068}\u{56de}\u{7b54}",
    ),
    (
        "line_no",
        "Answer entry {id}: no",
        "\u{5224}\u{65ad}\u{5f85}\u{3061} {id} \u{306b}\u{300c}\u{3044}\u{3044}\u{3048}\u{300d}\u{3068}\u{56de}\u{7b54}",
    ),
    (
        "recommended_yes",
        "Recommended: yes",
        "\u{304a}\u{3059}\u{3059}\u{3081}: \u{306f}\u{3044}",
    ),
    (
        "recommended_no",
        "Recommended: no",
        "\u{304a}\u{3059}\u{3059}\u{3081}: \u{3044}\u{3044}\u{3048}",
    ),
    (
        "note",
        "Note (optional)",
        "\u{30e1}\u{30e2}\u{ff08}\u{4efb}\u{610f}\u{ff09}",
    ),
    (
        "note_sent",
        "Sent with the note: {text}",
        "\u{4e00}\u{7dd2}\u{306b}\u{9001}\u{308b}\u{30e1}\u{30e2}: {text}",
    ),
    (
        "note_refused",
        "This note cannot be sent. Use one line that does not start with \u{201c}-\u{201d}.",
        "\u{3053}\u{306e}\u{30e1}\u{30e2}\u{306f}\u{9001}\u{308c}\u{307e}\u{305b}\u{3093}\u{3002}1 \u{884c}\u{3067}\u{66f8}\u{304d}\u{3001}\u{5148}\u{982d}\u{3092}\u{300c}-\u{300d}\u{306b}\u{3057}\u{306a}\u{3044}\u{3067}\u{304f}\u{3060}\u{3055}\u{3044}\u{3002}",
    ),
    (
        "cancel",
        "Cancel",
        "\u{30ad}\u{30e3}\u{30f3}\u{30bb}\u{30eb}",
    ),
    (
        "send_yes",
        "Send yes",
        "\u{300c}\u{306f}\u{3044}\u{300d}\u{3092}\u{9001}\u{308b}",
    ),
    (
        "send_no",
        "Send no",
        "\u{300c}\u{3044}\u{3044}\u{3048}\u{300d}\u{3092}\u{9001}\u{308b}",
    ),
    (
        "card_yes",
        "Answer yes",
        "\u{306f}\u{3044}\u{3068}\u{7b54}\u{3048}\u{308b}",
    ),
    (
        "card_no",
        "Answer no",
        "\u{3044}\u{3044}\u{3048}\u{3068}\u{7b54}\u{3048}\u{308b}",
    ),
    (
        "running",
        "Answering entry {id}\u{2026}",
        "\u{5224}\u{65ad}\u{5f85}\u{3061} {id} \u{306b}\u{56de}\u{7b54}\u{3057}\u{3066}\u{3044}\u{307e}\u{3059}\u{2026}",
    ),
    (
        "ok_yes",
        "Answered entry {id}: yes.",
        "\u{5224}\u{65ad}\u{5f85}\u{3061} {id} \u{306b}\u{300c}\u{306f}\u{3044}\u{300d}\u{3068}\u{56de}\u{7b54}\u{3057}\u{307e}\u{3057}\u{305f}\u{3002}",
    ),
    (
        "ok_no",
        "Answered entry {id}: no.",
        "\u{5224}\u{65ad}\u{5f85}\u{3061} {id} \u{306b}\u{300c}\u{3044}\u{3044}\u{3048}\u{300d}\u{3068}\u{56de}\u{7b54}\u{3057}\u{307e}\u{3057}\u{305f}\u{3002}",
    ),
    (
        "failed",
        "Answer failed: {text}",
        "\u{56de}\u{7b54}\u{3067}\u{304d}\u{307e}\u{305b}\u{3093}\u{3067}\u{3057}\u{305f}: {text}",
    ),
];

const DISMISS: (&str, &str) = ("Dismiss", "\u{9589}\u{3058}\u{308b}");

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

/// The models in `lang`, with no entry to answer and with one.
fn models(lang: &str) -> [Value; 2] {
    let question = json!([{
        "id": 5, "kind": "question", "status": "escalated", "task_id": "t1",
        "created_at": "2026-11-24T09:50:00.000Z", "question": "Go on?",
    }]);
    [(json!([]), 0), (question, 1)].map(|(pending, count)| {
        let m = screen::model(&status(pending), NOW_MS, &Words::new(lang));
        let entries = &m["answers"]["entries"];
        assert_eq!(entries.as_array().map(Vec::len), Some(count), "{lang}");
        m
    })
}

/// No key missing or extra, no word of the other language, `{id}` and `{text}` as written.
fn sends_the_words(lang: &str) {
    let pick = |en: &'static str, ja: &'static str| if lang == "ja" { ja } else { en };
    let confirm: Map<String, Value> = CONFIRM
        .iter()
        .map(|(k, en, ja)| (k.to_string(), json!(pick(en, ja))))
        .collect();
    for m in models(lang) {
        assert_eq!(
            m["answers"]["confirm_words"],
            Value::Object(confirm.clone()),
            "{lang}"
        );
        assert_eq!(
            m["outcome_words"],
            json!({"dismiss": pick(DISMISS.0, DISMISS.1)}),
            "{lang}"
        );
    }
}

#[test]
fn t1_the_model_sends_the_words_in_english() {
    sends_the_words("en");
    assert_eq!(screen::INTERFACE, 2);
}

#[test]
fn t2_the_model_sends_the_words_in_japanese() {
    sends_the_words("ja");
}
