//! Issue 1167 (form B): under `merge_approval_mode` `acceptance`, a pull request with no test
//! commit whose only change to a Rust source file outside `tests/` appends new
//! `#[cfg(test)] mod NAME { ... }` items at the file's end, every earlier byte kept, is test-only
//! (Issue 1103). Anything else in such a file is refused as `no_manifest` (not test-only): a new
//! test inside an existing test module, a byte changed before the end, a NAME that is an identifier
//! of the file (also one used only inside a macro call, also raw), an `impl`, an item macro, a
//! nested `mod x;`, an attribute outside the plain test set, a macro outside the std list or one
//! hiding an item in its tokens, a renamed import of a listed macro, a mode change, an unparsable
//! file, a module without `#[cfg(test)]`.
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

/// The base's Rust source: a production function, a macro whose only call names
/// `helper_in_macro` (an identifier syn's visitor does not read), and an existing test module.
const LIB: &str = "pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

macro_rules! m {
    ($i:ident) => {
        pub fn $i() -> i32 {
            1
        }
    };
}

m!(helper_in_macro);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds() {
        assert_eq!(add(1, 2), 3);
    }
}
";

/// A new test module appended at the end of `LIB`.
const MORE: &str = "
#[cfg(test)]
mod more {
    use super::add;

    fn two() -> i32 {
        2
    }

    #[test]
    fn adds_two() {
        assert_eq!(add(two(), 0), 2);
    }

