//! Issue 707: a refusal by the merge gate whose only cause is that the person merges in the GitHub
//! web UI does not count toward the pause of a range after two refusals of its pull requests in a
//! row (docs/design/belt.md 2.4). Such a refusal is `tests_edited` (a test that was there before
//! the test commit edited after it) or `no_manifest` (no declared acceptance test) alone, at a
//! head whose CI passed and whose last diff review passed. Every other refusal counts as before:
//!
//! - one of `tests_edited` and one of `no_manifest` in a row: the range goes on;
//! - two heads whose CI failed: the range is paused;
//! - two `no_manifest` heads with no diff review: paused;
//! - two `tests_edited` heads whose check runs could not be read: paused;
//! - two `no_manifest` heads that change the language check: paused.
//!
//! The world is that of `tests/gate_read_unavailable.rs` (a local origin publishing
//! `refs/pull/<n>/head`, the project's clone in the repositories folder, the door in this process,
//! a stand-in answering from the case's folder), copied here, under the merge approval mode
//! `acceptance` with the tasks in a range approved under `acceptance`. Each pull request is a
//! branch of its own from the base.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const OLD: &str = "def test_old():\n    assert 1 + 1 == 2\n";
const OLD_EDITED: &str = "def test_old():\n    assert 1 + 2 == 3\n";
const TRAILER: &str = "\n\nAcceptance-Test: tests/test_calc.py";

