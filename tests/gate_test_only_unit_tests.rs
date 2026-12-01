//! Issue 1167: under `merge_approval_mode` `acceptance`, a pull request with no test commit whose
//! changes to a Rust source file outside `tests/` lie only inside its `#[cfg(test)]` / `#[test]`
//! items is test-only (Issue 1103), read with a Rust parser at the merge base and at head. A file
//! changed both inside and outside its test items, code on the line of a test module's closing
//! brace, a file the parser cannot read, a mode change, and an existing test changed in a way the
//! edited-test reading does not see are refused as `no_manifest`. An edit of an existing test item
//! the edited-test reading sees still stops for the person as `tests_edited`.
//!
//! The gate's world is that of `tests/gate_without_test.rs` (helpers copied, the base given a
//! Rust source file): the door on real git repositories, `gh` a stand-in script, each case in a
//! child process of this test binary with the mode set.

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
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;

const BUGGY: &str = "def add(a, b):\n    return a - b\n";

/// The base's Rust source: a production function and an existing test module.
const LIB: &str = "pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds() {
        assert_eq!(add(1, 2), 3);
    }
}
";

/// The base's second Rust source: a test whose attribute the edited-test reading does not read.
const SPACED: &str = "pub fn one() -> i32 {
    1
}

#[test ]
fn one_is_one() {
    assert_eq!(one(), 1);
}
";

/// `LIB` with a new test inside the existing module and a new test module at the end.
const LIB_MORE_TESTS: &str = "pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds() {
        assert_eq!(add(1, 2), 3);
    }

    #[test]
    fn adds_negatives() {
        assert_eq!(add(-1, -2), -3);
    }
}

#[cfg(test)]
mod more {
    #[test]
    fn adds_zero() {
        assert_eq!(super::add(0, 0), 0);
    }
}
";

// ---- the gate's world (from tests/gate_review_state.rs) -----------------------------------------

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
        // SAFETY: set once, in the child, before the gate's door reads the environment.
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
    person: String,
    base: String,
}

impl Case {
    /// A case whose base holds code, a pyproject, a workflow, a test and two Rust source files.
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
        c.base = c.commit(
            "base",
            &[
                ("calc.py", Some(BUGGY)),
                ("pyproject.toml", Some("[project]\nname = 'x'\n")),
                (".github/workflows/ci.yml", Some("on: push\n")),
                (
                    "tests/test_other.py",
                    Some("def test_other():\n    assert True\n"),
                ),
                ("src/lib.rs", Some(LIB)),
                ("src/spaced.rs", Some(SPACED)),
            ],
        );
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

    /// Publish HEAD as PR `pr`'s head and let the stand-in answer `gh pr view` for it.
    fn publish(&self, pr: i64) -> String {
        let head = self.head();
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), &head]);
        let view = json!({"number": pr, "url": format!("file://{}/pull/{pr}", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
        head
    }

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

    /// Publish HEAD as PR `pr`, CI passed at it (the job `test` succeeded), on base C.
    fn ci_head(&self, pr: i64) -> String {
        let head = self.publish(pr);
        self.answer(
            &head,
            "check-runs",
            &[
                json!({"app": ACTIONS, "name": "test", "conclusion": "success",
                     "completed_at": T1, "suite": 1}),
            ],
        );
        self.answer(
            &head,
            "runs",
            &[json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]})],
        );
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
                rusqlite::params![run],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![self.repo, pr, head, run],
            )
            .unwrap();
    }

    /// A diff review the worker of `t1` ran, recorded as the door records it: `answer` is the
    /// review's result.
    fn record_review(&self, answer: &Value) {
        let w = StateWriter::open(&self.db).unwrap();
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

    /// A passed diff review of `head` with `blockers`, `claimed` saying whether its reader was
    /// asked to check a refactor-only claim (the field a real round records: case 5 shows it).
    fn review(&self, head: &str, blockers: i64, claimed: bool) {
        let mut answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex",
                                "round": 1, "allowed": 3, "head": head,
                                "findings": {"blocker": blockers, "major": 0, "minor": 0}});
        if claimed {
            answer["refactor_claimed"] = json!(true);
        }
        self.record_review(&answer);
    }

    /// PR 7 at HEAD with passed CI, tied to `t1`, with a passed review of the head; the answer.
    fn judged(&self, blockers: i64, claimed: bool) -> Value {
        let head = self.ci_head(7);
        self.tie(7, &head);
        self.review(&head, blockers, claimed);
        self.gate_at(7, &head)
    }
}

fn reason(v: &Value) -> &str {
    v["reason"].as_str().unwrap()
}

fn assert_allowed(c: &Case, v: &Value, kind: &str) {
    assert_eq!(
        (&v["verdict"], &v["allow"]),
        (&json!("no_manifest"), &json!(true)),
        "{v}"
    );
    assert!(reason(v).contains("Issue 1103"), "{v}");
    let e = c.gate_events().pop().unwrap();
    assert_eq!(e["without_test"], json!(kind), "{e}");
    assert_eq!(e["result"], json!("no_manifest"), "{e}");
}

fn assert_refused(c: &Case, v: &Value, verdict: &str) {
    assert_eq!(
        (&v["verdict"], &v["allow"]),
        (&json!(verdict), &json!(false)),
        "{v}"
    );
    let e = c.gate_events().pop().unwrap();
    assert!(e["without_test"].is_null(), "{e}");
}

// ---- Issue 1167 ---------------------------------------------------------------------------------

