//! Issue 1169 (docs/design/design-tests-approval.md, section 7): when the person answered yes to
//! a pending entry of the task whose `edits_tests` names the task's own declared test, an edit of
//! that test after its test commit no longer refuses the merge as "protected paths changed after
//! the test commit" under `merge_approval_mode` `acceptance`. Without the approval it is refused
//! as before, and so it is when the yes is not the person's, is a no, is another task's, or names
//! another path; a declared test deleted or replaced by a symlink, a file added under a declared
//! folder, test infrastructure or a helper the test commit changed stay refused even when named;
//! a path changed beside the approved one keeps the whole refusal; a declared test the base merged
//! in cleanly and a new helper stay Issue 513 lines for the person's key.
//!
//! The helpers are those of `tests/gate_design_tests_approval.rs`, copied (that file keeps its own).

// Some copied helpers are not used here.
#![allow(dead_code)]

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
const D: &str = "dddddddddddddddddddddddddddddddddddddddd";
const T1: &str = "2026-11-05T01:00:00Z";
const T2: &str = "2026-11-05T02:00:00Z";
const ACTIONS: i64 = 15368;

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const TRAILER: &str = "\n\nAcceptance-Test: tests/test_calc.py";
/// The word, kept out of this file's own command lines.
const M: &str = "mer\x67e";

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
    /// The person's key: the gate is the person's verb (Issue 433 retired the gate key).
    person: String,
    base: String,
}

impl Case {
    /// A case whose base holds the bug, a pyproject, a workflow and another test.
    fn new(name: &str) -> Case {
        Case::with_base(
            name,
            &[
                ("calc.py", Some(BUGGY)),
                ("pyproject.toml", Some("[project]\nname = 'x'\n")),
                (".github/workflows/ci.yml", Some("on: push\n")),
                (
                    "tests/other.py",
                    Some("def test_other():\n    assert True\n"),
                ),
                (
                    "tests/test_other.py",
                    Some("def test_other():\n    assert True\n"),
                ),
            ],
        )
    }

