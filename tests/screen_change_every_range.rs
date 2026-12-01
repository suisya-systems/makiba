//! Issue 1180: `makiba screen model` sends the "Ask to change it" control (`ranges[].change`,
//! key `range.change`, with its words) on every range that has not ended, as the screen
//! (makiba-screen#6) draws the button there: a proposed, an active and a paused range carry it,
//! an ended range does not. A press sends a fixed line to the secretary, which the screen builds
//! from the range's number, so the control carries no line and no confirmation.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

/// The words of `range.change`: the English and the owner's Japanese, written as escapes
/// (tools/check_language.py allows no Japanese under tests/ outside tests/fixtures/i18n/).
fn change_words(lang: &str) -> &'static str {
    if lang == "ja" {
        "\u{5909}\u{66f4}\u{3092}\u{983c}\u{3080}"
    } else {
        "Ask to change it"
    }
}

fn range(id: i64, status: &str) -> Value {
    let ended_reason = if status == "ended" {
        json!("ended")
    } else {
        Value::Null
    };
    json!({"id": id, "project": "loom", "status": status, "ended_reason": ended_reason,
           "issues": [], "takes": null, "brief_head": "Brief.", "at_once": 2,
           "approval_mode": "human", "approves_under": "human", "replaces": null,
           "follow_ups": "inside", "design_ahead": false,
           "budget": {"tasks": 10, "hours": null, "fixes": 3},
           "used": {"tasks": 0, "hours": 0.0}, "approved_by": null, "approved_at": null,
           "approved_read_at": null, "read_id": 70 + id,
           "read_at": "2026-11-24T09:30:00.000Z", "read_complete": true, "skipped": [],
           "candidates": [], "items": [], "places": {}, "stops": [], "stops_taken": {}})
}

/// A status with one range of each status: proposed (51), active (52), paused (53), ended (54).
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
        "ranges": [
            range(51, "proposed"),
            range(52, "active"),
            range(53, "paused"),
            range(54, "ended"),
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

#[test]
fn every_range_not_ended_carries_ask_to_change_it_with_its_words() {
    for lang in ["en", "ja"] {
        let w = Words::new(lang);
        assert_eq!(w.get("range.change"), change_words(lang), "{lang} table");
        let m = screen::model(&status(), NOW_MS, &w);

        for (id, status) in [(51, "proposed"), (52, "active"), (53, "paused")] {
            let r = range_of(&m, id);
            assert_eq!(r["status"], status, "{lang} range {id}");
            let ch = &r["change"];
            assert_eq!(
                ch["key"], "range.change",
                "{lang} {status} range {id}: {ch}"
            );
            assert_eq!(
                ch["words"],
                json!(change_words(lang)),
                "{lang} {status} range {id}: {ch}"
            );
            assert_ne!(
                ch["words"],
                json!("range.change"),
                "{lang} {status} range {id}: sent as its record name"
            );
            assert_eq!(ch["line"], Value::Null, "{lang} {status} range {id}: {ch}");
            assert_eq!(
                ch["confirm"],
                Value::Null,
                "{lang} {status} range {id}: {ch}"
            );
        }

        let ended = range_of(&m, 54);
        assert_eq!(ended["status"], "ended", "{lang}");
        assert_eq!(
            ended["change"],
            Value::Null,
            "{lang}: an ended range has nothing to change"
        );
    }
}
