//! Issue 274: how often each line's holder stopped something. A refusal of a Claude Code hook is
//! left as a record where the launch's settings name it, taken in as the event `hook_refused`, and
//! counted per line of `crate::lines` by `makiba holder-cost --json`.
//!
//! No `makibad` and no clock: the launch is prepared in process, the hooks and `holder-cost` are
//! the built binary, and the pass that takes the records in is called directly.

use makiba::base::BaseDenies;
use makiba::daemon::dispatch::Dispatch;
use makiba::daemon::hook_refused::HookRefused;
use makiba::daemon::prepare::{Places, Prepare};
use makiba::db::writer::{RunUpsert, StateWriter};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const VAR: &str = "MAKIBA_REFUSAL_RECORD";

/// A task id with a dot: the record's name must keep all of it.
const TASK: &str = "t.1";

/// `makiba hook <name>` on `payload`, its records named by `prefix`: the exit code.
fn hook(name: &str, payload: &str, prefix: Option<&str>) -> Option<i32> {
    let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
    c.args(["hook", name])
        .env_remove(VAR)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(prefix) = prefix {
        c.env(VAR, prefix);
    }
    let mut child = c.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    child.wait().unwrap().code()
}

fn bash(command: &str) -> String {
    json!({"tool_name": "Bash", "tool_input": {"command": command}}).to_string()
}

fn files(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .map(|f| f.unwrap().path())
        .collect()
}

/// The settings of the document run `TASK`, prepared as `makibad` prepares it.
fn prepared(root: &Path, w: &StateWriter) -> Value {
    w.ensure_project("p", None, None).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: TASK,
        project_slug: "p",
        status: Some("queued"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree)
             VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'spawn-1', 'document', 'fake',
                     'b', ?2)",
            [TASK, &root.join("docs").join(TASK).to_string_lossy()],
        )
        .unwrap();
    Dispatch::new(4).pass(w).unwrap();
    let places = Places {
        workers: root.join("workers"),
        docs: root.join("docs"),
        repos: root.join("repos"),
        settings: root.join("state/settings"),
        state_db: root.join("state/state.db"),
    };
    let ready = Prepare::new(places, BaseDenies::default()).pass(w).unwrap();
    assert_eq!(ready, [TASK]);
    let file = root.join("state/settings").join(format!("{TASK}.json"));
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

#[test]
fn a_hooks_refusals_are_counted_per_line() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    std::fs::create_dir_all(root.join("state")).unwrap();
    // SAFETY: the only test of this binary, and no thread of it has started yet.
    unsafe {
        std::env::set_var("MAKIBA_PERSON_KEY", root.join("person.key"));
    }
    let w = StateWriter::open(&root.join("state/state.db")).unwrap();

    // The launch's settings name the records, outside the run's write surface.
    let settings = prepared(&root, &w);
    let records = root.join("state/git-hooks/hook-refused");
    let prefix = records.join(format!("w-{TASK}"));
    assert_eq!(
        settings["env"][VAR].as_str(),
        Some(prefix.to_str().unwrap()),
        "{settings}"
    );
    let prefix = prefix.to_str().unwrap();

    // A check that passes, and a refusal with no place named, leave nothing.
    assert_eq!(hook("deny-push", &bash("git log"), Some(prefix)), Some(0));
    let push = bash("git push origin a-branch-of-mine");
    assert_eq!(hook("deny-push", &push, None), Some(2));
    assert_eq!(files(&records), Vec::<PathBuf>::new());

    // A refusal stays a refusal and leaves one record of the hook and the line, not the command.
    assert_eq!(hook("deny-push", &push, Some(prefix)), Some(2));
    let left = files(&records);
    assert_eq!(left.len(), 1, "{left:?}");
    let name = left[0].file_name().unwrap().to_str().unwrap();
    assert!(
        name.starts_with(&format!("w-{TASK}@")) && name.ends_with(".json"),
        "{name}"
    );
    let text = std::fs::read_to_string(&left[0]).unwrap();
    assert!(!text.contains("a-branch-of-mine"), "{text}");
    let record: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(record["hook"], "deny-push", "{record}");
    assert_eq!(record["line"], "L-K2", "{record}");

    // One event for the record, which is gone; a second pass adds nothing.
    let pass = HookRefused::new(&root.join("state"));
    pass.pass(&w).unwrap();
    pass.pass(&w).unwrap();
    assert_eq!(files(&records), Vec::<PathBuf>::new());
    let events: Vec<(String, String)> = w
        .conn()
        .prepare(
            "SELECT r.task_id, e.payload_json FROM events e JOIN runs r ON r.id = e.run_id
             WHERE e.kind = 'hook_refused'",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].0, TASK);
    let payload: Value = serde_json::from_str(&events[0].1).unwrap();
    assert_eq!(payload["line"], "L-K2", "{payload}");
    assert_eq!(payload["agent"], format!("w-{TASK}"), "{payload}");

    // The read: one row for every line and step.
    let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["holder-cost", "--from", "1", "--to", "1000000", "--json"])
        .env("MAKIBA_STATE_DIR", root.join("state"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let rows = report["hook_refusals"].as_array().expect("hook_refusals");
    assert_eq!(rows.len(), makiba::lines::ENTRIES.len(), "{rows:?}");
    let row = |line: &str| rows.iter().find(|r| r["line"] == line).unwrap().clone();
    assert_eq!(
        row("L-K2"),
        json!({"line": "L-K2", "count": 1, "by_hook": {"deny-push": 1}})
    );
    // Held by a hook that has not refused.
    assert_eq!(
        row("L-K8"),
        json!({"line": "L-K8", "count": 0, "by_hook": {}})
    );
    // Held by no hook that records: not a zero.
    assert_eq!(
        row("L-K10"),
        json!({"line": "L-K10", "count": null, "by_hook": {}})
    );
    // Its holder refuses under another line.
    assert_eq!(
        row("S-11"),
        json!({"line": "S-11", "count": null, "by_hook": {}, "counted_under": ["L-K2"]})
    );
    assert_eq!(
        row("L-K12"),
        json!({"line": "L-K12", "count": null, "by_hook": {}, "counted_under": ["L-K3"]})
    );
}
