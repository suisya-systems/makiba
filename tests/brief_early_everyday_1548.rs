//! Issue 1548: a new task of a project in phase `early` is told that it need not ask before it
//! edits an everyday test file, with the merge gate's whole definition of one
//! (docs/design/phase.md).
//!
//! - Under `merge_approval_mode` `acceptance`, with a readable `.github/trust-paths` at the
//!   clone's `refs/remotes/origin/main`, the brief of a range task (`belt::fill`) and of a one-off
//!   dispatch (no Issue, an Issue read, an Issue that could not be read) holds the paragraph.
//! - No other brief does: phase unset or `stable`, no list, a list with a line that cannot be
//!   read, mode `human`, a document task.
//!
//! No daemon: the door is called in this process on the stand-in base; `gh` is a stand-in script
//! (`MAKIBA_GH`) that answers `issue view` from files.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::belt::fill;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};

const BRIEF: &str = "Secretary brief.\nStop and ask before you change an existing test.";
const OPENING: &str = "This project is in phase early:";
const INDEX: &str = "Lessons index: ";

/// Every condition of the gate's definition, and of what then goes on, as the paragraph says it.
const SAYS: [&str; 33] = [
    "you need not ask before you edit an everyday test file",
    "a line above that names the file itself still holds",
    ".github/trust-paths",
    "every line of it can be read",
    "`.github/`",
    "`.claude/`",
    "`.mcp.json`",
    "`conftest.py`",
    "`pytest.ini`",
    "`.pytest.ini`",
    "`pytest.toml`",
    "`.pytest.toml`",
    "`pyproject.toml`",
    "`setup.cfg`",
    "`tox.ini`",
    "`package.json`",
    "`vitest.config.`",
    "`vitest.workspace.`",
    "`vite.config.`",
    "`gate_`",
    "`acceptance_`",
    "`test_acceptance`",
    "`merge_`",
    "`role_settings`",
    "`secretary_surface`",
    "`hook`",
    "a regular file",
    "changes nothing under `.github/`",
    "asked about all of them",
    "no Blocker and no Major",
    "CI checked the change",
    "no declared test of yours was changed by a merge of the base",
    "makibad itself approved your design",
];

