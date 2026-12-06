//! Issue 1476: a code task is test-first with nobody asking for it.
//!
//! - A worker launched by a range, and one launched by a one-off dispatch, whose brief says
//!   nothing of the order, is given it by its rules file: the test alone first, a report, and the
//!   change only after CI failed there; with the changes that need no test commit.
//! - The secretary's skills follow it: no first push without it, and what the person is told of a
//!   branch pushed without it.
//!
//! The harness is that of tests/range_model_none.rs: a state of the test's own, a door and the
//! belt's own pass in this process, `gh` a stand-in script. The dispatched launch is put at
//! `settings_ready` with agent `claude_code` and launched by `Launch::pass` on a base that keeps
//! every launch spec and runs nothing. A time cap is only a hang watchdog.

mod common;

use makiba::agents;
use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, EventStream, LaunchSpec, Terminal, TerminalRef,
};
use makiba::daemon::belt::Belt;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::launch::Launch;
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::json;
use std::path::Path;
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
        common::exe::write(&script, STAND_IN);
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
        // As the preparation of a worker's launch writes it.
        agents::write_rules(agents::Role::Worker).unwrap();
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

/// `text` with every run of whitespace collapsed to one space.
fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The value after `flag`.
fn value<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
    let i = argv.iter().position(|a| a == flag)?;
    argv.get(i + 1).map(String::as_str)
}

/// The one launch in `w` as its preparation would leave it, launched for Claude Code's module:
/// its argument vector.
fn launch(w: &StateWriter, dir: &Path) -> Vec<String> {
    let workplace = dir.join("work");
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
    Launch::new(dir, "127.0.0.1:1".into())
        .pass(w, &base)
        .unwrap_or_else(|e| panic!("launch: {e:?}"));
    let specs = launched.lock().unwrap();
    assert_eq!(specs.len(), 1, "one task is launched: {specs:?}");
    specs[0].argv.clone()
}

/// The brief in `argv` holds `brief` and nothing of the order, and the rules file it names does.
fn assert_given_the_order(argv: &[String], brief: &str) {
    let given = argv.last().expect("an argument vector");
    assert!(given.contains(brief), "not the brief: {given}");
    for word in ["Acceptance-Test", "test commit", "test-first"] {
        assert!(!given.contains(word), "the brief says {word:?}: {given}");
    }
    let file = value(argv, "--append-system-prompt-file").expect("no rules file");
    let text = flat(&std::fs::read_to_string(file).unwrap());
    let at = text
        .find(" ## Test first ")
        .expect("the worker's rules have no section \"Test first\"");
    let section = &text[at + 4..];
    let section = &section[..section.find(" ## ").unwrap_or(section.len())];
    for phrase in [
        // The order, with nobody asking for it.
        "is test-first, whether or not its brief says so, and whatever commit form the repository's own instructions ask for",
        "See the test fail without the change and pass with it",
        "The first commit of your branch is the test alone",
        "`Acceptance-Test: <path>` for each of these files (a helper or data file under `tests/common/` or `tests/fixtures/` needs none; a test there does)",
        "`report` `done` with \"test commit\", its full id",
        "Commit the change only once the secretary tells you that CI failed at the test commit",
        "never change the declared tests, a file the test commit changed, the test setup",
        "a data or helper file under `tests/` outside `tests/common/` and `tests/fixtures/`, or `.github/`",
        // The changes that need no test commit.
        "No test commit is made for:",
        "a change of only Markdown or files under `docs/`, or of only tests under `tests/`",
        "that leaves the test setup alone",
        "a change that alters no behaviour and nothing under `.github/`",
        "`Refactor-Only: <what is restructured and why behaviour is unchanged>`",
        "a task that goes on with a branch already at origin",
        // What cannot go in this order, and a branch made out of it.
        "`report` `blocked` before your first commit",
        "the repository has no CI that runs on pull requests",
        "once pushed, such a branch cannot be mended",
    ] {
        assert!(
            section.contains(phrase),
            "the section \"Test first\" of the worker's rules does not say {phrase:?}"
        );
    }
}

/// A state with project `p`, and a door on it: the door, the person's and the secretary's keys.
fn org(db: &Path) -> (Door, String, String) {
    init();
    let w = StateWriter::open(db).unwrap();
    w.ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    (door, person, secretary)
}

#[test]
fn a_range_task_gets_the_order_with_a_brief_head_that_does_not_mention_it() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let (door, person, secretary) = org(&db);
    let w = StateWriter::open(&db).unwrap();
    let id = door
        .handle(
            Some(&secretary),
            "range",
            json!({"action": "propose", "project": "p", "issues": [5], "at_once": 1,
                   "budget_tasks": 1, "brief_head": "The brief head."}),
            None,
            true,
        )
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
    let draft = pass_until(
        "read of the draft",
        "SELECT max(id) FROM events WHERE kind = 'range_read' AND id > ?1
         AND json_extract(payload_json, '$.complete') = 1",
        0,
    );
    door.handle(
        Some(&person),
        "range",
        json!({"action": "approve", "id": id, "read": draft,
               "approval_mode": makiba::daemon::gate::merge_approval_mode()}),
        None,
        false,
    )
    .unwrap_or_else(|e| panic!("approve: {e:?}"));
    pass_until(
        "dispatch",
        "SELECT max(l.id) FROM run_launch l JOIN runs r ON r.id = l.run_id WHERE r.range_id = ?1",
        id,
    );
    let argv = launch(&w, tmp.path());
    assert_given_the_order(&argv, "The brief head.");
    assert_given_the_order(&argv, "Do five.");
}

#[test]
fn a_one_off_task_gets_the_order_with_a_brief_that_does_not_mention_it() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let (door, _, secretary) = org(&db);
    door.handle(
        Some(&secretary),
        "dispatch",
        json!({"kind": "code", "task_id": "one-off", "title": "One off", "project": "p",
               "brief": "Do one thing."}),
        None,
        true,
    )
    .unwrap_or_else(|e| panic!("dispatch: {e:?}"));
    let w = StateWriter::open(&db).unwrap();
    assert_given_the_order(&launch(&w, tmp.path()), "Do one thing.");
}

fn assert_says(rel: &str, phrases: &[&str]) {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)).unwrap();
    let text = flat(&text);
    for phrase in phrases {
        assert!(text.contains(phrase), "{rel} does not say {phrase:?}");
    }
}

#[test]
fn the_secretary_pushes_no_code_task_that_is_out_of_order() {
    assert_says(
        "skills/pull-request/SKILL.md",
        &[
            "A code task's branch declares an acceptance test: the worker rules (section \"Test first\")",
            "Before the first push of a code task, see that its first commit declares the test, or that the change is one those rules make no test commit for; otherwise do not push",
            "the branch can be mended only before the push",
        ],
    );
    assert_says(
        "skills/delegate/SKILL.md",
        &[
            "A code task is test-first by the worker rules, section \"Test first\": the brief does not need to ask for it",
        ],
    );
}

#[test]
fn the_secretary_tells_the_person_what_is_left_of_a_branch_pushed_out_of_order() {
    assert_says(
        "skills/pull-request/SKILL.md",
        &[
            "unless the change is one the gate lets through without one: every changed file is Markdown or under `docs/`, or it is test-only, or refactor-only as its passed diff review was asked to check (Issue 1103)",
            "cannot be mended once pushed",
            "land it without that proof (under `human`, when they choose this, you call merge for it in spite of this line and they run `makiba merge approve <id>` for the entry it makes; under `acceptance`, they merge it in the GitHub web UI), or have it built again test-first as a new task",
        ],
    );
}
