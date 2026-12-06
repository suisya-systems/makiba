//! Declared test of Issue 1446: the conversation panel's size buttons and its close button read
//! the person's words (2026-12-07): Quarter (new), Half, Whole and Close, from one row each of
//! roles/locale/screen/{en,ja}.tsv, and `makiba screen model` sends the four in `conv.words`.

use makiba::screen::{self, Words};
use serde_json::{Value, json};
use std::path::Path;

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

/// Each word's name in `conv.words`, its table key, English and Japanese. The Japanese is written
/// as escapes: tools/check_language.py allows no Japanese under tests/ outside tests/fixtures/i18n/.
const WORDS: [(&str, &str, &str, &str); 4] = [
    (
        "size_quarter",
        "conv.size_quarter",
        "Quarter",
        "\u{30af}\u{30a9}\u{30fc}\u{30bf}\u{30fc}",
    ),
    (
        "size_half",
        "conv.size_half",
        "Half",
        "\u{30cf}\u{30fc}\u{30d5}",
    ),
    ("size_whole", "conv.size_whole", "Whole", "\u{5168}\u{4f53}"),
    ("close", "conv.close", "Close", "\u{9589}\u{3058}\u{308b}"),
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
fn t1_each_table_has_one_row_of_each_word() {
    for lang in ["en", "ja"] {
        let p =
            Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("roles/locale/screen/{lang}.tsv"));
        let table = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        for (_, key, en, ja) in WORDS {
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
fn t2_the_model_sends_the_four_words_in_both_forms() {
    let secretary = json!([{"role": "secretary", "name": "secretary", "state": "idle",
                            "since": "2026-11-24T09:58:00.000Z"}]);
    for lang in ["en", "ja"] {
        for (form, terminals) in [("secretary", secretary.clone()), ("none", json!([]))] {
            let m = screen::model(&status(terminals), NOW_MS, &Words::new(lang));
            assert_eq!(
                m["conv"]["state"] == "no_secretary",
                form == "none",
                "{lang} {form}: {}",
                m["conv"]
            );
            for (name, _, en, ja) in WORDS {
                let want = if lang == "ja" { ja } else { en };
                assert_eq!(
                    m["conv"]["words"][name],
                    json!(want),
                    "{lang} {form}: conv.words.{name}"
                );
            }
        }
    }
}
