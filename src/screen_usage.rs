//! The tokens of each task and what they cost at the person's price table (Issue 2482), in the
//! screen model: `usage` (per task, the overhead as a row of its own, per day) and each range's
//! `usage` (the sums of its tasks). Read from the status read's `usage` (`daemon::usage::read_json`).
//!
//! A sum adds the rows of its parts (a row: one role and model, or one day and model). The cost is
//! tokens times the price per million tokens of the row's model and kind. It is `null`, never
//! zero, when a model has no price or a row's `unknown` names a kind; `cost_unknown` names them.

use crate::words::Words;
use serde_json::{Value, json};

const KINDS: [&str; 4] = ["input", "output", "cache_write", "cache_read"];

fn count(v: &Value, kind: &str) -> i64 {
    v[kind].as_i64().unwrap_or(0)
}

/// The sums, cost and cache share of `rows` (each `{model, input, output, cache_write,
/// cache_read, calls, unknown}`) at `prices`.
fn sums(rows: &[&Value], prices: &Value, w: &Words) -> Value {
    let mut total = [0i64; 4];
    let mut calls = 0;
    let mut cost = 0.0;
    let mut models: Vec<String> = Vec::new();
    let mut kinds: Vec<&str> = Vec::new();
    for r in rows {
        calls += count(r, "calls");
        for (i, k) in KINDS.iter().enumerate() {
            total[i] += count(r, k);
        }
        let model = r["model"].as_str().unwrap_or("unknown");
        let price = &prices[model];
        if !price.is_object() {
            if !models.iter().any(|m| m == model) {
                models.push(model.to_string());
            }
        } else {
            for k in KINDS {
                cost += count(r, k) as f64 * price[k].as_f64().unwrap_or(0.0) / 1e6;
            }
        }
        for u in r["unknown"].as_array().into_iter().flatten() {
            if let Some(k) = KINDS.iter().find(|k| u.as_str() == Some(**k))
                && !kinds.contains(k)
            {
                kinds.push(k);
            }
        }
    }
    models.sort();
    kinds.sort_by_key(|k| KINDS.iter().position(|x| x == k));
    let known = models.is_empty() && kinds.is_empty() && !rows.is_empty();
    let cost = known.then(|| (cost * 1e6).round() / 1e6);
    let shared = total[0] + total[2] + total[3];
    let share_known = shared > 0
        && !["input", "cache_write", "cache_read"]
            .iter()
            .any(|k| kinds.contains(k));
    let share = share_known.then(|| total[3] as f64 / shared as f64);
    let cost_words = match cost {
        Some(c) => w.fill("usage.cost", &[("cost", format!("{c:.2}"))]),
        None => {
            let mut why: Vec<String> = models.clone();
            why.extend(kinds.iter().map(|k| k.to_string()));
            w.fill("usage.cost_unknown", &[("why", why.join(", "))])
        }
    };
    json!({
        "input": total[0], "output": total[1], "cache_write": total[2], "cache_read": total[3],
        "calls": calls, "cost": cost, "cost_unknown": {"models": models, "kinds": kinds},
        "cache_share": share,
        "cost_words": cost_words,
        "cache_share_words": share.map(|s| w.fill("usage.cache_share",
            &[("n", format!("{:.0}", s * 100.0))])),
    })
}

fn rows_of(part: &Value) -> Vec<&Value> {
    part["by_role"].as_array().into_iter().flatten().collect()
}

fn with(mut v: Value, key: &str, val: Value) -> Value {
    v[key] = val;
    v
}

/// The model's `usage`, or `None` when the status read carries none.
pub fn part(status: &Value, w: &Words) -> Option<Value> {
    let u = status.get("usage").filter(|u| u.is_object())?;
    let prices = &u["prices"];
    let tasks: Vec<Value> = u["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| {
            with(
                sums(&rows_of(t), prices, w),
                "task_id",
                t["task_id"].clone(),
            )
        })
        .collect();
    let overhead = if u["overhead"].is_object() {
        sums(&rows_of(&u["overhead"]), prices, w)
    } else {
        Value::Null
    };
    let mut days: Vec<Value> = Vec::new();
    let all: Vec<&Value> = u["days"].as_array().into_iter().flatten().collect();
    let mut names: Vec<&Value> = all.iter().map(|d| &d["day"]).collect();
    names.dedup();
    for day in names {
        let rows: Vec<&Value> = all.iter().filter(|d| d["day"] == *day).copied().collect();
        days.push(with(sums(&rows, prices, w), "day", day.clone()));
    }
    Some(json!({
        "tasks": tasks, "overhead": overhead, "days": days,
        "words": {"heading": w.get("usage.heading"), "overhead": w.get("usage.overhead"),
                  "at_api_prices": w.get("usage.at_api_prices")},
    }))
}

/// Each range of `ranges` gets `usage`: the sums of the tasks of its items, read from the status
/// read's `ranges` (a range's `id`). A range with no recorded task gets none.
pub fn add_to_ranges(status: &Value, ranges: &mut Value, w: &Words) {
    let Some(u) = status.get("usage").filter(|u| u.is_object()) else {
        return;
    };
    let Some(list) = ranges.as_array_mut() else {
        return;
    };
    for r in list {
        let Some(read) = status["ranges"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|s| s["id"] == r["id"])
        else {
            continue;
        };
        let tasks: Vec<&str> = read["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|i| i["task_id"].as_str())
            .collect();
        let rows: Vec<&Value> = u["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| t["task_id"].as_str().is_some_and(|t| tasks.contains(&t)))
            .flat_map(rows_of)
            .collect();
        if !rows.is_empty() {
            r["usage"] = sums(&rows, &u["prices"], w);
        }
    }
}
