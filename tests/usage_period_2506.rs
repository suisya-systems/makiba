//! Declared test of Issue 2506: the usage of the status read, and the screen model that shows it,
//! can be read for a period [from, to): the calls whose time falls in it, per task, overhead and
//! day, with the cost and the cache share of the screen model. A week is the default period when
//! one is asked; the read with no period stays all-time; a task that spans two periods has its
//! calls split by call time.

use makiba::daemon::usage::PeriodAsk;
use makiba::db::writer::StateWriter;
use makiba::screen::{self, Words};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[path = "screen_rows_1262.rs"]
mod rows;

const NOW_MS: i64 = 1_795_514_400_000;

fn db() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("state.db");
    let w = StateWriter::open(&path).unwrap();
    // (call, task, at, input): t1 spans two weeks; the call at 12-21T00:00:00 is the end bound.
    let calls = [
        ("a", Some("t1"), "2026-12-10T12:00:00.000Z", 1_000_000),
        ("b", Some("t1"), "2026-12-16T12:00:00.000Z", 2_000_000),
        ("c", Some("t2"), "2026-12-20T23:59:59.000Z", 4_000_000),
        ("d", None, "2026-12-18T08:00:00.000Z", 8_000_000),
        ("e", Some("t2"), "2026-12-21T00:00:00.000Z", 16_000_000),
        ("f", Some("t1"), "2026-12-14T00:00:00.000Z", 32_000_000),
    ];
    for (id, task, at, input) in calls {
        w.conn()
            .execute(
                "INSERT INTO usage_calls (call_id, launch_id, task_id, role, model, input, output,
                                          cache_write, cache_read, at)
                 VALUES (?1, NULL, ?2, 'worker', 'm-one', ?3, 0, 0, ?3, ?4)",
                rusqlite::params![id, task, input, at],
            )
            .unwrap();
    }
    (tmp, path)
}

fn ask(from: Option<&str>, to: Option<&str>) -> PeriodAsk {
    PeriodAsk {
        from: from.map(str::to_string),
        to: to.map(str::to_string),
    }
}

fn usage(path: &Path, p: Option<&PeriodAsk>) -> Value {
    makiba::status_local::read_period(path, p).unwrap()["usage"].clone()
}

fn task<'a>(u: &'a Value, id: &str) -> &'a Value {
    u["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == id)
        .unwrap_or_else(|| panic!("no task {id} in {u}"))
}

#[test]
fn the_read_with_no_period_stays_all_time() {
    let (_t, path) = db();
    let u = usage(&path, None);
    assert_eq!(task(&u, "t1")["input"], json!(35_000_000), "{u}");
    assert!(u["period"].is_null(), "{u}");
    let same = makiba::status_local::read(&path).unwrap()["usage"].clone();
    assert_eq!(same, u);
}

#[test]
fn a_period_sums_the_calls_whose_time_falls_in_it_and_splits_a_task_by_call_time() {
    let (_t, path) = db();
    let p = ask(Some("2026-12-14T00:00:00Z"), Some("2026-12-21T00:00:00Z"));
    let u = usage(&path, Some(&p));
    // t1: the calls of 12-14 (the start bound counts) and 12-16, not the one of 12-10.
    assert_eq!(task(&u, "t1")["input"], json!(34_000_000), "{u}");
    assert_eq!(task(&u, "t1")["calls"], json!(2), "{u}");
    // t2: only the call before the end bound; the call at the end bound is out.
    assert_eq!(task(&u, "t2")["input"], json!(4_000_000), "{u}");
    assert_eq!(u["overhead"]["input"], json!(8_000_000), "{u}");
    let days: Vec<&Value> = u["days"].as_array().unwrap().iter().collect();
    assert!(days.iter().all(|d| d["day"] != "2026-12-10"), "{u}");
    assert_eq!(u["period"]["from"], json!("2026-12-14T00:00:00.000Z"));
    assert_eq!(u["period"]["to"], json!("2026-12-21T00:00:00.000Z"));
    // The earlier week is the other side of the split.
    let before = usage(
        &path,
        Some(&ask(
            Some("2026-12-07T00:00:00Z"),
            Some("2026-12-14T00:00:00Z"),
        )),
    );
    assert_eq!(task(&before, "t1")["input"], json!(1_000_000), "{before}");
    assert!(before["tasks"].as_array().unwrap().len() == 1, "{before}");
}

#[test]
fn a_week_is_the_period_when_only_its_end_is_given() {
    let (_t, path) = db();
    let u = usage(&path, Some(&ask(None, Some("2026-12-21T00:00:00Z"))));
    assert_eq!(
        u["period"]["from"],
        json!("2026-12-14T00:00:00.000Z"),
        "{u}"
    );
    assert_eq!(task(&u, "t1")["input"], json!(34_000_000), "{u}");
    // Asked with neither bound: the week ending now holds none of these calls.
    let now = usage(&path, Some(&ask(None, None)));
    assert!(now["period"]["from"].is_string() && now["period"]["to"].is_string());
}

#[test]
fn a_bound_that_is_not_a_time_is_refused() {
    let (_t, path) = db();
    let bad = ask(Some("last week"), None);
    assert!(makiba::status_local::read_period(&path, Some(&bad)).is_err());
}

#[test]
fn the_screen_model_shows_the_period_and_prices_only_its_calls() {
    let (_t, path) = db();
    let p = ask(Some("2026-12-14T00:00:00Z"), Some("2026-12-21T00:00:00Z"));
    let mut status = rows::fixture();
    status["usage"] = usage(&path, Some(&p));
    status["usage"]["prices"] =
        json!({"m-one": {"input": 3, "output": 15, "cache_write": 3.75, "cache_read": 0.3}});
    let m = screen::model(&status, NOW_MS, &Words::new("en"))["usage"].clone();
    assert_eq!(
        m["period"]["from"],
        json!("2026-12-14T00:00:00.000Z"),
        "{m}"
    );
    let t1 = m["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == "t1")
        .unwrap();
    // 34M input at 3 per million + 34M cache read at 0.3 per million.
    assert!((t1["cost"].as_f64().unwrap() - 112.2).abs() < 1e-6, "{t1}");
    assert!(
        (t1["cache_share"].as_f64().unwrap() - 0.5).abs() < 1e-9,
        "{t1}"
    );
    // All-time: no period in the model.
    status["usage"] = usage(&path, None);
    let all = screen::model(&status, NOW_MS, &Words::new("en"))["usage"].clone();
    assert!(all["period"].is_null(), "{all}");
}