    #[test]
    #[should_panic]
    fn fails() {
        panic!(\"boom\");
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
    /// A case whose base holds code, a pyproject, a workflow, a test, `src/lib.rs` (`LIB`)
    /// and a file a nested `mod payload;` would load.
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
                // What a nested `mod payload;` in an appended module `more` would load.
                (
                    "src/more/payload.rs",
                    Some("impl Default for crate::Unrelated {}\n"),
                ),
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

/// A case `name` whose change turns `src/lib.rs` into `text`, judged with CI passed and a passed
/// review.
fn judge_lib(name: &str, text: &str) -> (Case, Value) {
    let c = Case::new(name);
    c.commit("change src/lib.rs", &[("src/lib.rs", Some(text))]);
    let v = c.judged(0, false);
    (c, v)
}

/// `LIB` with a module appended: `#[cfg(test)]` and `mod <head> { <body> }`.
fn appended(head: &str, body: &str) -> String {
    format!("{LIB}\n#[cfg(test)]\nmod {head} {{\n{body}\n}}\n")
}

/// 1. A new `#[cfg(test)]` module appended at the end of a src file, nothing else changed, is
///    test-only and lands without a test commit.
#[test]
fn an_appended_test_module_is_test_only() {
    if !in_mode("acceptance", "an_appended_test_module_is_test_only") {
        return;
    }
    let (c, v) = judge_lib("apmore", &format!("{LIB}{MORE}"));
    assert_allowed(&c, &v, "test_only");
    assert!(reason(&v).contains("test-only"), "{v}");
}

/// 2. A new test added inside the existing test module is not an append: refused.
#[test]
fn a_new_test_inside_an_existing_module_is_refused() {
    if !in_mode(
        "acceptance",
        "a_new_test_inside_an_existing_module_is_refused",
    ) {
        return;
    }
    let text = lib_with(
        "    #[test]\n    fn adds() {\n",
        "    #[test]\n    fn adds_zero() {\n        assert_eq!(add(0, 0), 0);\n    }\n\n    #[test]\n    fn adds() {\n",
    );
    let (c, v) = judge_lib("apinside", &text);
    assert_refused(&c, &v, "no_manifest");
}

/// 3. An appended module beside one byte changed before the end: refused.
#[test]
fn a_byte_changed_before_the_end_is_refused() {
    if !in_mode("acceptance", "a_byte_changed_before_the_end_is_refused") {
        return;
    }
    let text = format!("{}{MORE}", lib_with("    a + b\n", "    b + a\n"));
    let (c, v) = judge_lib("apbyte", &text);
    assert_refused(&c, &v, "no_manifest");
    // A comment added before the end changes no item, but it is a byte changed: refused too.
    let text = format!(
        "{}{MORE}",
        lib_with("#[cfg(test)]\nmod tests", "// x\n#[cfg(test)]\nmod tests")
    );
    let (c, v) = judge_lib("apcomment", &text);
    assert_refused(&c, &v, "no_manifest");
}

/// 4. A module NAME that is an identifier of the file: a function's name, a name used only
///    inside a macro call, a raw spelling of a function's name, a name a std macro could resolve
///    through: each refused.
#[test]
fn a_module_name_used_in_the_file_is_refused() {
    if !in_mode("acceptance", "a_module_name_used_in_the_file_is_refused") {
        return;
    }
    for (i, name) in ["add", "helper_in_macro", "r#add", "m", "std"]
        .iter()
        .enumerate()
    {
        let body = "    #[test]\n    fn t() {\n        assert_eq!(super::add(1, 1), 2);\n    }";
        let (c, v) = judge_lib(&format!("apname{i}"), &appended(name, body));
        assert_refused(&c, &v, "no_manifest");
    }
}

/// 5. What an appended module may not hold: an `impl` (also hidden in a macro's tokens), an item
///    macro, a nested file module, an attribute outside the plain test set (a derive included,
///    since an import can make any derive look like a std one), a macro outside the std list, and
///    an import renamed to a listed macro's name.
#[test]
fn an_appended_module_holding_more_than_plain_tests_is_refused() {
    if !in_mode(
        "acceptance",
        "an_appended_module_holding_more_than_plain_tests_is_refused",
    ) {
        return;
    }
    for (i, body) in [
        "    struct S;\n    impl S {\n        fn f(&self) {}\n    }",
        "    #[test]\n    fn t() {\n        struct S;\n        impl Clone for S {\n            fn clone(&self) -> S {\n                S\n            }\n        }\n    }",
        "    #[test]\n    fn t() {\n        assert!({\n            struct S;\n            impl Default for S {\n                fn default() -> S {\n                    S\n                }\n            }\n            true\n        });\n    }",
        "    macro_rules! n {\n        () => {};\n    }",
        "    mod payload;",
        "    #[derive(Debug)]\n    struct S;",
        "    #[inline]\n    fn f() {}",
        "    #[test]\n    fn t() {\n        m!(other_name);\n    }",
        "    use super::add as assert_eq;",
        "    extern crate core as c2;",
    ]
    .iter()
    .enumerate()
    {
        let (c, v) = judge_lib(&format!("apbody{i}"), &appended("more", body));
        assert_refused(&c, &v, "no_manifest");
    }
}

/// 6. A mode change of the src file beside an appended module: refused.
#[test]
fn a_mode_change_beside_an_appended_module_is_refused() {
    if !in_mode(
        "acceptance",
        "a_mode_change_beside_an_appended_module_is_refused",
    ) {
        return;
    }
    let c = Case::new("apmode");
    c.commit(
        "add a test module",
        &[("src/lib.rs", Some(&format!("{LIB}{MORE}")))],
    );
    c.git(&["update-index", "--chmod=+x", "src/lib.rs"]);
    c.git(&["commit", "-q", "-m", "make it executable"]);
    let v = c.judged(0, false);
    assert_refused(&c, &v, "no_manifest");
}

/// 7. An appended text the parser cannot read: refused (fail closed).
#[test]
fn an_unparsable_append_is_refused() {
    if !in_mode("acceptance", "an_unparsable_append_is_refused") {
        return;
    }
    let (c, v) = judge_lib("apparse", &appended("more", "    fn broken( {}"));
    assert_refused(&c, &v, "no_manifest");
}

/// 8. An appended module without `#[cfg(test)]`, and an appended item that is not a module:
///    refused.
#[test]
fn an_append_that_is_not_a_test_module_is_refused() {
    if !in_mode(
        "acceptance",
        "an_append_that_is_not_a_test_module_is_refused",
    ) {
        return;
    }
    let (c, v) = judge_lib(
        "apnocfg",
        &format!("{LIB}\nmod more {{\n    #[test]\n    fn t() {{}}\n}}\n"),
    );
    assert_refused(&c, &v, "no_manifest");
    let (c, v) = judge_lib("apfn", &format!("{LIB}\n#[cfg(test)]\nfn more() {{}}\n"));
    assert_refused(&c, &v, "no_manifest");
}
