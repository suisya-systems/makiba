//! Declared test of Issue 2482 (slice C of Issue 2407): the person's price table is a setting
//! (`config set usage_prices`), and the screen model carries per task, per range and per day the
//! four token sums, the cost at those prices and the share served from cache; the overhead is a
//! row of its own; the cost is labelled "at API prices" in both screen languages.
//!
//! The prices are per million tokens, as JSON: `{"<model>": {"input": n, "output": n,
//! "cache_write": n, "cache_read": n}}`.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::screen::{self, Words};
use makiba::spec::{DoorError, Role};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

#[path = "screen_rows_1262.rs"]
mod rows;

const NOW_MS: i64 = 1_795_514_400_000;
const PRICES: &str =
    r#"{"m-one": {"input": 3, "output": 15, "cache_write": 3.75, "cache_read": 0.3}}"#;

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    person: String,
    worker: String,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let worker = issue_key(&w, Role::Worker, "w-t1", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        Org {
            _tmp: tmp,
            db,
            door,
            person,
            worker,
        }
    }

    fn config(&self, key: &str, action: &str, value: Option<&str>) -> Result<Value, DoorError> {
        let args = json!({"action": action, "key": "usage_prices", "value": value});
        self.door.handle(Some(key), "config", args, None, false)
    }

    fn call(&self, id: &str, task: Option<&str>, role: &str, model: &str, at: &str, n: i64) {
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO usage_calls (call_id, launch_id, task_id, role, model, input, output,
                                          cache_write, cache_read, at)
                 VALUES (?1, NULL, ?2, ?3, ?4, ?5, ?5, ?5, ?5, ?6)",
                rusqlite::params![id, task, role, model, n, at],
            )
            .unwrap();
    }
}

#[test]
fn the_person_sets_and_reads_the_price_table_and_a_malformed_one_is_refused_with_the_reason() {
    let o = Org::new();
    let r = o.config(&o.person, "get", None).unwrap();
    assert!(r["value"].is_null(), "unset: {r}");
    o.config(&o.person, "set", Some(PRICES)).unwrap();
    let r = o.config(&o.person, "get", None).unwrap();
    let table: Value = serde_json::from_str(r["value"].as_str().unwrap()).unwrap();
    assert_eq!(table["m-one"]["cache_write"], json!(3.75), "{r}");

    for (bad, why) in [
        ("not json", "JSON"),
        ("[1]", "object"),
        (
            r#"{"m": {"input": 1, "output": 1, "cache_write": 1}}"#,
            "cache_read",
        ),
        (
            r#"{"m": {"input": -1, "output": 1, "cache_write": 1, "cache_read": 1}}"#,
            "input",
        ),
        (
            r#"{"m": {"input": 1, "output": 1, "cache_write": 1, "cache_read": 1, "tip": 1}}"#,
            "tip",
        ),
        (
            r#"{"m": {"input": "1", "output": 1, "cache_write": 1, "cache_read": 1}}"#,
            "input",
        ),
    ] {
        let e = o.config(&o.person, "set", Some(bad)).unwrap_err();
        assert!(
            format!("{e:?}").contains(why),
            "{bad}: {e:?} names no {why}"
        );
    }
    // The refused sets left the table as it was.
    let r = o.config(&o.person, "get", None).unwrap();
    assert!(r["value"].as_str().unwrap().contains("m-one"), "{r}");
    // A worker does not set prices.
    assert!(o.config(&o.worker, "set", Some(PRICES)).is_err());
}

#[test]
fn the_status_read_carries_the_prices_and_the_calls_by_day_and_model() {
    let o = Org::new();
    o.config(&o.person, "set", Some(PRICES)).unwrap();
    o.call(
        "a",
        Some("t1"),
        "worker",
        "m-one",
        "2026-12-20T12:00:00.000Z",
        1,
    );
    o.call(
        "b",
        None,
        "secretary",
        "m-one",
        "2026-12-20T12:30:00.000Z",
        2,
    );
    o.call(
        "c",
        Some("t1"),
        "worker",
        "m-one",
        "2026-12-22T12:00:00.000Z",
        4,
    );
    let usage = makiba::status_local::read(&o.db).unwrap()["usage"].clone();
    assert_eq!(usage["prices"]["m-one"]["output"], json!(15), "{usage}");
    let days = usage["days"].as_array().unwrap();
    assert_eq!(days.len(), 2, "{usage}");
    let first = days.iter().find(|d| d["input"] == json!(3)).unwrap();
    assert_eq!(first["model"], json!("m-one"));
    assert_eq!(first["calls"], json!(2));
    assert_ne!(
        first["day"],
        days.iter().find(|d| d["input"] == json!(4)).unwrap()["day"]
    );
}

fn usage_row(role: &str, model: &str, c: [i64; 4], unknown: &[&str]) -> Value {
    json!({"role": role, "model": model, "input": c[0], "output": c[1], "cache_write": c[2],
           "cache_read": c[3], "calls": 1, "unknown": unknown})
}

fn part(rows: Vec<Value>) -> Value {
    let sum = |k: &str| rows.iter().map(|r| r[k].as_i64().unwrap()).sum::<i64>();
    json!({"by_role": rows, "input": sum("input"), "output": sum("output"),
           "cache_write": sum("cache_write"), "cache_read": sum("cache_read"),
           "calls": rows.len(), "unknown": []})
}

fn with_task(mut p: Value, task: &str) -> Value {
    p["task_id"] = json!(task);
    p
}

