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
    let mut priced_cost = 0.0;
    let mut priced_rows = 0;
    let mut left = [0i64; 4];
    let mut left_calls = 0;
    let mut models: Vec<String> = Vec::new();
    let mut kinds: Vec<&str> = Vec::new();
    for r in rows {
        calls += count(r, "calls");
        for (i, k) in KINDS.iter().enumerate() {
            total[i] += count(r, k);
        }
        let model = r["model"].as_str().unwrap_or("unknown");
        let price = &prices[model];
        let mut row_cost = 0.0;
        if !price.is_object() {
            if !models.iter().any(|m| m == model) {
                models.push(model.to_string());
            }
        } else {
            for k in KINDS {
                row_cost += count(r, k) as f64 * price[k].as_f64().unwrap_or(0.0) / 1e6;
            }
        }
        cost += row_cost;
        let mut row_kinds = false;
        for u in r["unknown"].as_array().into_iter().flatten() {
            if let Some(k) = KINDS.iter().find(|k| u.as_str() == Some(**k)) {
                row_kinds = true;
                if !kinds.contains(k) {
                    kinds.push(k);
                }
            }
        }
        // Issue 2520: a row with no price or an unknown kind is left out of the priced part whole.
        if price.is_object() && !row_kinds {
            priced_cost += row_cost;
            priced_rows += 1;
        } else {
            left_calls += count(r, "calls");
            for (i, k) in KINDS.iter().enumerate() {
                left[i] += count(r, k);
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
    // Issue 2520: the cost of the priced calls beside what was left out; null, never zero, where
    // no call is priced.
    let cost_priced = (priced_rows > 0).then(|| (priced_cost * 1e6).round() / 1e6);
    // Issue 2788: up to when the sum holds.
    let newest = rows.iter().filter_map(|r| r["newest_at"].as_str()).max();
    let mut v = json!({
        "newest_at": newest,
        "input": total[0], "output": total[1], "cache_write": total[2], "cache_read": total[3],
        "calls": calls, "cost": cost, "cost_unknown": {"models": models, "kinds": kinds},
        "cost_priced": cost_priced,
        "left_out": {"calls": left_calls, "input": left[0], "output": left[1],
                     "cache_write": left[2], "cache_read": left[3],
                     "models": models, "kinds": kinds},
        "cache_share": share,
        "price_basis_words": w.get("usage.price_basis"),
        "cache_share_words": share.map(|s| w.fill("usage.cache_share",
            &[("n", format!("{:.0}", s * 100.0))])),
    });
    say_costs(&mut v, w);
    v
}

/// `cost_words` and `cost_priced_words` of the sum `v`, from the numbers it gives.
fn say_costs(v: &mut Value, w: &Words) {
    let why: Vec<&str> = ["models", "kinds"]
        .iter()
        .flat_map(|key| v["left_out"][key].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .collect();
    let why = why.join(", ");
    let cost = v["cost"].as_f64();
    let cost_words = match cost {
        Some(c) => w.fill("usage.cost", &[("cost", format!("{c:.2}"))]),
        None => w.fill("usage.cost_unknown", &[("why", why.clone())]),
    };
    let cost_priced_words = match v["cost_priced"].as_f64() {
        Some(c) if cost.is_none() => Some(w.fill(
            "usage.cost_priced",
            &[
                ("cost", format!("{c:.2}")),
                ("left", count(&v["left_out"], "calls").to_string()),
                ("calls", count(v, "calls").to_string()),
                ("why", why),
            ],
        )),
        _ => None,
    };
    v["cost_words"] = json!(cost_words);
    v["cost_priced_words"] = json!(cost_priced_words);
}

fn rows_of(part: &Value) -> Vec<&Value> {
    part["by_role"].as_array().into_iter().flatten().collect()
}

/// The sums of `rows`, `null` where no call is recorded: nothing to add is not a cost of zero.
fn recorded(rows: &[&Value], prices: &Value, w: &Words) -> Value {
    if rows.is_empty() {
        return Value::Null;
    }
    sums(rows, prices, w)
}

/// The rows of `rows` whose `role` (empty where a row names none) `keep` takes.
fn of_role<'a>(rows: &[&'a Value], keep: impl Fn(&str) -> bool) -> Vec<&'a Value> {
    rows.iter()
        .filter(|r| keep(r["role"].as_str().unwrap_or("")))
        .copied()
        .collect()
}

