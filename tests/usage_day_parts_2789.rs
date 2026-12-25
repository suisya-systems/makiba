//! Declared test of Issue 2789: each day of the screen model's `usage.days` gives, beside its sum,
//! one sum per group of roles (`parts`: worker, reviews, secretary, curator, makibad, other) in one
//! fixed order with words in both screen languages; the parts add up to the day, also in what they
//! leave out; a day with no recorded call between two that have some is a day with no calls; a period
//! gives only its own days; every sum says it is at API prices and not what was paid. The numbers
//! are made up.

use makiba::daemon::usage::PeriodAsk;
use makiba::db::writer::StateWriter;
use makiba::screen::{self, Words};
use serde_json::{Value, json};
use std::path::PathBuf;

const NOW_MS: i64 = 1_795_514_400_000;
const M: i64 = 1_000_000;
const GROUPS: [&str; 6] = [
    "worker",
    "reviews",
    "secretary",
    "curator",
    "makibad",
    "other",
];

struct Org {
    _dir: tempfile::TempDir,
    db: PathBuf,
    w: StateWriter,
}

impl Org {
    fn new() -> Org {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        Org { _dir: dir, db, w }
    }

    /// One call of `input` input tokens at noon UTC of `day`; `output` is null when `None`.
    fn call(&self, id: &str, role: &str, model: &str, day: &str, input: i64, output: Option<i64>) {
        self.w
            .conn()
            .execute(
                "INSERT INTO usage_calls (call_id, task_id, role, model, input, output,
                                          cache_write, cache_read, at)
                 VALUES (?1, NULL, ?2, ?3, ?4, ?5, 0, 0, ?6)",
                rusqlite::params![
                    id,
                    role,
                    model,
                    input,
                    output,
                    format!("{day}T12:00:00.000Z")
                ],
            )
            .unwrap();
    }

    /// The model's `usage` in `lang`, of the calls of `period`; model `m` costs 1 per million.
    fn usage(&self, lang: &str, period: Option<&PeriodAsk>) -> Value {
        let mut status = makiba::status_local::read_period(&self.db, period).unwrap();
        status["usage"]["prices"] =
            json!({"m": {"input": 1, "output": 1, "cache_write": 1, "cache_read": 1}});
        screen::model(&status, NOW_MS, &Words::new(lang))["usage"].clone()
    }
}

fn days(u: &Value) -> &Vec<Value> {
    u["days"].as_array().unwrap()
}

fn names(u: &Value) -> Vec<&str> {
    days(u).iter().map(|d| d["day"].as_str().unwrap()).collect()
}

fn part<'a>(day: &'a Value, group: &str) -> &'a Value {
    day["parts"]
        .as_array()
        .unwrap_or_else(|| panic!("no parts in {day}"))
        .iter()
        .find(|p| p["group"] == group)
        .unwrap_or_else(|| panic!("no part {group} in {day}"))
}

/// The parts of `day` are the six groups in their order, and add up to the day.
fn adds_up(day: &Value) {
    let parts = day["parts"]
        .as_array()
        .unwrap_or_else(|| panic!("no parts in {day}"));
    let order: Vec<&str> = parts.iter().map(|p| p["group"].as_str().unwrap()).collect();
    assert_eq!(order, GROUPS, "{day}");
    for path in [
        "/input",
        "/output",
        "/cache_write",
        "/cache_read",
        "/calls",
        "/left_out/calls",
        "/left_out/input",
    ] {
        let sum: i64 = parts
            .iter()
            .map(|p| p.pointer(path).unwrap().as_i64().unwrap())
            .sum();
        assert_eq!(
            day.pointer(path).unwrap().as_i64(),
            Some(sum),
            "{path}: {day}"
        );
    }
    let priced: f64 = parts.iter().filter_map(|p| p["cost_priced"].as_f64()).sum();
    assert!(
        (day["cost_priced"].as_f64().unwrap_or(0.0) - priced).abs() < 1e-6,
        "{day}"
    );
}

fn every_role() -> Org {
    let o = Org::new();
    let roles = [
        ("worker", 1),
        ("reviewer", 2),
        ("secretary", 3),
        ("curator", 4),
        ("words", 5),
        ("somebody-new", 6),
    ];
    for (role, n) in roles {
        o.call(role, role, "m", "2026-12-20", n * M, Some(0));
    }
    o
}

