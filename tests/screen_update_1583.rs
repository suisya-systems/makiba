//! Issue 1583: the screen model offers the update of makiba, only while a `makibad` that can do it
//! runs, names the running build in every model, and `confirmed` gives the line of the update
//! only for what was typed exactly.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

// The Japanese of Issue 1583 is written as escapes: tools/check_language.py allows none under
// tests/ outside tests/fixtures/i18n/.
const NOW_MS: i64 = 1_795_514_400_000;
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn status(running: bool, can_upgrade: bool, version: Value, commit: Value) -> Value {
    json!({"makibad": {"running": running, "can_upgrade": can_upgrade, "version": version,
                       "build_commit": commit, "heartbeat_at": "2026-11-24T10:00:00.000Z"}})
}

fn model(status: &Value, lang: &str) -> Value {
    screen::model(status, NOW_MS, &Words::new(lang))
}

#[test]
fn the_model_offers_the_update_in_both_languages() {
    let s = status(true, true, json!("0.3.0"), json!(COMMIT));
    let en = model(&s, "en");
    assert_eq!(
        en["update"],
        json!({
            "key": "update.latest",
            "words": {
                "button": "Update to the latest release",
                "confirm": "makiba shuts down and starts again. Work in progress pauses, then resumes.",
                "type_words": "Type latest to update.",
                "cancel": "Cancel",
                "send": "Update now",
                "running": "Updating makiba…",
                "done": "Update finished.",
                "failed": "Update failed:",
                "check_failed": "Could not check what you typed:",
                "mismatch": "What you typed is not latest: nothing was done.",
            },
            "now_words": "Current version: 0.3.0",
            "next_words": null,
            "confirm": {"act": "update", "id": "latest"},
        })
    );
    assert_eq!(en["build_words"], "0.3.0 (0123456789ab)");
    let ja = model(&s, "ja");
    assert_eq!(
        ja["update"]["words"],
        json!({
            "button": "\u{6700}\u{65b0}\u{30ea}\u{30ea}\u{30fc}\u{30b9}\u{306b}\u{66f4}\u{65b0}",
            "confirm": "makiba \u{306f}\u{3044}\u{3063}\u{305f}\u{3093}\u{7d42}\u{4e86}\u{3057}\u{3066}\u{8d77}\u{52d5}\u{3057}\u{76f4}\u{3057}\u{307e}\u{3059}。\u{9032}\u{884c}\u{4e2d}\u{306e}\u{4f5c}\u{696d}\u{306f}\u{4e00}\u{6642}\u{4e2d}\u{65ad}\u{3057}、\u{305d}\u{306e}\u{3042}\u{3068}\u{518d}\u{958b}\u{3057}\u{307e}\u{3059}。",
            "type_words": "\u{66f4}\u{65b0}\u{3059}\u{308b}\u{306b}\u{306f} latest \u{3068}\u{5165}\u{529b}\u{3057}\u{3066}\u{304f}\u{3060}\u{3055}\u{3044}。",
            "cancel": "\u{30ad}\u{30e3}\u{30f3}\u{30bb}\u{30eb}",
            "send": "\u{4eca}\u{3059}\u{3050}\u{66f4}\u{65b0}",
            "running": "makiba \u{3092}\u{66f4}\u{65b0}\u{3057}\u{3066}\u{3044}\u{307e}\u{3059}…",
            "done": "\u{66f4}\u{65b0}\u{304c}\u{5b8c}\u{4e86}\u{3057}\u{307e}\u{3057}\u{305f}。",
            "failed": "\u{66f4}\u{65b0}\u{3067}\u{304d}\u{307e}\u{305b}\u{3093}\u{3067}\u{3057}\u{305f}:",
            "check_failed": "\u{5165}\u{529b}\u{3092}\u{78ba}\u{8a8d}\u{3067}\u{304d}\u{307e}\u{305b}\u{3093}\u{3067}\u{3057}\u{305f}:",
            "mismatch": "\u{5165}\u{529b}\u{304c} latest \u{3068}\u{9055}\u{3046}\u{305f}\u{3081}、\u{4f55}\u{3082}\u{3057}\u{3066}\u{3044}\u{307e}\u{305b}\u{3093}。",
        })
    );
    assert_eq!(
        ja["update"]["now_words"],
        "\u{73fe}\u{5728}\u{306e}\u{30d0}\u{30fc}\u{30b8}\u{30e7}\u{30f3}: 0.3.0"
    );
    for lang in ["en", "ja"] {
        assert!(Words::keys(lang).contains(&"update.next"), "{lang}");
    }
}

#[test]
fn nothing_is_offered_without_a_running_makibad_that_can() {
    for s in [
        status(false, true, json!("0.3.0"), json!(COMMIT)),
        status(true, false, json!("0.3.0"), json!(COMMIT)),
        status(true, false, Value::Null, json!(COMMIT)),
        json!({}),
    ] {
        let m = model(&s, "en");
        assert!(m.as_object().unwrap().contains_key("update"), "{s}");
        assert_eq!(m["update"], Value::Null, "{s}");
        assert!(m.as_object().unwrap().contains_key("build_words"), "{s}");
    }
    let no_commit = status(true, false, json!("0.3.0"), Value::Null);
    assert_eq!(model(&no_commit, "en")["build_words"], "0.3.0");
    let no_version = status(true, false, Value::Null, json!(COMMIT));
    assert_eq!(model(&no_version, "en")["build_words"], Value::Null);
}

#[test]
fn the_line_is_given_only_for_the_id_typed_exactly() {
    let line = |id: &str, typed: &str| {
        screen::confirmed(
            &json!({"key": "update.latest", "confirm": {"act": "update", "id": id}}),
            typed,
        )
    };
    assert_eq!(line("latest", "latest"), "makiba upgrade");
    assert_eq!(line("1.2.3", "1.2.3"), "makiba upgrade --version 1.2.3");
    for (id, typed) in [
        ("latest", "Latest"),
        ("latest", "latest "),
        ("latest", ""),
        ("1.2.3", "latest"),
    ] {
        assert_eq!(line(id, typed), Value::Null, "{id:?} {typed:?}");
    }
    // Nothing but a version or `latest` goes into the line.
    for id in [
        "1.2",
        "1.2.3.4",
        "v1.2.3",
        "1.2.x",
        "1..3",
        "1.2.3; rm -rf /",
        "--help",
        "",
    ] {
        assert_eq!(line(id, id), Value::Null, "{id:?}");
    }
}
