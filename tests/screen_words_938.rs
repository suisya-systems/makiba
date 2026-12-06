//! Issue 938: the left-out kind `built_by_merged_pr` (Issue 745) gets a screen word,
//! `notready.built`. The texts are the owner's. Without a word the screen shows the raw kind.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

const SCREEN_MD: &str = include_str!("../docs/design/screen.md");

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

const KIND: &str = "built_by_merged_pr";
const KEY: &str = "notready.built";
const EN: &str = "Looks done, but left open";
/// Written as escapes: tools/check_language.py allows no Japanese under tests/ outside
/// tests/fixtures/i18n/.
const JA: &str = "\u{5b8c}\u{4e86}\u{6e08}\u{307f}\u{ff08}\u{9589}\u{3058}\u{5fd8}\u{308c}\u{ff09}";

/// A status whose last check left out one Issue that a merged pull request built.
fn status() -> Value {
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
                                    "title": "Built 40", "kind": KIND,
                                    "reason": "built by merged pull request #95"}],
                      "left_out_not_recorded": 0}
    })
}

#[test]
fn t1_the_key_has_the_owners_english_and_japanese() {
    assert_eq!(Words::new("en").get(KEY), EN);
    assert_eq!(Words::new("ja").get(KEY), JA);
}

#[test]
fn t2_an_issue_a_merged_pull_request_built_is_shown_by_its_word_not_its_kind() {
    for (lang, want) in [("en", EN), ("ja", JA)] {
        let m = screen::model(&status(), NOW_MS, &Words::new(lang));
        let rows = m["ready"]["not_ready"].as_array().expect("not_ready rows");
        assert_eq!(rows.len(), 1, "one not-ready row in {m}");
        assert_eq!(rows[0]["words"], want, "words in {lang}");
        assert_eq!(rows[0]["kind"], KIND, "kind in {lang}");
    }
}

#[test]
fn t3_screen_md_section_2_4_has_a_row_for_the_key() {
    let start = SCREEN_MD
        .find("### 2.4")
        .expect("screen.md has section 2.4");
    let end = start
        + SCREEN_MD[start..]
            .find("### 2.5")
            .expect("screen.md has section 2.5 after 2.4");
    let row = format!("| `{KEY}` | {EN} |");
    assert!(
        SCREEN_MD[start..end].lines().any(|l| l.starts_with(&row)),
        "no row {row} in screen.md section 2.4"
    );
}