const STAND_IN: &str = r#"#!/bin/sh
# gh issue view <n> --repo github.com/<o>/<n> ...: the file issue-<n>.json, else a failure.
[ "$1 $2" = "issue view" ] || { echo "unexpected call: $1 $2" >&2; exit 2; }
f="$FAKE_GH_DIR/issue-$3.json"
if [ -e "$f" ]; then cat "$f"; else echo "not found" >&2; exit 1; fi
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The folder the tests of one process share: the `gh` stand-in, the clones and the workplaces.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(
            &script,
            common::issue_authors::answers(STAND_IN, common::issue_authors::Known::Flat),
        );
        for d in ["answers", "repos", "workers", "docs", "knowledge"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(
            root.join("answers").join("issue-7.json"),
            json!({"title": "Seven", "body": "Body of seven.", "comments": []}).to_string(),
        )
        .unwrap();
        // SAFETY: set once, before this file's tests read the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_KNOWLEDGE_DIR", root.join("knowledge"));
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

/// Run the calling test's body in a child of this binary with `MAKIBA_MERGE_APPROVAL_MODE` set:
/// `true` in the child (run the body), `false` in the parent once the child passed.
fn in_mode(mode: &str, test: &str) -> bool {
    if std::env::var("BRIEF_TEST_CHILD").is_ok() {
        assert_eq!(std::env::var(gate::MODE_ENV).as_deref(), Ok(mode));
        return true;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--test-threads=1", "--nocapture"])
        .env("BRIEF_TEST_CHILD", "1")
        .env(gate::MODE_ENV, mode)
        .output()
        .unwrap();
    let text =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{test} in mode {mode}:\n{text}");
    assert!(text.contains("1 passed"), "{test} did not run:\n{text}");
    false
}

fn git_in(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// One organization with project `slug`, its clone, and its door.
struct Org {
    _tmp: tempfile::TempDir,
    slug: String,
    db: PathBuf,
}

impl Org {
    /// `list`: the clone's `.github/trust-paths` at `origin/main`, or none. `phase`: as set.
    fn new(slug: &str, list: Option<&str>, phase: Option<&str>) -> Org {
        let clone = init().join("repos").join(slug);
        std::fs::create_dir_all(clone.join(".github")).unwrap();
        git_in(&clone, &["init", "-q"]);
        std::fs::write(clone.join("README.md"), "x\n").unwrap();
        if let Some(list) = list {
            std::fs::write(clone.join(".github/trust-paths"), list).unwrap();
        }
        git_in(&clone, &["add", "."]);
        git_in(&clone, &["commit", "-q", "-m", "base"]);
        git_in(&clone, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
            .unwrap();
        if let Some(phase) = phase {
            event(
                &w,
                "config_set",
                json!({"project": slug, "key": "phase", "value": phase}),
            );
        }
        Org {
            _tmp: tmp,
            slug: slug.into(),
            db,
        }
    }

    /// The brief of a one-off dispatch of `task`.
    fn dispatch(&self, task: &str, kind: &str, issue: Option<i64>) -> String {
        let w = StateWriter::open(&self.db).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let mut args = json!({"kind": kind, "task_id": task, "title": "fix",
                              "project": self.slug, "brief": BRIEF});
        if let Some(n) = issue {
            args["issue"] = json!(n);
        }
        door.handle(Some(&secretary), "dispatch", args.clone(), None, true)
            .unwrap_or_else(|e| panic!("dispatch {args} refused: {e:?}"));
        self.brief(task)
    }

    /// The brief of the one task of a range, dispatched by the belt.
    fn range(&self) -> String {
        let w = StateWriter::open(&self.db).unwrap();
        let project = w.ensure_project(&self.slug, None, None).unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approved_by, approved_at)
                 VALUES (?1, '[1]', 1, 1, ?2, 'secretary', 'active', 'person',
                         strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                params![project, BRIEF],
            )
            .unwrap();
        let range = w.conn().last_insert_rowid();
        let approved = event(&w, "range_approved", json!({"range_id": range}));
        let read = event(
            &w,
            "range_read",
            json!({"range_id": range, "complete": true, "activation": approved}),
        );
        w.conn()
            .execute(
                "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                                               admitted)
                 VALUES (?1, ?2, 0, 1, 'One', 'Body of one.', 1)",
                params![range, read],
            )
            .unwrap();
        let task = format!("r{range}-1");
        let dispatched = w.transaction(|w| fill(w, "fake")).unwrap();
        assert_eq!(dispatched, vec![task.clone()]);
        drop(w);
        self.brief(&task)
    }

    fn brief(&self, task: &str) -> String {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap()
            .query_row(
                "SELECT l.brief FROM run_launch l JOIN runs r ON r.id = l.run_id
                 WHERE r.task_id = ?1 ORDER BY l.id LIMIT 1",
                [task],
                |r| r.get(0),
            )
            .unwrap()
    }
}

fn event(w: &StateWriter, kind: &str, payload: Value) -> i64 {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        ..Default::default()
    })
    .unwrap()
}

/// The paragraph of `brief`: the one line that opens with `OPENING`, saying all of `SAYS`.
fn paragraph(brief: &str) -> &str {
    let found: Vec<&str> = brief.lines().filter(|l| l.starts_with(OPENING)).collect();
    assert_eq!(found.len(), 1, "one paragraph: {brief}");
    for says in SAYS {
        assert!(found[0].contains(says), "{says:?} not said: {}", found[0]);
    }
    found[0]
}

/// The paragraph comes after `before` and, the lessons index line staying last, before that line.
fn assert_between(brief: &str, before: &str) {
    let at = |s: &str| {
        brief
            .find(s)
            .unwrap_or_else(|| panic!("{s:?} not in: {brief}"))
    };
    assert!(at(before) < at(OPENING), "{brief}");
    let last = brief.trim_end().lines().last().unwrap_or_default();
    assert!(last.starts_with(INDEX), "{brief}");
}

#[test]
fn an_early_projects_new_tasks_are_told_about_everyday_tests() {
    let name = "an_early_projects_new_tasks_are_told_about_everyday_tests";
    if !in_mode("acceptance", name) {
        return;
    }
    let list = "# safety\ntests/test_listed.py\n";
    let range = Org::new("p1548r", Some(list), Some("early")).range();
    assert!(range.starts_with(BRIEF), "{range}");
    assert_between(&range, "Body of one.");
    let said = paragraph(&range);

    let org = Org::new("p1548d", Some(list), Some("early"));
    let plain = org.dispatch("t1", "code", None);
    assert!(plain.starts_with(BRIEF), "{plain}");
    assert_eq!(paragraph(&plain), said);

    let read = org.dispatch("t7", "code", Some(7));
    assert_between(&read, "Body of seven.");
    assert_eq!(paragraph(&read), said);

    let unread = org.dispatch("t8", "code", Some(8));
    assert_between(&unread, "could not read");
    assert_eq!(paragraph(&unread), said);
}

#[test]
fn no_other_task_is_told() {
    if !in_mode("acceptance", "no_other_task_is_told") {
        return;
    }
    let list = "tests/test_listed.py\n";
    for (slug, list, phase) in [
        ("p1548unset", Some(list), None),
        ("p1548stable", Some(list), Some("stable")),
        ("p1548nolist", None, Some("early")),
        ("p1548badlist", Some("tests/a b.py\n"), Some("early")),
    ] {
        let org = Org::new(slug, list, phase);
        let brief = org.dispatch("t1", "code", None);
        if list.is_some() && phase != Some("early") {
            // Issue 1694: such a task is told something else, never the early paragraph.
            assert!(brief.starts_with(BRIEF), "{slug}: {brief}");
            assert!(!brief.contains(OPENING), "{slug}: {brief}");
        } else {
            assert_eq!(brief, BRIEF, "{slug}");
        }
        let range = org.range();
        assert!(!range.contains(OPENING), "{slug}: {range}");
    }
    let org = Org::new("p1548doc", Some(list), Some("early"));
    assert_eq!(org.dispatch("t1", "document", None), BRIEF);
}

#[test]
fn under_human_mode_no_task_is_told() {
    if !in_mode("human", "under_human_mode_no_task_is_told") {
        return;
    }
    let org = Org::new("p1548human", Some("tests/test_listed.py\n"), Some("early"));
    assert_eq!(org.dispatch("t1", "code", None), BRIEF);
    let range = org.range();
    assert!(!range.contains(OPENING), "{range}");
}
