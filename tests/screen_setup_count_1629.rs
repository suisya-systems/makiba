//! Issue 1629: a prepared repository that waits for the person's approval (`model.setups` with an
//! approval) is counted in "needs you", in the top number and in its project's entry, and its card
//! carries the `row` that holds the tag's words. One that cannot be approved is counted nowhere.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;
const AT: &str = "2026-11-24T09:00:00.000Z";

/// The Japanese as escapes: tools/check_language.py allows no Japanese under tests/.
const JA_TAG: &str = "\u{5224}\u{65ad}\u{5f85}\u{3061}";
const JA_COUNT: &str = "\u{5224}\u{65ad}\u{5f85}\u{3061} {n}";

/// (language, the tag, the top number, a project's entry).
const LANGS: [(&str, &str, &str, &str); 2] = [
    ("en", "needs you", "Needs you {n}", "{n} need you"),
    ("ja", JA_TAG, JA_COUNT, JA_COUNT),
];

fn filled(template: &str, n: usize) -> Value {
    json!(template.replace("{n}", &n.to_string()))
}

/// A kept proposal as `daemon::door::setups` gives it.
fn setup(repo: &str, slug: Value, blocked: Value) -> Value {
    let register = !slug.is_null();
    json!({"repo": repo, "slug": slug, "slug_why": null, "read": 7, "register": register,
           "ci_reported": false, "add_owner": true, "owners_read": "", "hosts_read": "",
           "hosts": [], "notes": [], "blocked": blocked})
}

fn status(setups: Vec<Value>, pending: Vec<Value>) -> Value {
    json!({
        "makibad": {"pid": 4242, "heartbeat_at": AT, "subscribed": true, "running": true},
        "organization": "makiba",
        "projects": [{"slug": "loom", "repo": "example-org/loom"}],
        "runs": [{"task_id": "t-1", "project": "loom", "status": "in_use"}],
        "terminals": [], "anomalies": [], "pull_requests": [],
        "ranges": [], "pending": pending, "next_work": null, "setups": setups,
    })
}

/// An escalated question of `loom`.
fn question() -> Value {
    json!({"id": 3, "task_id": "t-1", "kind": "question",
           "question": "Go on?", "status": "escalated", "created_at": AT, "context": {}})
}

fn model(s: &Value, lang: &str) -> Value {
    screen::model(s, NOW_MS, &Words::new(lang))
}

fn check_top(m: &Value, words: &str, count: usize, places: &[&str]) {
    let top = &m["top"];
    assert_eq!(top["needs_you"], count, "{top}");
    assert_eq!(top["needs_you_in"], json!(places), "{top}");
    assert_eq!(top["words"]["needs_you"], filled(words, count), "{top}");
    assert_eq!(top["tiles"][0]["key"], "needs_you", "{top}");
    assert_eq!(top["tiles"][0]["count"], count, "{top}");
}

#[test]
fn a1_a_repository_to_approve_is_counted_at_the_top() {
    let s = status(
        vec![setup("example-org/weft", json!("weft"), Value::Null)],
        vec![],
    );
    for (lang, _, top, _) in LANGS {
        let m = model(&s, lang);
        check_top(&m, top, 1, &["weft"]);
        // Not registered yet: no entry of `projects` is made for it.
        let slugs: Vec<&Value> = m["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| &p["slug"])
            .collect();
        assert_eq!(slugs, [&json!("loom")], "{lang}");
    }
}

#[test]
fn a2_a_registered_projects_entry_counts_it() {
    let waiting = setup("example-org/loom", json!("loom"), Value::Null);
    for (pending, count) in [(vec![], 1), (vec![question()], 2)] {
        let s = status(vec![waiting.clone()], pending);
        for (lang, _, top, entry) in LANGS {
            let m = model(&s, lang);
            check_top(&m, top, count, &["loom"]);
            let p = &m["projects"][0];
            assert_eq!(p["state_words"], filled(entry, count), "{lang}: {p}");
            assert_eq!(
                p["line"],
                json!({"name": "loom", "count": count, "state": "needs_you",
                       "state_words": filled(entry, count)}),
                "{lang}"
            );
        }
    }
}

#[test]
fn a3_one_that_cannot_be_approved_is_counted_nowhere_and_has_no_tag() {
    let s = status(
        vec![
            setup("example-org/loom", json!("loom"), json!("changed")),
            setup("example-org/weft", json!("weft"), json!("fetching")),
            setup("example-org/harbor", Value::Null, Value::Null),
        ],
        vec![],
    );
    for (lang, _, top, _) in LANGS {
        let m = model(&s, lang);
        check_top(&m, top, 0, &[]);
        assert_eq!(m["projects"][0]["state_words"], Value::Null, "{lang}");
        let cards = m["setups"].as_array().unwrap();
        assert_eq!(cards.len(), 3, "{lang}");
        for card in cards {
            assert_eq!(card["approve"], Value::Null, "{lang}: {card}");
            assert_eq!(
                card["row"],
                json!({"title": card["repo"], "detail": card["slug"], "state": null,
                       "state_words": null, "age_words": null, "bar": null}),
                "{lang}"
            );
        }
    }
}

#[test]
fn a4_the_card_to_approve_carries_its_tag() {
    let s = status(
        vec![setup("example-org/weft", json!("weft"), Value::Null)],
        vec![],
    );
    for (lang, tag, _, _) in LANGS {
        let m = model(&s, lang);
        let card = &m["setups"][0];
        assert!(card["approve"].is_object(), "{lang}: {card}");
        assert_eq!(
            card["row"],
            json!({"title": "example-org/weft", "detail": "weft", "state": "needs_you",
                   "state_words": tag, "age_words": null, "bar": null}),
            "{lang}"
        );
    }
}
