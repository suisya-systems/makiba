//! Issue 829: `makiba holder-cost --from` at `i64::MIN` must not overflow. The span is read from
//! the event after `from - 1`; at the least `i64` that subtraction has no value, so a `--from` at
//! or below 1 reads the span from the first event, as `--from 1` does.
//!
//! No `makibad` runs here: the ledger is written with `StateWriter` and read by the built binary.

use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Output, Stdio};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

fn event(w: &StateWriter, kind: &str, task: &str, payload: Value) -> i64 {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: Some(task),
        ..Default::default()
    })
    .unwrap()
}

fn holder_cost(root: &Path, from: i64, to: i64) -> Output {
    Command::new(MAKIBA)
        .args([
            "holder-cost",
            &format!("--from={from}"),
            &format!("--to={to}"),
            "--json",
        ])
        .env("MAKIBA_STATE_DIR", root.join("state"))
        .env("MAKIBA_PERSON_KEY", root.join("config/person.key"))
        .env("MAKIBA_GATE_KEY", root.join("config/gate.key"))
        .env("MAKIBA_APPROVAL_KEY", root.join("config/approval.key"))
        .env("MAKIBA_DOOR", "none")
        .env("MAKIBA_PORT", "0")
        .env("MAKIBA_BASE", "stub")
        .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn report(root: &Path, from: i64, to: i64) -> Value {
    let out = holder_cost(root, from, to);
    assert!(
        out.status.success(),
        "makiba holder-cost --from={from} --to={to} failed ({:?}): {}{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "makiba holder-cost printed no JSON ({e}): {}",
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

#[test]
fn a_from_at_the_least_i64_reads_the_span_from_the_first_event() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    for d in ["state", "config"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    std::fs::write(root.join("config/gate.key"), "gate-key-829\n").unwrap();
    let w = StateWriter::open(&root.join("state/state.db")).unwrap();
    w.ensure_project("acme", None, Some("https://github.com/acme/widget"))
        .unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t-829",
        project_slug: "acme",
        title: Some("Holder cost"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    event(
        &w,
        "belt_dispatched",
        "t-829",
        json!({"range_id": 1, "issue": 829, "task_id": "t-829", "design_only": false}),
    );
    let last = event(
        &w,
        "pr_merged",
        "t-829",
        json!({"repo": "acme/widget", "pr": 8290, "title": "T",
               "merged_at": "2026-12-05T00:00:00Z", "merge_commit": format!("{:0>40}", 8290),
               "task_id": "t-829", "merged_by": "someone", "merged_via": "gate"}),
    );
    drop(w);

    let from_one = report(&root, 1, last);
    assert_eq!(
        from_one["landed"].as_array().map(Vec::len),
        Some(1),
        "the ledger's one landing is in the span 1..={last}: {from_one}"
    );
    let mut from_min = report(&root, i64::MIN, last);
    assert_eq!(
        from_min["span"]["from"],
        json!(i64::MIN),
        "the report names the span as asked: {from_min}"
    );
    from_min["span"]["from"] = json!(1);
    assert_eq!(
        from_min, from_one,
        "--from at i64::MIN reads the same events as --from 1"
    );
}
