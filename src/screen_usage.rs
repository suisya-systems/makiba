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
    let cost_words = match cost {
        Some(c) => w.fill("usage.cost", &[("cost", format!("{c:.2}"))]),
        None => {
            let mut why: Vec<String> = models.clone();
            why.extend(kinds.iter().map(|k| k.to_string()));
            w.fill("usage.cost_unknown", &[("why", why.join(", "))])
        }
    };
    // Issue 2520: the cost of the priced calls beside what was left out; null, never zero, where
    // no call is priced.
    let cost_priced = (priced_rows > 0).then(|| (priced_cost * 1e6).round() / 1e6);
    let cost_priced_words = match cost_priced {
        Some(c) if cost.is_none() => {
            let mut why: Vec<String> = models.clone();
            why.extend(kinds.iter().map(|k| k.to_string()));
            Some(w.fill(
                "usage.cost_priced",
                &[
                    ("cost", format!("{c:.2}")),
                    ("left", left_calls.to_string()),
                    ("calls", calls.to_string()),
                    ("why", why.join(", ")),
                ],
            ))
        }
        _ => None,
    };
    // Issue 2788: up to when the sum holds.
    let newest = rows.iter().filter_map(|r| r["newest_at"].as_str()).max();
    json!({
        "newest_at": newest,
        "input": total[0], "output": total[1], "cache_write": total[2], "cache_read": total[3],
        "calls": calls, "cost": cost, "cost_unknown": {"models": models, "kinds": kinds},
        "cost_priced": cost_priced, "cost_priced_words": cost_priced_words,
        "left_out": {"calls": left_calls, "input": left[0], "output": left[1],
                     "cache_write": left[2], "cache_read": left[3],
                     "models": models, "kinds": kinds},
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

/// The sums of `rows`, `null` where no call is recorded: nothing to add is not a cost of zero.
fn recorded(rows: &[&Value], prices: &Value, w: &Words) -> Value {
    if rows.is_empty() {
        return Value::Null;
    }
    sums(rows, prices, w)
}

/// Issue 2788: the sums of `rows` (each with its `role`) by part: the worker, the reviews (the
/// readers) and every other role. They add up to the sum of `rows`.
fn roles(rows: &[&Value], prices: &Value, w: &Words) -> Value {
    let part = |keep: &dyn Fn(&str) -> bool| {
        let of: Vec<&Value> = rows
            .iter()
            .filter(|r| keep(r["role"].as_str().unwrap_or("")))
            .copied()
            .collect();
        recorded(&of, prices, w)
    };
    json!({
        "worker": part(&|r| r == "worker"),
        "reviews": part(&|r| r == "reviewer"),
        "other": part(&|r| r != "worker" && r != "reviewer"),
    })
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
