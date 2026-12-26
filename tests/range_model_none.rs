//! Issue 1405: a range proposed with `model` `none` runs its tasks on Claude Code's default, as
//! one proposed with no model does: nothing is stored, and the argument vector of the task's
//! launch carries no `--model`.
//!
//! Each test opens a state of its own with project `p` (GitHub `o/p`) and a door on the stand-in
//! base, in this process. The read and the dispatch are the belt's own pass with `gh` a stand-in
//! script, so no test reaches the network. The dispatched launch is then put at `settings_ready`
//! with agent `claude_code` and launched by `Launch::pass` on a base that keeps every launch
//! spec and runs nothing: no `claude` is started. A time cap is only a hang watchdog.

mod common;

use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, EventStream, LaunchSpec, Terminal, TerminalRef,
};
use makiba::daemon::belt::{Belt, read_ranges};
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::launch::Launch;
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);

/// `gh issue|pr list|view`: the file of the answers folder named for the call, else an empty list
/// (or, for a `view`, a failure).
const STAND_IN: &str = r#"#!/bin/sh
case "$1 $2" in
  "issue list") case "$*" in *"--state open"*) cat "$FAKE_GH_DIR/issue-open.json" ;; *) echo '[]' ;; esac ;;
  "pr list") echo '[]' ;;
  *) echo "not found" >&2; exit 1 ;;
esac
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// What the tests of this file share: the stand-in `gh` and its answer (#5 open), and the folders
/// `makibad` is told of.
fn init() {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(
            &script,
            common::issue_authors::answers(STAND_IN, common::issue_authors::Known::Flat),
        );
        let five = json!({"number": 5, "title": "Five", "body": "Do five.", "labels": [],
                          "milestone": null, "createdAt": "2026-11-01T00:00:00Z",
                          "updatedAt": "2026-11-01T00:00:00Z", "comments": []});
        std::fs::write(root.join("issue-open.json"), json!([five]).to_string()).unwrap();
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", &root);
            std::env::set_var("MAKIBA_GOALS_DIR", root.join("goals"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
            std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "4");
        }
    });
}

/// The stand-in base, with every launch spec kept.
struct Recording {
    stub: Stub,
    launched: Arc<Mutex<Vec<LaunchSpec>>>,
}

impl Base for Recording {
    fn name(&self) -> &'static str {
        self.stub.name()
    }
    fn hello(&self) -> Result<BaseInfo, BaseError> {
        self.stub.hello()
    }
    fn launch(&self, spec: &LaunchSpec) -> Result<TerminalRef, BaseError> {
        self.launched.lock().unwrap().push(spec.clone());
        self.stub.launch(spec)
    }
    fn list(&self) -> Result<Vec<Terminal>, BaseError> {
        self.stub.list()
    }
    fn get(&self, t: &TerminalRef) -> Result<Terminal, BaseError> {
        self.stub.get(t)
    }
    fn read(&self, t: &TerminalRef, lines: usize) -> Result<Vec<String>, BaseError> {
        self.stub.read(t, lines)
    }
    fn keys(&self, t: &TerminalRef, keys: &[&str]) -> Result<(), BaseError> {
        self.stub.keys(t, keys)
    }
    fn send(&self, t: &TerminalRef, text: &str, only_if_idle: bool) -> Result<(), BaseError> {
        self.stub.send(t, text, only_if_idle)
    }
    fn end(&self, t: &TerminalRef) -> Result<(), BaseError> {
        self.stub.end(t)
    }
    fn events(&self) -> Result<EventStream, BaseError> {
        self.stub.events()
    }
    fn start(&self) -> Result<(), BaseError> {
        self.stub.start()
    }
    fn worker_denies(&self) -> BaseDenies {
        self.stub.worker_denies()
    }
}

