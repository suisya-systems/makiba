//! Declared test of Issue 2830: the screen model's `usage` does not grow with the record. The
//! tasks, the days and the clauses' pull requests are each held to a byte budget, the newest kept,
//! with what is left out said; a running task and a listed one are kept though their calls are the
//! oldest; and every sum still counts every task.

use makiba::screen::{self, Words};
use serde_json::{Value, json};
use std::collections::HashSet;

const NOW_MS: i64 = 1_795_514_400_000;
/// The whole answer of a record of this shape.
const BOUND: usize = 3_000_000;
const TASKS_BYTES: usize = 1_400_000;
const DAYS_BYTES: usize = 400_000;
const PRS_BYTES: usize = 150_000;
/// The pull requests each filler task landed.
const PRS_PER_TASK: usize = 8;

fn row(input: i64, newest_at: &str) -> Value {
    json!({"role": "worker", "model": "m", "input": input, "output": 1, "cache_write": 1,
           "cache_read": 1, "calls": 1, "unknown": [], "newest_at": newest_at})
}

fn task(id: &str, newest_at: &str) -> Value {
    json!({"task_id": id, "by_role": [row(1, newest_at)]})
}

/// The id of the `i`th filler task; all are of one width, a higher one with a newer call.
fn filler(i: usize) -> String {
    format!("t{i:06}")
}

/// The `n`th day from 2020-01-01.
fn date(mut n: usize) -> String {
    let (mut y, mut m) = (2020, 1);
    loop {
        let last = match m {
            2 if y % 4 == 0 => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        if n < last {
            return format!("{y:04}-{m:02}-{:02}", n + 1);
        }
        n -= last;
        m += 1;
        if m > 12 {
            (y, m) = (y + 1, 1);
        }
    }
}

/// A record of `tasks` filler tasks, their landed pull requests and `days` days, beside one
/// running task and one a range lists, both with calls older than every filler's.
fn status(tasks: usize, days: usize) -> Value {
    let old = "2000-01-01T00:00:00.000Z";
    let mut recorded = vec![task("listed", old), task("running", old)];
    let mut clauses = serde_json::Map::new();
    let mut projects = serde_json::Map::new();
    let mut landed = Vec::new();
    for i in 0..tasks {
        let id = filler(i);
        recorded.push(task(&id, &format!("2026-01-01T00:00:00.{i:06}Z")));
        clauses.insert(id.clone(), json!(1));
        projects.insert(id.clone(), json!("loom"));
        for k in 0..PRS_PER_TASK {
            let pr = 100_000 + i * PRS_PER_TASK + k;
            landed.push(json!({"task_id": id, "repo": "o/loom", "pr": pr}));
        }
    }
    let days: Vec<Value> = (0..days)
        .map(|n| {
            let mut d = row(5, old);
            d["day"] = json!(date(n));
            d
        })
        .collect();
    json!({
        "makibad": {"running": true},
        "projects": [{"slug": "loom", "repo": "o/loom"}],
        "runs": [{"task_id": "running", "project": "loom", "status": "in_use", "range_id": 1}],
        "ranges": [{"id": 1, "project": "loom", "status": "active",
                    "items": [{"issue": 10, "place": "landed", "task_id": "listed"}]}],
        "usage": {"prices": null, "tasks": recorded, "overhead": {"by_role": [row(7, old)]},
                  "days": days, "task_clauses": clauses, "task_projects": projects,
                  "landed": landed}
    })
}

fn model(status: &Value) -> Value {
    screen::model(status, NOW_MS, &Words::new("en"))
}

fn arr(v: &Value) -> &Vec<Value> {
    v.as_array().unwrap_or_else(|| panic!("no list: {v}"))
}

/// What a list takes in the answer: each entry and the comma after it.
fn bytes(list: &[Value]) -> usize {
    list.iter().map(|e| e.to_string().len() + 1).sum()
}

fn ids(tasks: &[Value]) -> Vec<String> {
    tasks
        .iter()
        .map(|t| t["task_id"].as_str().unwrap().to_string())
        .collect()
}

fn clause_of<'a>(usage: &'a Value, clause: &Value) -> &'a Value {
    arr(&usage["clauses"])
        .iter()
        .find(|c| c["clause"] == *clause)
        .unwrap_or_else(|| panic!("no clause {clause}"))
}

