//! Issue 730: the merge gate records on its `acceptance_gate` row, as the field `owner_lift`, that
//! its refusal of a head whose CI passed is the owner's lift (only the person merges it, in the
//! GitHub web UI), and the belt reads that field, not the reason text, when it counts refusals
//! toward the pause of a range after two refusals of its pull requests in a row (Issue 707):
//!
//! - two heads refused by the gate as the owner's lift (an acceptance approval of a head that has
//!   no test commit): each row carries `owner_lift`, and the range goes on;
//! - a row with `owner_lift` and a reason in other words, then a refusal that counts: the range
//!   goes on;
//! - a row with the reason text of the owner's lift and no `owner_lift`, then a refusal that
//!   counts: the range is paused.
//!
//! The world is that of `tests/web_ui_refusals_do_not_pause.rs` (a local origin publishing
//! `refs/pull/<n>/head`, the project's clone in the repositories folder, the door in this process,
//! a stand-in answering from the case's folder), copied here, under the merge approval mode
//! `acceptance` with the tasks in a range approved under `acceptance`. Each pull request is a
//! branch of its own from the base, with no test commit.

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

/// The reason the gate gives today for an approved head with no test commit.
const LIFT_REASON: &str =
    "the head the person approved has no test commit (Acceptance-Test) any more: the owner's lift";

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

    /// Task `task` of the range with PR `pr`, a fix and its test in one commit (no test commit),
    /// on a branch of its own from the base: launched, tied to the PR by a watch, its CI passed,
    /// and a passed diff review of the head when `reviewed`. Its head.
    fn pr(&self, task: &str, pr: i64, reviewed: bool) -> String {
        self.git(&["checkout", "-q", "-B", &format!("b{pr}"), &self.base]);
        let head = self.commit(
            &format!("fix with its test {pr}"),
            &[("calc.py", Some(FIXED)), ("tests/test_calc.py", Some(TEST))],
        );
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), &head]);
        let view = json!({"number": pr, "url": format!("file://{}/pull/{pr}", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
        self.answer(
            &head,
            "check-runs",
            &[
                json!({"app": ACTIONS, "name": "test", "conclusion": "success", "completed_at": T1, "suite": 1}),
            ],
        );
        self.answer(
            &head,
            "runs",
            &[json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]})],
        );
        self.ci(pr, "passed", &head);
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

    /// The person's acceptance approval of PR `pr` at `head` (an `acceptance_approved` row), which
    /// the gate judges the head on.
    fn approved(&self, task: &str, pr: i64, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind: "acceptance_approved",
            actor: Some("makibad"),
            payload: Some(
                &json!({"repo": self.repo, "pr": pr, "head": head, "method": "squash",
                                  "set": ["changed calc.py"], "pending_id": 1, "task_id": task}),
            ),
            run_task_id: Some(task),
            ..Default::default()
        })
        .unwrap();
    }

    /// An `acceptance_gate` refusal of PR `pr` at `head` written as the gate writes one on a head
    /// whose CI passed and whose diff review passed, with `reason` and the extra fields `more`.
    fn refusal_row(&self, task: &str, pr: i64, head: &str, reason: &str, more: Value) {
        let mut payload = json!({
            "repo": self.repo, "pr": pr, "base": self.base, "head": head, "result": "rejected",
            "reason": reason, "mode": "acceptance", "allow": false, "verdict": "rejected",
            "task": task, "range_id": self.range, "range_mode": "acceptance",
            "review": {"state": "passed", "head": head}, "via": "request",
        });
        for (k, v) in more.as_object().unwrap() {
            payload[k] = v.clone();
        }
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind: "acceptance_gate",
            actor: Some("secretary"),
            payload: Some(&payload),
            run_task_id: Some(task),
            ..Default::default()
        })
        .unwrap();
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

    /// The newest `acceptance_gate` row of PR `pr`.
    fn gate_row(&self, pr: i64) -> Value {
        let text: String = self
            .conn()
            .query_row(
                "SELECT payload_json FROM events WHERE kind = 'acceptance_gate'
                   AND json_extract(payload_json, '$.pr') = ?1 ORDER BY id DESC LIMIT 1",
                [pr],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&text).unwrap()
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
}

/// The gate refused `v` as the owner's lift.
fn refused_as_owner_lift(v: &Value) {
    assert_eq!(v["allow"], json!(false), "{v}");
    assert_eq!(v["verdict"], json!("rejected"), "{v}");
    assert!(
        v["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("the owner's lift"),
        "{v}"
    );
}

#[test]
fn the_gate_records_the_owner_lift_on_its_row_and_two_such_refusals_do_not_pause() {
    let c = Case::new("lift");
    let h7 = c.pr("t1", 7, true);
    let h8 = c.pr("t2", 8, true);
    c.approved("t1", 7, &h7);
    c.approved("t2", 8, &h8);
    refused_as_owner_lift(&c.request(7, &h7));
    assert_eq!(
        c.gate_row(7)["owner_lift"],
        json!(true),
        "{}",
        c.gate_row(7)
    );
    refused_as_owner_lift(&c.request(8, &h8));
    assert_eq!(
        c.gate_row(8)["owner_lift"],
        json!(true),
        "{}",
        c.gate_row(8)
    );
    assert_eq!(c.range_status(), "active");
}

#[test]
fn a_row_with_owner_lift_and_a_reason_in_other_words_does_not_count_toward_the_pause() {
    let c = Case::new("reworded");
    let h7 = c.pr("t1", 7, true);
    let h8 = c.pr("t2", 8, false);
    c.refusal_row(
        "t1",
        7,
        &h7,
        "the approved head lost its test commit; only the person can land it",
        json!({"owner_lift": true}),
    );
    let v8 = c.request(8, &h8);
    assert_eq!(v8["allow"], json!(false), "{v8}");
    assert_eq!(c.range_status(), "active", "{v8}");
}

#[test]
fn a_row_with_the_owner_lift_reason_but_no_field_counts_toward_the_pause() {
    let c = Case::new("textonly");
    let h7 = c.pr("t1", 7, true);
    let h8 = c.pr("t2", 8, false);
    c.refusal_row("t1", 7, &h7, LIFT_REASON, json!({}));
    let v8 = c.request(8, &h8);
    assert_eq!(v8["allow"], json!(false), "{v8}");
    assert_eq!(c.range_status(), "paused", "{v8}");
}
