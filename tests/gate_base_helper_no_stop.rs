//! Issue 1499: the merge gate shows that the base changed test helpers after the test commit
//! (Issue 513, `base_helpers`), and that alone no longer asks the person.
//!
//! - Whatever the declared test is (a Rust test whose `common` lists a folder, a Rust test that
//!   opens the changed file, a JavaScript test): no warning, no belt stop, no pending merge entry.
//!   `merge request` is accepted, and the line is in the gate's reason and the accepted answer;
//!   the `acceptance_gate` row keeps the paths. makibad's notice of its own request says it too.
//! - What else asks stays: a helper the pull request changed warns and stops, by its own line
//!   alone; an edited test and a head no review read are refused; mode `human` asks. There the
//!   entry shows the line, and a second base change does not make its approval stale.
//! - The person's yes to an edited test holds after the base changed a helper, also a yes to a
//!   stop of before this rule, which recorded the line.
//!
//! The fixture is that of `tests/gate_helper_referred.rs`, copied (that file keeps its own). The
//! mode is read from makibad's environment, so each case runs in a child of this test binary.

// Some copied helpers are not used here.
#![allow(dead_code)]

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::auto_merge::AutoMerge;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};
use std::time::Duration;

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-12-01T01:00:00Z";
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
    door: Arc<Door>,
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
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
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

// ---- Issue 1499 ---------------------------------------------------------------------------------

const WORDS: &str = "test helpers the base changed after the test commit was made";
const OWN: &str = "test helpers changed after the test commit";
const DATA: &str = "tests/cases.json";
const COMMON: &str = "tests/common/mod.rs";
const OTHER_JS: &str = "tests/other.test.js";
/// A test of the base (an edit of it is an edited test) and a helper of it.
const OTHER: &str = "tests/test_other.py";
const HELPER: &str = "tests/helper.py";

const COMMON_V1: &str = "pub fn kids(p: &std::path::Path) -> usize {\n    std::fs::read_dir(p).map(|d| d.count()).unwrap_or(0)\n}\n";
const USES_COMMON: (&str, &str) = (
    "tests/declared.rs",
    "mod common;\n\n#[test]\nfn adds() {\n    assert_eq!(2 + 2, 4);\n}\n",
);
const READS_DATA: (&str, &str) = (
    "tests/declared.rs",
    "#[test]\nfn reads() {\n    std::fs::read_to_string(\"tests/cases.json\").unwrap();\n}\n",
);
const JS: (&str, &str) = (
    "tests/calc.test.js",
    "import { add } from \"../calc.js\";\nif (add(2, 2) !== 4) throw 1;\n",
);
const CHANGED: [(&str, Option<&str>); 1] = [(DATA, Some("[2]\n"))];

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Pull request 7 of task `t1` with `declared` as its declared test, and `more` in its fix, CI
/// passed and reviewed clean, not yet in a range.
fn open(name: &str, declared: (&str, &str), more: &[(&str, Option<&str>)]) -> (Case, String) {
    let c = Case::with_base(
        name,
        &[
            ("calc.py", Some(BUGGY)),
            (".github/workflows/ci.yml", Some("on: push\n")),
            (COMMON, Some(COMMON_V1)),
            (DATA, Some("[1]\n")),
            (OTHER_JS, Some("1;\n")),
            (OTHER, Some("def test_other():\n    assert True\n")),
            (HELPER, Some("X = 1\n")),
        ],
    );
    c.commit(
        &format!("test: failing test\n\nAcceptance-Test: {}", declared.0),
        &[(declared.0, Some(declared.1))],
    );
    let mut fix = vec![("calc.py", Some(FIXED))];
    fix.extend_from_slice(more);
    c.commit("fix", &fix);
    let head = c.ci_all(7);
    c.tie(7, &head, "code");
    c.clean_review(&head);
    (c, head)
}

/// The base-helper line in the gate's reason: from its words to the end.
fn line(v: &Value) -> String {
    let r = reason(v);
    let at = r.find(WORDS).unwrap_or_else(|| panic!("no line in {v}"));
    r[at..].to_string()
}

impl Case {
    fn last_gate(&self) -> Value {
        self.gate_events().pop().unwrap()
    }

    /// The texts of the messages to the secretary that hold `words`.
    fn notices(&self, words: &str) -> Vec<String> {
        let db = Connection::open(&self.db).unwrap();
        let mut st = db.prepare("SELECT body FROM messages ORDER BY id").unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .filter(|b| b.contains(words))
            .collect()
    }

