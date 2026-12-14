//! Issue 1991: the rebuild reminder goes to the person, not to the secretary.
//!
//! Only the person can rebuild and restart makibad, yet the reminder woke the secretary. The gate
//! now holds the notice back for the person (the `build_behind` event stays), and the screen model
//! gives one row of how far the running build is behind, beside the running build's words.

use makiba::daemon::notify_gate::{self, Decision};
use makiba::screen::{self, Words};
use serde_json::{Value, json};

// The Japanese is written as escapes: tools/check_language.py allows none under tests/ outside
// tests/fixtures/i18n/.
const NOW_MS: i64 = 1_795_514_400_000;
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const TIP: &str = "89abcdef0123456789abcdef0123456789abcdef";

fn status(behind: Option<Value>) -> Value {
    let mut s = json!({"makibad": {"running": true, "can_upgrade": false, "version": "0.3.0",
                                   "build_commit": COMMIT,
                                   "heartbeat_at": "2026-11-24T10:00:00.000Z"}});
    if let Some(b) = behind {
        s["makibad"]["behind"] = b;
    }
    s
}

fn behind(src_changes: i64) -> Value {
    json!({"project": "p", "branch": "main", "tip": TIP, "landings": 3,
           "src_changes": src_changes})
}

fn model(status: &Value, lang: &str) -> Value {
    screen::model(status, NOW_MS, &Words::new(lang))
}

#[test]
fn the_gate_tells_the_person_only() {
    assert_eq!(
        notify_gate::decide("build_behind"),
        Decision {
            send: false,
            reason: "person_only"
        }
    );
}

#[test]
fn the_screen_names_how_far_the_build_is_behind_in_one_row() {
    let s = status(Some(behind(2)));
    assert_eq!(
        model(&s, "en")["behind_words"],
        json!(
            "main has 2 later changes to src/ than this build; rebuild and restart makiba to use \
             them"
        )
    );
    assert_eq!(
        model(&s, "ja")["behind_words"],
        json!(
            "main \u{306b}\u{306f}\u{3053}\u{306e}\u{30d3}\u{30eb}\u{30c9}\u{3088}\u{308a}\u{5f8c}\
             \u{306e} src/ \u{3078}\u{306e}\u{5909}\u{66f4}\u{304c} 2 \u{4ef6}\u{3042}\u{308a}\
             \u{307e}\u{3059}\u{3002}\u{4f7f}\u{3046}\u{306b}\u{306f} makiba \u{3092}\u{30d3}\
             \u{30eb}\u{30c9}\u{3057}\u{76f4}\u{3057}\u{3066}\u{518d}\u{8d77}\u{52d5}\u{3057}\
             \u{3066}\u{304f}\u{3060}\u{3055}\u{3044}\u{3002}"
        )
    );
}

#[test]
fn no_row_without_a_later_change_to_src() {
    for s in [
        status(Some(behind(0))),
        status(Some(Value::Null)),
        status(None),
    ] {
        let m = model(&s, "en");
        assert!(m.as_object().unwrap().contains_key("behind_words"), "{s}");
        assert_eq!(m["behind_words"], Value::Null, "{s}");
    }
}
