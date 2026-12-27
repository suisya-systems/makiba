//! Declared test of Issue 2389: `docs/screen-model-fields.md` names the screen-model fields an
//! outside reader may rely on, and every field it names is still sent. A field removed or
//! renamed fails here; the way out is the doc's own: raise `screen::INTERFACE`, and change the
//! doc's interface line and field list with it (the doc says so).
//!
//! The doc lists one field per table row, as a dotted path in backticks in the row's first cell;
//! `[]` after a name stands for the entries of a list (at least one entry must carry the rest).

use makiba::screen::{self, Words};
use serde_json::{Value, json};
use std::path::Path;

#[path = "screen_rows_1262.rs"]
mod rows;

const NOW_MS: i64 = 1_795_514_400_000;

fn doc() -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/screen-model-fields.md");
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// The paths of the doc's field table: rows `| `path` | ... |`.
fn listed(doc: &str) -> Vec<String> {
    doc.lines()
        .filter_map(|l| {
            let cell = l.strip_prefix('|')?.split('|').next()?.trim();
            let path = cell.strip_prefix('`')?.strip_suffix('`')?;
            Some(path.to_string())
        })
        .collect()
}

/// The models the fields are looked for in: the recorded fixture with a merge entry and a
/// left-out row that carries its blockers added.
fn models() -> Vec<Value> {
    let mut status = rows::fixture();
    let merge = json!({"repo": "example-org/loom", "pr": 5, "head": "abc", "method": "squash",
                       "verdict": "ok", "reason": null, "warnings": [], "approval": null});
    let mut hand = merge.clone();
    hand["hand"] = json!(true);
    hand["pr"] = json!(6);
    let pending = status["pending"].as_array_mut().unwrap();
    let open = json!({"id": 90, "kind": "merge", "status": "open", "task_id": null,
                      "question": "Merge it?", "created_at": "2026-11-24T09:51:00.000Z",
                      "context": {}, "merge": merge});
    let by_hand = json!({"id": 91, "kind": "question", "status": "escalated", "task_id": null,
                         "question": "Merge it by hand?",
                         "created_at": "2026-11-24T09:52:00.000Z",
                         "context": {}, "merge": hand});
    pending.push(open);
    pending.push(by_hand);
    status["next_work"]["left_out"] = json!([
        {"project": "weft", "repo": "example-org/weft", "issue": 40, "title": "T40",
         "kind": "not_ready", "reason": "blocked",
         "blocked_by": [{"repo": "example-org/weft", "issue": 41, "open": true, "alone": true}]}
    ]);
    // Issue 2482: recorded tokens, so the `usage` fields are sent.
    let row = json!({"role": "worker", "model": "m", "input": 1, "output": 1, "cache_write": 1,
                     "cache_read": 1, "calls": 1, "unknown": []});
    let part = json!({"by_role": [row], "input": 1, "output": 1, "cache_write": 1,
                      "cache_read": 1, "calls": 1, "unknown": []});
    let mut task = part.clone();
    task["task_id"] = json!("r1-10");
    // Issue 2788: a review round, so the fields of `usage.tasks[].rounds[]` are sent.
    task["rounds"] = json!([{"mode": "diff", "round": 1, "verdict": "passed", "running": false,
                             "worker": [row.clone()], "reviewer": [row.clone()]}]);
    task["since_rounds"] = json!([row.clone()]);
    status["usage"] = json!({"tasks": [task], "overhead": part, "prices": null,
        "days": [{"day": "2026-11-24", "model": "m", "input": 1, "output": 1, "cache_write": 1,
                  "cache_read": 1, "calls": 1, "unknown": []}]});
    // Issue 2883: a request, so the fields of `requests[]` are sent.
    status["requests"] = json!([{"key": "00000000000000000000000000000000",
        "received_at": "2026-11-24T09:00:00.000Z", "state": "ended",
        "taken_at": "2026-11-24T09:05:00.000Z", "ended_at": "2026-11-24T09:30:00.000Z",
        "issues": ["example-org/loom#1"], "words": null}]);
    vec![screen::model(&status, NOW_MS, &Words::new("en"))]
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
fn the_doc_names_fields_and_the_interface_they_are_for() {
    let d = doc();
    let line = d
        .lines()
        .find_map(|l| l.strip_prefix("Interface: "))
        .unwrap_or_else(|| panic!("no `Interface: N` line in the doc"));
    assert_eq!(
        line.trim(),
        screen::INTERFACE.to_string(),
        "the doc lists the fields of another interface than screen::INTERFACE: review the list"
    );
    let fields = listed(&d);
    assert!(fields.len() >= 30, "too few fields listed: {fields:?}");
    for must in [
        "answers.entries[].asked_at",
        "answers.entries[].version",
        "ready.not_ready[].blocked_by",
        "ranges[].items[].place",
        "top.tiles",
    ] {
        assert!(fields.iter().any(|f| f == must), "{must} is not listed");
    }
}

#[test]
fn every_listed_field_is_still_sent() {
    let ms = models();
    let gone: Vec<String> = listed(&doc())
        .into_iter()
        .filter(|f| {
            let parts: Vec<&str> = f.split('.').collect();
            !ms.iter().any(|m| resolves(m, &parts))
        })
        .collect();
    assert!(
        gone.is_empty(),
        "fields the doc names that the model no longer sends (raise screen::INTERFACE and change \
         docs/screen-model-fields.md): {gone:?}"
    );
}