    fn printed(&self, id: i64) -> String {
        makiba::status_local::merge_entry_text(&self.db, id)
            .unwrap_or_else(|e| panic!("entry {id}: {e}"))
    }
}

/// The base changes `changed` after the test commit of pull request 7, a range task under
/// `acceptance` declaring `declared`: shown, and landed with nothing asked.
fn shown_and_landed(
    name: &str,
    declared: (&str, &str),
    changed: &[(&str, Option<&str>)],
    row: &[&str],
) {
    let (mut c, head) = open(name, declared, &[]);
    c.in_range("acceptance");
    move_base(&mut c, changed);
    let v = c.gate_at(7, &head);
    assert_eq!(
        (&v["verdict"], &v["allow"], &v["warn"]),
        (&json!("passed"), &json!(true), &json!(false)),
        "{v}"
    );
    let line = line(&v);
    assert_eq!(c.last_gate()["base_helpers"], json!(row), "{v}");
    assert!(c.stops().is_empty(), "{:?} {v}", c.stops());
    let r = c.request(&head);
    assert_eq!(r["status"], json!("accepted"), "{r}");
    assert_eq!(r["warnings"], json!([line]), "{r}");
    assert_eq!(c.events("merge_attempted").len(), 1, "{r}");
    assert_eq!(c.merge_entries(), 0, "{r}");
}

#[test]
fn a_changed_file_beside_a_rust_test_with_common_is_shown_and_lands() {
    let name = "a_changed_file_beside_a_rust_test_with_common_is_shown_and_lands";
    if in_mode("acceptance", name) {
        shown_and_landed("nscommon", USES_COMMON, &CHANGED, &[DATA]);
    }
}

#[test]
fn a_changed_file_the_rust_test_opens_is_shown_and_lands() {
    let name = "a_changed_file_the_rust_test_opens_is_shown_and_lands";
    if in_mode("acceptance", name) {
        shown_and_landed("nsreads", READS_DATA, &CHANGED, &[DATA]);
    }
}

#[test]
fn changed_test_files_beside_a_javascript_test_are_shown_and_land() {
    let name = "changed_test_files_beside_a_javascript_test_are_shown_and_land";
    if in_mode("acceptance", name) {
        shown_and_landed(
            "nsjs",
            JS,
            &[(DATA, Some("[2]\n")), (OTHER_JS, Some("2;\n"))],
            &[DATA, OTHER_JS],
        );
    }
}

#[test]
fn makibads_own_request_says_the_line_in_its_notice() {
    let name = "makibads_own_request_says_the_line_in_its_notice";
    if !in_mode("acceptance", name) {
        return;
    }
    let (mut c, head) = open("nsauto", JS, &[]);
    c.in_range("acceptance");
    move_base(&mut c, &CHANGED);
    let line = line(&c.gate_at(7, &head));
    // The command row makibad's own request leaves, with the door's real answer.
    let r = c.request(&head);
    assert_eq!(r["status"], json!("accepted"), "{r}");
    let args = json!({"action": "request", "repo": c.repo, "pr": 7, "head": head,
                      "auto": {"task": "t1", "readiness": 1, "after_ms": 0, "waited_ms": 0}});
    let w = StateWriter::open(&c.db).unwrap();
    w.conn()
        .execute(
            "INSERT INTO commands (actor, verb, idem, status, args_json, result_json)
             VALUES ('makibad', 'merge', 'auto-merge:1499', 'accepted', ?1, ?2)",
            rusqlite::params![
                args.to_string(),
                json!({"ok": true, "result": r}).to_string()
            ],
        )
        .unwrap();
    AutoMerge::new(Arc::clone(&c.door), Duration::from_secs(3600))
        .pass(&w)
        .unwrap();
    let told = c.notices("makibad asked for the merge of");
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains(&line), "{line} not in {told:?}");
}

#[test]
fn a_helper_the_pull_request_changed_still_stops_by_its_own_line() {
    let name = "a_helper_the_pull_request_changed_still_stops_by_its_own_line";
    if !in_mode("acceptance", name) {
        return;
    }
    let (mut c, head) = open("nsown", JS, &[(HELPER, Some("X = 2\n"))]);
    c.in_range("acceptance");
    move_base(&mut c, &CHANGED);
    let v = c.gate_at(7, &head);
    assert_eq!(
        (&v["allow"], &v["warn"]),
        (&json!(true), &json!(true)),
        "{v}"
    );
    line(&v);
    let stops = c.stops();
    assert_eq!(stops.len(), 1, "{stops:?}");
    assert_eq!(stops[0].0, "tests");
    let asked = &c.context(stops[0].2)["helpers"];
    assert_eq!(asked.as_array().unwrap().len(), 1, "{asked}");
    assert!(asked[0].as_str().unwrap().starts_with(OWN), "{asked}");
    let r = c.request(&head);
    assert_eq!(r["status"], json!("pending"), "{r}");
    let warnings = r["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{r}");
    assert!(warnings[0].as_str().unwrap().starts_with(OWN), "{r}");
    assert!(c.events("merge_attempted").is_empty());
}