/// Checks the answer of `status(tasks, days)` and gives its size and what it kept of each list.
fn check(tasks: usize, days: usize) -> (usize, [usize; 3]) {
    let m = model(&status(tasks, days));
    let size = m.to_string().len();
    assert!(size < BOUND, "{tasks} tasks: {size} bytes");
    let u = &m["usage"];

    // The tasks: the running and the listed one, then the newest fillers that fit, by id.
    let kept = arr(&u["tasks"]);
    let fillers = kept.len() - 2;
    let mut want = vec!["listed".to_string(), "running".to_string()];
    want.extend((tasks - fillers..tasks).map(filler));
    assert_eq!(ids(kept), want);
    let one = bytes(&kept[2..3]);
    assert!(bytes(kept) <= TASKS_BYTES, "{}", bytes(kept));
    assert!(bytes(kept) + one > TASKS_BYTES, "{} + {one}", bytes(kept));
    assert_eq!(u["tasks_total"], json!(tasks + 2));
    assert_eq!(u["tasks_left_out"], json!(tasks + 2 - kept.len()));

    // The days: the newest that fit, each the sum of every task's calls of it.
    let shown = arr(&u["days"]);
    let want: Vec<Value> = (days - shown.len()..days).map(|n| json!(date(n))).collect();
    let got: Vec<Value> = shown.iter().map(|d| d["day"].clone()).collect();
    assert_eq!(got, want);
    // Days may also take what the tasks leave of their own budget.
    let room = DAYS_BYTES + TASKS_BYTES.saturating_sub(bytes(kept));
    assert!(bytes(shown) <= room, "{} > {room}", bytes(shown));
    assert!(bytes(shown) + bytes(&shown[..1]) > room);
    assert!(shown.iter().all(|d| d["input"] == json!(5)));
    assert_eq!(u["days_total"], json!(days));
    assert_eq!(u["days_left_out"], json!(days - shown.len()));

    // The clause's pull requests: the newest that fit, of kept tasks, in landed order.
    let c = clause_of(u, &json!(1));
    let prs = arr(&c["prs"]);
    let landed = tasks * PRS_PER_TASK;
    let got: Vec<i64> = prs.iter().map(|p| p["pr"].as_i64().unwrap()).collect();
    let want: Vec<i64> = (landed - prs.len()..landed)
        .map(|k| 100_000 + k as i64)
        .collect();
    assert_eq!(got, want);
    let listed: HashSet<String> = ids(kept).into_iter().collect();
    assert!(ids(prs).iter().all(|t| listed.contains(t)));
    assert!(bytes(prs) <= PRS_BYTES, "{}", bytes(prs));
    assert!(bytes(prs) + bytes(&prs[..1]) > PRS_BYTES);
    assert_eq!(c["prs_total"], json!(landed));
    assert_eq!(c["prs_left_out"], json!(landed - prs.len()));
    let more = c["words"]["more"].as_str().unwrap_or_default();
    assert!(more.contains(&(landed - prs.len()).to_string()), "{more}");

    // The sums count every task, kept or not.
    assert_eq!(c["input"], json!(tasks));
    assert_eq!(clause_of(u, &Value::Null)["input"], json!(2));
    assert_eq!(u["overhead"]["input"], json!(7));
    assert_eq!(m["ranges"][0]["usage"]["input"], json!(1));

    (size, [kept.len(), shown.len(), prs.len()])
}

#[test]
fn the_answer_is_bounded_and_no_larger_with_twice_the_record() {
    let (size, kept) = check(3000, 400);
    let (twice_size, twice_kept) = check(6000, 800);
    assert_eq!(twice_kept, kept);
    // Only the counts and the sums gain digits.
    assert!(twice_size <= size + 1024, "{size} then {twice_size}");
}

#[test]
fn a_record_of_few_tasks_is_given_whole() {
    let s = status(3, 5);
    let m = model(&s);
    let u = &m["usage"];
    assert_eq!(ids(arr(&u["tasks"])), ids(arr(&s["usage"]["tasks"])), "{u}");
    assert_eq!(arr(&u["days"]).len(), 5);
    let c = clause_of(u, &json!(1));
    assert_eq!(c["prs"], s["usage"]["landed"]);
    assert_eq!(c["words"].get("more"), None);
    for (v, key) in [
        (&u["tasks_left_out"], "tasks"),
        (&u["days_left_out"], "days"),
        (&c["prs_left_out"], "pull requests"),
    ] {
        assert_eq!(*v, json!(0), "{key}");
    }
    assert_eq!(u["tasks_total"], json!(5));
    assert_eq!(u["days_total"], json!(5));
    assert_eq!(c["prs_total"], json!(3 * PRS_PER_TASK));
}