/// Issue 2788: the sums of `rows` (each with its `role`) by part: the worker, the reviews (the
/// readers) and every other role. They add up to the sum of `rows`.
fn roles(rows: &[&Value], prices: &Value, w: &Words) -> Value {
    let part = |keep: fn(&str) -> bool| recorded(&of_role(rows, keep), prices, w);
    json!({
        "worker": part(|r| r == "worker"),
        "reviews": part(|r| r == "reviewer"),
        "other": part(|r| r != "worker" && r != "reviewer"),
    })
}

/// Issue 2789: the groups of a day's parts, in the order they are given, each with the recorded
/// role it takes (`words`: makibad's own model calls). The last takes every role none other does.
const DAY_GROUPS: [(&str, Option<&str>); 6] = [
    ("worker", Some("worker")),
    ("reviews", Some("reviewer")),
    ("secretary", Some("secretary")),
    ("curator", Some("curator")),
    ("makibad", Some("words")),
    ("other", None),
];

/// The sums of a day or a day's part, also of no row: then no call is recorded, which its cost
/// words say in place of an unknown cost.
fn day_sums(rows: &[&Value], prices: &Value, w: &Words) -> Value {
    let mut v = sums(rows, prices, w);
    if rows.is_empty() {
        v["cost_words"] = json!(w.get("usage.no_calls"));
    }
    v
}

/// One entry of `usage.days`: the sum of the day's `rows` and its parts by group, both from the
/// same rows of one role and model, so the parts add up to the day.
fn day_entry(day: Value, rows: &[&Value], prices: &Value, w: &Words) -> Value {
    // A row of a read that does not split a day by role stands for itself.
    let split: Vec<&Value> = rows
        .iter()
        .flat_map(|r| match r["by_role"].as_array() {
            Some(by) => by.iter().collect(),
            None => vec![*r],
        })
        .collect();
    let parts: Vec<Value> = DAY_GROUPS
        .iter()
        .map(|(group, role)| {
            let of = of_role(&split, |r| match role {
                Some(role) => r == *role,
                None => DAY_GROUPS.iter().all(|(_, named)| *named != Some(r)),
            });
            let mut v = day_sums(&of, prices, w);
            v["group"] = json!(group);
            v["words"] = json!({"label": w.get(&format!("usage.group.{group}"))});
            v
        })
        .collect();
    let mut v = sums(&split, prices, w);
    // A day's costs are added from its parts' rounded ones, so they add up to the last digit.
    for key in ["cost", "cost_priced"] {
        if !v[key].is_null() {
            let sum: f64 = parts.iter().filter_map(|p| p[key].as_f64()).sum();
            v[key] = json!((sum * 1e6).round() / 1e6);
        }
    }
    say_costs(&mut v, w);
    if split.is_empty() {
        v["cost_words"] = json!(w.get("usage.no_calls"));
    }
    v["day"] = day;
    v["parts"] = Value::Array(parts);
    v
}

