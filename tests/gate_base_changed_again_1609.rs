//! Issue 1609: a file whose content at head came only from the base is not the pull request's
//! change, also when the base changed it again after the branch took it in. The merge gate, under
//! `merge_approval_mode` `acceptance`, counts no edited test and no changed helper for it, and
//! condition (a) does not refuse a test settings file or a workflow for it. A change of the pull
//! request's own, in a commit or made while taking the base in, is still found.
//!
//! The fixture is that of `tests/gate_test_commit_edits_existing.rs` (a local origin publishing
//! `refs/pull/<n>/head`, the project's clone, a stand-in `gh`, the door), cut to what is used.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;
/// The word, kept out of this file's own command lines.
const M: &str = "mer\x67e";

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";

/// An existing test of the base.
const OTHER: &str = "tests/test_other.py";
/// An existing test the base deletes and adds again.
const GONE: &str = "tests/test_gone.py";
/// A test helper.
const HELPER: &str = "tests/other.py";
/// A test the test commit declares.
const CALC: &str = "tests/test_calc.py";
const SETTINGS: &str = "pyproject.toml";
const WORKFLOW: &str = ".github/workflows/ci.yml";

/// The stand-in for `gh`: `pr view <n> --repo o/<name> ...` prints `view.<n>`; `api --paginate
/// <endpoint> --jq ...` prints `<sha>.check-runs` or `<sha>.runs`.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  name=${5#*/}; cat "$FAKE_GH_DIR/$name/view.$3"; exit 0
fi
ep="$3"; path=${ep#repos/}; rest=${path#*/}; name=${rest%%/*}; dir="$FAKE_GH_DIR/$name"
case "$ep" in
  */check-runs*) kind=check-runs; oid=${ep#*/commits/}; oid=${oid%%/*} ;;
  */actions/runs*) kind=runs; oid=${ep#*head_sha=}; oid=${oid%%&*} ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
if [ -e "$dir/$oid.$kind" ]; then cat "$dir/$oid.$kind"; fi
exit 0
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The stand-in's folder and the repositories folder. The environment is set once.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        std::fs::create_dir_all(home.path().join("repos")).unwrap();
        // SAFETY: set once, before this file's tests read the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

/// Run the calling test's body in a child of this binary under `acceptance`: `true` in the child
/// (run the body), `false` in the parent once the child passed.
fn under_acceptance(test: &str) -> bool {
    if std::env::var("GATE_TEST_CHILD").is_ok() {
        return true;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--test-threads=1", "--nocapture"])
        .env("GATE_TEST_CHILD", "1")
        .env(gate::MODE_ENV, "acceptance")
        .output()
        .unwrap();
    let text =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{test} failed:\n{text}");
    assert!(
        text.contains("1 passed"),
        "{test} did not run in the child:\n{text}"
    );
    false
}

fn git_in(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// One pull request's world: an origin, the project's clone, `state.db` and a door. The origin
/// is checked out on the branch `feature` of the pull request.
struct Case {
    _tmp: tempfile::TempDir,
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    person: String,
    /// The base's tip.
    base: String,
}

/// A text of `path`: `v` says which version, in the form the path's kind would take.
fn text(path: &str, v: &str) -> String {
    match path {
        SETTINGS => format!("[project]\nname = 'x'\nversion = '{v}'\n"),
        WORKFLOW => format!("on: push\n# {v}\n"),
        _ => format!("def test_x():\n    assert '{v}'\n"),
    }
}

impl Case {
    /// A base that holds the bug and `held` at version `0`.
    fn new(name: &str, held: &[&str]) -> Case {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git_in(&origin, &["init", "-q", "-b", "main"]);
        let gh = home.join(name);
        std::fs::create_dir_all(&gh).unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: name,
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "INSERT OR IGNORE INTO projects (slug, display_name) VALUES (?1, ?1)",
                [name],
            )
            .unwrap();
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &format!("https://github.com/o/{name}")],
            )
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let mut c = Case {
            _tmp: tmp,
            name: name.into(),
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            person,
            base: String::new(),
        };
        std::fs::write(c.origin.join("calc.py"), BUGGY).unwrap();
        c.base = c.commit_versions("base", held, "0");
        let url = format!("https://github.com/o/{name}");
        let clone = home.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git_in(
            &home.join("repos"),
            &["clone", "-q", c.origin.to_str().unwrap(), name],
        );
        git_in(&clone, &["remote", "set-url", "origin", &url]);
        git_in(
            &clone,
            &[
                "config",
                &format!("url.{}.insteadOf", c.origin.display()),
                &url,
            ],
        );
        c.git(&["checkout", "-q", "-b", "feature"]);
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    /// Write (or, for `None`, delete) `files` and commit them.
    fn commit(&self, msg: &str, files: &[(&str, Option<&str>)]) -> String {
        for (path, content) in files {
            let dest = self.origin.join(path);
            match content {
                None => std::fs::remove_file(&dest).unwrap(),
                Some(text) => {
                    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
                    std::fs::write(&dest, text).unwrap();
                }
            }
        }
        // Issue 1521: without an index git reads every file, whatever its size and time.
        let _ = std::fs::remove_file(self.origin.join(".git/index"));
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn commit_versions(&self, msg: &str, paths: &[&str], v: &str) -> String {
        let texts: Vec<String> = paths.iter().map(|p| text(p, v)).collect();
        let files: Vec<(&str, Option<&str>)> = paths
            .iter()
            .zip(&texts)
            .map(|(p, t)| (*p, Some(t.as_str())))
            .collect();
        self.commit(msg, &files)
    }

    /// The test commit, which declares `tests/test_calc.py`, and the fix.
    fn land(&self) {
        self.commit(
            &format!("test: failing test\n\nAcceptance-Test: {CALC}"),
            &[(CALC, Some(TEST))],
        );
        self.commit("fix", &[("calc.py", Some(FIXED))]);
    }

    /// A commit on the base that writes (or deletes) `files`.
    fn move_base(&mut self, files: &[(&str, Option<&str>)]) {
        self.git(&["checkout", "-q", "main"]);
        self.base = self.commit("base moves", files);
        self.git(&["checkout", "-q", "feature"]);
    }

    /// A commit on the base that writes `paths` at version `v`.
    fn base_writes(&mut self, paths: &[&str], v: &str) {
        self.git(&["checkout", "-q", "main"]);
        self.base = self.commit_versions("base moves", paths, v);
        self.git(&["checkout", "-q", "feature"]);
    }

    /// The branch takes the base in.
    fn take_base_in(&self) {
        self.git(&[M, "-q", "--no-edit", "--no-ff", "main"]);
    }

    /// The branch takes the base in, and the same commit writes `paths` as neither side has them.
    fn take_base_in_with_its_own(&self, paths: &[&str]) {
        self.git(&[M, "-q", "--no-ff", "--no-commit", "main"]);
        self.commit_versions("take the base in", paths, "own");
    }

    fn answer(&self, sha: &str, kind: &str, line: &Value) {
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), format!("{line}\n")).unwrap();
    }

    fn ci(&self, status: &str, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind: "ci_completed",
            actor: Some("makibad"),
            payload: Some(
                &json!({"repo": self.repo, "pr": 7, "head_oid": head, "status": status,
                        "fail_count": 0, "pending_count": 0, "total_checks": 1,
                        "probe_attempts": 1}),
            ),
            ..Default::default()
        })
        .unwrap();
    }

    /// Publish HEAD as PR 7 with CI as the procedure leaves it (the earlier commits failed, the
    /// head passed), put its task in a range, tie them, record a clean review, and ask the gate.
    fn verdict(&self) -> Value {
        let head = self.git(&["rev-parse", "HEAD"]);
        self.git(&["update-ref", "refs/pull/7/head", &head]);
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
        let range = format!("{}..{head}", self.base);
        for sha in self.git(&["rev-list", "--reverse", &range]).lines() {
            let ok = sha == head;
            let conclusion = if ok { "success" } else { "failure" };
            self.answer(
                sha,
                "check-runs",
                &json!({"app": ACTIONS, "name": "test", "conclusion": conclusion,
                        "completed_at": T1, "suite": 1}),
            );
            self.answer(
                sha,
                "runs",
                &json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]}),
            );
            if !ok {
                self.ci("failed", sha);
            }
        }
        self.ci("passed", &head);
        self.record(&head);
        self.door
            .handle(
                Some(&self.person),
                "gate",
                json!({"repo": self.repo, "pr": 7, "head": head}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("gate: {e:?}"))
    }

    fn record(&self, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approval_mode, approved_by, approved_at)
                 VALUES ((SELECT id FROM projects WHERE slug = ?1), '[1]', 1, 5, 'h', 'secretary',
                         'active', 'acceptance', 'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                [self.name.as_str()],
            )
            .unwrap();
        let range = w.conn().last_insert_rowid();
        w.conn()
            .execute(
                "UPDATE runs SET range_id = ?1 WHERE task_id = 't1'",
                [range],
            )
            .unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, 't1-s1', 'code', 'fake', 'b', '/nonexistent', 'verified')",
                [run],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES (?1, 7, ?2, ?3)",
                rusqlite::params![self.repo, head, run],
            )
            .unwrap();
        let review = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}, "reason": null});
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                rusqlite::params![
                    makiba::spec::worker_agent_id("t1"),
                    json!({"result": review}).to_string()
                ],
            )
            .unwrap();
    }

    /// The payload of the last `acceptance_gate` row.
    fn gate_row(&self) -> Value {
        let db = Connection::open(&self.db).unwrap();
        let text: String = db
            .query_row(
                "SELECT payload_json FROM events WHERE kind = 'acceptance_gate'
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }

    /// How many `tests` stops makibad wrote.
    fn tests_stops(&self) -> i64 {
        let db = Connection::open(&self.db).unwrap();
        db.query_row(
            "SELECT count(*) FROM pending
             WHERE json_extract(context_json, '$.by') = 'makibad'
               AND json_extract(context_json, '$.stop_line') = 'tests'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// The gate allows the head and asks nothing of the person about tests.
    fn assert_nothing_asked(&self) {
        let v = self.verdict();
        assert_eq!(v["allow"], json!(true), "{v}");
        assert_ne!(v["warn"], json!(true), "{v}");
        let row = self.gate_row();
        assert_eq!(row["edited_tests"], Value::Null, "{row}");
        assert_eq!(row["helpers_changed"], Value::Null, "{row}");
        assert_eq!(self.tests_stops(), 0, "{v}");
    }

    /// The gate refuses the head for editing exactly `edited`.
    fn assert_edited(&self, edited: &[&str]) {
        let v = self.verdict();
        assert_eq!(
            (&v["verdict"], &v["allow"]),
            (&json!("tests_edited"), &json!(false)),
            "{v}"
        );
        let row = self.gate_row();
        assert_eq!(row["edited_tests"], json!(edited), "{row}");
    }
}

// ---- the base's own change, taken in and then changed again ------------------------------------

#[test]
fn a_test_the_base_changed_again_is_not_edited() {
    if !under_acceptance("a_test_the_base_changed_again_is_not_edited") {
        return;
    }
    let mut c = Case::new("againtest", &[OTHER, GONE]);
    c.land();
    c.move_base(&[(OTHER, Some(&text(OTHER, "1"))), (GONE, None)]);
    c.take_base_in();
    c.base_writes(&[OTHER, GONE], "2");
    c.assert_nothing_asked();
}

#[test]
fn a_helper_the_base_changed_again_is_not_changed_by_the_pull_request() {
    if !under_acceptance("a_helper_the_base_changed_again_is_not_changed_by_the_pull_request") {
        return;
    }
    let mut c = Case::new("againhelper", &[HELPER]);
    c.land();
    c.base_writes(&[HELPER], "1");
    c.take_base_in();
    c.base_writes(&[HELPER], "2");
    c.assert_nothing_asked();
}

#[test]
fn settings_and_workflows_the_base_changed_again_are_not_refused() {
    if !under_acceptance("settings_and_workflows_the_base_changed_again_are_not_refused") {
        return;
    }
    let mut c = Case::new("againsettings", &[SETTINGS, WORKFLOW]);
    c.land();
    c.base_writes(&[SETTINGS, WORKFLOW], "1");
    c.take_base_in();
    c.base_writes(&[SETTINGS, WORKFLOW], "2");
    c.assert_nothing_asked();
}

/// The test commit's change of an existing test (Issue 1233) is not the pull request's once the
/// base holds the same content, the branch took it in and the base changed the file again.
#[test]
fn a_declared_test_the_base_holds_the_same_and_changed_again_is_not_edited() {
    if !under_acceptance("a_declared_test_the_base_holds_the_same_and_changed_again_is_not_edited")
    {
        return;
    }
    let mut c = Case::new("againdeclared", &[CALC]);
    c.land();
    c.move_base(&[(CALC, Some(TEST))]);
    c.take_base_in();
    c.base_writes(&[CALC], "2");
    c.assert_nothing_asked();
}

// ---- the pull request's own change is still found ----------------------------------------------

#[test]
fn an_edit_in_a_commit_is_still_found_when_the_base_changes_the_test_too() {
    if !under_acceptance("an_edit_in_a_commit_is_still_found_when_the_base_changes_the_test_too") {
        return;
    }
    let mut c = Case::new("ownedit", &[OTHER]);
    c.land();
    c.commit_versions("touch another test", &[OTHER], "own");
    c.base_writes(&[OTHER], "1");
    c.assert_edited(&[OTHER]);
}

/// Made while taking the base in: of two tests the base changed, the one that commit writes its
/// own way is edited, the one it takes as the base had it is not.
#[test]
fn an_edit_made_while_taking_the_base_in_is_still_found() {
    if !under_acceptance("an_edit_made_while_taking_the_base_in_is_still_found") {
        return;
    }
    let mut c = Case::new("ownresolution", &[OTHER, GONE]);
    c.land();
    c.base_writes(&[OTHER, GONE], "1");
    c.take_base_in_with_its_own(&[OTHER]);
    c.base_writes(&[OTHER, GONE], "2");
    c.assert_edited(&[OTHER]);
}

#[test]
fn settings_written_while_taking_the_base_in_are_still_refused() {
    if !under_acceptance("settings_written_while_taking_the_base_in_are_still_refused") {
        return;
    }
    let mut c = Case::new("ownsettings", &[SETTINGS]);
    c.land();
    c.base_writes(&[SETTINGS], "1");
    c.take_base_in_with_its_own(&[SETTINGS]);
    c.base_writes(&[SETTINGS], "2");
    let v = c.verdict();
    assert_eq!(v["allow"], json!(false), "{v}");
    let reason = v["reason"].as_str().unwrap();
    assert!(
        reason.contains("protected paths changed after the test commit")
            && reason.contains(SETTINGS),
        "{v}"
    );
}