fn model(lang: &str, prices: Value) -> Value {
    let mut status = rows::fixture();
    let one = |unknown: &[&str]| {
        usage_row(
            "worker",
            "m-one",
            [1_000_000, 100_000, 200_000, 800_000],
            unknown,
        )
    };
    status["usage"] = json!({
        "prices": prices,
        "tasks": [
            with_task(part(vec![one(&[])]), "r1-10"),
            with_task(part(vec![usage_row("worker", "m-two", [5, 5, 5, 5], &[])]), "r1-11"),
            with_task(part(vec![one(&["output"])]), "r1-12"),
            with_task(part(vec![usage_row("worker", "m-one", [2_000_000, 0, 0, 0], &[])]), "other"),
        ],
        "overhead": part(vec![usage_row("secretary", "m-one", [1_000_000, 0, 0, 0], &[])]),
        "days": [
            {"day": "2026-11-24", "model": "m-one", "input": 3_000_000, "output": 100_000,
             "cache_write": 200_000, "cache_read": 800_000, "calls": 3, "unknown": []},
            {"day": "2026-11-25", "model": "m-two", "input": 5, "output": 5, "cache_write": 5,
             "cache_read": 5, "calls": 1, "unknown": []},
        ],
    });
    screen::model(&status, NOW_MS, &Words::new(lang))["usage"].clone()
}

fn find<'a>(list: &'a Value, key: &str, v: &str) -> &'a Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|e| e[key] == v)
        .unwrap_or_else(|| panic!("no {key}={v} in {list}"))
}

#[test]
fn a_task_shows_its_sums_cost_and_cache_share_and_an_unpriced_model_makes_the_cost_unknown() {
    let u = model("en", serde_json::from_str(PRICES).unwrap());
    let t = find(&u["tasks"], "task_id", "r1-10");
    assert_eq!(t["input"], json!(1_000_000));
    assert_eq!(t["output"], json!(100_000));
    assert_eq!(t["cache_write"], json!(200_000));
    assert_eq!(t["cache_read"], json!(800_000));
    // 3 + 1.5 + 0.75 + 0.24 per the table.
    assert!((t["cost"].as_f64().unwrap() - 5.49).abs() < 1e-9, "{t}");
    assert!(
        (t["cache_share"].as_f64().unwrap() - 0.4).abs() < 1e-9,
        "{t}"
    );
    assert!(
        t["cost_words"].as_str().unwrap().contains("at API prices"),
        "{t}"
    );

    // No price for the model: the tokens stay, the cost is null with the model named.
    let t = find(&u["tasks"], "task_id", "r1-11");
    assert_eq!(t["input"], json!(5));
    assert!(t["cost"].is_null(), "{t}");
    assert_eq!(t["cost_unknown"]["models"], json!(["m-two"]));

    // A kind some call did not report makes the cost unknown too.
    let t = find(&u["tasks"], "task_id", "r1-12");
    assert!(t["cost"].is_null(), "{t}");
    assert_eq!(t["cost_unknown"]["kinds"], json!(["output"]));
    assert_eq!(t["cost_unknown"]["models"], json!([]));
}

#[test]
fn with_no_price_table_every_cost_is_unknown_and_never_zero() {
    let u = model("en", Value::Null);
    let t = find(&u["tasks"], "task_id", "r1-10");
    assert!(t["cost"].is_null(), "{t}");
    assert_eq!(t["input"], json!(1_000_000));
    assert_eq!(t["cost_unknown"]["models"], json!(["m-one"]));
}

#[test]
fn the_overhead_is_a_row_of_its_own_and_the_days_are_sums() {
    let u = model("en", serde_json::from_str(PRICES).unwrap());
    assert_eq!(u["overhead"]["input"], json!(1_000_000), "{u}");
    assert!(
        (u["overhead"]["cost"].as_f64().unwrap() - 3.0).abs() < 1e-9,
        "{u}"
    );
    assert!(u["overhead"].get("task_id").is_none());
    let d = find(&u["days"], "day", "2026-11-24");
    assert!(
        (d["cost"].as_f64().unwrap() - 5.49 - 3.0 * 2.0).abs() < 1e-9,
        "{d}"
    );
    let d = find(&u["days"], "day", "2026-11-25");
    assert!(d["cost"].is_null(), "{d}");
    assert_eq!(d["cost_unknown"]["models"], json!(["m-two"]));
}

#[test]
fn a_range_sums_its_tasks_and_only_its_tasks() {
    let mut status = rows::fixture();
    let single = |task: &str| {
        with_task(
            part(vec![usage_row(
                "worker",
                "m-one",
                [1_000_000, 0, 0, 0],
                &[],
            )]),
            task,
        )
    };
    status["usage"] = json!({"prices": serde_json::from_str::<Value>(PRICES).unwrap(),
        "tasks": [single("r1-10"), single("r1-11"), single("other")], "overhead": null,
        "days": []});
    let m = screen::model(&status, NOW_MS, &Words::new("en"));
    let r = m["ranges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == 1)
        .unwrap();
    assert_eq!(r["usage"]["input"], json!(2_000_000), "{}", r["usage"]);
    assert!((r["usage"]["cost"].as_f64().unwrap() - 6.0).abs() < 1e-9);
    assert!(m["usage"]["overhead"].is_null());
}

#[test]
fn the_cost_is_labelled_at_api_prices_in_both_screen_languages() {
    let en = model("en", serde_json::from_str(PRICES).unwrap());
    let ja = model("ja", serde_json::from_str(PRICES).unwrap());
    let words = |u: &Value| find(&u["tasks"], "task_id", "r1-10")["cost_words"].clone();
    assert!(words(&en).as_str().unwrap().contains("at API prices"));
    assert!(
        words(&ja).as_str().unwrap().contains("API"),
        "{}",
        words(&ja)
    );
    assert_ne!(words(&en), words(&ja));
}
