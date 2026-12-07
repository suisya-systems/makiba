//! Declared test of Issue 1522: `makiba screen model` sends the words of the conversation
//! panel's failures (the person's words, 2026-12-07) in `conv.words`, in English and Japanese,
//! whatever the secretary's state, and today's words there stay.

use makiba::screen::{self, Words};
use serde_json::{Value, json};
use std::path::Path;

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

/// Each new word's name in `conv.words`, its English and its Japanese. The table key is
/// `conv.<name>`. The Japanese is written as escapes: tools/check_language.py allows no
/// Japanese under tests/ outside tests/fixtures/i18n/.
const NEW: [(&str, &str, &str); 4] = [
    (
        "open_failed",
        "The conversation didn't open here. Try again, or use the secretary's terminal.",
        "\u{3053}\u{3053}\u{306b}\u{4f1a}\u{8a71}\u{3092}\u{958b}\u{3051}\u{307e}\u{305b}\u{3093}\u{3067}\u{3057}\u{305f}\u{3002}\u{3082}\u{3046}\u{4e00}\u{5ea6}\u{958b}\u{304f}\u{304b}\u{3001}\u{7a93}\u{53e3}\u{306e}\u{7aef}\u{672b}\u{3092}\u{4f7f}\u{3063}\u{3066}\u{304f}\u{3060}\u{3055}\u{3044}\u{3002}",
    ),
    (
        "press_failed",
        "That didn't work. Try again.",
        "\u{3046}\u{307e}\u{304f}\u{3044}\u{304d}\u{307e}\u{305b}\u{3093}\u{3067}\u{3057}\u{305f}\u{3002}\u{3082}\u{3046}\u{4e00}\u{5ea6}\u{8a66}\u{3057}\u{3066}\u{304f}\u{3060}\u{3055}\u{3044}\u{3002}",
    ),
    (
        "size_max",
        "The conversation can't get any bigger.",
        "\u{4f1a}\u{8a71}\u{306e}\u{8868}\u{793a}\u{306f}\u{3053}\u{308c}\u{4ee5}\u{4e0a}\u{5927}\u{304d}\u{304f}\u{3067}\u{304d}\u{307e}\u{305b}\u{3093}\u{3002}",
    ),
    (
        "several",
        "Other terminals have the secretary's name. Close them to open the conversation here.",
        "\u{7a93}\u{53e3}\u{3068}\u{540c}\u{3058}\u{540d}\u{524d}\u{306e}\u{7aef}\u{672b}\u{304c}\u{307b}\u{304b}\u{306b}\u{3082}\u{3042}\u{308a}\u{307e}\u{3059}\u{3002}\u{305d}\u{308c}\u{3092}\u{9589}\u{3058}\u{308b}\u{3068}\u{3001}\u{3053}\u{3053}\u{3067}\u{4f1a}\u{8a71}\u{3092}\u{958b}\u{3051}\u{307e}\u{3059}\u{3002}",
    ),
];

/// The words sent before this Issue that do not depend on the secretary's terminal.
const KEPT: [(&str, &str, &str); 11] = [
    ("secretary", "Secretary", "\u{7a93}\u{53e3}"),
    ("sent_only", "Sent", "\u{9001}\u{4fe1}\u{6e08}\u{307f}"),
    (
        "sent",
        "Sent · the secretary is working",
        "\u{9001}\u{4fe1}\u{6e08}\u{307f}\u{30fb}\u{7a93}\u{53e3}\u{304c}\u{4f5c}\u{696d}\u{4e2d}",
    ),
    (
        "sent_text",
        "Sent: {text}",
        "\u{9001}\u{308a}\u{307e}\u{3057}\u{305f}: {text}",
    ),
    (
        "send_failed",
        "Not sent: {text}",
        "\u{9001}\u{308c}\u{307e}\u{305b}\u{3093}\u{3067}\u{3057}\u{305f}: {text}",
    ),
    (
        "open",
        "Open the conversation",
        "\u{4f1a}\u{8a71}\u{3092}\u{958b}\u{304f}",
    ),
    ("close", "Close", "\u{9589}\u{3058}\u{308b}"),
    (
        "size_quarter",
        "Quarter",
        "\u{30af}\u{30a9}\u{30fc}\u{30bf}\u{30fc}",
    ),
    ("size_half", "Half", "\u{30cf}\u{30fc}\u{30d5}"),
    ("size_whole", "Whole", "\u{5168}\u{4f53}"),
    (
        "in_terminal",
        "The conversation is in the terminal",
        "\u{4f1a}\u{8a71}\u{306f}\u{7aef}\u{672b}\u{3067}",
    ),
];

fn status(terminals: Value) -> Value {
    json!({
        "makibad": {"pid": 4242, "heartbeat_at": "2026-11-24T09:59:57.000Z",
                    "subscribed": true, "running": true},
        "organization": "makiba",
        "projects": [{"slug": "loom", "repo": "acme/loom"}],
        "runs": [],
        "terminals": terminals,
        "anomalies": [],
        "pending": [],
        "pr_watches": [],
        "pull_requests": [],
        "ranges": [],
        "belt": [],
        "next_work": null
    })
}

/// The files themselves, not `Words::get`: a row missing from ja.tsv would fall back silently.
#[test]
fn t1_each_table_has_one_row_of_each_new_word() {
    for lang in ["en", "ja"] {
        let p =
            Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("roles/locale/screen/{lang}.tsv"));
        let table = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        for (name, en, ja) in NEW {
            let key = format!("conv.{name}");
            let rows: Vec<&str> = table
                .lines()
                .filter_map(|l| l.split_once('\t'))
                .filter(|(k, _)| *k == key)
                .map(|(_, text)| text)
                .collect();
            let want = if lang == "ja" { ja } else { en };
            assert_eq!(rows, [want], "{lang}.tsv {key}");
        }
    }
}

#[test]
fn t2_the_model_sends_the_new_and_the_kept_words_in_every_state() {
    let secretary = |state: Value| {
        json!([{"role": "secretary", "name": "secretary", "state": state,
                "since": "2026-11-24T09:58:00.000Z"}])
    };
    let forms = [
        ("idle", secretary(json!("idle"))),
        ("working", secretary(json!("working"))),
        ("blocked", secretary(json!("blocked"))),
        ("unrecorded state", secretary(Value::Null)),
        ("no secretary", json!([])),
    ];
    for lang in ["en", "ja"] {
        for (form, terminals) in forms.clone() {
            let m = screen::model(&status(terminals), NOW_MS, &Words::new(lang));
            assert_eq!(
                m["conv"]["state"] == "no_secretary",
                form == "no secretary",
                "{lang} {form}: {}",
                m["conv"]
            );
            for (name, en, ja) in NEW.into_iter().chain(KEPT) {
                let want = if lang == "ja" { ja } else { en };
                assert_eq!(
                    m["conv"]["words"][name],
                    json!(want),
                    "{lang} {form}: conv.words.{name}"
                );
            }
            // The words that depend on the form are still sent.
            let words = m["conv"]["words"].as_object().unwrap();
            for name in ["state", "with_secretary", "where"] {
                assert!(words.contains_key(name), "{lang} {form}: conv.words.{name}");
            }
        }
    }
    assert_eq!(screen::INTERFACE, 2);
}