/// The stand-in for the GitHub CLI. The case's folder is named by the repository in the arguments
/// (`--repo o/<name>` or `repos/o/<name>/...`). Every call is logged in `calls`, one line each.
/// `pr view <n>` prints `view.<n>`; the check runs and workflow runs of a commit print
/// `<sha>.check-runs` / `<sha>.runs`. `fail.view` and `fail.check-runs` make reads of that kind
/// fail: a count, decremented by each failing read, or `always`.
const STAND_IN: &str = r#"#!/bin/sh
name=""; prev=""
for a in "$@"; do
  if [ "$prev" = "--repo" ]; then name=${a#*/}; fi
  case "$a" in
    repos/*) r=${a#repos/}; r=${r#*/}; name=${r%%/*} ;;
  esac
  prev="$a"
done
dir="$FAKE_GH_DIR/$name"
echo "$*" >> "$dir/calls"
fails() {
  f="$dir/fail.$1"
  [ -e "$f" ] || return 1
  n=$(cat "$f")
  if [ "$n" = "always" ]; then return 0; fi
  if [ "$n" -gt 0 ]; then echo $((n - 1)) > "$f"; return 0; fi
  return 1
}
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  if fails view; then echo "HTTP 502: Bad Gateway" >&2; exit 1; fi
  cat "$dir/view.$3"; exit 0
fi
case "$*" in
  *check-runs*) oid=${3#*/commits/}; oid=${oid%%/*}
    if fails check-runs; then echo "HTTP 502: Bad Gateway" >&2; exit 1; fi
    if [ -e "$dir/$oid.check-runs" ]; then cat "$dir/$oid.check-runs"; fi; exit 0 ;;
  *actions/runs*) oid=${3#*head_sha=}; oid=${oid%%&*}
    if [ -e "$dir/$oid.runs" ]; then cat "$dir/$oid.runs"; fi; exit 0 ;;
esac
echo "unexpected call: $*" >&2; exit 2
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
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "acceptance");
            std::env::set_var("MAKIBA_GATE_READ_WAIT_MS", "10");
        }
    });
    HOME.get().unwrap().path().to_path_buf()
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

/// What a pull request of a case holds.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// A test commit, and a fix that also edits `tests/test_old.py`, there before the test commit.
    TestsEdited,
    /// No test commit: a new test and the fix in one commit.
    NoManifest,
    /// No test commit, and the fix changes the language check too.
    NoManifestLanguage,
}

/// One repository's world: an origin, the project's clone, `state.db`, the door, and a range of
/// this project approved under `acceptance` (with no task yet).
struct Case {
    _tmp: tempfile::TempDir,
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    secretary: String,
    base: String,
    range: i64,
}

impl Case {
    fn new(name: &str) -> Case {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git_in(&origin, &["init", "-q", "-b", "main"]);
        let gh = home.join(name);
        std::fs::create_dir_all(&gh).unwrap();
        let state = tmp.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let db = state.join("state.db");
        let w = StateWriter::open(&db).unwrap();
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
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approval_mode, approved_by, approved_at)
                 VALUES ((SELECT id FROM projects WHERE slug = ?1), '[1, 2]', 2, 5, 'h',
                         'secretary', 'active', 'acceptance', 'person',
                         strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                [name],
            )
            .unwrap();
        let range = w.conn().last_insert_rowid();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let mut c = Case {
            _tmp: tmp,
            name: name.into(),
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            secretary,
            base: String::new(),
            range,
        };
        c.base = c.commit(
            "base",
            &[
                ("calc.py", Some(BUGGY)),
                ("tests/test_old.py", Some(OLD)),
                ("tools/check_language.py", Some("print('ok')\n")),
                ("pyproject.toml", Some("[project]\nname = 'x'\n")),
                (".github/workflows/ci.yml", Some("on: push\n")),
            ],
        );
        let clone = home.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git_in(
            &home.join("repos"),
            &["clone", "-q", c.origin.to_str().unwrap(), name],
        );
        let url = format!("https://github.com/o/{name}");
        git_in(&clone, &["remote", "set-url", "origin", &url]);
        git_in(
            &clone,
            &[
                "config",
                &format!("url.{}.insteadOf", c.origin.display()),
                &url,
            ],
        );
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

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
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Task `task` of the range with PR `pr` holding `kind`, on a branch of its own from the base:
    /// launched, tied to the PR by a watch, its CI recorded (the head `passed` when `ci_passed`,
    /// else `failed`; every earlier commit failed), and a passed diff review of the head when
    /// `reviewed`. Its head.
    fn pr(&self, task: &str, pr: i64, kind: Kind, ci_passed: bool, reviewed: bool) -> String {
        self.git(&["checkout", "-q", "-B", &format!("b{pr}"), &self.base]);
        match kind {
            Kind::TestsEdited => {
                self.commit(
                    &format!("test: failing test{TRAILER}"),
                    &[("tests/test_calc.py", Some(TEST))],
                );
                self.commit(
                    "fix",
                    &[
                        ("calc.py", Some(FIXED)),
                        ("tests/test_old.py", Some(OLD_EDITED)),
                    ],
                );
            }
            Kind::NoManifest => {
                self.commit(
                    "fix with its test",
                    &[("calc.py", Some(FIXED)), ("tests/test_calc.py", Some(TEST))],
                );
            }
            Kind::NoManifestLanguage => {
                self.commit(
                    "fix with its test",
                    &[
                        ("calc.py", Some(FIXED)),
                        ("tests/test_calc.py", Some(TEST)),
                        ("tools/check_language.py", Some("print('changed')\n")),
                    ],
                );
            }
        }
        let head = self.git(&["rev-parse", "HEAD"]);
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), &head]);
        let view = json!({"number": pr, "url": format!("file://{}/pull/{pr}", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
        let range = format!("{}..{head}", self.base);
        for sha in self.git(&["rev-list", "--reverse", &range]).lines() {
            let ok = sha == head && ci_passed;
            let conclusion = if ok { "success" } else { "failure" };
            self.answer(
                sha,
                "check-runs",
                &[
                    json!({"app": ACTIONS, "name": "test", "conclusion": conclusion, "completed_at": T1, "suite": 1}),
                ],
            );
            self.answer(
                sha,
                "runs",
                &[json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]})],
            );
            self.ci(pr, if ok { "passed" } else { "failed" }, sha);
        }
        let w = StateWriter::open(&self.db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: &self.name,
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .unwrap();
        w.conn()
            .execute(
                "UPDATE runs SET range_id = ?1 WHERE id = ?2",
                [self.range, run],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, ?2, 'code', 'fake', 'b', '/nonexistent', 'verified')",
                rusqlite::params![run, format!("{task}-s1")],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![self.repo, pr, head, run],
            )
            .unwrap();
        if reviewed {
            let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                                "allowed": 3, "head": head,
                                "findings": {"blocker": 0, "major": 0, "minor": 0}});
            w.conn()
                .execute(
                    "INSERT INTO commands (actor, verb, status, result_json) VALUES (?1, 'review', 'done', ?2)",
                    rusqlite::params![
                        makiba::spec::worker_agent_id(task),
                        json!({"result": answer}).to_string()
                    ],
                )
                .unwrap();
        }
        head
    }

    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), text).unwrap();
    }

    /// A `ci_completed` row.
    fn ci(&self, pr: i64, status: &str, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind: "ci_completed",
            actor: Some("makibad"),
            payload: Some(
                &json!({"repo": self.repo, "pr": pr, "head_oid": head, "status": status,
                                   "fail_count": 0, "pending_count": 0, "total_checks": 1,
                                   "probe_attempts": 1}),
            ),
            ..Default::default()
        })
        .unwrap();
    }

    /// Make every read of the check runs fail.
    fn fail_check_runs(&self) {
        std::fs::write(self.gh.join("fail.check-runs"), "always").unwrap();
    }

    /// Issue 2021: the PR watch's `queue_readiness` `ready` of `head` of PR `pr`, which a merge
    /// request at that head needs.
    fn told_ready(&self, pr: i64, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind: "queue_readiness",
            actor: Some("makibad"),
            payload: Some(&json!({"repo": self.repo, "pr": pr, "head_oid": head,
                                  "verdict": "ready"})),
            ..Default::default()
        })
        .unwrap();
    }

    /// The secretary's `merge` request for PR `pr` at `head`: the gate's answer.
    fn request(&self, pr: i64, head: &str) -> Value {
        self.told_ready(pr, head);
        let r: Result<Value, DoorError> = self.door.handle(
            Some(&self.secretary),
            "merge",
            json!({"action": "request", "repo": self.repo, "pr": pr, "head": head}),
            None,
            true,
        );
        r.unwrap_or_else(|e| panic!("merge: {e:?}"))
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn range_status(&self) -> String {
        self.conn()
            .query_row(
                "SELECT status FROM ranges WHERE id = ?1",
                [self.range],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn paused_events(&self) -> i64 {
        self.conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'range_paused'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }
}

/// The gate refused `v` with the verdict `verdict`.
fn refused_with(v: &Value, verdict: &str) {
    assert_eq!(v["allow"], json!(false), "{v}");
    assert_eq!(v["verdict"], json!(verdict), "{v}");
}

#[test]
fn a_tests_edited_and_a_no_manifest_refusal_in_a_row_do_not_pause_the_range() {
    let c = Case::new("webui");
    let h7 = c.pr("t1", 7, Kind::TestsEdited, true, true);
    let h8 = c.pr("t2", 8, Kind::NoManifest, true, true);
    let v7 = c.request(7, &h7);
    refused_with(&v7, "tests_edited");
    assert!(
        v7["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("GitHub web UI"),
        "{v7}"
    );
    let v8 = c.request(8, &h8);
    refused_with(&v8, "no_manifest");
    assert!(
        v8["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("GitHub web UI"),
        "{v8}"
    );
    assert_eq!(c.range_status(), "active");
    assert_eq!(c.paused_events(), 0);
}

#[test]
fn two_refusals_for_failed_checks_in_a_row_still_pause_the_range() {
    let c = Case::new("failedci");
    let h7 = c.pr("t1", 7, Kind::TestsEdited, false, true);
    let h8 = c.pr("t2", 8, Kind::NoManifest, false, true);
    let v7 = c.request(7, &h7);
    assert_eq!(v7["allow"], json!(false), "{v7}");
    assert_eq!(c.range_status(), "active", "one refusal");
    let v8 = c.request(8, &h8);
    assert_eq!(v8["allow"], json!(false), "{v8}");
    assert_eq!(c.range_status(), "paused", "{v7}\n{v8}");
}

#[test]
fn two_no_manifest_refusals_without_a_passed_review_still_pause_the_range() {
    let c = Case::new("noreview");
    let h7 = c.pr("t1", 7, Kind::NoManifest, true, false);
    let h8 = c.pr("t2", 8, Kind::NoManifest, true, false);
    refused_with(&c.request(7, &h7), "no_manifest");
    assert_eq!(c.range_status(), "active", "one refusal");
    refused_with(&c.request(8, &h8), "no_manifest");
    assert_eq!(c.range_status(), "paused");
}

#[test]
fn two_tests_edited_refusals_whose_check_runs_could_not_be_read_still_pause_the_range() {
    let c = Case::new("unread");
    let h7 = c.pr("t1", 7, Kind::TestsEdited, true, true);
    let h8 = c.pr("t2", 8, Kind::TestsEdited, true, true);
    c.fail_check_runs();
    let v7 = c.request(7, &h7);
    refused_with(&v7, "tests_edited");
    assert_eq!(c.range_status(), "active", "one refusal");
    refused_with(&c.request(8, &h8), "tests_edited");
    assert_eq!(c.range_status(), "paused");
}

#[test]
fn two_no_manifest_refusals_that_change_the_language_check_still_pause_the_range() {
    let c = Case::new("language");
    let h7 = c.pr("t1", 7, Kind::NoManifestLanguage, true, true);
    let h8 = c.pr("t2", 8, Kind::NoManifestLanguage, true, true);
    refused_with(&c.request(7, &h7), "no_manifest");
    assert_eq!(c.range_status(), "active", "one refusal");
    refused_with(&c.request(8, &h8), "no_manifest");
    assert_eq!(c.range_status(), "paused");
}
