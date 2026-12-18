//! Issue 2375: a pull request N2 of task T, opened from T's branch at a head past the test commit
//! M, replaces an earlier pull request N1 of T from the same branch that was closed without a
//! merge and has a failed CI run recorded at M (the test-first proof): `pr opened` of N2 is
//! recorded, its record names N1 and M, and the merge gate takes the proof for N2.
//!
//! - Recorded: N1 closed, failed at M; `pr opened` of N2 at H is recorded with `replaces` N1 and
//!   `proof_head` M, and a later head of N2 is recorded with `pr pushed` too.
//! - The gate: with CI passed at N2's head and the job that failed at M passing there, the `gate`
//!   verb on N2 passes on the proof taken from N1.
//! - Two candidates: the first on another head branch at GitHub, the second on N2's: the record
//!   names the second.
//! - Refused as before (nothing recorded, N2 not watched): N1 still open, N1 merged, N1 failed at
//!   another head only, N1 another task's, N1's head branch at GitHub another branch.
//!
//! The world is built as in tests/acceptance_gate.rs and tests/pr_pull_ref_lag_2351.rs: a local
//! origin publishing `refs/pull/<n>/head`, the project's clone in the repositories folder, a `gh`
//! stand-in (`MAKIBA_GH`) answering `pr view` and the check-run and workflow-run reads from files,
//! and the door in this process. No network and no socket.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-12-19T01:00:00Z";
const ACTIONS: i64 = 15368;
const BRANCH: &str = "makiba/t1";

/// The stand-in for `gh`, as in tests/acceptance_gate.rs: `pr view <n> --repo o/<name> ...`
/// prints `view.<n>`; `api ... <endpoint>` prints `<sha>.check-runs` or `<sha>.runs`.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  name=${5#*/}; dir="$FAKE_GH_DIR/$name"
  if [ -e "$dir/view.$3" ]; then cat "$dir/view.$3"; exit 0; fi
  echo "no pull request $3" >&2; exit 1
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
            std::env::set_var("MAKIBA_GATE_READ_WAIT_MS", "10");
            std::env::set_var(gate::MODE_ENV, "human");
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

/// One project's world: the origin with `main` and the branch `makiba/t1` holding the test commit
/// `m` and the fix `h`, the project's clone, `state.db` with the runs of t1 and t2, and the door.
struct World {
    _tmp: tempfile::TempDir,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    secretary: String,
    person: String,
    m: String,
    h: String,
}

