//! Issue 986: `makiba screen history` reads a task's events in pages of the read surface's bound
//! (`status_local::events`, at most 1000 a call) and stops at a page shorter than that bound. A
//! task of exactly 1000 events fills one page whole: the next page is empty and the history holds
//! every one of them, once. Were the read surface's bound ever lowered below the verb's page, a
//! full page would read as short and this history would be cut.

use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};
use std::process::{Command, Stdio};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

#[test]
fn history_of_exactly_one_full_page_is_read_whole() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    for d in ["state", "config"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let w = StateWriter::open(&root.join("state/state.db")).unwrap();
    w.ensure_project("acme", None, Some("https://github.com/acme/widget"))
        .unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t-page",
        project_slug: "acme",
        title: Some("Screen verb"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    w.begin().unwrap();
    let mut ids = Vec::new();
    for i in 0..1000 {
        let payload = json!({"state": "start", "text": format!("plan {i}")});
        ids.push(
            w.append_event(&NewEvent {
                kind: "worker_reported",
                actor: Some("t-page"),
                payload: Some(&payload),
                run_task_id: Some("t-page"),
                ..Default::default()
            })
            .unwrap(),
        );
    }
    w.commit().unwrap();
    let out = Command::new(MAKIBA)
        .args(["screen", "history", "--task", "t-page", "--lang", "en"])
        .env("MAKIBA_STATE_DIR", root.join("state"))
        .env("MAKIBA_PERSON_KEY", root.join("config/person.key"))
        .env("MAKIBA_GATE_KEY", root.join("config/gate.key"))
        .env("MAKIBA_APPROVAL_KEY", root.join("config/approval.key"))
        .env("MAKIBA_DOOR", "none")
        .env("MAKIBA_PORT", "0")
        .env("MAKIBA_BASE", "stub")
        .env("LANG", "C")
        .env_remove("LC_ALL")
        .env_remove("LC_MESSAGES")
        .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "makiba screen history failed: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let got: Vec<i64> = v["history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect();
    assert_eq!(got.len(), 1000);
    assert_eq!(got, ids, "every event of the task, once, oldest first");
}
