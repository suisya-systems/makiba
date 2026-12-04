//! Issue 1216: a range's budget line says what it counts. `budget_words` names the budget
//! (`ranges[].used.counted` of `ranges[].budget.tasks`), and a new field `total_words` gives every
//! task of the range (`ranges[].used.tasks`, follow-ups included), on the range card and on the
//! project entry, so a budget of "3 of 3" cannot hide five tasks. The words are the owner's
//! (pending entry 395, 2026-12-04).

use makiba::screen::{self, Words};
use serde_json::{Value, json};

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;
const AT: &str = "2026-11-24T09:00:00.000Z";

fn item(issue: i64) -> Value {
    json!({"issue": issue, "title": format!("Issue {issue}"), "place": "not_in", "since": AT,
           "task_id": null, "pr": null, "pr_title": null})
}

/// Two projects: `loom` with an active range whose follow-ups ran beyond its budget (budget 3,
/// 2 counted, 5 tasks in all), `harbor` with a proposed range whose budget (4) differs from its
/// Issue count (3) and that has no task yet.
fn status() -> Value {
    json!({
        "makibad": {"pid": 4242, "heartbeat_at": AT, "subscribed": true, "running": true},
        "organization": "makiba",
        "projects": [{"slug": "harbor", "repo": "acme/harbor"},
                     {"slug": "loom", "repo": "acme/loom"}],
        "runs": [], "terminals": [], "anomalies": [], "pending": [], "pull_requests": [],
        "ranges": [
            {"id": 83, "project": "loom", "status": "active", "items": [], "places": {},
             "approved_at": AT, "budget": {"tasks": 3, "fixes": 3},
             "used": {"tasks": 5, "counted": 2}},
            {"id": 86, "project": "harbor", "status": "proposed",
             "items": [item(1), item(2), item(3)], "places": {"not_in": 3},
             "approved_at": null, "budget": {"tasks": 4, "fixes": 3},
             "used": {"tasks": 0, "counted": 0}},
        ],
        "next_work": null,
    })
}

fn find<'a>(list: &'a Value, key: &str, val: Value) -> &'a Value {
    list.as_array()
        .unwrap_or_else(|| panic!("not a list: {list}"))
        .iter()
        .find(|v| v[key] == val)
        .unwrap_or_else(|| panic!("no {key} = {val} in {list}"))
}

/// The words of each range in `lang`: (budget of 83, total of 83, budget of 86).
fn check(lang: &str, budget_83: &str, total_83: &str, budget_86: &str) {
    let m = screen::model(&status(), NOW_MS, &Words::new(lang));
    let r83 = find(&m["ranges"], "id", json!(83));
    assert_eq!(
        r83["budget_words"],
        json!(budget_83),
        "{lang}: range 83: {r83}"
    );
    assert_eq!(
        r83["total_words"],
        json!(total_83),
        "{lang}: range 83: {r83}"
    );
    let r86 = find(&m["ranges"], "id", json!(86));
    assert_eq!(
        r86["budget_words"],
        json!(budget_86),
        "{lang}: range 86: {r86}"
    );
    assert_eq!(r86["total_words"], Value::Null, "{lang}: range 86: {r86}");

    let loom = find(&m["projects"], "slug", json!("loom"));
    assert_eq!(
        loom["budget_words"],
        json!(budget_83),
        "{lang}: loom: {loom}"
    );
    assert_eq!(loom["total_words"], json!(total_83), "{lang}: loom: {loom}");
    let harbor = find(&m["projects"], "slug", json!("harbor"));
    assert_eq!(
        harbor["budget_words"],
        json!(budget_86),
        "{lang}: harbor: {harbor}"
    );
    assert_eq!(
        harbor["total_words"],
        Value::Null,
        "{lang}: harbor: {harbor}"
    );
}

#[test]
fn t1_budget_and_total_in_english() {
    check(
        "en",
        "budget: 2 of 3 used",
        "5 tasks in all",
        "budget: 0 of 4 used",
    );
}

/// The Japanese as escapes: tools/check_language.py allows no Japanese under tests/.
#[test]
fn t2_budget_and_total_in_japanese() {
    check(
        "ja",
        "\u{4e88}\u{7b97} 3 \u{4ef6}\u{4e2d} 2 \u{4ef6}\u{3092}\u{4f7f}\u{7528}",
        "\u{30bf}\u{30b9}\u{30af} \u{8a08} 5 \u{4ef6}",
        "\u{4e88}\u{7b97} 4 \u{4ef6}\u{4e2d} 0 \u{4ef6}\u{3092}\u{4f7f}\u{7528}",
    );
}
