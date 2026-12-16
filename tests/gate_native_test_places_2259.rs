//! Issue 2259: the merge gate counts as a test, besides a file under a folder `tests`, a test kept
//! where its own language keeps it, anywhere in the tree: a file under a folder `__tests__`, or
//! one named `*_test.go`, `<stem>.test.<ext>` or `<stem>.spec.<ext>` (`ext` one of js, jsx, ts,
//! tsx, mjs, cjs, mts, cts), `test_*.py` or `*_test.py`.
//!
//! - `gate::edited_tests` names such a file a pull request changes or deletes, and not one it only
//!   adds, nor a plain file whose name merely looks close.
//! - `gate::test_only` holds for a change of only such files and docs.
//! - Under `merge_approval_mode` `acceptance`, the door's gate answers `tests_edited` for a pull
//!   request that changes or deletes an existing one, and lets one that only adds one (and a doc)
//!   land as test-only.
//!
//! The git part builds scratch repositories and calls the gate's readers directly. The door part
//! is the gate's world of `tests/gate_without_test.rs` (helpers copied): the door on real git
//! repositories, `gh` a stand-in script, each case in a child process of this test binary with
//! the mode set.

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

/// One file of each kind Issue 2259 adds, as the base holds them.
const NATIVE: &[&str] = &[
    "pkg/calc_test.go",
    "src/calc.test.ts",
    "src/calc.spec.js",
    "src/calc.test.jsx",
    "src/calc.spec.tsx",
    "src/calc.test.mjs",
    "src/calc.spec.cjs",
    "src/calc.test.mts",
    "src/calc.spec.cts",
    "src/__tests__/calc.js",
    "__tests__/top.js",
    "py/test_calc.py",
    "py/calc_test.py",
];

/// Plain files whose names come close to a test's and are none.
const PLAIN: &[&str] = &[
    "src/calc.ts",
    "pkg/calc.go",
    "src/calc.test.rb",
    "src/calc.test.d.ts",
    "src/calctest.js",
    "py/test.py",
    "py/calc_test.txt",
    "src/__tests__.js",
];

// ---- the git part -------------------------------------------------------------------------------

