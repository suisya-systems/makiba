//! Issue 2503: a merge call at a head no diff review has read, of a range task whose run is still
//! open and has not reported done, is refused (review_missing, Issue 344) and makes no landing
//! question for the person: not when the worker is parked on an open question and cannot be told,
//! nor when it reported blocked after makibad sent it back for the round (Issue 1833). A worker
//! that reported done without the round still makes the person's stop.
//!
//! The helpers are those of `tests/gate_stale_review_retry_1833.rs`, trimmed (that file keeps its
//! own). The mode runs in a child process of this test binary.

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

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const TRAILER: &str = "\n\nAcceptance-Test: tests/test_calc.py";

/// The stand-in for `gh`: `pr view <n> --repo o/<name> ...` prints `view.<n>`; `api --paginate
/// <endpoint> --jq ...` prints `<sha>.check-runs` or `<sha>.runs`. Every call is logged in `calls`.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  name=${5#*/}; dir="$FAKE_GH_DIR/$name"
  echo "pr view $3" >> "$dir/calls"
  if [ -e "$dir/fail" ]; then echo "no auth" >&2; exit 1; fi
  cat "$dir/view.$3"; exit 0
fi
ep="$3"; path=${ep#repos/}; rest=${path#*/}; name=${rest%%/*}; dir="$FAKE_GH_DIR/$name"
case "$ep" in
  */check-runs*) kind=check-runs; oid=${ep#*/commits/}; oid=${oid%%/*} ;;
  */actions/runs*) kind=runs; oid=${ep#*head_sha=}; oid=${oid%%&*} ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
echo "api $kind $oid $ep" >> "$dir/calls"
if [ -e "$dir/fail" ] || [ -e "$dir/fail-api" ]; then echo "boom" >&2; exit 1; fi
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

/// Run the calling test's body in a child of this binary with `MAKIBA_MERGE_APPROVAL_MODE` set:
/// `true` in the child (run the body), `false` in the parent once the child passed.
fn in_mode(mode: &str, test: &str) -> bool {
    if std::env::var("GATE_TEST_CHILD").is_ok() {
        assert_eq!(
            std::env::var(gate::MODE_ENV).as_deref(),
            Ok(mode),
            "the child runs in its mode"
        );
        return true;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--test-threads=1", "--nocapture"])
        .env("GATE_TEST_CHILD", "1")
        .env(gate::MODE_ENV, mode)
        .output()
        .unwrap();
    let text =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "{test} in mode {mode} failed:\n{text}"
    );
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

/// One pull request's world: an origin, the project's clone, `state.db` and a door.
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
}

impl Case {
    /// A case whose base holds the bug, a pyproject, a workflow and another test.
    fn new(name: &str) -> Case {
        let files: &[(&str, Option<&str>)] = &[
            ("calc.py", Some(BUGGY)),
            ("pyproject.toml", Some("[project]\nname = 'x'\n")),
            (".github/workflows/ci.yml", Some("on: push\n")),
            (
                "tests/test_other.py",
                Some("def test_other():\n    assert True\n"),
            ),
        ];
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
        };
        c.base = c.commit("base", files);
        let clone = home.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git_in(
            &home.join("repos"),
            &["clone", "-q", c.origin.to_str().unwrap(), name],
        );
        git_in(
            &clone,
            &[
                "remote",
                "set-url",
                "origin",
                &format!("https://github.com/o/{name}"),
            ],
        );
        git_in(
            &clone,
            &[
                "config",
                &format!("url.{}.insteadOf", c.origin.display()),
                &format!("https://github.com/o/{name}"),
            ],
        );
        c.git(&["checkout", "-q", "-b", "feature"]);
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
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
        self.head()
    }

    /// The test commit and the fix.
    fn land(&self) {
        self.commit(
            &format!("test: failing test{TRAILER}"),
            &[("tests/test_calc.py", Some(TEST))],
        );
        self.commit("fix", &[("calc.py", Some(FIXED))]);
    }

    /// Publish HEAD as PR `pr`'s head and let the stand-in answer `gh pr view` for it.
    fn publish(&self, pr: i64) -> String {
        let head = self.head();
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), &head]);
        let view = json!({"number": pr, "url": format!("file://{}/pull/{pr}", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
        head
    }

    /// The stand-in's answer of one `gh api` call at `sha`: the lines `--jq` would print.
    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), text).unwrap();
    }

    /// A `ci_completed` row, written while no makibad runs.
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

    /// CI as the secretary's procedure leaves it: every commit of the PR but its head was pushed
    /// and failed (the job `test` failed there), the head passed; all on base C.
    fn ci_all(&self, pr: i64) -> String {
        let head = self.publish(pr);
        let range = format!("{}..{head}", self.base);
        for sha in self.git(&["rev-list", "--reverse", &range]).lines() {
            let ok = sha == head;
            let run = json!({"app": ACTIONS, "name": "test",
                             "conclusion": if ok { "success" } else { "failure" },
                             "completed_at": T1, "suite": 1});
            self.answer(sha, "check-runs", &[run]);
            self.answer(
                sha,
                "runs",
                &[json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]})],
            );
            if !ok {
                self.ci(pr, "failed", sha);
            }
        }
        self.ci(pr, "passed", &head);
        head
    }

    /// Task `t1` is launched as a code task, and a watch ties it to PR `pr` at `head`.
    fn tie(&self, pr: i64, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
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
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![self.repo, pr, head, run],
            )
            .unwrap();
    }

    /// A passed, clean diff review the worker of `t1` ran at `head`, as the door records it.
    fn clean_review(&self, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": 0, "major": 1, "minor": 0}, "reason": null});
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                rusqlite::params![
                    makiba::spec::worker_agent_id("t1"),
                    json!({"result": answer}).to_string()
                ],
            )
            .unwrap();
    }

    /// Make `t1` a task of a range of this project approved under acceptance.
    fn in_range(&self) {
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
        let id = w.conn().last_insert_rowid();
        w.conn()
            .execute("UPDATE runs SET range_id = ?1 WHERE task_id = 't1'", [id])
            .unwrap();
    }

    /// The run of `t1` takes `status`.
    fn run_status(&self, status: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute("UPDATE runs SET status = ?1 WHERE task_id = 't1'", [status])
            .unwrap();
    }

    /// The worker of `t1` reports, as a message of `kind` (`report_done`, `report_blocked`).
    fn report(&self, kind: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO events (kind, actor, payload_json) VALUES ('message_sent', 'x', '{}')",
                [],
            )
            .unwrap();
        let ev = w.conn().last_insert_rowid();
        w.conn()
            .execute(
                "INSERT INTO messages (event_id, sender, recipient, kind, body)
                 VALUES (?1, ?2, 'secretary', ?3, 'r')",
                rusqlite::params![ev, makiba::spec::worker_agent_id("t1"), kind],
            )
            .unwrap();
    }

    /// The secretary's merge request for PR 7 at `head`, after the PR watch found it ready for
    /// the queue (Issue 2021).
    fn merge_at(&self, head: &str) -> Value {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind: "queue_readiness",
            actor: Some("makibad"),
            payload: Some(&json!({"repo": self.repo, "pr": 7, "head_oid": head,
                                  "verdict": "ready"})),
            ..Default::default()
        })
        .unwrap();
        drop(w);
        self.door
            .handle(
                Some(&self.secretary),
                "merge",
                json!({"action": "request", "repo": self.repo, "pr": 7, "head": head,
                       "method": "squash"}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("merge: {e:?}"))
    }

    /// The stops `makibad` wrote for the person: (line, status).
    fn stops(&self) -> Vec<(String, String)> {
        let db = Connection::open(&self.db).unwrap();
        let mut st = db
            .prepare(
                "SELECT json_extract(context_json, '$.stop_line'), status FROM pending
                 WHERE json_extract(context_json, '$.by') = 'makibad' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The stops still waiting for the person.
    fn open_stops(&self) -> Vec<(String, String)> {
        self.stops()
            .into_iter()
            .filter(|(_, s)| s == "escalated")
            .collect()
    }

    /// The notices `makibad` sent to the worker of `t1`.
    fn worker_notices(&self) -> Vec<String> {
        let db = Connection::open(&self.db).unwrap();
        let mut st = db
            .prepare(
                "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = ?1 ORDER BY id",
            )
            .unwrap();
        st.query_map([makiba::spec::worker_agent_id("t1")], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

/// A test-first pull request 7 of the range task `t1` with passed CI, whose last diff review read
/// the commit before its head: the head is unreviewed. Its head.
fn unreviewed(name: &str) -> (Case, String) {
    let c = Case::new(name);
    c.land();
    let head = c.ci_all(7);
    c.tie(7, &head);
    let older = c.git(&["rev-parse", "HEAD~1"]);
    c.clean_review(&older);
    c.in_range();
    (c, head)
}

fn assert_refused_unreviewed(v: &Value) {
    assert_eq!(
        (&v["verdict"], &v["allow"]),
        (&json!("review_missing"), &json!(false)),
        "{v}"
    );
    assert_eq!(v["review"]["state"], json!("stale"), "{v}");
}

#[test]
fn a_merge_call_at_an_unreviewed_head_of_a_parked_blocked_run_asks_the_person_nothing() {
    if !in_mode(
        "acceptance",
        "a_merge_call_at_an_unreviewed_head_of_a_parked_blocked_run_asks_the_person_nothing",
    ) {
        return;
    }
    let (c, head) = unreviewed("open1");
    // The worker stopped on an open question; its run waits parked for the person's answer.
    c.report("report_blocked");
    c.run_status("parked");
    let v = c.merge_at(&head);
    assert_refused_unreviewed(&v);
    assert!(c.stops().is_empty(), "{:?}", c.stops());
    assert!(v["pending_id"].is_null(), "{v}");
    // Asked again at the same head, still no question for the person.
    let v = c.merge_at(&head);
    assert_refused_unreviewed(&v);
    assert!(c.stops().is_empty(), "{:?}", c.stops());
}

#[test]
fn a_blocked_report_after_the_worker_was_sent_back_asks_the_person_nothing() {
    if !in_mode(
        "acceptance",
        "a_blocked_report_after_the_worker_was_sent_back_asks_the_person_nothing",
    ) {
        return;
    }
    let (c, head) = unreviewed("open2");
    let v = c.merge_at(&head);
    assert_refused_unreviewed(&v);
    assert!(c.stops().is_empty(), "{:?}", c.stops());
    assert_eq!(c.worker_notices().len(), 1, "{:?}", c.worker_notices());
    // The worker stops on an open question and says the diff round has not run.
    c.report("report_blocked");
    let v = c.merge_at(&head);
    assert_refused_unreviewed(&v);
    assert!(c.stops().is_empty(), "{:?}", c.stops());
    assert!(v["pending_id"].is_null(), "{v}");
}

#[test]
fn a_parked_run_that_reported_done_without_the_round_is_still_a_stop() {
    if !in_mode(
        "acceptance",
        "a_parked_run_that_reported_done_without_the_round_is_still_a_stop",
    ) {
        return;
    }
    let (c, head) = unreviewed("open3");
    c.report("report_done");
    c.run_status("parked");
    let v = c.merge_at(&head);
    assert_refused_unreviewed(&v);
    assert_eq!(c.open_stops().len(), 1, "{:?}", c.stops());
}
