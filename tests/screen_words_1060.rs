//! Issue 1060: the screen names the anomaly `holding_unreadable` (Issue 726) as it names the other
//! rules: its row in the band of the whole organization carries the words of
//! `fail.unreadable_folder` in the model's language, not the bare rule name, and its control
//! "Ask the secretary to look" carries the fixed sentence naming the rule. The texts are the
//! owner's (pending entry 404).

use makiba::screen::{self, Words};
use serde_json::{Value, json};

const SCREEN_MD: &str = include_str!("../docs/design/screen.md");
const EN_TSV: &str = include_str!("../roles/locale/screen/en.tsv");
const JA_TSV: &str = include_str!("../roles/locale/screen/ja.tsv");

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

const KEY: &str = "fail.unreadable_folder";
const RULE: &str = "holding_unreadable";
const EN: &str = "cannot read a folder of files it is deleting";
/// The owner's Japanese, written as escapes: tools/check_language.py allows no Japanese under
/// tests/ outside tests/fixtures/i18n/.
const JA: &str = "\u{524a}\u{9664}\u{4e2d}\u{306e}\u{30d5}\u{30a1}\u{30a4}\u{30eb}\u{3092}\u{7f6e}\u{304f}\u{30d5}\u{30a9}\u{30eb}\u{30c0}\u{3092}\u{8aad}\u{307f}\u{53d6}\u{308c}\u{306a}\u{3044}";

/// A status with one open `holding_unreadable` (its `task_id` null, as the emptier raises it).
fn status() -> Value {
    json!({
        "makibad": {"pid": 4242, "heartbeat_at": "2026-11-24T09:59:57.000Z",
                    "subscribed": true, "running": true},
        "merge_approval_mode": "human",
        "merge_approval_mode_here": "human",
        "organization": "makiba",
        "projects": [],
        "runs": [],
        "terminals": [{"role": "secretary", "name": "secretary", "state": "idle",
                       "since": "2026-11-24T09:58:00.000Z"}],
        "anomalies": [{"task_id": null, "rule": RULE,
                       "since": "2026-11-24T09:30:00.000Z", "notice": null}],
        "pending": [],
        "pr_watches": [],
        "pull_requests": [],
        "ranges": [],
        "belt": [],
        "next_work": null
    })
}

/// The one row of the band of the whole organization, in the language `lang`.
fn band_row(lang: &str) -> Value {
    let m = screen::model(&status(), NOW_MS, &Words::new(lang));
    let rows = m["band"]["rows"].as_array().expect("band rows").clone();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["kind"], RULE);
    rows[0].clone()
}

#[test]
fn t1_the_row_has_its_english_words_and_the_fixed_sentence() {
    let row = band_row("en");
    assert_eq!(row["words"], EN, "{row}");
    let look = row["controls"]
        .as_array()
        .expect("controls")
        .iter()
        .find(|c| c["key"] == "act.ask_look")
        .expect("the control act.ask_look")
        .clone();
    assert_eq!(
        look["line"], "makiba send secretary 'Please look at holding_unreadable.'",
        "{look}"
    );
}

#[test]
fn t2_the_row_has_its_japanese_words() {
    assert_eq!(band_row("ja")["words"], JA);
}

#[test]
fn t3_the_key_has_a_row_in_both_tables_and_in_screen_md() {
    let start = SCREEN_MD
        .find("### 2.4 The words on the screen")
        .expect("screen.md has section 2.4");
    let end = start
        + SCREEN_MD[start..]
            .find("### 2.5")
            .expect("screen.md has section 2.5 after 2.4");
    let row = format!("| `{KEY}` | {EN} |");
    assert!(
        SCREEN_MD[start..end].contains(&row),
        "no row {row} in screen.md section 2.4"
    );
    assert!(
        EN_TSV.lines().any(|l| l == format!("{KEY}\t{EN}")),
        "no {KEY} in en.tsv"
    );
    assert!(
        JA_TSV.lines().any(|l| l == format!("{KEY}\t{JA}")),
        "no {KEY} in ja.tsv"
    );
}