fn git_at(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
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
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Write (`Some`) or delete (`None`) each file under `dir` and commit; the commit's id.
fn commit_at(dir: &Path, msg: &str, files: &[(&str, Option<&str>)]) -> String {
    for (path, content) in files {
        let dest = dir.join(path);
        match content {
            None => std::fs::remove_file(&dest).unwrap(),
            Some(text) => {
                std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
                std::fs::write(&dest, text).unwrap();
            }
        }
    }
    git_at(dir, &["add", "--all"]);
    git_at(dir, &["commit", "-q", "--allow-empty", "-m", msg]);
    git_at(dir, &["rev-parse", "HEAD"])
}

/// A scratch repository whose `main` holds every file of `NATIVE` and `PLAIN`, and a doc; the
/// folder and the base's id. Each case then branches from `main`.
fn scratch() -> (tempfile::TempDir, String) {
    let tmp = tempfile::tempdir().unwrap();
    git_at(tmp.path(), &["init", "-q", "-b", "main"]);
    let files: Vec<(&str, Option<&str>)> = NATIVE
        .iter()
        .chain(PLAIN)
        .map(|p| (*p, Some("first\n")))
        .chain([("README.md", Some("readme\n"))])
        .collect();
    let base = commit_at(tmp.path(), "base", &files);
    (tmp, base)
}

/// A branch `name` from `base` with one commit of `files`; its head.
fn branch(dir: &Path, base: &str, name: &str, files: &[(&str, Option<&str>)]) -> String {
    git_at(dir, &["checkout", "-q", "-b", name, base]);
    commit_at(dir, name, files)
}

fn sorted(paths: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
    v.sort();
    v
}

/// 1. A pull request that changes every file of `NATIVE` and `PLAIN`: `edited_tests` names exactly
///    the files of `NATIVE`.
#[test]
fn a_changed_native_test_is_an_edited_test() {
    let (tmp, base) = scratch();
    let files: Vec<(&str, Option<&str>)> = NATIVE
        .iter()
        .chain(PLAIN)
        .map(|p| (*p, Some("changed\n")))
        .collect();
    let head = branch(tmp.path(), &base, "change", &files);
    let edited = gate::edited_tests(tmp.path(), &base, &head, None, &[]).unwrap();
    assert_eq!(edited, sorted(NATIVE));
}

/// 2. A pull request that deletes `pkg/calc_test.go`, `src/calc.test.ts` and
///    `src/__tests__/calc.js`: `edited_tests` names those three.
#[test]
fn a_deleted_native_test_is_an_edited_test() {
    let (tmp, base) = scratch();
    let gone = [
        "pkg/calc_test.go",
        "src/calc.test.ts",
        "src/__tests__/calc.js",
    ];
    let files: Vec<(&str, Option<&str>)> = gone.iter().map(|p| (*p, None)).collect();
    let head = branch(tmp.path(), &base, "delete", &files);
    let edited = gate::edited_tests(tmp.path(), &base, &head, None, &[]).unwrap();
    assert_eq!(edited, sorted(&gone));
}

/// 3. A pull request that only adds native tests: `edited_tests` names none.
#[test]
fn an_added_native_test_is_no_edited_test() {
    let (tmp, base) = scratch();
    let head = branch(
        tmp.path(),
        &base,
        "add",
        &[
            ("pkg/new_test.go", Some("new\n")),
            ("src/new.test.ts", Some("new\n")),
            ("src/__tests__/new.js", Some("new\n")),
            ("py/test_new.py", Some("new\n")),
        ],
    );
    let edited = gate::edited_tests(tmp.path(), &base, &head, None, &[]).unwrap();
    assert!(edited.is_empty(), "{edited:?}");
}

/// 4. A change of only native tests and a doc is test-only; with code, or with test
///    infrastructure under `__tests__`, it is not.
#[test]
fn a_change_of_only_native_tests_is_test_only() {
    let (tmp, base) = scratch();
    let tests: &[(&str, Option<&str>)] = &[
        ("pkg/new_test.go", Some("new\n")),
        ("src/new.test.ts", Some("new\n")),
        ("src/new.spec.jsx", Some("new\n")),
        ("src/__tests__/new.js", Some("new\n")),
        ("py/test_new.py", Some("new\n")),
        ("py/new_test.py", Some("new\n")),
        ("docs/x.md", Some("doc\n")),
    ];
    let only = branch(tmp.path(), &base, "only", tests);
    assert!(
        gate::test_only(tmp.path(), &base, &only),
        "native tests and a doc"
    );
    let edit = branch(
        tmp.path(),
        &base,
        "edit",
        &[("pkg/calc_test.go", Some("changed\n"))],
    );
    assert!(
        gate::test_only(tmp.path(), &base, &edit),
        "an edited native test"
    );

    let mut with_code = tests.to_vec();
    with_code.push(("pkg/calc.go", Some("changed\n")));
    let code = branch(tmp.path(), &base, "code", &with_code);
    assert!(!gate::test_only(tmp.path(), &base, &code), "with code");
    let mut with_infra = tests.to_vec();
    with_infra.push(("src/__tests__/package.json", Some("{}\n")));
    let infra = branch(tmp.path(), &base, "infra", &with_infra);
    assert!(
        !gate::test_only(tmp.path(), &base, &infra),
        "with test setup"
    );
}

// ---- the gate's world (from tests/gate_without_test.rs) -----------------------------------------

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
    /// A case whose base holds code, a pyproject, a workflow, a test under `tests/` and three
    /// native tests outside it.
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
                (
                    "pkg/calc_test.go",
                    Some("package calc\n\nfunc TestAdd(t *testing.T) {}\n"),
                ),
                ("src/calc.test.ts", Some("test('add', () => {});\n")),
                ("src/__tests__/calc.js", Some("test('add', () => {});\n")),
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

    /// A passed diff review of `head` with no finding, recorded as the door records it.
    fn review(&self, head: &str) {
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex",
                            "round": 1, "allowed": 3, "head": head,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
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

    /// PR 7 at HEAD with passed CI, tied to `t1`, with a passed review of the head; the answer.
    fn judged(&self) -> Value {
        let head = self.ci_head(7);
        self.tie(7, &head);
        self.review(&head);
        self.gate_at(7, &head)
    }
}

/// The gate answered `tests_edited` and does not let the pull request land.
fn assert_tests_edited(v: &Value, path: &str) {
    assert_eq!(
        (&v["verdict"], &v["allow"]),
        (&json!("tests_edited"), &json!(false)),
        "{v}"
    );
    assert!(v["reason"].as_str().unwrap().contains(path), "{v}");
}

// ---- the door part ------------------------------------------------------------------------------

/// 5. A change of an existing `pkg/calc_test.go` needs the person: `tests_edited`.
#[test]
fn a_changed_go_test_needs_the_person() {
    if !in_mode("acceptance", "a_changed_go_test_needs_the_person") {
        return;
    }
    let c = Case::new("ngo");
    c.commit(
        "change a test",
        &[(
            "pkg/calc_test.go",
            Some("package calc\n\nfunc TestAdd(t *testing.T) { t.Skip() }\n"),
        )],
    );
    assert_tests_edited(&c.judged(), "pkg/calc_test.go");
}

/// 6. A change of an existing `src/calc.test.ts` needs the person: `tests_edited`.
#[test]
fn a_changed_ts_test_needs_the_person() {
    if !in_mode("acceptance", "a_changed_ts_test_needs_the_person") {
        return;
    }
    let c = Case::new("nts");
    c.commit(
        "change a test",
        &[("src/calc.test.ts", Some("test.skip('add', () => {});\n"))],
    );
    assert_tests_edited(&c.judged(), "src/calc.test.ts");
}

/// 7. A deletion of an existing `src/__tests__/calc.js` needs the person: `tests_edited`.
#[test]
fn a_deleted_tests_folder_test_needs_the_person() {
    if !in_mode("acceptance", "a_deleted_tests_folder_test_needs_the_person") {
        return;
    }
    let c = Case::new("njs");
    c.commit("delete a test", &[("src/__tests__/calc.js", None)]);
    assert_tests_edited(&c.judged(), "src/__tests__/calc.js");
}

/// 8. A pull request that only adds a native test and a doc lands as test-only.
#[test]
fn an_added_native_test_lands_as_test_only() {
    if !in_mode("acceptance", "an_added_native_test_lands_as_test_only") {
        return;
    }
    let c = Case::new("nadd");
    c.commit(
        "add a test",
        &[
            (
                "pkg/new_test.go",
                Some("package calc\n\nfunc TestNew(t *testing.T) {}\n"),
            ),
            ("docs/new.md", Some("x\n")),
        ],
    );
    let v = c.judged();
    assert_eq!(
        (&v["verdict"], &v["allow"]),
        (&json!("no_manifest"), &json!(true)),
        "{v}"
    );
    let e = c.gate_events().pop().unwrap();
    assert_eq!(e["without_test"], json!("test_only"), "{e}");
}
