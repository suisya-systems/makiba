//! Issue 2788: a task with no review round goes through the check of the documented fields that
//! `tests/screen_model_fields_doc_2389.rs` makes (its own fixture now has a round), its parts by
//! role add up to its sum, and a round under way gives no readers' sum whatever is recorded.

use makiba::screen::{self, Words};
use serde_json::{Value, json};
use std::path::Path;

#[path = "screen_rows_1262.rs"]
mod rows;

const NOW_MS: i64 = 1_795_514_400_000;

fn row(role: &str, input: i64) -> Value {
    json!({"role": role, "model": "m", "input": input, "output": 1, "cache_write": 1,
           "cache_read": 1, "calls": 1, "unknown": []})
}

/// The recorded fixture with the usage of one task, `task`.
fn model(task: &Value) -> Value {
    let mut status = rows::fixture();
    let overhead = json!({"by_role": [row("secretary", 1)]});
    let mut day = row("worker", 1);
    day["day"] = json!("2026-11-24");
    status["usage"] = json!({"tasks": [task], "overhead": overhead, "prices": null,
                             "days": [day]});
    screen::model(&status, NOW_MS, &Words::new("en"))
}

/// Whether the dotted `path` (with `[]` for list entries) resolves in `v`.
fn resolves(v: &Value, path: &[&str]) -> bool {
    let Some((first, rest)) = path.split_first() else {
        return true;
    };
    let (name, list) = match first.strip_suffix("[]") {
        Some(n) => (n, true),
        None => (*first, false),
    };
    let Some(child) = v.get(name) else {
        return false;
    };
    if list {
        child
            .as_array()
            .is_some_and(|a| a.iter().any(|e| resolves(e, rest)))
    } else {
        resolves(child, rest)
    }
}

#[test]
fn a_task_with_no_round_sends_the_documented_usage_fields() {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/screen-model-fields.md");
    let doc = std::fs::read_to_string(p).unwrap();
    // A task with no round has no entry of `rounds` to carry that entry's own fields.
    let fields: Vec<&str> = doc
        .lines()
        .filter_map(|l| {
            let cell = l.strip_prefix('|')?.split('|').next()?.trim();
            cell.strip_prefix('`')?.strip_suffix('`')
        })
        .filter(|f| f.starts_with("usage.") && !f.starts_with("usage.tasks[].rounds[]."))
        .collect();
    assert!(
        fields.contains(&"usage.tasks[].since_last_round"),
        "{fields:?}"
    );
    let m = model(&json!({"task_id": "r1-10", "by_role": [row("worker", 1)]}));
    let gone: Vec<&&str> = fields
        .iter()
        .filter(|f| !resolves(&m, &f.split('.').collect::<Vec<_>>()))
        .collect();
    assert!(gone.is_empty(), "{gone:?}");
    assert_eq!(m["usage"]["tasks"][0]["rounds"], json!([]));
}

#[test]
fn a_tasks_sum_is_the_sum_of_its_parts() {
    let by_role = [row("worker", 2), row("reviewer", 3), row("secretary", 5)];
    let m = model(&json!({"task_id": "r1-10", "by_role": by_role}));
    let t = &m["usage"]["tasks"][0];
    for key in ["input", "output", "cache_write", "cache_read", "calls"] {
        let parts: i64 = ["worker", "reviews", "other"]
            .iter()
            .map(|part| t["roles"][part][key].as_i64().unwrap())
            .sum();
        assert_eq!(t[key].as_i64(), Some(parts), "{key}: {t}");
    }
    assert_eq!(t["input"], json!(10), "{t}");
}

#[test]
fn a_round_under_way_gives_no_readers_sum_though_calls_are_recorded() {
    let m = model(&json!({"task_id": "r1-10", "by_role": [row("reviewer", 3)],
        "rounds": [{"mode": "diff", "round": 1, "verdict": null, "running": true,
                    "worker": [], "reviewer": [row("reviewer", 3)]}],
        "since_rounds": []}));
    let t = &m["usage"]["tasks"][0];
    assert!(t["rounds"][0]["reviews"].is_null(), "{t}");
    assert_eq!(t["roles"]["reviews"]["input"], json!(3), "{t}");
}