fn read_only(db: &Path) -> Connection {
    Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

/// A range of #5 proposed with `extra`, approved, its task dispatched by the belt and launched.
/// The range's `model` on the read surface, and the argument vector of the launch.
fn launch_one(extra: Value) -> (Value, Vec<String>) {
    init();
    let tmp = tempfile::tempdir().unwrap();
    let db: PathBuf = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let w = StateWriter::open(&db).unwrap();

    let mut args = json!({"action": "propose", "project": "p", "issues": [5], "at_once": 1,
                          "budget_tasks": 1, "brief_head": "The brief head."});
    for (k, v) in extra.as_object().unwrap() {
        args[k] = v.clone();
    }
    let id = door
        .handle(Some(&secretary), "range", args, None, true)
        .unwrap_or_else(|e| panic!("propose: {e:?}"))["id"]
        .as_i64()
        .unwrap();

    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    let mut pass_until = |what: &str, sql: &str, arg: i64| -> i64 {
        let start = Instant::now();
        loop {
            w.transaction(|w| belt.pass(w))
                .unwrap_or_else(|e| panic!("pass: {e:?}"));
            let found: Option<i64> = read_only(&db)
                .query_row(sql, params![arg], |r| r.get(0))
                .unwrap();
            if let Some(found) = found {
                return found;
            }
            assert!(start.elapsed() < WAIT, "watchdog: no {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    const COMPLETE_READ: &str = "SELECT max(id) FROM events WHERE kind = 'range_read' AND id > ?1
         AND json_extract(payload_json, '$.complete') = 1";
    let draft = pass_until("read of the draft", COMPLETE_READ, 0);
    let approved = door
        .handle(
            Some(&person),
            "range",
            json!({"action": "approve", "id": id, "read": draft,
                   "approval_mode": makiba::daemon::gate::merge_approval_mode()}),
            None,
            false,
        )
        .unwrap_or_else(|e| panic!("approve: {e:?}"));
    assert_eq!(approved["status"], json!("active"), "{approved}");
    pass_until(
        "dispatch",
        "SELECT max(l.id) FROM run_launch l JOIN runs r ON r.id = l.run_id WHERE r.range_id = ?1",
        id,
    );

    // The launch as its preparation would leave it, for Claude Code's module.
    let workplace = tmp.path().join("work");
    std::fs::create_dir_all(&workplace).unwrap();
    w.conn()
        .execute(
            "UPDATE run_launch SET stage = 'settings_ready', agent = 'claude_code',
                    worktree = ?1",
            [workplace.to_string_lossy()],
        )
        .unwrap();
    let launched = Arc::new(Mutex::new(Vec::new()));
    let base = Recording {
        stub: Stub::new(),
        launched: Arc::clone(&launched),
    };
    Launch::new(tmp.path(), "127.0.0.1:1".into())
        .pass(&w, &base)
        .unwrap_or_else(|e| panic!("launch: {e:?}"));

    let model = read_ranges(&read_only(&db))
        .unwrap()
        .into_iter()
        .find(|r| r["id"] == json!(id))
        .unwrap_or_else(|| panic!("range {id} not listed"))["model"]
        .clone();
    let specs = launched.lock().unwrap();
    assert_eq!(specs.len(), 1, "one task is launched: {specs:?}");
    (model, specs[0].argv.clone())
}

fn passes_a_model(argv: &[String]) -> bool {
    argv.iter()
        .any(|a| a == "--model" || a.starts_with("--model="))
}

/// The Issue's case.
#[test]
fn a_range_proposed_with_model_none_launches_without_a_model_argument() {
    let (model, argv) = launch_one(json!({"model": "none"}));
    assert!(!passes_a_model(&argv), "{argv:?}");
    assert_eq!(model, Value::Null);
}

#[test]
fn a_range_proposed_with_no_model_launches_without_a_model_argument() {
    let (model, argv) = launch_one(json!({}));
    assert!(!passes_a_model(&argv), "{argv:?}");
    assert_eq!(model, Value::Null);
}

/// The control: what the two tests above look for is seen when a range names a model.
#[test]
fn a_range_proposed_with_a_model_launches_with_it() {
    let (model, argv) = launch_one(json!({"model": "sonnet"}));
    assert!(
        argv.windows(2).any(|w| w == ["--model", "sonnet"]),
        "{argv:?}"
    );
    assert_eq!(model, json!("sonnet"));
}