#[test]
fn a_day_is_split_into_the_groups_and_the_parts_add_up_to_it() {
    let u = every_role().usage("en", None);
    let day = &days(&u)[0];
    adds_up(day);
    assert_eq!(day["input"], json!(21 * M), "{day}");
    assert_eq!(day["cost"].as_f64(), Some(21.0), "{day}");
    for (group, n) in GROUPS.iter().zip(1..) {
        let p = part(day, group);
        assert_eq!(p["input"], json!(n * M), "{p}");
        assert_eq!(p["cost"].as_f64(), Some(n as f64), "{p}");
    }
    let says = "at API prices, not what was paid";
    assert_eq!(day["price_basis_words"], json!(says), "{day}");
    assert_eq!(
        part(day, "worker")["price_basis_words"],
        json!(says),
        "{day}"
    );
}

#[test]
fn the_group_words_exist_in_both_screen_languages() {
    let o = every_role();
    let (en, ja) = (o.usage("en", None), o.usage("ja", None));
    for group in GROUPS {
        let label = |u: &Value| part(&days(u)[0], group)["words"]["label"].clone();
        let (en, ja) = (label(&en), label(&ja));
        let (en, ja) = (en.as_str().unwrap(), ja.as_str().unwrap());
        assert!(!en.is_empty() && !en.contains('.'), "{group}: {en}");
        assert!(!ja.is_ascii(), "{group}: {ja}");
    }
    let basis = days(&ja)[0]["price_basis_words"].as_str().unwrap();
    assert!(basis.contains("API") && !basis.is_ascii(), "{basis}");
}

#[test]
fn a_part_that_leaves_calls_out_says_so_and_the_parts_still_add_up() {
    let o = Org::new();
    // The same model in two roles: only the reviewer's call lacks a count.
    o.call("w", "worker", "m", "2026-12-20", 2 * M, Some(0));
    o.call("r", "reviewer", "m", "2026-12-20", M, None);
    o.call("u", "reviewer", "unpriced", "2026-12-20", 7, Some(0));
    let u = o.usage("en", None);
    let day = &days(&u)[0];
    adds_up(day);
    assert!(day["cost"].is_null(), "{day}");
    assert_eq!(day["cost_priced"].as_f64(), Some(2.0), "{day}");
    assert_eq!(part(day, "worker")["cost"].as_f64(), Some(2.0), "{day}");
    let r = part(day, "reviews");
    assert!(r["cost"].is_null() && r["cost_priced"].is_null(), "{r}");
    assert_eq!(r["left_out"]["calls"], json!(2), "{r}");
    assert_eq!(r["left_out"]["models"], json!(["unpriced"]), "{r}");
    assert_eq!(r["left_out"]["kinds"], json!(["output"]), "{r}");
}

#[test]
fn a_quiet_day_between_two_with_calls_is_a_day_with_no_calls() {
    let o = Org::new();
    let recorded = ["2026-12-30", "2027-01-02", "2028-02-28", "2028-03-01"];
    for day in recorded {
        o.call(day, "worker", "m", day, M, Some(0));
    }
    o.w.conn()
        .execute(
            "INSERT INTO usage_calls (call_id, role, model, at)
             VALUES ('x', 'worker', 'm', 'no time')",
            [],
        )
        .unwrap();
    let u = o.usage("en", None);
    let all = days(&u);
    assert!(all.last().unwrap()["day"].is_null(), "{u}");
    let dated: Vec<&str> = all.iter().filter_map(|d| d["day"].as_str()).collect();
    assert_eq!(
        dated[..4],
        ["2026-12-30", "2026-12-31", "2027-01-01", "2027-01-02"],
        "{dated:?}"
    );
    assert_eq!(
        dated[dated.len() - 3..],
        ["2028-02-28", "2028-02-29", "2028-03-01"],
        "{dated:?}"
    );
    // 2026-12-30 to 2028-03-01, both included.
    assert_eq!(dated.len(), 428);
    let quiet = &all[1];
    adds_up(quiet);
    assert_eq!(quiet["calls"], json!(0), "{quiet}");
    assert!(
        quiet["cost"].is_null() && quiet["cost_priced"].is_null(),
        "{quiet}"
    );
    assert_eq!(quiet["cost_words"], json!("no calls recorded"), "{quiet}");
    assert_eq!(part(quiet, "worker")["calls"], json!(0), "{quiet}");
    let ja = o.usage("ja", None);
    assert_ne!(days(&ja)[1]["cost_words"], quiet["cost_words"]);
}

#[test]
fn a_period_gives_only_its_own_days() {
    let o = Org::new();
    for day in ["2026-12-01", "2026-12-11", "2026-12-13", "2026-12-24"] {
        o.call(day, "worker", "m", day, M, Some(0));
    }
    let ask = PeriodAsk {
        from: Some("2026-12-10T00:00:00Z".into()),
        to: Some("2026-12-17T00:00:00Z".into()),
    };
    let u = o.usage("en", Some(&ask));
    assert_eq!(names(&u), ["2026-12-11", "2026-12-12", "2026-12-13"], "{u}");
    adds_up(&days(&u)[0]);
}
