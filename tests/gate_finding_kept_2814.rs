//! Issue 2814: under `merge_approval_mode` `acceptance`, a head whose judged diff review is clean
//! itself but records a finding of an earlier round that no reader has answered (`open`) is held
//! as the person's pending merge entry, which names that finding; with none open it is asked for as
//! before.
//!
//! The world is that of `tests/gate_major_left_2810.rs`, cut down: a local origin, the project's
//! clone, `gh` a stand-in script.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prwatch;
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

const STAND_IN: &str = r#"#!/bin/sh
name=""; prev=""
for a in "$@"; do
  if [ "$prev" = "--repo" ]; then name=${a#*/}; fi
  case "$a" in
    repos/*) r=${a#repos/}; r=${r#*/}; name=${r%%/*} ;;
    name=*) name=${a#name=} ;;
    id=PR_*) name=${a#id=PR_} ;;
  esac
  prev="$a"
done
dir="$FAKE_GH_DIR/$name"
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then cat "$dir/view.$3"; exit 0; fi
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

/// One project: pull request 7 of task `p`, told ready with CI passed.
struct Case {
    _tmp: tempfile::TempDir,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    secretary: String,
    base: String,
    head: String,
}

impl Case {
    /// The last diff review of pull request 7's head, its round 2, is clean and records `open`.
    fn new(name: &str, open: Value) -> Case {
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
        w.upsert_run(&RunUpsert {
            task_id: "p",
            project_slug: name,
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let url = format!("https://github.com/o/{name}");
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &url],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 SELECT id, 'p-s1', 'code', 'fake', 'b', '/nonexistent', 'verified'
                   FROM runs WHERE task_id = 'p'",
                [],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let mut c = Case {
            _tmp: tmp,
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            secretary,
            base: String::new(),
            head: String::new(),
        };
        c.base = c.commit(
            "base",
            &[
                ("calc.py", "A = 1\n"),
                (".github/acceptance-check", "acceptance\n"),
                (".github/workflows/ci.yml", "on: push\n"),
            ],
        );
        let repos = home.join("repos");
        git_in(&repos, &["clone", "-q", c.origin.to_str().unwrap(), name]);
        let clone = repos.join(name);
        git_in(&clone, &["remote", "set-url", "origin", &url]);
        let instead = format!("url.{}.insteadOf", c.origin.display());
        git_in(&clone, &["config", &instead, &url]);
        c.git(&["checkout", "-q", "-b", "feature", "main"]);
        c.commit(
            "test: p\n\nAcceptance-Test: tests/test_p.py",
            &[("tests/test_p.py", "def test_p():\n    assert True\n")],
        );
        c.head = c.commit("The fix", &[("calc.py", "A = 2\n")]);
        c.publish();
        c.review(open);
        c.append(
            "queue_readiness",
            json!({"repo": c.repo, "pr": 7, "head_oid": c.head, "task_id": "p",
                   "base": "main", "base_tip": c.base, "ci_base": c.base,
                   "merge_state": "clean", "verdict": "ready", "reason": Value::Null,
                   "own_checks": [], "landings": [], "watched": false, "command": Value::Null}),
        );
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn commit(&self, msg: &str, files: &[(&str, &str)]) -> String {
        for (path, content) in files {
            let dest = self.origin.join(path);
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::write(&dest, content).unwrap();
        }
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.db).unwrap()
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn append(&self, kind: &str, payload: Value) {
        self.writer()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some("p"),
                ..Default::default()
            })
            .unwrap();
    }

    /// The head is pull request 7's: every commit before it failed CI, it passed.
    fn publish(&self) {
        let head = &self.head;
        self.git(&["update-ref", "refs/pull/7/head", head]);
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
        prwatch::register(&self.writer(), "pr_opened", "p", &self.repo, 7, head).unwrap();
        let range = format!("{}..{head}", self.base);
        for sha in self.git(&["rev-list", "--reverse", &range]).lines() {
            let (conclusion, status) = if sha == head {
                ("success", "passed")
            } else {
                ("failure", "failed")
            };
            let run = json!({"app": ACTIONS, "name": "test", "conclusion": conclusion,
                             "completed_at": T1, "suite": 1});
            let made = json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]});
            std::fs::write(
                self.gh.join(format!("{sha}.check-runs")),
                format!("{run}\n"),
            )
            .unwrap();
            std::fs::write(self.gh.join(format!("{sha}.runs")), format!("{made}\n")).unwrap();
            self.append(
                "ci_completed",
                json!({"repo": self.repo, "pr": 7, "head_oid": sha, "status": status,
                       "fail_count": 0, "pending_count": 0, "total_checks": 1,
                       "probe_attempts": 1}),
            );
        }
        self.conn()
            .execute("UPDATE pr_watches SET status = 'completed'", [])
            .unwrap();
    }

    fn review(&self, open: Value) {
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 2,
                            "allowed": 3, "head": self.head,
                            "text": "FINDINGS: blocker=0 major=0 minor=0",
                            "findings": {"blocker": 0, "major": 0, "minor": 0}, "open": open});
        self.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                [
                    makiba::spec::worker_agent_id("p"),
                    json!({"result": answer}).to_string(),
                ],
            )
            .unwrap();
    }

    fn asks(&self) -> Value {
        let args = json!({"action": "request", "repo": self.repo, "pr": 7, "head": self.head});
        self.door
            .handle(Some(&self.secretary), "merge", args, None, false)
            .unwrap_or_else(|e| panic!("merge: {e:?}"))
    }

    fn attempts(&self) -> i64 {
        self.conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'merge_attempted'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }
}

#[test]
fn a_clean_round_that_keeps_an_earlier_finding_is_held_for_the_person() {
    let finding = "[Blocker] calc.py:1 - round one's finding - mend it";
    let c = Case::new(
        "fk-held",
        json!([{"finding": finding, "round": 1, "asked": 2}]),
    );
    let v = c.asks();
    assert_eq!(v["status"], json!("pending"), "{v}");
    assert_eq!(c.attempts(), 0, "{v}");
    let context: String = c
        .conn()
        .query_row(
            "SELECT context_json FROM pending WHERE id = ?1 AND kind = 'merge' AND status = 'open'",
            [v["pending_id"].as_i64().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    let context: Value = serde_json::from_str(&context).unwrap();
    let text = context["text"].as_str().unwrap();
    assert!(
        text.contains("it left 1 finding(s) to fix") && text.contains(finding),
        "{text}"
    );
}

#[test]
fn a_clean_round_with_nothing_open_lands_as_before() {
    let c = Case::new("fk-clean", json!([]));
    let v = c.asks();
    assert_eq!(v["status"], json!("accepted"), "{v}");
    assert_eq!(c.attempts(), 1);
}
