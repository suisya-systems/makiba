//! Issue 1103 with Issue 707: a test-only pull request (no test commit) that edits a test that
//! was there before it is let through by the gate's test-only route and then refused as
//! `tests_edited`, its acceptance result `no_manifest`. That refusal's only cause is that the
//! person merges in the GitHub web UI, as before Issue 1103 (when it was a `no_manifest` refusal),
//! so two of them in a row do not pause the range (docs/design/belt.md 2.4). Two such refusals
//! whose CI failed still pause it.
//!
//! The world is that of `tests/web_ui_refusals_do_not_pause.rs`, copied here, under the merge
//! approval mode `acceptance` with the tasks in a range approved under `acceptance`. Each pull
//! request is a branch of its own from the base.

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
const NEW: &str = "def test_new():\n    assert True\n";
const OLD: &str = "def test_old():\n    assert 1 + 1 == 2\n";
const OLD_EDITED: &str = "def test_old():\n    assert 1 + 2 == 3\n";

/// The stand-in for the GitHub CLI. The case's folder is named by the repository in the arguments
/// (`--repo o/<name>` or `repos/o/<name>/...`). Every call is logged in `calls`, one line each.
/// `pr view <n>` prints `view.<n>`; the check runs and workflow runs of a commit print
/// `<sha>.check-runs` / `<sha>.runs`.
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
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  cat "$dir/view.$3"; exit 0
fi
case "$*" in
  *check-runs*) oid=${3#*/commits/}; oid=${oid%%/*}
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

    /// Task `task` of the range with PR `pr`, a test-only change that adds a test and edits
    /// `tests/test_old.py` (there before it), on a branch of its own from the base: launched,
    /// tied to the PR by a watch, its head's CI recorded (`passed` when `ci_passed`, else
    /// `failed`), and a passed diff review of the head. Its head.
    fn pr(&self, task: &str, pr: i64, ci_passed: bool) -> String {
        self.git(&["checkout", "-q", "-B", &format!("b{pr}"), &self.base]);
        self.commit(
            "tests: add one, tighten one",
            &[
                ("tests/test_new.py", Some(NEW)),
                ("tests/test_old.py", Some(OLD_EDITED)),
            ],
        );
        let head = self.git(&["rev-parse", "HEAD"]);
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), &head]);
        let view = json!({"number": pr, "url": format!("file://{}/pull/{pr}", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
        let conclusion = if ci_passed { "success" } else { "failure" };
        self.answer(
            &head,
            "check-runs",
            &[
                json!({"app": ACTIONS, "name": "test", "conclusion": conclusion, "completed_at": T1, "suite": 1}),
            ],
        );
        self.answer(
            &head,
            "runs",
            &[json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]})],
        );
        self.ci(pr, if ci_passed { "passed" } else { "failed" }, &head);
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

    /// The newest `acceptance_gate` payload.
    fn last_gate(&self) -> Value {
        let text: String = self
            .conn()
            .query_row(
                "SELECT payload_json FROM events WHERE kind = 'acceptance_gate'
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }
}

#[test]
fn two_test_only_refusals_for_edited_tests_do_not_pause_the_range() {
    let c = Case::new("testonly");
    let h7 = c.pr("t1", 7, true);
    let h8 = c.pr("t2", 8, true);
    for (pr, head) in [(7, &h7), (8, &h8)] {
        let v = c.request(pr, head);
        assert_eq!(
            (&v["allow"], &v["verdict"]),
            (&json!(false), &json!("tests_edited")),
            "{v}"
        );
        let e = c.last_gate();
        assert_eq!(e["result"], json!("no_manifest"), "{e}");
        assert_eq!(e["without_test"], json!("test_only"), "{e}");
    }
    assert_eq!(c.range_status(), "active");
}

#[test]
fn two_test_only_refusals_whose_ci_failed_still_pause_the_range() {
    let c = Case::new("testonlyci");
    let h7 = c.pr("t1", 7, false);
    let h8 = c.pr("t2", 8, false);
    assert_eq!(c.request(7, &h7)["allow"], json!(false));
    assert_eq!(c.range_status(), "active", "one refusal");
    assert_eq!(c.request(8, &h8)["allow"], json!(false));
    assert_eq!(c.range_status(), "paused");
}