impl World {
    fn new(name: &str) -> World {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git_in(&origin, &["init", "-q", "-b", "main"]);
        let gh = home.join(name);
        std::fs::create_dir_all(&gh).unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        for task in ["t1", "t2"] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: name,
                title: Some("T"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        }
        let url = format!("https://github.com/o/{name}");
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &url],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let mut world = World {
            _tmp: tmp,
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            secretary,
            person,
            m: String::new(),
            h: String::new(),
        };
        world.commit(
            "base",
            &[
                ("calc.py", "def add(a, b):\n    return a - b\n"),
                (".github/workflows/ci.yml", "on: pull_request\n"),
            ],
        );
        let repos = home.join("repos");
        assert!(!repos.join(name).exists(), "the world {name} is made twice");
        git_in(
            &repos,
            &["clone", "-q", world.origin.to_str().unwrap(), name],
        );
        let clone = repos.join(name);
        git_in(&clone, &["remote", "set-url", "origin", &url]);
        git_in(
            &clone,
            &[
                "config",
                &format!("url.{}.insteadOf", world.origin.display()),
                &url,
            ],
        );
        world.git(&["checkout", "-q", "-b", BRANCH]);
        world.m = world.commit(
            "test: failing test\n\nAcceptance-Test: tests/test_calc.py",
            &[(
                "tests/test_calc.py",
                "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n",
            )],
        );
        world.h = world.commit("fix", &[("calc.py", "def add(a, b):\n    return a + b\n")]);
        world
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
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Pull request `pr` at `head` from the head branch `branch`, as GitHub shows it.
    fn publish(&self, pr: i64, head: &str, branch: &str) {
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), head]);
        let view = json!({"number": pr, "url": format!("file://{}/pull/{pr}", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head, "headRefName": branch});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
    }

    fn pr(&self, state: &str, task: &str, pr: i64, head: &str) -> Response {
        self.door.handle(
            Some(&self.secretary),
            "pr",
            json!({"state": state, "repo": self.repo, "pr": pr, "head": head, "task": task}),
            None,
            false,
        )
    }

    fn event(&self, kind: &str, task: &str, payload: Value) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            run_task_id: Some(task),
            ..Default::default()
        })
        .unwrap();
    }

    fn ci(&self, task: &str, pr: i64, status: &str, head: &str) {
        self.event(
            "ci_completed",
            task,
            json!({"repo": self.repo, "pr": pr, "head_oid": head, "status": status,
                   "fail_count": 0, "pending_count": 0, "total_checks": 1, "probe_attempts": 1}),
        );
    }

    fn closed(&self, task: &str, pr: i64) {
        self.event(
            "pr_closed",
            task,
            json!({"repo": self.repo, "pr": pr, "title": "T", "task_id": task}),
        );
    }

    /// An earlier pull request `pr` of `task` from `branch`, recorded at the test commit, with
    /// CI `status` there.
    fn earlier(&self, task: &str, pr: i64, branch: &str, status: &str) {
        self.publish(pr, &self.m.clone(), branch);
        self.pr("opened", task, pr, &self.m.clone())
            .unwrap_or_else(|e| panic!("pr opened of #{pr} at the test commit: {e:?}"));
        self.ci(task, pr, status, &self.m.clone());
    }

    /// The `pr_opened` payloads of `pr`, oldest first.
    fn opened(&self, pr: i64) -> Vec<Value> {
        let db = Connection::open(&self.db).unwrap();
        let mut st = db
            .prepare(
                "SELECT payload_json FROM events WHERE kind = 'pr_opened'
                 AND json_extract(payload_json, '$.pr') = ?1 ORDER BY id",
            )
            .unwrap();
        st.query_map([pr], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    }

    fn watches(&self, pr: i64) -> i64 {
        Connection::open(&self.db)
            .unwrap()
            .query_row("SELECT count(*) FROM pr_watches WHERE pr = ?1", [pr], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// `pr opened` of N2 = 2 by t1 at `h` is refused as before: nothing recorded, not watched.
    fn assert_refused(&self) {
        self.publish(2, &self.h.clone(), BRANCH);
        let r = self.pr("opened", "t1", 2, &self.h.clone());
        let e = r.expect_err("a pull request past the test commit with no proof is refused");
        assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
        assert!(
            e.message.contains("no failed CI run is recorded"),
            "the refusal of Issue 307: {e:?}"
        );
        assert!(self.opened(2).is_empty(), "nothing recorded");
        assert_eq!(self.watches(2), 0, "N2 is not watched");
    }

    /// `pr opened` of N2 = 2 by t1 at `h` is recorded, naming `n1` and the test commit.
    fn assert_replaces(&self, n1: i64) {
        self.publish(2, &self.h.clone(), BRANCH);
        let r = self.pr("opened", "t1", 2, &self.h.clone());
        assert!(r.is_ok(), "N2 replaces #{n1}: {r:?}");
        let opened = self.opened(2);
        assert_eq!(opened.len(), 1, "{opened:?}");
        assert_eq!(opened[0]["replaces"], json!(n1), "{opened:?}");
        assert_eq!(opened[0]["proof_head"], json!(self.m), "{opened:?}");
        assert_eq!(self.watches(2), 1, "N2 is watched");
    }
}

#[test]
fn a_replacement_of_a_closed_pull_request_is_recorded_with_its_proof() {
    let w = World::new("replaced");
    w.earlier("t1", 1, BRANCH, "failed");
    w.closed("t1", 1);
    w.assert_replaces(1);
    // A later head of N2 is recorded too: the proof is N2's now.
    let h2 = w.commit("more", &[("notes.txt", "more\n")]);
    w.publish(2, &h2, BRANCH);
    let r = w.pr("pushed", "t1", 2, &h2);
    assert!(r.is_ok(), "a later head of N2: {r:?}");
}

#[test]
fn the_gate_takes_the_proof_of_the_replaced_pull_request() {
    let w = World::new("gated");
    w.earlier("t1", 1, BRANCH, "failed");
    w.closed("t1", 1);
    w.assert_replaces(1);
    let answer = |sha: &str, kind: &str, line: Value| {
        std::fs::write(w.gh.join(format!("{sha}.{kind}")), format!("{line}\n")).unwrap();
    };
    for (sha, c) in [(&w.m, "failure"), (&w.h, "success")] {
        answer(
            sha,
            "check-runs",
            json!({"app": ACTIONS, "name": "test", "conclusion": c, "completed_at": T1,
                   "suite": 1}),
        );
        answer(
            sha,
            "runs",
            json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]}),
        );
    }
    w.ci("t1", 2, "passed", &w.h);
    let v = w
        .door
        .handle(
            Some(&w.person),
            "gate",
            json!({"repo": w.repo, "pr": 2, "head": w.h}),
            None,
            false,
        )
        .unwrap_or_else(|e| panic!("gate: {e:?}"));
    assert_eq!(v["verdict"], json!("passed"), "{v}");
    assert!(
        v["reason"]
            .as_str()
            .unwrap()
            .contains("failed at the test commit"),
        "{v}"
    );
}

#[test]
fn of_two_closed_pull_requests_the_one_on_the_same_branch_is_replaced() {
    let w = World::new("twocands");
    w.earlier("t1", 1, BRANCH, "failed");
    w.closed("t1", 1);
    w.earlier("t1", 4, BRANCH, "failed");
    w.closed("t1", 4);
    // #1 is from another head branch at GitHub now.
    w.publish(1, &w.m.clone(), "elsewhere");
    w.assert_replaces(4);
}

#[test]
fn an_open_pull_request_is_not_replaced() {
    let w = World::new("stillopen");
    w.earlier("t1", 1, BRANCH, "failed");
    w.assert_refused();
}

#[test]
fn a_merged_pull_request_is_not_replaced() {
    let w = World::new("merged");
    w.earlier("t1", 1, BRANCH, "failed");
    w.event(
        "pr_merged",
        "t1",
        json!({"repo": w.repo, "pr": 1, "head_oid": w.m}),
    );
    w.closed("t1", 1);
    w.assert_refused();
}

#[test]
fn a_pull_request_with_no_failed_run_at_the_test_commit_is_not_replaced() {
    let w = World::new("nofail");
    w.earlier("t1", 1, BRANCH, "passed");
    let other = w.git(&["rev-parse", &format!("{}~1", w.m)]);
    w.ci("t1", 1, "failed", &other);
    w.closed("t1", 1);
    w.assert_refused();
}

#[test]
fn another_tasks_pull_request_is_not_replaced() {
    let w = World::new("othertask");
    w.git(&["branch", "makiba/t2", BRANCH]);
    w.earlier("t2", 1, "makiba/t2", "failed");
    w.closed("t2", 1);
    w.assert_refused();
}

#[test]
fn a_pull_request_from_another_branch_is_not_replaced() {
    let w = World::new("otherbranch");
    w.earlier("t1", 1, BRANCH, "failed");
    w.closed("t1", 1);
    w.publish(1, &w.m.clone(), "elsewhere");
    w.assert_refused();
}
