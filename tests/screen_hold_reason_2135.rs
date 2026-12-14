//! Issue 2135: a pull request held until lifted shows the hold's reason on the screen.
//!
//! The screen model is built from a `status --json` with one open pull request and its hold. A
//! hold that ends only by a lift says the reason as written, in one line, cut to its first 120
//! characters, in English and Japanese. A hold that ends on a pull request, an Issue or an answer
//! keeps its words.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

const NOW: i64 = 1_797_000_000_000;

/// The detail of the held pull request's row in `language`.
fn detail(reason: Value, ends: Value, language: &str) -> String {
    let status = json!({
        "makibad": {"running": true, "heartbeat_at": "2026-12-14T00:00:00.000Z"},
        "projects": [{"slug": "p2135", "repo": "o/p2135"}],
        "runs": [], "terminals": [], "anomalies": [], "pending": [],
        "pull_requests": [{
            "repo": "o/p2135", "pr": 5, "task_id": "a", "title": "T",
            "head_oid": "5555555555555555555555555555555555555555", "ci": "passed",
            "state": "open", "merged_via": null, "merged_by": null, "merge_state": "blocked",
            "merge_order": [], "at_test_commit": false, "waiting": null,
            "hold": {"event_id": 9, "by": "secretary", "reason": reason, "ends": ends},
        }],
        "next_work": null, "ranges": []
    });
    let model = screen::model(&status, NOW, &Words::new(language));
    model["pull_requests"][0]["row"]["detail"]
        .as_str()
        .unwrap_or_else(|| panic!("no row detail: {model}"))
        .to_string()
}

fn lift(reason: Value, language: &str) -> String {
    detail(reason, json!({"kind": "lift"}), language)
}

/// The words of a hold until lifted, before its reason.
const HELD: [(&str, &str); 2] = [
    ("en", "held until lifted"),
    (
        "ja",
        "\u{89e3}\u{9664}\u{307e}\u{3067}\u{4fdd}\u{7559}\u{4e2d}",
    ),
];

#[test]
fn a_hold_until_lifted_says_its_reason_as_written() {
    // A reason in each language is shown as it is under both.
    for reason in [
        "waiting for a re-check on the host",
        "\u{30db}\u{30b9}\u{30c8}\u{3067}\u{306e}\u{518d}\u{78ba}\u{8a8d}\u{5f85}\u{3061}",
    ] {
        for (language, held) in HELD {
            let d = lift(json!(reason), language);
            assert!(d.ends_with(&format!("{held}: {reason}")), "{d}");
        }
    }
}

#[test]
fn the_reason_is_one_line() {
    for (language, held) in HELD {
        let d = lift(json!("  first line\r\nsecond\tline\n\nthird  "), language);
        assert!(
            d.ends_with(&format!("{held}: first line second line third")),
            "{d}"
        );
    }
}

#[test]
fn a_long_reason_is_cut_by_characters() {
    // Three bytes a character: a cut by bytes would differ, or panic.
    let whole = "\u{3042}".repeat(120);
    for (language, held) in HELD {
        let d = lift(json!(whole), language);
        assert!(d.ends_with(&format!("{held}: {whole}")), "{d}");

        let d = lift(json!(format!("{whole}\u{3044}")), language);
        assert!(d.ends_with(&format!("{held}: {whole}\u{2026}")), "{d}");
    }
}

#[test]
fn a_hold_with_no_reason_keeps_its_words() {
    for reason in [Value::Null, json!(""), json!(" \n ")] {
        for (language, held) in HELD {
            let d = lift(reason.clone(), language);
            assert!(d.ends_with(held), "{d}");
        }
    }
}

#[test]
fn a_hold_that_ends_on_something_else_says_no_reason() {
    for kind in ["pr", "issue", "answer", "answered_no"] {
        for (language, _) in HELD {
            let d = detail(
                json!("the reason text"),
                json!({"kind": kind, "number": 7}),
                language,
            );
            assert!(d.contains('7'), "{kind}: {d}");
            assert!(!d.contains("the reason text"), "{kind}: {d}");
        }
    }
}
