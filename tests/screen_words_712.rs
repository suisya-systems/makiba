//! Issue 712: the left-out kind `goal_clause_unreadable` (Issue 684) gets a screen word,
//! `notready.goal_unreadable`, and `notready.unreadable` gets its Japanese. The texts are the
//! owner's (questions W1 and W2, answered on 2026-11-30). Without a word the screen shows the raw
//! kind.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

const SCREEN_MD: &str = include_str!("../docs/design/screen.md");

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

/// The keys with the owner's English and Japanese. The Japanese is written as escapes:
/// tools/check_language.py allows no Japanese under tests/ outside tests/fixtures/i18n/.
const WORDS: [(&str, &str, &str); 2] = [
    (
        "notready.goal_unreadable",
        "Its goal line is not written in a form that can be read",
        "\u{30b4}\u{30fc}\u{30eb}\u{306e}\u{66f8}\u{304d}\u{65b9}\u{304c}\u{9593}\u{9055}\u{3063}\u{3066}\u{3044}\u{308b}",
    ),
    (
        "notready.unreadable",
        "A line naming what it waits for names no Issue",
        "\u{5f85}\u{3061}\u{5148}\u{306e}\u{66f8}\u{304d}\u{65b9}\u{304c}\u{9593}\u{9055}\u{3063}\u{3066}\u{3044}\u{308b}",
    ),
];

/// A status whose last check left out one Issue with `kind`.
fn status_leaving_out(kind: &str) -> Value {
    json!({
        "makibad": {"pid": 4242, "heartbeat_at": "2026-11-24T09:59:57.000Z",
                    "subscribed": true, "running": true},
        "merge_approval_mode": "human",
        "merge_approval_mode_here": "human",
        "organization": "makiba",
        "projects": [{"slug": "loom", "repo": "acme/loom", "default_branch": "main",
                      "network_hosts": "",
                      "goal_ledger": {"state": "ok", "clauses": 3, "placed_at": null,
                                      "placed_by": null}}],
        "runs": [],
        "terminals": [{"role": "secretary", "name": "secretary", "state": "idle",
                       "since": "2026-11-24T09:58:00.000Z"}],
        "anomalies": [],
        "pending": [],
        "pr_watches": [],
        "pull_requests": [],
        "ranges": [],
        "belt": [],
        "next_work": {"scan_id": 900, "scanned_at": "2026-11-24T09:41:00.000Z",
                      "trigger": "run_closed", "status": "no_candidates", "error": null,
                      "candidate_count": 0, "input_truncated": "", "candidates": [],
                      "candidates_not_recorded": 0,
                      "left_out": [{"project": "loom", "repo": "acme/loom", "issue": 40,
                                    "title": "Held 40", "kind": kind,
                                    "reason": "goal clause not in the form"}],
                      "left_out_not_recorded": 0}
    })
}

fn not_ready_words(lang: &str, kind: &str) -> Value {
    let m = screen::model(&status_leaving_out(kind), NOW_MS, &Words::new(lang));
    let rows = m["ready"]["not_ready"].as_array().expect("not_ready rows");
    assert_eq!(rows.len(), 1, "one not-ready row in {m}");
    rows[0]["words"].clone()
}

#[test]
fn t1_each_key_has_the_owners_english_and_japanese() {
    let en = Words::new("en");
    let ja = Words::new("ja");
    for (key, want_en, want_ja) in WORDS {
        assert_eq!(en.get(key), want_en, "English of {key}");
        assert_eq!(ja.get(key), want_ja, "Japanese of {key}");
    }
}

#[test]
fn t2_a_goal_clause_unreadable_entry_is_shown_by_its_word_not_its_kind() {
    let (_, en, ja) = WORDS[0];
    assert_eq!(not_ready_words("en", "goal_clause_unreadable"), en);
    assert_eq!(not_ready_words("ja", "goal_clause_unreadable"), ja);
    let (_, en, ja) = WORDS[1];
    assert_eq!(not_ready_words("en", "dependency_unreadable"), en);
    assert_eq!(not_ready_words("ja", "dependency_unreadable"), ja);
}

#[test]
fn t3_screen_md_section_2_4_has_a_row_for_each_key() {
    let start = SCREEN_MD
        .find("### 2.4")
        .expect("screen.md has section 2.4");
    let end = start
        + SCREEN_MD[start..]
            .find("### 2.5")
            .expect("screen.md has section 2.5 after 2.4");
    let section = &SCREEN_MD[start..end];
    for (key, want_en, _) in WORDS {
        let row = format!("| `{key}` | {want_en} |");
        assert!(
            section.lines().any(|l| l.starts_with(&row)),
            "no row {row} in screen.md section 2.4"
        );
    }
}
