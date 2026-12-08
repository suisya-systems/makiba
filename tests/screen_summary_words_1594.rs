//! Declared test of Issue 1594: the button that folds an entry's summary reads a word of one row
//! of roles/locale/screen/{en,ja}.tsv (`summary.open`), and `makiba screen model` sends it in the
//! model's language as `summary_words.open`.

use makiba::screen::{self, Words};
use serde_json::{Value, json};
use std::path::Path;

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

/// Each language and its word. The Japanese is written as escapes: tools/check_language.py
/// allows no Japanese under tests/ outside tests/fixtures/i18n/.
const WORDS: [(&str, &str); 2] = [("en", "Summary"), ("ja", "\u{6982}\u{8981}")];

fn status() -> Value {
    json!({
        "makibad": {"pid": 4242, "heartbeat_at": "2026-11-24T09:59:57.000Z",
                    "subscribed": true, "running": true},
        "organization": "makiba",
        "projects": [{"slug": "loom", "repo": "acme/loom"}],
        "runs": [],
        "terminals": [],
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
fn t1_each_table_has_one_row_of_the_word() {
    for (lang, word) in WORDS {
        let p =
            Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("roles/locale/screen/{lang}.tsv"));
        let table = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        let rows: Vec<&str> = table
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .filter(|(k, _)| *k == "summary.open")
            .map(|(_, text)| text)
            .collect();
        assert_eq!(rows, [word], "{lang}.tsv summary.open");
    }
}

#[test]
fn t2_the_model_sends_the_word_in_its_language() {
    for (lang, word) in WORDS {
        let m = screen::model(&status(), NOW_MS, &Words::new(lang));
        assert_eq!(m["summary_words"], json!({"open": word}), "{lang}");
    }
}
