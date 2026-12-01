//! Issue 1181: on a Japanese screen the secretary's line gives its heading (`conv.secretary`)
//! and its place (`conv.where`) in Japanese, not in English. Both forms of the line are read:
//! with the secretary's terminal row and with none. The English stays as it was.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

/// The owner's Japanese, written as escapes: tools/check_language.py allows no Japanese under
/// tests/ outside tests/fixtures/i18n/.
const JA_SECRETARY: &str = "\u{7a93}\u{53e3}";
const JA_WHERE: &str = "\u{7aef}\u{672b} secretary";

fn status(terminals: Value) -> Value {
    json!({
        "makibad": {"pid": 4242, "heartbeat_at": "2026-11-24T09:59:57.000Z",
                    "subscribed": true, "running": true},
        "merge_approval_mode": "human",
        "merge_approval_mode_here": "human",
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

fn with_secretary() -> Value {
    status(
        json!([{"role": "secretary", "name": "secretary", "state": "idle",
                   "since": "2026-11-24T09:58:00.000Z"}]),
    )
}

fn without_secretary() -> Value {
    status(json!([{"role": "worker", "name": "w-r-1", "state": "idle",
                   "since": "2026-11-24T09:57:00.000Z"}]))
}

fn conv(st: &Value, lang: &str) -> Value {
    screen::model(st, NOW_MS, &Words::new(lang))["conv"].clone()
}

#[test]
fn the_japanese_model_gives_the_secretarys_heading_and_place_in_japanese() {
    let c = conv(&with_secretary(), "ja");
    assert_eq!(c["state"], "ordinary", "{c}");
    assert_eq!(c["words"]["secretary"], JA_SECRETARY, "{c}");
    assert_eq!(c["words"]["where"], JA_WHERE, "{c}");

    let c = conv(&without_secretary(), "ja");
    assert_eq!(c["state"], "no_secretary", "{c}");
    assert_eq!(c["words"]["secretary"], JA_SECRETARY, "{c}");
    assert_eq!(c["words"]["where"], Value::Null, "{c}");
}

#[test]
fn the_english_model_keeps_its_words() {
    let c = conv(&with_secretary(), "en");
    assert_eq!(c["words"]["secretary"], "Secretary", "{c}");
    assert_eq!(c["words"]["where"], "terminal secretary", "{c}");

    let c = conv(&without_secretary(), "en");
    assert_eq!(c["words"]["secretary"], "Secretary", "{c}");
    assert_eq!(c["words"]["where"], Value::Null, "{c}");
}
