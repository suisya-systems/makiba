//! Issue 1634: the version of the rules a `worker_spawned` records belongs to the attempt that
//! started its terminal (found by the key the terminal carries) and to the settings the launch was
//! prepared with. Where either cannot be told, no version is recorded rather than another one.
//!
//! The launch step is driven on the stand-in base; no `makibad` runs.

use makiba::agents::{self, Role, TaskSettings};
use makiba::base::stub::Stub;
use makiba::daemon::launch::Launch;
use makiba::db::writer::{RunUpsert, StateWriter};
use serde_json::{Value, json};
use std::path::Path;

fn queue(w: &StateWriter, root: &Path, task: &str) {
    w.upsert_run(&RunUpsert {
        task_id: task,
        project_slug: "p",
        status: Some("queued"),
        ..Default::default()
    })
    .unwrap();
    let work = root.join(task);
    std::fs::create_dir_all(&work).unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'spawn-' || ?1, 'document',
                     'fake', 'Do it.', ?2, 'settings_ready')",
            rusqlite::params![task, work.to_string_lossy()],
        )
        .unwrap();
}

fn unrecord(w: &StateWriter, task: &str) {
    w.conn()
        .execute(
            "UPDATE run_launch SET stage = 'settings_ready' WHERE spawn_id = 'spawn-' || ?1",
            [task],
        )
        .unwrap();
}

fn rules(w: &StateWriter, task: &str) -> Option<Value> {
    let p: String = w
        .conn()
        .query_row(
            "SELECT payload_json FROM events WHERE kind = 'worker_spawned'
               AND json_extract(payload_json, '$.task_id') = ?1 ORDER BY id DESC LIMIT 1",
            [task],
            |r| r.get(0),
        )
        .unwrap();
    serde_json::from_str::<Value>(&p)
        .unwrap()
        .get("rules")
        .cloned()
}

/// Prepare the settings of `task` as the preparation does.
fn prepare(settings: &Path) {
    let task = TaskSettings {
        role: Some(Role::Worker),
        ..Default::default()
    };
    agents::by_name("fake")
        .unwrap()
        .write_task_settings(settings, &task)
        .unwrap();
}

#[test]
fn the_version_recorded_is_the_attempts_and_the_prepared_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    // SAFETY: the only test of this binary, and no thread of it has started yet.
    unsafe {
        std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        std::env::set_var("MAKIBA_FAKE_AGENT", r#"["/nonexistent", "record"]"#);
    }
    let state = root.join("state");
    let settings = state.join("settings");
    std::fs::create_dir_all(&settings).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    w.ensure_project("p", None, Some("https://github.com/acme/widget"))
        .unwrap();
    let base = Stub::new();
    let pass = || {
        Launch::new(&state, "127.0.0.1:1".into())
            .pass(&w, &base)
            .unwrap()
    };
    let append = |task: &str, text: &str| {
        let path = settings.join(format!("{task}.rules"));
        let mut all = std::fs::read_to_string(&path).unwrap();
        all.push_str(text);
        std::fs::write(path, all).unwrap();
    };

    // A later attempt that started nothing does not change what the terminal was started with.
    prepare(&settings.join("a.json"));
    queue(&w, &root, "a");
    pass();
    let first = rules(&w, "a").expect("a version");
    append("a", &format!("\n{} {}", "0".repeat(64), "f".repeat(64)));
    unrecord(&w, "a");
    pass();
    assert_eq!(rules(&w, "a"), Some(first.clone()));

    // A terminal whose attempt kept nothing (another binary's) takes no other attempt's.
    let kept = std::fs::read_to_string(settings.join("a.rules")).unwrap();
    let key = kept.split_whitespace().next().unwrap().to_string();
    std::fs::write(
        settings.join("a.rules"),
        format!("\n{} {}", "0".repeat(64), "f".repeat(64)),
    )
    .unwrap();
    unrecord(&w, "a");
    pass();
    assert_eq!(rules(&w, "a"), None);

    // Nor is a record cut short taken.
    std::fs::write(settings.join("a.rules"), format!("\n{key} fff")).unwrap();
    unrecord(&w, "a");
    pass();
    assert_eq!(rules(&w, "a"), None);

    // The settings the launch was prepared with count, not the starting binary's.
    prepare(&settings.join("b.json"));
    std::fs::write(settings.join("b.template"), "{\"other\": true}").unwrap();
    queue(&w, &root, "b");
    pass();
    let other = rules(&w, "b").expect("a version");
    assert_ne!(other, first);

    // Settings prepared by a binary that kept no template: no version.
    std::fs::write(settings.join("c.json"), json!({}).to_string()).unwrap();
    queue(&w, &root, "c");
    assert_eq!(pass(), ["w-c"]);
    assert_eq!(rules(&w, "c"), None);
}
