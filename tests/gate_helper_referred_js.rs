//! Issue 1260: for a pull request whose declared tests are JavaScript (`tests/*.test.js`, run by
//! `node --test`), the merge gate and the belt read the declared test's references as Issue 1137
//! does for Rust: the files under `tests/` it imports or requires (transitively) and the data
//! files it names by a literal path. Another `*.test.js` the base changed, which no declared test
//! imports, gives no stop; a helper the declared test imports, requires or reads still stops, and
//! only it is named; a reference that cannot be read keeps the stop for every changed helper.
//!
//! - Through the door (`gate`, the belt's `tests` stop, `merge request`) in a range under
//!   `acceptance`: the cases of makiba-screen#81 and #84, and a helper imported, required
//!   transitively, read as data, or behind a reference that cannot be read.
//! - Directly through `gate::referred_helpers`: the strict accepted form (re-exports, built-in
//!   bare specifiers, a folder's `index.mjs`) and each form that keeps every helper.
//!
//! The fixture is that of `tests/gate_helper_referred.rs`, copied (that file keeps its own): a
//! local origin publishing `refs/pull/<n>/head`, the project's clone, a stand-in `gh`, the door
//! with the person's and the secretary's keys, task `t1` in a range so that the gate's answer is
//! also a belt stop. The mode is read from makibad's environment, so each door case runs in a
//! child process of this test binary.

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
    /// The secretary's `merge request` of PR 7 at `head`.
    fn request(&self, head: &str) -> Value {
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

// ---- Issue 1260 -----------------------------------------------------------------------------------

/// The declared test of every door case.
const DECLARED: &str = "tests/scroll-boxes.test.js";
const CARDS: &str = "tests/cards.test.js";
const TOTAL: &str = "tests/total-words.test.js";
const HELPERS: &str = "tests/helpers.js";
const SUPPORT: &str = "tests/lib/support.js";
const DEEP: &str = "tests/lib/deep.cjs";
const CASES_JSON: &str = "tests/cases.json";
/// Every helper of the door fixture a base may change.
const ALL: [&str; 5] = [CARDS, TOTAL, HELPERS, DEEP, CASES_JSON];

const CARDS_V1: &str = "import { test } from \"node:test\";\nimport assert from \"node:assert/strict\";\n\ntest(\"cards\", () => {\n  assert.equal(1, 1);\n});\n";
const CARDS_V2: &str = "import { test } from \"node:test\";\nimport assert from \"node:assert/strict\";\n\ntest(\"cards\", () => {\n  assert.equal(2, 2);\n});\n";
const TOTAL_V2: &str = "import { test } from \"node:test\";\nimport assert from \"node:assert/strict\";\n\ntest(\"total words\", () => {\n  assert.equal(3, 3);\n});\n";
const HELPERS_V1: &str = "export function one() {\n  return 1;\n}\n";
const HELPERS_V2: &str = "export function one() {\n  return 2 - 1;\n}\n";
const SUPPORT_V1: &str = "const { two } = require(\"./deep.cjs\");\n\nmodule.exports = { two };\n";
const DEEP_V1: &str = "module.exports = { two: () => 2 };\n";
const DEEP_V2: &str = "module.exports = { two: () => 1 + 1 };\n";
const CASES_V1: &str = "[{\"case\": 1}]\n";
const CASES_V2: &str = "[{\"case\": 1}, {\"case\": 2}]\n";

/// A declared test as makiba-screen writes them: it imports only `node:*` and a source file
/// outside `tests/`.
const IMPORTS_NOTHING: &str = "// The boxes are checked from their text.\nimport { test } from \"node:test\";\nimport assert from \"node:assert/strict\";\nimport { readFileSync } from \"node:fs\";\nimport {\n  boxes,\n  BOX_HEIGHT,\n} from \"../src/boxes.js\";\n\nconst here = new URL(\".\", import.meta.url);\n\ntest(\"boxes\", () => {\n  assert.equal(boxes(), 1);\n  assert.ok(readFileSync(new URL(\"../src/boxes.js\", here), \"utf8\").length > 0);\n});\n";
/// A declared test that imports `tests/helpers.js`.
const USES_HELPERS: &str = "import { test } from \"node:test\";\nimport assert from \"node:assert/strict\";\nimport { one } from \"./helpers.js\";\n\ntest(\"one\", () => {\n  assert.equal(one(), 1);\n});\n";
/// A declared test that requires `tests/lib/support.js` (no extension), which requires
/// `tests/lib/deep.cjs`.
const REQUIRES_SUPPORT: &str = "const { test } = require(\"node:test\");\nconst assert = require(\"node:assert/strict\");\nconst { two } = require(\"./lib/support\");\n\ntest(\"two\", () => {\n  assert.equal(two(), 2);\n});\n";
/// A declared test that reads `tests/cases.json` by a literal path.
const READS_CASES: &str = "import { test } from \"node:test\";\nimport assert from \"node:assert/strict\";\nimport { readFileSync } from \"node:fs\";\n\ntest(\"cases\", () => {\n  const t = readFileSync(new URL(\"./cases.json\", import.meta.url), \"utf8\");\n  assert.ok(t.includes(\"case\"));\n});\n";
/// A declared test whose reference cannot be read: a specifier built at run time.
const DYNAMIC: &str = "const { test } = require(\"node:test\");\nconst m = require(process.env.H);\n\ntest(\"m\", () => {\n  m.run();\n});\n";

impl Case {
    /// A base holding the bug, a workflow, a source file and the JavaScript helpers.
    fn js_helpers(name: &str) -> Case {
        Case::with_base(
            name,
            &[
                ("calc.py", Some(BUGGY)),
                (".github/workflows/ci.yml", Some("on: push\n")),
                (
                    "src/boxes.js",
                    Some(
                        "export const BOX_HEIGHT = 3;\nexport function boxes() {\n  return 1;\n}\n",
                    ),
                ),
                (CARDS, Some(CARDS_V1)),
                (HELPERS, Some(HELPERS_V1)),
                (SUPPORT, Some(SUPPORT_V1)),
                (DEEP, Some(DEEP_V1)),
                (CASES_JSON, Some(CASES_V1)),
            ],
        )
    }
}

/// Pull request 7 of task `t1` in a range under `acceptance`: a test commit declaring
/// `tests/scroll-boxes.test.js` (holding `declared`), the fix, then main changes `changed` and is
/// merged into the head cleanly; CI passed, the head reviewed clean, and the gate asked at it.
fn after_base_change(
    name: &str,
    declared: &str,
    changed: &[(&str, Option<&str>)],
) -> (Case, String, Value) {
    let mut c = Case::js_helpers(name);
    c.commit(
        &format!("test: failing test\n\nAcceptance-Test: {DECLARED}"),
        &[(DECLARED, Some(declared))],
    );
    c.commit("fix", &[("calc.py", Some(FIXED))]);
    move_base(&mut c, changed);
    merge_base_in(&c, &[]);
    let head = c.ci_all(7);
    c.tie(7, &head, "code");
    c.clean_review(&head);
    c.in_range("acceptance");
    let v = c.gate_at(7, &head);
    (c, head, v)
}

/// The gate allowed with no warning, its row names no base helper, the belt wrote no stop, and
/// `merge request` landed with no pending merge entry.
fn assert_no_stop(c: &Case, v: &Value, head: &str) {
    assert_eq!(v["allow"], json!(true), "{v}");
    assert_ne!(v["warn"], json!(true), "{v}");
    let e = c.gate_events().pop().unwrap();
    // An empty list is left out of the row.
    assert!(
        e["base_helpers"].as_array().is_none_or(|a| a.is_empty()),
        "{e}"
    );
    assert!(c.stops().is_empty(), "{:?} {v}", c.stops());
    let r = c.request(head);
    assert_eq!(r["status"], json!("accepted"), "{r}");
    assert_eq!(c.events("merge_attempted").len(), 1, "{r}");
    assert_eq!(c.merge_entries(), 0, "{r}");
}

/// The gate warned and its row names exactly `named` as base helpers, the belt wrote one
/// `tests` stop whose lines name them, neither the gate's answer nor the stop names any other
/// helper of the fixture, and `merge request` waits for the person's key.
fn assert_stops(c: &Case, v: &Value, head: &str, named: &[&str]) {
    for p in ALL {
        if !named.contains(&p) {
            assert!(!v.to_string().contains(p), "{p} in the gate's answer {v}");
        }
    }
    assert_eq!(
        (&v["allow"], &v["warn"]),
        (&json!(true), &json!(true)),
        "{v}"
    );
    let e = c.gate_events().pop().unwrap();
    assert_eq!(e["base_helpers"], json!(named), "{e}");
    let stops = c.stops();
    assert_eq!(stops.len(), 1, "{stops:?} {v}");
    assert_eq!(stops[0].0, "tests", "{stops:?}");
    let ctx = c.context(stops[0].2);
    let lines = ctx["helpers"].to_string();
    for p in named {
        assert!(lines.contains(p), "{p} not in {ctx}");
    }
    for p in ALL {
        if !named.contains(&p) {
            assert!(!ctx.to_string().contains(p), "{p} in the stop {ctx}");
        }
    }
    let r = c.request(head);
    assert_eq!(r["status"], json!("pending"), "{r}");
    assert!(c.events("merge_attempted").is_empty(), "{r}");
}

/// makiba-screen#81 and #84: another `*.test.js` the base added or changed, which the declared
/// test does not import, gives no stop.
#[test]
fn a_js_test_importing_nothing_under_tests_is_not_stopped_by_another_test_file() {
    let name = "a_js_test_importing_nothing_under_tests_is_not_stopped_by_another_test_file";
    if !in_mode("acceptance", name) {
        return;
    }
    let (c, head, v) = after_base_change(
        "jsalone",
        IMPORTS_NOTHING,
        &[(TOTAL, Some(TOTAL_V2)), (CARDS, Some(CARDS_V2))],
    );
    assert_no_stop(&c, &v, &head);
}

#[test]
fn a_js_test_importing_helpers_stops_for_it() {
    let name = "a_js_test_importing_helpers_stops_for_it";
    if !in_mode("acceptance", name) {
        return;
    }
    let (c, head, v) = after_base_change(
        "jshelpers",
        USES_HELPERS,
        &[(HELPERS, Some(HELPERS_V2)), (CARDS, Some(CARDS_V2))],
    );
    assert_stops(&c, &v, &head, &[HELPERS]);
}

#[test]
fn a_js_test_requiring_a_helper_transitively_stops_for_it() {
    let name = "a_js_test_requiring_a_helper_transitively_stops_for_it";
    if !in_mode("acceptance", name) {
        return;
    }
    let (c, head, v) = after_base_change(
        "jsdeep",
        REQUIRES_SUPPORT,
        &[(DEEP, Some(DEEP_V2)), (CARDS, Some(CARDS_V2))],
    );
    assert_stops(&c, &v, &head, &[DEEP]);
}

#[test]
fn a_js_test_reading_a_data_file_stops_for_it() {
    let name = "a_js_test_reading_a_data_file_stops_for_it";
    if !in_mode("acceptance", name) {
        return;
    }
    let (c, head, v) = after_base_change(
        "jscases",
        READS_CASES,
        &[(CASES_JSON, Some(CASES_V2)), (CARDS, Some(CARDS_V2))],
    );
    assert_stops(&c, &v, &head, &[CASES_JSON]);
}

#[test]
fn an_unreadable_js_reference_keeps_the_stop() {
    let name = "an_unreadable_js_reference_keeps_the_stop";
    if !in_mode("acceptance", name) {
        return;
    }
    let (c, head, v) = after_base_change(
        "jsdynamic",
        DYNAMIC,
        &[(CARDS, Some(CARDS_V2)), (HELPERS, Some(HELPERS_V2))],
    );
    assert_stops(&c, &v, &head, &[CARDS, HELPERS]);
}

// ---- Issue 1260: `referred_helpers` read directly --------------------------------------------------

/// The paths of `based` that `gate::referred_helpers` keeps for the declared tests `manifest`, in
/// a new repository holding `files` in one commit (the base and the head).
fn kept(files: &[(&str, &str)], manifest: &[&str], based: &[&str]) -> Vec<String> {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git_in(dir, &["init", "-q", "-b", "main"]);
    for (path, text) in files {
        let dest = dir.join(path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, text).unwrap();
    }
    git_in(dir, &["add", "--all"]);
    git_in(dir, &["commit", "-q", "-m", "files"]);
    let sha = git_in(dir, &["rev-parse", "HEAD"]);
    let manifest: Vec<String> = manifest.iter().map(|m| m.to_string()).collect();
    let mut based: Vec<gate::Change> = based
        .iter()
        .map(|p| gate::Change {
            path: p.to_string(),
            ids: vec!["none".into(), "none".into()],
        })
        .collect();
    gate::referred_helpers(dir, &sha, &sha, &manifest, &mut based);
    based.into_iter().map(|c| c.path).collect()
}

const D: &str = "tests/declared.test.js";
const OTHER: &str = "tests/other.test.js";
const OTHER_TEXT: &str = "import { test } from \"node:test\";\n\ntest(\"other\", () => {});\n";

/// The paths of `[OTHER, helper]` kept for declared test `D` holding `declared`, beside `files`.
fn kept_for(declared: &str, files: &[(&str, &str)], helper: &str) -> Vec<String> {
    let mut all = vec![(D, declared), (OTHER, OTHER_TEXT)];
    all.extend_from_slice(files);
    kept(&all, &[D], &[OTHER, helper])
}

#[test]
fn a_re_export_reaches_the_helper_it_names() {
    let got = kept_for(
        "import { h, x } from \"./index.js\";\n",
        &[
            (
                "tests/index.js",
                "export * from \"./h.js\";\nexport { x } from \"./x.js\";\nexport const y = 1;\n",
            ),
            ("tests/h.js", "export const h = 1;\n"),
            ("tests/x.js", "export const x = 2;\n"),
        ],
        "tests/h.js",
    );
    assert_eq!(got, vec!["tests/h.js".to_string()]);
}

#[test]
fn built_in_bare_specifiers_are_read() {
    let got = kept_for(
        "import fs from \"fs\";\nimport assert from \"assert/strict\";\nimport { test } from \"node:test\";\nimport { one } from \"./helpers.js\";\n",
        &[("tests/helpers.js", "export const one = 1;\n")],
        "tests/helpers.js",
    );
    assert_eq!(got, vec!["tests/helpers.js".to_string()]);
}

#[test]
fn a_folder_import_reaches_its_index_mjs() {
    let declared = "import * as l from \"./lib\";\n";
    let got = kept(
        &[
            ("tests/a.test.mjs", declared),
            (OTHER, OTHER_TEXT),
            ("tests/lib/index.mjs", "export const l = 1;\n"),
        ],
        &["tests/a.test.mjs"],
        &[OTHER, "tests/lib/index.mjs"],
    );
    assert_eq!(got, vec!["tests/lib/index.mjs".to_string()]);
}

/// Each form the strict reading does not accept keeps every helper.
#[test]
fn a_form_that_cannot_be_read_keeps_every_helper() {
    let h = ("tests/helpers.js", "export const one = 1;\n");
    let both = vec![OTHER.to_string(), "tests/helpers.js".to_string()];
    let cases: Vec<(&str, Vec<(&str, &str)>)> = vec![
        // The word `import` in prose.
        (
            "// what we import: nothing here\nimport { test } from \"node:test\";\n",
            vec![h],
        ),
        // A package's own `imports` map.
        ("import x from \"#helpers\";\n", vec![h]),
        // A require made at run time.
        (
            "import { createRequire } from \"node:module\";\nconst r = createRequire(import.meta.url);\n",
            vec![h],
        ),
        // A relative import whose file is in neither tree.
        ("import { a } from \"./missing.js\";\n", vec![h]),
        // A comment inside a re-export.
        (
            "import { one } from \"./index.js\";\n",
            vec![
                h,
                (
                    "tests/index.js",
                    "export * from /* c */ \"./helpers.js\";\n",
                ),
            ],
        ),
        // An escaped specifier.
        ("import { one } from \"./h\\u0065lpers.js\";\n", vec![h]),
        // A folder with its own package.json.
        (
            "const l = require(\"./lib\");\n",
            vec![
                h,
                ("tests/lib/index.js", "module.exports = 1;\n"),
                ("tests/lib/package.json", "{\"main\": \"entry.js\"}\n"),
                ("tests/lib/entry.js", "module.exports = 2;\n"),
            ],
        ),
        // A bare specifier that is not a built-in.
        ("import x from \"lodash\";\n", vec![h]),
        // A required file with no extension.
        (
            "const s = require(\"./support\");\n",
            vec![h, ("tests/support", "module.exports = 1;\n")],
        ),
        // A folder listed.
        (
            "import { readdirSync } from \"node:fs\";\nconst names = readdirSync(\"tests\");\n",
            vec![h],
        ),
    ];
    for (declared, files) in cases {
        let got = kept_for(declared, &files, "tests/helpers.js");
        assert_eq!(got, both, "{declared}");
    }
}

#[test]
fn a_manifest_of_js_and_rust_keeps_every_helper() {
    let got = kept(
        &[
            (D, "import { test } from \"node:test\";\n"),
            ("tests/other.rs", "#[test]\nfn t() {}\n"),
            (OTHER, OTHER_TEXT),
            ("tests/helpers.js", "export const one = 1;\n"),
        ],
        &[D, "tests/other.rs"],
        &[OTHER, "tests/helpers.js"],
    );
    assert_eq!(got, vec![OTHER.to_string(), "tests/helpers.js".to_string()]);
}