/// `LIB` with `from` replaced by `to`, which must be found once.
fn lib_with(from: &str, to: &str) -> String {
    assert_eq!(LIB.matches(from).count(), 1, "{from}");
    LIB.replacen(from, to, 1)
}

/// 1. A src file changed only inside test items (a new test in the existing module, a new test
///    module) is test-only and lands without a test commit.
#[test]
fn a_src_change_only_inside_test_items_is_test_only() {
    if !in_mode(
        "acceptance",
        "a_src_change_only_inside_test_items_is_test_only",
    ) {
        return;
    }
    let c = Case::new("utonly");
    c.commit("add unit tests", &[("src/lib.rs", Some(LIB_MORE_TESTS))]);
    let v = c.judged(0, false);
    assert_allowed(&c, &v, "test_only");
    assert!(reason(&v).contains("test-only"), "{v}");
}

/// 2. A src file changed inside a test module and outside it is no test-only change.
#[test]
fn a_src_change_inside_and_outside_test_items_is_refused() {
    if !in_mode(
        "acceptance",
        "a_src_change_inside_and_outside_test_items_is_refused",
    ) {
        return;
    }
    let c = Case::new("utboth");
    let text = LIB_MORE_TESTS.replacen("    a + b\n", "    a.wrapping_add(b)\n", 1);
    assert_ne!(text, LIB_MORE_TESTS);
    c.commit("add a test and change code", &[("src/lib.rs", Some(&text))]);
    let v = c.judged(0, false);
    assert_refused(&c, &v, "no_manifest");
}

/// 3. An edit of an existing `#[cfg(test)]` test item, not approved, stops for the person.
#[test]
fn an_edited_existing_unit_test_stops_for_the_person() {
    if !in_mode(
        "acceptance",
        "an_edited_existing_unit_test_stops_for_the_person",
    ) {
        return;
    }
    let c = Case::new("utedit");
    let text = lib_with("assert_eq!(add(1, 2), 3);", "assert_eq!(add(2, 2), 4);");
    c.commit("change a unit test", &[("src/lib.rs", Some(&text))]);
    let v = c.judged(0, false);
    assert_eq!(
        (&v["verdict"], &v["allow"]),
        (&json!("tests_edited"), &json!(false)),
        "{v}"
    );
    assert!(reason(&v).contains("src/lib.rs"), "{v}");
    let e = c.gate_events().pop().unwrap();
    assert_eq!(e["without_test"], json!("test_only"), "{e}");
}

/// 4a. Code on the line of a test module's closing brace is outside the test item: refused.
#[test]
fn code_after_a_test_modules_brace_is_refused() {
    if !in_mode("acceptance", "code_after_a_test_modules_brace_is_refused") {
        return;
    }
    let c = Case::new("utbrace");
    let text = lib_with(
        "        assert_eq!(add(1, 2), 3);\n    }\n}\n",
        "        assert_eq!(add(1, 2), 3);\n    }\n} pub fn more() {}\n",
    );
    c.commit("add a function", &[("src/lib.rs", Some(&text))]);
    let v = c.judged(0, false);
    assert_refused(&c, &v, "no_manifest");
}

/// 4b. A src file the parser cannot read is not test-only (fail closed).
#[test]
fn an_unreadable_src_file_is_refused() {
    if !in_mode("acceptance", "an_unreadable_src_file_is_refused") {
        return;
    }
    let c = Case::new("utparse");
    let text = lib_with(
        "    use super::*;\n",
        "    use super::*;\n    fn broken( {}\n",
    );
    c.commit("break a test module", &[("src/lib.rs", Some(&text))]);
    let v = c.judged(0, false);
    assert_refused(&c, &v, "no_manifest");
}

/// 5a. A line only added inside an existing test removes no line, so the edited-test reading does
///     not see it: not test-only, the person is needed.
#[test]
fn a_line_added_inside_an_existing_test_is_refused() {
    if !in_mode(
        "acceptance",
        "a_line_added_inside_an_existing_test_is_refused",
    ) {
        return;
    }
    let c = Case::new("utreturn");
    let text = lib_with("    fn adds() {\n", "    fn adds() {\n        return;\n");
    c.commit("skip a unit test", &[("src/lib.rs", Some(&text))]);
    let v = c.judged(0, false);
    assert_refused(&c, &v, "no_manifest");
}

/// 5b. An edit of an existing test spelled `#[test ]`, which the edited-test reading does not
///     read as a test: not test-only, the person is needed.
#[test]
fn an_edit_of_a_test_the_edit_reading_misses_is_refused() {
    if !in_mode(
        "acceptance",
        "an_edit_of_a_test_the_edit_reading_misses_is_refused",
    ) {
        return;
    }
    let c = Case::new("utspaced");
    let text = SPACED.replacen("    assert_eq!(one(), 1);\n", "    assert!(true);\n", 1);
    assert_ne!(text, SPACED);
    c.commit("weaken a test", &[("src/spaced.rs", Some(&text))]);
    let v = c.judged(0, false);
    assert_refused(&c, &v, "no_manifest");
}

/// 6. A mode change of a src file beside a change only inside its test items: refused.
#[test]
fn a_mode_change_beside_unit_tests_is_refused() {
    if !in_mode("acceptance", "a_mode_change_beside_unit_tests_is_refused") {
        return;
    }
    let c = Case::new("utmode");
    c.commit("add unit tests", &[("src/lib.rs", Some(LIB_MORE_TESTS))]);
    c.git(&["update-index", "--chmod=+x", "src/lib.rs"]);
    c.git(&["commit", "-q", "-m", "make it executable"]);
    let v = c.judged(0, false);
    assert_refused(&c, &v, "no_manifest");
}
