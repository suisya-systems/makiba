//! The tokens of each task and what they cost at the person's price table (Issue 2482), in the
//! screen model: `usage` (per task, the overhead as a row of its own, per day) and each range's
//! `usage` (the sums of its tasks). Read from the status read's `usage` (`daemon::usage::read_json`).
//!
//! A sum adds the rows of its parts (a row: one role and model, or one day and model). The cost is
//! tokens times the price per million tokens of the row's model and kind. It is `null`, never
//! zero, when a model has no price or a row's `unknown` names a kind; `cost_unknown` names them.

use crate::words::Words;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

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
        "cost_priced": cost_priced, "cost_priced_words": null,
        "left_out": {"calls": left_calls, "input": left[0], "output": left[1],
                     "cache_write": left[2], "cache_read": left[3],
                     "models": models, "kinds": kinds},
        "cache_share": share,
        "cost_words": null,
        "price_basis_words": w.get("usage.price_basis"),
        "cache_share_words": share.map(|s| w.fill("usage.cache_share",
            &[("n", format!("{:.0}", s * 100.0))])),
    });
    say_cost(&mut v, false, w);
    v
}

/// Sets `cost_words` and `cost_priced_words` of the sum `v` from its numbers and the models and
/// kinds it names; `more`: some models are not named in it.
fn say_cost(v: &mut Value, more: bool, w: &Words) {
    let names = |key: &str| {
        list_of(&v["cost_unknown"][key])
            .into_iter()
            .filter_map(Value::as_str)
    };
    let why: Vec<&str> = names("models")
        .chain(more.then_some("\u{2026}"))
        .chain(names("kinds"))
        .collect();
    let why = why.join(", ");
    let cost = v["cost"].as_f64();
    let words = match cost {
        Some(c) => w.fill("usage.cost", &[("cost", format!("{c:.2}"))]),
        None => w.fill("usage.cost_unknown", &[("why", why.clone())]),
    };
    let priced = match v["cost_priced"].as_f64() {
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
    v["cost_words"] = json!(words);
    v["cost_priced_words"] = json!(priced);
}

/// The most model names a sum of a page has, and the most characters of one (Issue 2832).
const MODELS_NAMED: usize = 5;
const MODEL_CHARS: usize = 60;

/// Holds every sum in `v` to `MODELS_NAMED` model names, its words made from those; `models_total`
/// beside a list of them counts them all.
pub(crate) fn name_few_models(v: &mut Value, w: &Words) {
    if v["cost_unknown"]["models"].is_array() {
        let all = list_of(&v["cost_unknown"]["models"]).len();
        let mut cut = all > MODELS_NAMED;
        for part in ["cost_unknown", "left_out"] {
            v[part]["models_total"] = json!(all);
            if let Some(models) = v[part]["models"].as_array_mut() {
                models.truncate(MODELS_NAMED);
                for m in models {
                    cut |= cut_text(m, MODEL_CHARS);
                }
            }
        }
        // A sum that names every model whole keeps its words, those of a day with no call too.
        if cut {
            say_cost(v, all > MODELS_NAMED, w);
        }
    }
    match v {
        Value::Object(o) => o.values_mut().for_each(|v| name_few_models(v, w)),
        Value::Array(a) => a.iter_mut().for_each(|v| name_few_models(v, w)),
        _ => {}
    }
}

/// Holds the text `v` to `most` characters, the last one then `…`; whether it was longer.
pub(crate) fn cut_text(v: &mut Value, most: usize) -> bool {
    let Some(t) = v.as_str().filter(|t| t.chars().count() > most) else {
        return false;
    };
    let mut kept: String = t.chars().take(most - 1).collect();
    kept.push('\u{2026}');
    *v = json!(kept);
    true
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
    let mut v = day_sums(&split, prices, w);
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
pub(crate) fn days(all: &[&Value], prices: &Value, w: &Words) -> Vec<Value> {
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

pub(crate) fn list_of(v: &Value) -> Vec<&Value> {
    v.as_array().into_iter().flatten().collect()
}

/// One entry of `usage.tasks`: the task's sum, its parts by role, each review round with the
/// worker's sum before it, and the worker's sum since the last round (Issue 2788).
pub(crate) fn task_entry(t: &Value, prices: &Value, w: &Words) -> Value {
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

// Issue 2830: the record only grows, and the whole model is one message to the screen, so each
// list of `usage` that grows with it is held to a number of bytes, the newest kept. Every sum
// still counts every task.

/// The most bytes of `usage.tasks`, but for the tasks kept whatever it takes (`part`).
const TASKS_BYTES: usize = 1_400_000;
/// The most bytes of `usage.days`, beside what `usage.tasks` leaves of its own.
const DAYS_BYTES: usize = 400_000;
/// The most bytes of the `prs` of all of `usage.clauses` together.
const PRS_BYTES: usize = 150_000;

/// What `entry` takes in the answer: its text and the comma after it.
fn bytes(entry: &Value) -> usize {
    entry.to_string().len() + 1
}

/// Every text under a key `task_id`, or `task` (a shell step's), anywhere in `v`.
fn named_tasks<'a>(v: &'a Value, out: &mut HashSet<&'a str>) {
    match v {
        Value::Object(o) => {
            for key in ["task_id", "task"] {
                out.extend(o.get(key).and_then(Value::as_str));
            }
            o.values().for_each(|v| named_tasks(v, out));
        }
        Value::Array(a) => a.iter().for_each(|v| named_tasks(v, out)),
        _ => {}
    }
}

fn id_of(t: &Value) -> &str {
    t["task_id"].as_str().unwrap_or("")
}

/// The time of the newest call of the task `t` of the status read's `usage`, where one is known.
pub(crate) fn newest_of(t: &Value) -> Option<&str> {
    rows_of(t)
        .into_iter()
        .filter_map(|r| r["newest_at"].as_str())
        .max()
}

/// The entries of `usage.tasks`, in the read's order: those of `listed`, whatever their size,
/// then those with the newest calls while all of them stay within `TASKS_BYTES`.
fn task_entries(tasks: &[&Value], listed: &HashSet<&str>, prices: &Value, w: &Words) -> Vec<Value> {
    let mut kept: Vec<Option<Value>> = vec![None; tasks.len()];
    let mut others: Vec<(Option<&str>, usize)> = Vec::new();
    let mut total = 0;
    for (i, t) in tasks.iter().enumerate() {
        if listed.contains(id_of(t)) {
            let entry = task_entry(t, prices, w);
            total += bytes(&entry);
            kept[i] = Some(entry);
        } else {
            others.push((newest_of(t), i));
        }
    }
    // Newest first, a task with no known time last, one time's tasks in the read's order.
    others.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    for (_, i) in others {
        let entry = task_entry(tasks[i], prices, w);
        total += bytes(&entry);
        if total > TASKS_BYTES {
            break;
        }
        kept[i] = Some(entry);
    }
    kept.into_iter().flatten().collect()
}

/// The newest of `days` (the list's end) within `room` bytes, at least one.
fn newest_days(mut days: Vec<Value>, room: usize) -> Vec<Value> {
    let mut total = 0;
    let fit = days
        .iter()
        .rev()
        .take_while(|d| {
            total += bytes(d);
            total <= room
        })
        .count();
    days.split_off(days.len() - fit.max(1).min(days.len()))
}

/// The repository of a landed pull request, as compared: the case of its name says nothing.
fn repo_of(p: &Value) -> String {
    p["repo"].as_str().unwrap_or("").to_lowercase()
}

/// Of the `prs` of all of `clauses`, keeps those whose task has its entry or has no recorded
/// call (not in `left`), and of those the newest landed within `PRS_BYTES`; each clause says how
/// many it has and how many are left out.
fn cut_prs(clauses: &mut [Value], u: &Value, left: &HashSet<&str>, w: &Words) {
    let key = |p: &Value| {
        (
            id_of(p).to_string(),
            repo_of(p),
            p["pr"].as_i64().unwrap_or(0),
        )
    };
    let landed: HashMap<_, usize> = list_of(&u["landed"])
        .into_iter()
        .enumerate()
        .map(|(at, p)| (key(p), at))
        .collect();
    // Where each listed pull request first landed, taken before another task may stand for it.
    let places: Vec<Vec<usize>> = clauses
        .iter()
        .map(|c| {
            list_of(&c["prs"])
                .into_iter()
                .map(|p| landed.get(&key(p)).copied().unwrap_or(0))
                .collect()
        })
        .collect();
    // A pull request that several tasks of one clause landed is listed once (`clauses`), under
    // the first of them: where that one is left out, under one that is not.
    let shared = |p: &Value| {
        let task = id_of(p);
        let clause = u["task_clauses"][task].as_u64();
        (
            clause,
            clause.and(u["task_projects"][task].as_str().map(str::to_string)),
            repo_of(p),
            p["pr"].as_i64().unwrap_or(0),
        )
    };
    let mut kept: HashMap<_, &Value> = HashMap::new();
    for p in list_of(&u["landed"]) {
        if !left.contains(id_of(p)) {
            kept.entry(shared(p)).or_insert(p);
        }
    }
    for c in clauses.iter_mut() {
        for p in c["prs"].as_array_mut().into_iter().flatten() {
            if left.contains(id_of(p))
                && let Some(q) = kept.get(&shared(p))
            {
                *p = (*q).clone();
            }
        }
    }
    let mut newest: Vec<(usize, &Value)> = clauses
        .iter()
        .zip(&places)
        .flat_map(|(c, at)| at.iter().copied().zip(list_of(&c["prs"])))
        .filter(|(_, p)| !left.contains(id_of(p)))
        .collect();
    newest.sort_by_key(|p| std::cmp::Reverse(p.0));
    let mut total = 0;
    let fits: HashSet<usize> = newest
        .into_iter()
        .take_while(|(_, p)| {
            total += bytes(p);
            total <= PRS_BYTES
        })
        .map(|(at, _)| at)
        .collect();
    for (c, places) in clauses.iter_mut().zip(places) {
        let all = c["prs"].as_array().map_or(0, Vec::len);
        if let Some(prs) = c["prs"].as_array_mut() {
            let mut at = places.into_iter();
            prs.retain(|p| {
                let fit = at.next().is_some_and(|at| fits.contains(&at));
                fit && !left.contains(id_of(p))
            });
        }
        let out = all - c["prs"].as_array().map_or(0, Vec::len);
        c["prs_total"] = json!(all);
        c["prs_left_out"] = json!(out);
        if out > 0 {
            c["words"]["more"] = json!(w.fill("list.more", &[("n", out.to_string())]));
        }
    }
}

/// The model's `usage`, or `None` when the status read carries none. `model` is the screen's
/// model built so far: every task it names, and every run of the read, keeps its entry.
pub fn part(status: &Value, model: &Value, w: &Words) -> Option<Value> {
    let u = status.get("usage").filter(|u| u.is_object())?;
    let prices = &u["prices"];
    let recorded = list_of(&u["tasks"]);
    let mut listed = HashSet::new();
    named_tasks(model, &mut listed);
    named_tasks(&status["runs"], &mut listed);
    let tasks = task_entries(&recorded, &listed, prices, w);
    let overhead = overhead(u, w);
    let all_days = days(&list_of(&u["days"]), prices, w);
    let days_total = all_days.len();
    let unused = TASKS_BYTES.saturating_sub(tasks.iter().map(bytes).sum());
    let days = newest_days(all_days, DAYS_BYTES + unused);
    // A pull request is listed only where what its task came to can be read beside it.
    let shown: HashSet<&str> = tasks.iter().map(id_of).collect();
    let left: HashSet<&str> = recorded
        .iter()
        .map(|t| id_of(t))
        .filter(|t| !shown.contains(t))
        .collect();
    let mut clauses = clauses(u, w);
    cut_prs(&mut clauses, u, &left, w);
    Some(json!({
        "tasks_total": recorded.len(), "tasks_left_out": recorded.len() - tasks.len(),
        "days_total": days_total, "days_left_out": days_total - days.len(),
        "clauses": clauses,
        "tasks": tasks, "overhead": overhead, "days": days,
        // Issue 2506: the period every sum is of, null for all time.
        "period": u["period"].clone(),
        "words": part_words(w),
    }))
}

/// The sums of what belongs to no task, of the status read's `usage`.
fn overhead(u: &Value, w: &Words) -> Value {
    if u["overhead"].is_object() {
        sums(&rows_of(&u["overhead"]), &u["prices"], w)
    } else {
        Value::Null
    }
}

fn part_words(w: &Words) -> Value {
    json!({"heading": w.get("usage.heading"), "overhead": w.get("usage.overhead"),
           "at_api_prices": w.get("usage.at_api_prices"),
           "clauses_heading": w.get("usage.clauses_heading")})
}

/// `usage` of interface 4 (Issue 2836), or `None` when the status read carries none: the sum of
/// every run of the read that has a recorded call, in the read's order, and of what belongs to no
/// task. Every other list of `usage` is read by page.
pub(crate) fn first_part(status: &Value, w: &Words) -> Option<Value> {
    let u = status.get("usage").filter(|u| u.is_object())?;
    let recorded = list_of(&u["tasks"]);
    let running: Vec<Value> = list_of(&status["runs"])
        .into_iter()
        .filter_map(|r| {
            let t = recorded.iter().find(|t| t["task_id"] == r["task_id"])?;
            let mut sum = sums(&rows_of(t), &u["prices"], w);
            sum["task_id"] = t["task_id"].clone();
            Some(sum)
        })
        .collect();
    // `read_first` counts the tasks it does not read; a whole read has them all.
    let total = match u["tasks_total"].as_u64() {
        Some(n) => n,
        None => recorded.len() as u64,
    };
    Some(
        json!({"words": part_words(w), "period": null, "overhead": overhead(u, w),
                "tasks_total": total, "running": running}),
    )
}

/// Issue 2483: the sums per goal clause, read from the status read's `usage`: each task is under
/// the clause its Issue named at dispatch (`task_clauses`), else under `clause` null ("no
/// clause"). A clause shows under its id whether or not the ledger still has it. `prs` are the
/// landed pull requests of the clause's tasks, in the order they landed. A clause is one of a
/// project's ledger, so it is summed per project (`project`, from `task_projects`; null for "no
/// clause", which sums over all projects). Clauses go by number, the null one last.
pub(crate) fn clauses(u: &Value, w: &Words) -> Vec<Value> {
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
    // A pull request that several tasks of one clause landed under shows once.
    let mut seen = HashSet::new();
    for p in u["landed"].as_array().into_iter().flatten() {
        let i = group(&mut groups, key_of(p["task_id"].as_str().unwrap_or("")));
        if seen.insert((i, repo_of(p), p["pr"].as_i64())) {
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
    fn a_shared_pull_request_is_listed_under_a_task_of_the_clause_that_is_kept() {
        let pr = |t: &str| json!({"task_id": t, "repo": "o/loom", "pr": 5});
        let u = json!({"prices": null, "tasks": [task("a"), task("b"), task("c")],
            "task_clauses": {"a": 1, "b": 1, "c": 2},
            "task_projects": {"a": "loom", "b": "loom", "c": "loom"},
            "landed": [pr("a"), pr("b"), pr("c")]});
        let w = Words::new("en");
        let mut c = clauses(&u, &w);
        cut_prs(&mut c, &u, &HashSet::from(["a"]), &w);
        assert_eq!(c[0]["prs"], json!([pr("b")]), "{c:?}");
        assert_eq!(c[0]["prs_total"], json!(1));
        assert_eq!(c[0]["prs_left_out"], json!(0));
    }

    #[test]
    fn a_shared_pull_request_is_as_old_as_its_first_landing() {
        let pr = |t: &str, n: usize| json!({"task_id": t, "repo": "o/loom", "pr": n});
        // Pull request 1 is the oldest and is shared; more than fit the budget landed after it.
        let mut landed = vec![pr("a", 1)];
        landed.extend((2..5000).map(|n| pr("c", n)));
        landed.push(pr("b", 1));
        let u = json!({"prices": null, "tasks": [task("a"), task("b"), task("c")],
            "task_clauses": {"a": 1, "b": 1, "c": 1},
            "task_projects": {"a": "loom", "b": "loom", "c": "loom"}, "landed": landed});
        let w = Words::new("en");
        let mut c = clauses(&u, &w);
        cut_prs(&mut c, &u, &HashSet::from(["a"]), &w);
        let prs = c[0]["prs"].as_array().unwrap();
        assert!(prs.iter().all(|p| p["pr"] != json!(1)), "{:?}", prs[0]);
        assert_eq!(prs.last(), Some(&pr("c", 4999)));
    }

    #[test]
    fn a_repository_named_in_another_case_is_the_same_pull_request() {
        let pr = |t: &str, repo: &str| json!({"task_id": t, "repo": repo, "pr": 5});
        let u = json!({"prices": null, "tasks": [task("a"), task("b")],
            "task_clauses": {"a": 1, "b": 1}, "task_projects": {"a": "loom", "b": "loom"},
            "landed": [pr("a", "Org/Loom"), pr("b", "org/loom")]});
        let w = Words::new("en");
        let mut c = clauses(&u, &w);
        cut_prs(&mut c, &u, &HashSet::from(["a"]), &w);
        assert_eq!(c[0]["prs"], json!([pr("b", "org/loom")]), "{c:?}");
        assert_eq!(c[0]["prs_total"], json!(1));
    }

    #[test]
    fn a_task_only_a_shell_step_names_keeps_its_entry() {
        // The newer tasks alone pass the budget; "a" has no time, so it is the oldest.
        let mut tasks = vec![task("a")];
        tasks.extend((0..3000).map(|i| {
            let mut t = task(&format!("n{i}"));
            t["by_role"][0]["newest_at"] = json!("2026-01-01T00:00:00.000Z");
            t
        }));
        let status = json!({"usage": {"prices": null, "tasks": tasks}});
        let model = json!({"answers": [{"task_id": null, "shell": {"task": "a"}}]});
        let u = part(&status, &model, &Words::new("en")).unwrap();
        assert!(u["tasks_left_out"].as_u64().unwrap() > 0);
        let kept = u["tasks"].as_array().unwrap();
        assert!(kept.iter().any(|t| t["task_id"] == "a"));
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
