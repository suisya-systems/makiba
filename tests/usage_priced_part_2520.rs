//! Declared test of Issue 2520: a usage sum with calls that cannot be priced still gives the cost of
//! the calls that can (`cost_priced`), beside what was left out (`left_out`: calls, the four token
//! sums, the models and kinds). `cost` stays null where something is unknown; a sum with no priced
//! call gives no partial cost, not zero; the words say that calls were left out and how many.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

#[path = "screen_rows_1262.rs"]
mod rows;

const NOW_MS: i64 = 1_795_514_400_000;

fn row(model: &str, tokens: [i64; 4], calls: i64, unknown: &[&str]) -> Value {
    json!({"role": "worker", "model": model, "input": tokens[0], "output": tokens[1],
           "cache_write": tokens[2], "cache_read": tokens[3], "calls": calls,
           "unknown": unknown})
}

fn day(d: &str, r: &Value) -> Value {
    let mut v = r.clone();
    v["day"] = json!(d);
    v
}

fn model(lang: &str) -> Value {
    let mut status = rows::fixture();
    let priced = row("m-one", [1_000_000, 100_000, 0, 0], 2, &[]);
    let review = row("unknown", [7, 3, 0, 5], 4, &[]);
    let only_review = row("unknown", [1, 1, 1, 1], 1, &[]);
    status["usage"] = json!({
        "prices": {"m-one": {"input": 3, "output": 15, "cache_write": 3.75, "cache_read": 0.3}},
        "tasks": [
            {"task_id": "r1-10", "by_role": [priced, review]},
            {"task_id": "r1-11", "by_role": [only_review]},
        ],
        "overhead": {"by_role": [priced, review]},
        "days": [day("2026-12-21", &priced), day("2026-12-21", &review)],
        "task_clauses": {"r1-10": 13},
        "task_projects": {"r1-10": "loom"},
        "landed": [],
    });
    screen::model(&status, NOW_MS, &Words::new(lang))
}

fn check_partial(s: &Value) {
    assert!(s["cost"].is_null(), "{s}");
    assert!(
        (s["cost_priced"].as_f64().unwrap() - 4.5).abs() < 1e-9,
        "{s}"
    );
    let l = &s["left_out"];
    assert_eq!(l["calls"], json!(4), "{s}");
    assert_eq!(l["input"], json!(7), "{s}");
    assert_eq!(l["output"], json!(3), "{s}");
    assert_eq!(l["cache_write"], json!(0), "{s}");
    assert_eq!(l["cache_read"], json!(5), "{s}");
    assert_eq!(l["models"], json!(["unknown"]), "{s}");
    assert_eq!(l["kinds"], json!([]), "{s}");
    let words = s["cost_priced_words"].as_str().unwrap();
    assert!(words.contains("4.50") && words.contains('4'), "{words}");
    assert!(words.contains("unknown"), "{words}");
}

#[test]
fn every_sum_with_unpriced_calls_also_gives_the_priced_cost_and_what_was_left_out() {
    let m = model("en");
    let u = &m["usage"];
    check_partial(&u["tasks"][0]);
    check_partial(&u["overhead"]);
    check_partial(&u["days"][0]);
    check_partial(&u["clauses"][0]);
    let r = m["ranges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == 1)
        .unwrap();
    assert!(r["usage"]["cost"].is_null(), "{}", r["usage"]);
    assert!(r["usage"]["cost_priced"].is_number(), "{}", r["usage"]);
    assert_eq!(r["usage"]["left_out"]["calls"], json!(5), "{}", r["usage"]);
}

#[test]
fn a_sum_with_no_priced_call_gives_no_partial_cost_and_a_complete_sum_leaves_nothing_out() {
    let u = &model("en")["usage"];
    let t = &u["tasks"][1];
    assert!(t["cost"].is_null() && t["cost_priced"].is_null(), "{t}");
    assert!(t["cost_priced_words"].is_null(), "{t}");
    assert_eq!(t["left_out"]["calls"], json!(1), "{t}");

    let mut status = rows::fixture();
    status["usage"] = json!({
        "prices": {"m-one": {"input": 3, "output": 15, "cache_write": 3.75, "cache_read": 0.3}},
        "tasks": [{"task_id": "r1-10", "by_role": [row("m-one", [1_000_000, 0, 0, 0], 1, &[])]}],
        "overhead": null, "days": [],
    });
    let m = screen::model(&status, NOW_MS, &Words::new("en"));
    let t = &m["usage"]["tasks"][0];
    assert!((t["cost"].as_f64().unwrap() - 3.0).abs() < 1e-9, "{t}");
    assert!(
        (t["cost_priced"].as_f64().unwrap() - 3.0).abs() < 1e-9,
        "{t}"
    );
    assert_eq!(t["left_out"]["calls"], json!(0), "{t}");
    assert!(t["cost_priced_words"].is_null(), "{t}");
}

#[test]
fn the_priced_part_words_exist_in_both_screen_languages() {
    let en = model("en")["usage"]["tasks"][0]["cost_priced_words"].clone();
    let ja = model("ja")["usage"]["tasks"][0]["cost_priced_words"].clone();
    assert!(en.as_str().unwrap().contains("left out"), "{en}");
    assert_ne!(en, ja);
    assert!(ja.as_str().unwrap().contains("4.50"), "{ja}");
}