/// The day after `day` (`YYYY-MM-DD`), `None` for a text that is not one.
fn next_day(day: &str) -> Option<String> {
    let mut n = day.splitn(3, '-').map(|p| p.parse::<u32>().ok());
    let (y, m, d) = (n.next()??, n.next()??, n.next()??);
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let last = match m {
        2 => 28 + u32::from(leap),
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    let (y, m, d) = match (m, d) {
        (_, d) if d < last => (y, m, d + 1),
        (12, _) => (y + 1, 1, 1),
        _ => (y, m + 1, 1),
    };
    Some(format!("{y:04}-{m:02}-{d:02}"))
}

/// The longest stretch of quiet days that is filled. A longer one comes of a call's time that is
/// far off, and would make an entry for each day of centuries.
const QUIET_DAYS_MAX: usize = 3660;

/// `usage.days`: an entry for each day of the status read's `days` (in their order, the unknown
/// day last), and one with no calls for each day between two that have some, unless more than
/// `QUIET_DAYS_MAX` lie between them.
fn days(all: &[&Value], prices: &Value, w: &Words) -> Vec<Value> {
    let mut names: Vec<&Value> = all.iter().map(|d| &d["day"]).collect();
    names.dedup();
    let mut days = Vec::new();
    let mut before: Option<&str> = None;
    for day in names {
        if let (Some(before), Some(to)) = (before, day.as_str()) {
            let quiet: Vec<String> = std::iter::successors(next_day(before), |d| next_day(d))
                .take_while(|d| d.as_str() < to)
                .take(QUIET_DAYS_MAX + 1)
                .collect();
            if quiet.len() <= QUIET_DAYS_MAX {
                days.extend(
                    quiet
                        .into_iter()
                        .map(|d| day_entry(json!(d), &[], prices, w)),
                );
            }
        }
        before = day.as_str();
        let rows: Vec<&Value> = all.iter().filter(|d| d["day"] == *day).copied().collect();
        days.push(day_entry(day.clone(), &rows, prices, w));
    }
    days
}

fn list_of(v: &Value) -> Vec<&Value> {
    v.as_array().into_iter().flatten().collect()
}

/// One entry of `usage.tasks`: the task's sum, its parts by role, each review round with the
/// worker's sum before it, and the worker's sum since the last round (Issue 2788).
fn task_entry(t: &Value, prices: &Value, w: &Words) -> Value {
    let rows = rows_of(t);
    let rounds: Vec<Value> = list_of(&t["rounds"])
        .into_iter()
        .map(|r| {
            json!({
                "mode": r["mode"], "round": r["round"], "verdict": r["verdict"],
                "running": r["running"],
                "worker": recorded(&list_of(&r["worker"]), prices, w),
                // A round under way has no sum yet, whatever is recorded of it already (the
                // readers' calls are written apart from the round's end).
                "reviews": if r["running"] == true {
                    Value::Null
                } else {
                    recorded(&list_of(&r["reviewer"]), prices, w)
                },
            })
        })
        .collect();
    // A task with no round listed: all of the worker's calls are since the last one.
    let since = if t["rounds"].is_array() {
        list_of(&t["since_rounds"])
    } else {
        rows.iter()
            .filter(|r| r["role"] == "worker")
            .copied()
            .collect()
    };
    let mut v = sums(&rows, prices, w);
    v["task_id"] = t["task_id"].clone();
    v["roles"] = roles(&rows, prices, w);
    v["rounds"] = Value::Array(rounds);
    v["since_last_round"] = recorded(&since, prices, w);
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
        .map(|t| task_entry(t, prices, w))
        .collect();
    let overhead = if u["overhead"].is_object() {
        sums(&rows_of(&u["overhead"]), prices, w)
    } else {
        Value::Null
    };
    let days = days(&list_of(&u["days"]), prices, w);
    Some(json!({
        "tasks": tasks, "overhead": overhead, "days": days,
        // Issue 2506: the period every sum is of, null for all time.
        "period": u["period"].clone(),
        "clauses": clauses(u, w),
        "words": {"heading": w.get("usage.heading"), "overhead": w.get("usage.overhead"),
                  "at_api_prices": w.get("usage.at_api_prices"),
                  "clauses_heading": w.get("usage.clauses_heading")},
    }))
}

/// Issue 2483: the sums per goal clause, read from the status read's `usage`: each task is under
/// the clause its Issue named at dispatch (`task_clauses`), else under `clause` null ("no
/// clause"). A clause shows under its id whether or not the ledger still has it. `prs` are the
/// landed pull requests of the clause's tasks, in the order they landed. A clause is one of a
/// project's ledger, so it is summed per project (`project`, from `task_projects`; null for "no
/// clause", which sums over all projects). Clauses go by number, the null one last.
fn clauses(u: &Value, w: &Words) -> Vec<Value> {
    type Group<'a> = (Option<String>, Option<u64>, Vec<&'a Value>, Vec<Value>);
    let key_of = |task: &str| -> (Option<String>, Option<u64>) {
        match u["task_clauses"][task].as_u64() {
            Some(c) => (
                u["task_projects"][task].as_str().map(str::to_string),
                Some(c),
            ),
            None => (None, None),
        }
    };
    fn group(groups: &mut Vec<Group<'_>>, key: (Option<String>, Option<u64>)) -> usize {
        groups
            .iter()
            .position(|g| g.0 == key.0 && g.1 == key.1)
            .unwrap_or_else(|| {
                groups.push((key.0, key.1, Vec::new(), Vec::new()));
                groups.len() - 1
            })
    }
    let mut groups: Vec<Group> = Vec::new();
    for t in u["tasks"].as_array().into_iter().flatten() {
        let i = group(&mut groups, key_of(t["task_id"].as_str().unwrap_or("")));
        groups[i].2.extend(rows_of(t));
    }
    if let Some(m) = u["task_clauses"].as_object() {
        for task in m.keys() {
            group(&mut groups, key_of(task));
        }
    }
    for p in u["landed"].as_array().into_iter().flatten() {
        let i = group(&mut groups, key_of(p["task_id"].as_str().unwrap_or("")));
        // A pull request that several tasks of one clause landed under shows once.
        let same = |q: &Value| q["repo"] == p["repo"] && q["pr"] == p["pr"];
        if !groups[i].3.iter().any(same) {
            groups[i].3.push(p.clone());
        }
    }
    groups.sort_by(|a, b| (a.1.is_none(), &a.1, &a.0).cmp(&(b.1.is_none(), &b.1, &b.0)));
    groups
        .into_iter()
        .map(|(project, c, rows, prs)| {
            let label = match c {
                Some(n) => w.fill("usage.clause", &[("n", n.to_string())]),
                None => w.get("usage.no_clause"),
            };
            let mut v = sums(&rows, &u["prices"], w);
            v["clause"] = json!(c);
            v["project"] = json!(project);
            v["prs"] = json!(prs);
            v["words"] = json!({"label": label});
            v
        })
        .collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: &str) -> Value {
        json!({"task_id": id, "by_role": [{"role": "worker", "model": "m", "input": 1,
               "output": 0, "cache_write": 0, "cache_read": 0, "calls": 1, "unknown": []}]})
    }

    #[test]
    fn days_too_far_apart_are_not_filled_between() {
        let (a, b) = (json!({"day": "2026-01-01"}), json!({"day": "9999-12-31"}));
        let d = days(&[&a, &b], &Value::Null, &Words::new("en"));
        assert_eq!(d.len(), 2);
    }

    #[test]
    fn the_parts_of_a_day_add_up_to_it_whatever_is_rounded() {
        let row = |role: &str| json!({"role": role, "model": "m", "input": 1, "calls": 1});
        let day = json!({"day": "2026-01-01", "by_role": [row("worker"), row("reviewer")]});
        let prices = json!({"m": {"input": 0.4}});
        let d = day_entry(day["day"].clone(), &[&day], &prices, &Words::new("en"));
        for key in ["cost", "cost_priced"] {
            let parts = d["parts"].as_array().unwrap();
            let sum: f64 = parts.iter().filter_map(|p| p[key].as_f64()).sum();
            assert_eq!(d[key].as_f64(), Some(sum), "{key}: {d}");
        }
    }

    #[test]
    fn a_days_words_say_the_costs_it_gives_across_a_cent_boundary() {
        // At 0.6 per million the four parts round up to 0.015001, the calls together to 0.014999.
        let row = |role: &str, model: &str, input: i64| json!({"role": role, "model": model, "input": input, "calls": 1});
        let mut by = vec![
            row("worker", "m", 6251),
            row("reviewer", "m", 6251),
            row("secretary", "m", 6251),
            row("curator", "m", 6246),
        ];
        let (w, prices) = (Words::new("en"), json!({"m": {"input": 0.6}}));
        for priced_only in [false, true] {
            if priced_only {
                by.push(row("worker", "unpriced", 1));
            }
            let day = json!({"day": "2026-01-01", "by_role": by});
            let d = day_entry(day["day"].clone(), &[&day], &prices, &w);
            let (key, said) = match priced_only {
                false => ("cost", "cost_words"),
                true => ("cost_priced", "cost_priced_words"),
            };
            assert_eq!(d[key].as_f64(), Some(0.015001), "{d}");
            assert!(d[said].as_str().unwrap().starts_with("0.02 "), "{d}");
        }
    }

    #[test]
    fn the_same_clause_number_of_two_projects_is_two_rows() {
        let u = json!({"prices": null, "tasks": [task("a"), task("b")],
            "task_clauses": {"a": 13, "b": 13}, "task_projects": {"a": "loom", "b": "weft"},
            "landed": []});
        let c = clauses(&u, &Words::new("en"));
        assert_eq!(c.len(), 2, "{c:?}");
        assert_eq!(c[0]["project"], json!("loom"));
        assert_eq!(c[1]["project"], json!("weft"));
        assert_eq!(c[0]["input"], json!(1));
    }

    #[test]
    fn a_pull_request_several_tasks_landed_shows_under_each_of_their_clauses() {
        let pr = |t: &str| json!({"task_id": t, "repo": "o/loom", "pr": 5});
        let u = json!({"prices": null, "tasks": [task("a"), task("b")],
            "task_clauses": {"a": 1, "b": 2}, "task_projects": {"a": "loom", "b": "loom"},
            "landed": [pr("a"), pr("b")]});
        let c = clauses(&u, &Words::new("en"));
        assert_eq!(c[0]["prs"].as_array().unwrap().len(), 1, "{c:?}");
        assert_eq!(c[1]["prs"].as_array().unwrap().len(), 1, "{c:?}");
    }
}