    fn with_base(name: &str, files: &[(&str, Option<&str>)]) -> Case {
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
            secretary,
            person,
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

    /// The test commit (with `extra` files) and the fix.
    fn land_with(&self, test: &str, trailer: &str, extra: &[(&str, Option<&str>)]) -> String {
        let mut files = vec![("tests/test_calc.py", Some(test))];
        files.extend_from_slice(extra);
        let m = self.commit(&format!("test: failing test{trailer}"), &files);
        self.commit("fix", &[("calc.py", Some(FIXED))]);
        m
    }

    fn land(&self) -> String {
        self.land_with(TEST, TRAILER, &[])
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

    /// The check runs at `sha`, each `(app, name, conclusion, suite)`, completed at T1.
    fn checks(&self, sha: &str, runs: &[(i64, &str, &str, i64)]) {
        let lines: Vec<Value> = runs
            .iter()
            .map(|(app, name, c, suite)| {
                json!({"app": app, "name": name, "conclusion": c, "completed_at": T1, "suite": suite})
            })
            .collect();
        self.answer(sha, "check-runs", &lines);
    }

    /// The workflow run at `sha`: workflow 1, suite 1, made against `bases`.
    fn bases(&self, sha: &str, bases: &[&str]) {
        self.answer(
            sha,
            "runs",
            &[json!({"wf": 1, "suite": 1, "created": T1, "bases": bases})],
        );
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
            self.checks(
                sha,
                &[(ACTIONS, "test", if ok { "success" } else { "failure" }, 1)],
            );
            self.bases(sha, &[C]);
            if !ok {
                self.ci(pr, "failed", sha);
            }
        }
        self.ci(pr, "passed", &head);
        head
    }

    /// The door's answer to `gate` for PR `pr` at `head`, asked with the person's key.
    fn gate_at(&self, pr: i64, head: &str) -> Value {
        self.door
            .handle(
                Some(&self.person),
                "gate",
                json!({"repo": self.repo, "pr": pr, "head": head}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("gate: {e:?}"))
    }

    /// Publish HEAD as PR 7 with CI as above, and ask the gate.
    fn verdict(&self) -> Value {
        let head = self.ci_all(7);
        self.gate_at(7, &head)
    }

    fn assert_verdict(&self, verdict: &str, needle: &str) -> Value {
        let v = self.verdict();
        assert_eq!(v["verdict"], json!(verdict), "{v}");
        assert!(
            v["reason"].as_str().unwrap().contains(needle),
            "{needle:?} not in {v}"
        );
        v
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.gh.join("calls")).unwrap_or_default()
    }

    /// The payloads of `acceptance_gate`, oldest first.
    fn gate_events(&self) -> Vec<Value> {
        let db = Connection::open(&self.db).unwrap();
        let mut st = db
            .prepare("SELECT payload_json FROM events WHERE kind = 'acceptance_gate' ORDER BY id")
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    }

    /// Back to the base and land again: the test commit rewritten (a force push).
    fn rewrite_test(&self, test: &str) {
        self.git(&["reset", "-q", "--hard", &self.base]);
        self.land_with(test, TRAILER, &[]);
    }
}

fn move_base(c: &mut Case, files: &[(&str, Option<&str>)]) {
    let default = [
        ("README", Some("x\n")),
        (
            "pyproject.toml",
            Some("[project]\nname = 'x'\nversion = '2'\n"),
        ),
    ];
    c.git(&["checkout", "-q", "main"]);
    c.base = c.commit(
        "base moves",
        if files.is_empty() { &default } else { files },
    );
    c.git(&["checkout", "-q", "feature"]);
}

fn merge_base_in(c: &Case, flags: &[&str]) {
    let mut args = vec![M, "-q", "--no-edit"];
    args.extend_from_slice(flags);
    args.push("main");
    c.git(&args);
}

fn merge_cmd(n: &str, repo: &str, method: &str, sha: &str, tail: &str) -> String {
    format!("gh pr {M} {n} --repo {repo} {method} --match-head-commit {sha}{tail}")
}

// ---- the review state of the head ---------------------------------------------------------------

impl Case {
    /// Task `t1` is launched as `kind`, and a watch ties it to PR `pr` at `head`.
    fn tie(&self, pr: i64, head: &str, kind: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, 't1-s1', ?2, 'fake', 'b', '/nonexistent', 'verified')",
                rusqlite::params![run, kind],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![self.repo, pr, head, run],
            )
            .unwrap();
    }

    /// A diff review the worker of `t1` ran, recorded as the door records it.
    fn review(&self, verdict: &str, head: Option<&str>, findings: Value, reason: Option<&str>) {
        let w = StateWriter::open(&self.db).unwrap();
        let answer = json!({"verdict": verdict, "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head, "findings": findings, "reason": reason});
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

    fn clean_review(&self, head: &str) {
        self.review(
            "passed",
            Some(head),
            json!({"blocker": 0, "major": 1, "minor": 0}),
            None,
        );
    }
}

/// A test-first pull request 7 with passed CI, tied to the code task `t1`; its head.
fn tied(name: &str) -> (Case, String) {
    let c = Case::new(name);
    c.land();
    let head = c.ci_all(7);
    c.tie(7, &head, "code");
    (c, head)
}

fn reason(v: &Value) -> &str {
    v["reason"].as_str().unwrap()
}
// ---- the belt at the gate (Issue 282) -----------------------------------------------------------

const OTHER_EDITED: &str = "def test_other():\n    assert 1 == 1\n";

impl Case {
    /// Make `t1` a task of a range of this project approved under `mode`; the range's id.
    fn in_range(&self, mode: &str) -> i64 {
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approval_mode, approved_by, approved_at)
                 VALUES ((SELECT id FROM projects WHERE slug = ?1), '[1]', 1, 5, 'h', 'secretary',
                         'active', ?2, 'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                [self.name.as_str(), mode],
            )
            .unwrap();
        let id = w.conn().last_insert_rowid();
        w.conn()
            .execute("UPDATE runs SET range_id = ?1 WHERE task_id = 't1'", [id])
            .unwrap();
        id
    }

    /// The stops `makibad` wrote: (line, status, pending id).
    fn stops(&self) -> Vec<(String, String, i64)> {
        let db = Connection::open(&self.db).unwrap();
        let mut st = db
            .prepare(
                "SELECT json_extract(context_json, '$.stop_line'), status, id FROM pending
                 WHERE json_extract(context_json, '$.by') = 'makibad' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

/// As `tied`, with a clean review of the head: the gate would let it land.
fn landable(name: &str) -> (Case, String) {
    let (c, head) = tied(name);
    c.clean_review(&head);
    (c, head)
}

/// A test-first pull request 7 that also edits `tests/test_other.py`, a test of the base it does
/// not declare, after its test commit; passed CI, tied to `t1`, its head reviewed clean.
fn edits_a_test(name: &str) -> (Case, String) {
    let c = Case::new(name);
    c.land();
    c.commit(
        "touch another test",
        &[("tests/test_other.py", Some(OTHER_EDITED))],
    );
    let head = c.ci_all(7);
    c.tie(7, &head, "code");
    c.clean_review(&head);
    (c, head)
}

// ---- the answered `tests` stop (Issue 663) ----------------------------------------------------

impl Case {
    /// `key` answers pending entry `id` through the door.
    fn answer_with(&self, key: &str, id: i64, answer: &str) {
        self.door
            .handle(
                Some(key),
                "answer",
                json!({"id": id, "answer": answer}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("answer: {e:?}"));
    }

    /// `head` is recorded as PR 7's head, as a `pr pushed` leaves the watch.
    fn record(&self, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute("UPDATE pr_watches SET head_oid = ?1 WHERE pr = 7", [head])
            .unwrap();
    }

    /// Publish HEAD as PR 7 with passed CI, record it, and ask the gate.
    fn gate_new_head(&self) -> (String, Value) {
        let head = self.ci_all(7);
        self.record(&head);
        let v = self.gate_at(7, &head);
        (head, v)
    }

    /// The context of pending entry `id`.
    fn context(&self, id: i64) -> Value {
        let db = Connection::open(&self.db).unwrap();
        let text: String = db
            .query_row(
                "SELECT context_json FROM pending WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }
}

/// `edits_a_test` in a range of `mode`, asked at its head: the one `tests` stop, answered yes by
/// `who` (`None`: the person). The case, the approved head and the stop's id.
fn approved(name: &str, mode: &str, who: Option<&str>) -> (Case, String, i64) {
    let (c, head) = edits_a_test(name);
    approve(c, head, mode, who)
}

fn approve(c: Case, head: String, mode: &str, who: Option<&str>) -> (Case, String, i64) {
    c.in_range(mode);
    let v = c.gate_at(7, &head);
    let stops = c.stops();
    assert_eq!(stops.len(), 1, "{stops:?} {v}");
    assert_eq!(
        (stops[0].0.as_str(), stops[0].1.as_str()),
        ("tests", "escalated"),
        "{v}"
    );
    assert_eq!(v["pending_id"], json!(stops[0].2), "{v}");
    let key = who.map_or(c.person.clone(), String::from);
    c.answer_with(&key, stops[0].2, "yes");
    assert_eq!(c.stops()[0].1, "answered");
    (c, head, stops[0].2)
}

// ---- the landing on the person's approval (Issue 686) -------------------------------------------

impl Case {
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

    /// The secretary's `merge request` of PR 7 at `head`.
    fn request(&self, head: &str) -> Value {
        self.told_ready(7, head);
        self.door
            .handle(
                Some(&self.secretary),
                "merge",
                json!({"action": "request", "repo": self.repo, "pr": 7, "head": head}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("merge request: {e:?}"))
    }

    /// The payloads of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<Value> {
        let db = Connection::open(&self.db).unwrap();
        let mut st = db
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        st.query_map([kind], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    }

    /// The pending merge entries (the person's `merge approve`), any status.
    fn merge_entries(&self) -> i64 {
        let db = Connection::open(&self.db).unwrap();
        db.query_row(
            "SELECT count(*) FROM pending WHERE kind = 'merge'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    }
}

// ---- the person's design-stage yes that names existing tests (Issue 843) -----------------------

const OTHER: &str = "tests/test_other.py";
const OTHER_AGAIN: &str = "def test_other():\n    assert 2 == 2\n";
/// A second existing test of the base, which no approval names.
const THIRD: &str = "tests/test_third.py";

impl Case {
    /// A case whose base also holds `tests/test_third.py`.
    fn with_third(name: &str) -> Case {
        Case::with_base(
            name,
            &[
                ("calc.py", Some(BUGGY)),
                ("pyproject.toml", Some("[project]\nname = 'x'\n")),
                (".github/workflows/ci.yml", Some("on: push\n")),
                (
                    "tests/other.py",
                    Some("def test_other():\n    assert True\n"),
                ),
                (OTHER, Some("def test_other():\n    assert True\n")),
                (THIRD, Some("def test_third():\n    assert True\n")),
            ],
        )
    }

    /// The secretary's `pending add` of a design stop of `task` that names `tests` in its
    /// question and in `edits_tests`, escalated; its id.
    fn design_entry(&self, task: &str, tests: &[&str]) -> i64 {
        let question = format!(
            "Is the design of {task} approved? It edits the existing tests {}.",
            tests.join(", ")
        );
        let id = self
            .door
            .handle(
                Some(&self.secretary),
                "pending",
                json!({"action": "add", "task": task, "question": question,
                       "background": "b", "if_yes": "y", "if_no": "n", "recommend": "Yes.",
                       "why": "w", "stop_kind": "design", "recommend_answer": "yes",
                       "edits_tests": tests}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("pending add: {e:?}"))["id"]
            .as_i64()
            .unwrap();
        self.door
            .handle(
                Some(&self.secretary),
                "pending",
                json!({"action": "escalate", "id": id}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("pending escalate: {e:?}"));
        id
    }

    /// A design stop of `t1` naming `tests`, answered `answer` with `key`; its id.
    fn design_answered(&self, tests: &[&str], key: &str, answer: &str) -> i64 {
        let id = self.design_entry("t1", tests);
        self.answer_with(key, id, answer);
        id
    }

    /// A second task `t2` of the same project and range as `t1`.
    fn second_task(&self) {
        let w = StateWriter::open(&self.db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t2",
            project_slug: &self.name,
            title: Some("T2"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "UPDATE runs SET range_id = (SELECT range_id FROM runs WHERE task_id = 't1')
                 WHERE task_id = 't2'",
                [],
            )
            .unwrap();
    }

    /// The test commit, the fix, and a commit that edits `files` (existing tests); PR 7 with
    /// passed CI, tied to `t1`, its head reviewed clean. The head.
    fn edits(&self, files: &[(&str, Option<&str>)]) -> String {
        self.land();
        self.commit("touch existing tests", files);
        let head = self.ci_all(7);
        self.tie(7, &head, "code");
        self.clean_review(&head);
        head
    }
}

/// The request landed: accepted, one attempt at `head`, no pending merge entry, and the gate's
/// last row allowed `head`.
fn assert_accepted(c: &Case, v: &Value, head: &str) {
    assert_eq!(v["status"], json!("accepted"), "{v}");
    let attempts = c.events("merge_attempted");
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    assert_eq!(attempts[0]["head"], json!(head), "{}", attempts[0]);
    assert_eq!(c.merge_entries(), 0, "no web-UI merge, no merge approve");
    let e = c.gate_events().pop().unwrap();
    assert_eq!(
        (&e["allow"], &e["head"]),
        (&json!(true), &json!(head)),
        "{e}"
    );
}

/// The request was refused for the edited tests, and nothing was attempted.
fn assert_tests_edited(c: &Case, v: &Value) {
    assert_eq!(
        (&v["status"], &v["verdict"], &v["allow"]),
        (&json!("refused"), &json!("tests_edited"), &json!(false)),
        "{v}"
    );
    assert!(c.events("merge_attempted").is_empty());
}

/// The status of each `tests` stop makibad wrote, oldest first.
fn tests_stops(c: &Case) -> Vec<String> {
    c.stops()
        .into_iter()
        .filter(|(line, _, _)| line == "tests")
        .map(|(_, status, _)| status)
        .collect()
}

// ---- the person's yes that names the declared test (Issue 1169) ---------------------------------

const DECLARED: &str = "tests/test_calc.py";
/// The declared test, edited after the test commit; it still passes with the fix.
const DECLARED_EDITED: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n    assert add(1, 2) == 3\n";
const PROTECTED: &str = "protected paths changed after the test commit";
/// A helper by place that the test commit adds beside the declared test.
const HELPER: &str = "tests/common/helper.py";

impl Case {
    /// After the test commit and the fix, a commit that changes `files`; PR 7 with passed CI,
    /// tied to `t1`, its head reviewed clean. The head.
    fn after(&self, files: &[(&str, Option<&str>)]) -> String {
        self.commit("rework the declared test", files);
        self.publish_reviewed()
    }

    /// PR 7 at HEAD with passed CI, tied to `t1`, its head reviewed clean. The head.
    fn publish_reviewed(&self) -> String {
        let head = self.ci_all(7);
        self.tie(7, &head, "code");
        self.clean_review(&head);
        head
    }

    /// `path` becomes a symlink to `target` in a new commit.
    fn symlink(&self, path: &str, target: &str) {
        let dest = self.origin.join(path);
        std::fs::remove_file(&dest).unwrap();
        std::os::unix::fs::symlink(target, &dest).unwrap();
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "-m", "a symlink"]);
    }
}

/// The request was refused by condition (a) naming every path of `paths`, and nothing attempted.
fn assert_protected(c: &Case, v: &Value, paths: &[&str]) {
    assert_eq!(
        (&v["status"], &v["allow"]),
        (&json!("refused"), &json!(false)),
        "{v}"
    );
    assert_eq!(v["verdict"], json!("rejected"), "{v}");
    assert!(reason(v).contains(PROTECTED), "{v}");
    for p in paths {
        assert!(reason(v).contains(p), "{p} not in {v}");
    }
    assert!(c.events("merge_attempted").is_empty(), "{v}");
}

#[test]
fn an_approved_edit_of_the_declared_test_lands() {
    if !in_mode("acceptance", "an_approved_edit_of_the_declared_test_lands") {
        return;
    }
    let c = Case::new("dcok");
    c.in_range("acceptance");
    let s = c.design_answered(&[DECLARED], &c.person, "yes");
    c.land();
    let head = c.after(&[(DECLARED, Some(DECLARED_EDITED))]);
    let g = c.gate_at(7, &head);
    assert_eq!(g["allow"], json!(true), "{g}");
    assert!(reason(&g).contains(&format!("pending entry {s}")), "{g}");
    assert!(c.stops().is_empty(), "{:?}", c.stops());
    let v = c.request(&head);
    assert_accepted(&c, &v, &head);
    assert!(c.stops().is_empty(), "{:?}", c.stops());
}

#[test]
fn an_unapproved_edit_of_the_declared_test_is_refused() {
    if !in_mode(
        "acceptance",
        "an_unapproved_edit_of_the_declared_test_is_refused",
    ) {
        return;
    }
    let c = Case::new("dcnone");
    c.in_range("acceptance");
    c.land();
    let head = c.after(&[(DECLARED, Some(DECLARED_EDITED))]);
    let v = c.request(&head);
    assert_protected(&c, &v, &[DECLARED]);
}

#[test]
fn a_secretarys_yes_a_no_another_task_or_another_path_approves_nothing() {
    if !in_mode(
        "acceptance",
        "a_secretarys_yes_a_no_another_task_or_another_path_approves_nothing",
    ) {
        return;
    }
    let c = Case::new("dcwho");
    c.in_range("acceptance");
    c.second_task();
    c.design_answered(&[DECLARED], &c.secretary, "yes");
    c.design_answered(&[DECLARED], &c.person, "no");
    let other = c.design_entry("t2", &[DECLARED]);
    c.answer_with(&c.person, other, "yes");
    c.design_answered(&["tests/test_other.py"], &c.person, "yes");
    c.land();
    let head = c.after(&[(DECLARED, Some(DECLARED_EDITED))]);
    let v = c.request(&head);
    assert_protected(&c, &v, &[DECLARED]);
}

#[test]
fn a_declared_test_deleted_or_made_a_symlink_stays_refused() {
    if !in_mode(
        "acceptance",
        "a_declared_test_deleted_or_made_a_symlink_stays_refused",
    ) {
        return;
    }
    let c = Case::new("dcgone");
    c.in_range("acceptance");
    c.design_answered(&[DECLARED], &c.person, "yes");
    c.land();
    let head = c.after(&[(DECLARED, None)]);
    let v = c.request(&head);
    assert_protected(&c, &v, &[DECLARED]);

    let c = Case::new("dclink");
    c.in_range("acceptance");
    c.design_answered(&[DECLARED], &c.person, "yes");
    c.land();
    c.symlink(DECLARED, "../calc.py");
    let head = c.publish_reviewed();
    let v = c.request(&head);
    assert_protected(&c, &v, &[DECLARED]);
}

#[test]
fn a_file_added_under_a_declared_folder_stays_refused() {
    if !in_mode(
        "acceptance",
        "a_file_added_under_a_declared_folder_stays_refused",
    ) {
        return;
    }
    let c = Case::new("dcfolder");
    c.in_range("acceptance");
    let added = "tests/calc/test_more.py";
    c.design_answered(&["tests/calc/test_calc.py", added], &c.person, "yes");
    c.commit(
        "test: failing test\n\nAcceptance-Test: tests/calc",
        &[("tests/calc/test_calc.py", Some(TEST))],
    );
    c.commit("fix", &[("calc.py", Some(FIXED))]);
    let head = c.after(&[(added, Some(TEST))]);
    let v = c.request(&head);
    assert_protected(&c, &v, &[added]);
}

#[test]
fn infrastructure_or_a_test_commit_helper_named_stays_refused() {
    if !in_mode(
        "acceptance",
        "infrastructure_or_a_test_commit_helper_named_stays_refused",
    ) {
        return;
    }
    let c = Case::new("dcinfra");
    c.in_range("acceptance");
    c.design_answered(&[DECLARED, "pyproject.toml"], &c.person, "yes");
    c.land();
    let head = c.after(&[
        (DECLARED, Some(DECLARED_EDITED)),
        ("pyproject.toml", Some("[project]\nname = 'y'\n")),
    ]);
    let v = c.request(&head);
    assert_protected(&c, &v, &["pyproject.toml"]);

    let c = Case::new("dchelper");
    c.in_range("acceptance");
    c.design_answered(&[DECLARED, HELPER], &c.person, "yes");
    c.land_with(TEST, TRAILER, &[(HELPER, Some("X = 1\n"))]);
    let head = c.after(&[(DECLARED, Some(DECLARED_EDITED)), (HELPER, Some("X = 2\n"))]);
    let v = c.request(&head);
    assert_protected(&c, &v, &[HELPER]);
}

#[test]
fn a_path_changed_beside_the_approved_one_keeps_the_whole_refusal() {
    if !in_mode(
        "acceptance",
        "a_path_changed_beside_the_approved_one_keeps_the_whole_refusal",
    ) {
        return;
    }
    let c = Case::new("dcpartial");
    c.in_range("acceptance");
    c.design_answered(&[DECLARED], &c.person, "yes");
    c.land_with(TEST, TRAILER, &[(HELPER, Some("X = 1\n"))]);
    let head = c.after(&[(DECLARED, Some(DECLARED_EDITED)), (HELPER, Some("X = 2\n"))]);
    let v = c.request(&head);
    assert_protected(&c, &v, &[DECLARED, HELPER]);
}

#[test]
fn a_new_helper_beside_the_approved_edit_is_asked_as_before() {
    if !in_mode(
        "acceptance",
        "a_new_helper_beside_the_approved_edit_is_asked_as_before",
    ) {
        return;
    }
    let c = Case::new("dcnewhelper");
    c.in_range("acceptance");
    let new = "tests/helper_new.py";
    c.design_answered(&[DECLARED, new], &c.person, "yes");
    c.land();
    let head = c.after(&[(DECLARED, Some(DECLARED_EDITED)), (new, Some("Y = 1\n"))]);
    let g = c.gate_at(7, &head);
    assert!(!reason(&g).contains(PROTECTED), "{g}");
    assert!(reason(&g).contains(new), "{g}");
    assert_eq!(tests_stops(&c), vec!["escalated".to_string()], "{g}");
    let v = c.request(&head);
    assert!(c.events("merge_attempted").is_empty(), "{v}");
}

#[test]
fn a_declared_test_the_base_merged_in_stays_a_line_for_the_key() {
    if !in_mode(
        "acceptance",
        "a_declared_test_the_base_merged_in_stays_a_line_for_the_key",
    ) {
        return;
    }
    let old = "from calc import add\n\n\ndef test_add():\n    assert True\n\n\n\n\ndef test_tail():\n    assert True\n";
    let mut c = Case::with_base(
        "dcmerged",
        &[
            ("calc.py", Some(BUGGY)),
            ("pyproject.toml", Some("[project]\nname = 'x'\n")),
            (".github/workflows/ci.yml", Some("on: push\n")),
            (DECLARED, Some(old)),
        ],
    );
    c.in_range("acceptance");
    c.design_answered(&[DECLARED], &c.person, "yes");
    let mine = old.replace(
        "def test_add():\n    assert True",
        "def test_add():\n    assert add(2, 2) == 4",
    );
    c.land_with(&mine, TRAILER, &[]);
    move_base(
        &mut c,
        &[(
            DECLARED,
            Some(&old.replace(
                "def test_tail():\n    assert True",
                "def test_tail():\n    assert 1",
            )),
        )],
    );
    merge_base_in(&c, &[]);
    let head = c.publish_reviewed();
    let g = c.gate_at(7, &head);
    assert!(!reason(&g).contains(PROTECTED), "{g}");
    assert_eq!(tests_stops(&c), vec!["escalated".to_string()], "{g}");
    let v = c.request(&head);
    assert!(c.events("merge_attempted").is_empty(), "{v}");
}

#[test]
fn under_human_the_approved_edit_passes_the_gate_and_the_person_decides() {
    if !in_mode(
        "human",
        "under_human_the_approved_edit_passes_the_gate_and_the_person_decides",
    ) {
        return;
    }
    let c = Case::new("dchuman");
    c.in_range("human");
    c.design_answered(&[DECLARED], &c.person, "yes");
    c.land();
    let head = c.after(&[(DECLARED, Some(DECLARED_EDITED))]);
    let g = c.gate_at(7, &head);
    assert_eq!(g["allow"], json!(true), "{g}");
    assert!(!reason(&g).contains(PROTECTED), "{g}");
    let v = c.request(&head);
    assert_eq!(v["status"], json!("pending"), "{v}");
    assert_eq!(c.merge_entries(), 1, "{v}");
    assert!(c.events("merge_attempted").is_empty());
}