#[test]
fn an_edited_test_and_a_head_no_review_read_are_still_refused() {
    let name = "an_edited_test_and_a_head_no_review_read_are_still_refused";
    if !in_mode("acceptance", name) {
        return;
    }
    let edit = [(OTHER, Some("def test_other():\n    assert 1 == 1\n"))];
    let (mut c, head) = open("nsedited", JS, &edit);
    c.in_range("acceptance");
    move_base(&mut c, &CHANGED);
    let v = c.gate_at(7, &head);
    assert_eq!(
        (&v["verdict"], &v["allow"]),
        (&json!("tests_edited"), &json!(false)),
        "{v}"
    );
    line(&v);

    let (mut c, _) = open("nsunread", JS, &[]);
    c.in_range("acceptance");
    c.commit(
        "more",
        &[("calc.py", Some("def add(a, b):\n    return b + a\n"))],
    );
    move_base(&mut c, &CHANGED);
    let (_, v) = c.gate_new_head();
    assert_eq!(
        (&v["verdict"], &v["allow"]),
        (&json!("review_missing"), &json!(false)),
        "{v}"
    );
    line(&v);
}

#[test]
fn mode_human_still_asks_and_a_second_base_change_leaves_its_approval() {
    let name = "mode_human_still_asks_and_a_second_base_change_leaves_its_approval";
    if !in_mode("human", name) {
        return;
    }
    let (mut c, head) = open("nshuman", JS, &[]);
    move_base(&mut c, &CHANGED);
    let r = c.request(&head);
    assert_eq!(r["status"], json!("pending"), "{r}");
    assert_eq!(r["warnings"], json!([]), "{r}");
    let id = r["pending_id"].as_i64().unwrap();
    let text = c.printed(id);
    assert!(
        text.lines()
            .any(|l| l.starts_with("Gate: ") && l.contains(WORDS)),
        "{text}"
    );
    move_base(&mut c, &[(DATA, Some("[3]\n"))]);
    let v = c
        .door
        .handle(
            Some(&c.person),
            "merge",
            json!({"action": "approve", "id": id, "shown": sha256_hex(&text)}),
            None,
            false,
        )
        .unwrap_or_else(|e| panic!("approve: {e:?}"));
    assert_eq!(v["status"], json!("accepted"), "{v}");
    assert_eq!(c.events("merge_attempted").len(), 1);
}

/// An edited test the person answers yes to at `head`, then a base that changes a helper and is
/// taken in by a clean merge: the yes holds. With `before`, the stop also recorded the line.
fn yes_holds(name: &str, before: bool) {
    let edit = [(OTHER, Some("def test_other():\n    assert 1 == 1\n"))];
    let (mut c, head) = open(name, JS, &edit);
    c.in_range("acceptance");
    c.gate_at(7, &head);
    let stops = c.stops();
    assert_eq!(stops.len(), 1, "{stops:?}");
    let s = stops[0].2;
    if before {
        let old = format!("{WORDS}, with which the declared test was never shown failing: x");
        let w = StateWriter::open(&c.db).unwrap();
        w.conn()
            .execute(
                "UPDATE pending SET context_json = json_set(context_json, '$.helpers', json(?1))
                 WHERE id = ?2",
                rusqlite::params![json!([old]).to_string(), s],
            )
            .unwrap();
    }
    c.answer_with(&c.person, s, "yes");
    move_base(&mut c, &CHANGED);
    merge_base_in(&c, &[]);
    let (new, v) = c.gate_new_head();
    line(&v);
    assert_eq!(
        (&v["verdict"], &v["allow"], &v["pending_id"]),
        (&json!("passed"), &json!(true), &json!(s)),
        "{v}"
    );
    assert_eq!(c.stops().len(), 1, "{:?}", c.stops());
    let r = c.request(&new);
    assert_eq!(r["status"], json!("accepted"), "{r}");
}

#[test]
fn a_yes_to_an_edited_test_holds_when_the_base_changes_a_helper() {
    let name = "a_yes_to_an_edited_test_holds_when_the_base_changes_a_helper";
    if in_mode("acceptance", name) {
        yes_holds("nsyes", false);
        yes_holds("nsyesold", true);
    }
}
