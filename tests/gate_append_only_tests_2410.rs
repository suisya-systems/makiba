//! Issue 2410: an existing Rust test file that a pull request only adds new, separately named
//! items to is no edited test (`gate::edited_tests`), so the `tests` stop does not fire and the
//! pull request lands under `acceptance` as if no existing test was edited. Anything else in an
//! existing test file still counts: a removed or changed line, an added line inside an existing
//! item (an attribute such as `#[ignore]`, a line of its body, a comment or a blank line there),
//! a changed inner attribute, a new `use`, `impl`, `trait` or macro item (also inside a new item),
//! a new item named like a name the file already used, a deleted file, a changed mode, and any
//! test file the gate does not read item by item (Python and the like). When it counts, the gate
//! says which lines (`gate::edited_test_lines`), and the hand-merge request and the `tests` stop
//! name them.
//!
//! The gate-level cases build their own repositories under a hostile git config (`color.ui
//! always`, `diff.interHunkContext 5`). The door-level helpers are those of
//! `tests/gate_test_commit_edits_existing.rs`, copied (that file keeps its own).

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

// ---- the existing Rust test file -----------------------------------------------------------------

/// The base's `tests/a.rs`, one line per entry (line 1 first).
const OLD_LINES: [&str; 24] = [
    "use std::collections::BTreeMap;",
    "",
    "fn helper(n: u32) -> u32 {",
    "    n + 1",
    "}",
    "",
    "#[test]",
    "fn first() {",
    "    // the first check",
    "    assert_eq!(helper(1), 2);",
    "}",
    "",
    "#[test]",
    "fn second() {",
    "    let m: BTreeMap<u32, u32> = BTreeMap::new();",
    "    assert!(m.is_empty());",
    "}",
    "",
    "mod tests {",
    "    #[test]",
    "    fn inner() {",
    "        assert_eq!(super::helper(2), 3);",
    "    }",
    "}",
];

const A: &str = "tests/a.rs";
const B: &str = "tests/b.rs";

fn old() -> String {
    OLD_LINES.iter().map(|l| format!("{l}\n")).collect()
}

/// The old file with `lines` put in after line `after` (0: before the first).
fn insert(after: usize, lines: &[&str]) -> String {
    let mut out: Vec<String> = OLD_LINES.iter().map(|l| l.to_string()).collect();
    for (i, l) in lines.iter().enumerate() {
        out.insert(after + i, l.to_string());
    }
    out.iter().map(|l| format!("{l}\n")).collect()
}

/// The old file with line `n` (1-based) replaced by `with` (`None`: removed).
fn replace(n: usize, with: Option<&str>) -> String {
    let mut out: Vec<String> = OLD_LINES.iter().map(|l| l.to_string()).collect();
    match with {
        Some(w) => out[n - 1] = w.to_string(),
        None => {
            out.remove(n - 1);
        }
    }
    out.iter().map(|l| format!("{l}\n")).collect()
}

fn appended(lines: &[&str]) -> String {
    insert(OLD_LINES.len(), lines)
}

const NEW_TEST: [&str; 5] = [
    "",
    "#[test]",
    "fn third() {",
    "    assert_eq!(helper(3), 4);",
    "}",
];

// ---- gate-level repositories ----------------------------------------------------------------------

/// A repository whose `main` holds `files`, with a branch `feature` checked out.
struct Repo {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
}

fn run_git(dir: &Path, args: &[&str]) -> String {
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

impl Repo {
    fn new(files: &[(&str, Option<&str>)]) -> Repo {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("r");
        std::fs::create_dir_all(&dir).unwrap();
        run_git(&dir, &["init", "-q", "-b", "main"]);
        // A hostile config: the gate must read its diff whatever the person's git says.
        run_git(&dir, &["config", "color.ui", "always"]);
        run_git(&dir, &["config", "color.diff", "always"]);
        run_git(&dir, &["config", "diff.interHunkContext", "5"]);
        let r = Repo { _tmp: tmp, dir };
        r.commit("base", files);
        run_git(&r.dir, &["checkout", "-q", "-b", "feature"]);
        r
    }

    fn commit(&self, msg: &str, files: &[(&str, Option<&str>)]) -> String {
        for (path, content) in files {
            let dest = self.dir.join(path);
            match content {
                None => std::fs::remove_file(&dest).unwrap(),
                Some(text) => {
                    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
                    std::fs::write(&dest, text).unwrap();
                }
            }
        }
        let _ = std::fs::remove_file(self.dir.join(".git/index"));
        run_git(&self.dir, &["add", "--all"]);
        run_git(&self.dir, &["commit", "-q", "--allow-empty", "-m", msg]);
        run_git(&self.dir, &["rev-parse", "HEAD"])
    }

    fn chmod_exec(&self, path: &str) -> String {
        run_git(&self.dir, &["update-index", "--chmod=+x", path]);
        run_git(&self.dir, &["commit", "-q", "-m", "mode"]);
        run_git(&self.dir, &["rev-parse", "HEAD"])
    }

    /// The edited tests at `head`, judged with no test commit.
    fn edited(&self, head: &str) -> Vec<String> {
        gate::edited_tests(&self.dir, "main", head, None, &[]).unwrap()
    }

    /// The words of each edited test at `head`, with no test commit.
    fn lines(&self, head: &str) -> Vec<(String, String)> {
        gate::edited_test_lines(&self.dir, "main", head, None, &[]).unwrap()
    }
}

/// A base with `tests/a.rs` (and `tests/b.rs`, the same) and a `tests/test_x.py`.
fn base() -> Repo {
    let o = old();
    Repo::new(&[
        (A, Some(&o)),
        (B, Some(&o)),
        (
            "tests/test_x.py",
            Some("def test_x():\n    assert 1 == 1\n"),
        ),
        ("src/lib.rs", Some(LIB_OLD)),
    ])
}

/// `tests/a.rs` at head is `new`, with no test commit: the gate's words for it, `None` when it is
/// no edited test. The two readers agree on whether it is one.
fn judged(new: &str) -> Option<String> {
    let r = base();
    let head = r.commit("change", &[(A, Some(new))]);
    one(&r, &head, A)
}

/// What the gate says of `path` at `head` (no test commit); both readers asked.
fn one(r: &Repo, head: &str, path: &str) -> Option<String> {
    let edited = r.edited(head);
    let lines = r.lines(head);
    let paths: Vec<&String> = lines.iter().map(|(p, _)| p).collect();
    assert_eq!(
        edited.iter().collect::<Vec<_>>(),
        paths,
        "edited_tests and edited_test_lines name the same files"
    );
    lines.into_iter().find(|(p, _)| p == path).map(|(_, w)| w)
}

#[track_caller]
fn assert_words(got: Option<String>, needles: &[&str]) {
    let w = got.unwrap_or_else(|| panic!("an edited test, with words containing {needles:?}"));
    for n in needles {
        assert!(w.contains(n), "{n:?} not in {w:?}");
    }
}

// ---- what is let through -----------------------------------------------------------------------

#[test]
fn a_new_test_appended_at_the_end_is_no_edited_test() {
    assert_eq!(judged(&appended(&NEW_TEST)), None);
}

#[test]
fn a_new_test_put_in_between_two_old_ones_is_no_edited_test() {
    let new = insert(
        12,
        &["#[test]", "fn between() {", "    assert!(true);", "}", ""],
    );
    assert_eq!(judged(&new), None);
}

#[test]
fn a_new_test_added_inside_an_old_inline_module_is_no_edited_test() {
    let new = insert(
        23,
        &[
            "",
            "    #[test]",
            "    fn inner_two() {",
            "        assert_eq!(super::helper(3), 4);",
            "    }",
        ],
    );
    assert_eq!(judged(&new), None);
}

#[test]
fn new_helpers_with_fresh_names_are_no_edited_test() {
    let new = appended(&[
        "",
        "const LIMIT: u32 = 4;",
        "",
        "struct Pair(u32, u32);",
        "",
        "#[test]",
        "fn pair() {",
        "    let p = Pair(1, LIMIT);",
        "    assert_eq!(p.0 + p.1, 5);",
        "}",
    ]);
    assert_eq!(judged(&new), None);
}

// ---- what still counts, with its words ---------------------------------------------------------

#[test]
fn a_removed_line_counts_and_is_named() {
    assert_words(judged(&replace(9, None)), &[A, "line 9 removed or changed"]);
}

#[test]
fn a_changed_line_counts_and_is_named() {
    assert_words(
        judged(&replace(10, Some("    assert_eq!(helper(1), helper(1));"))),
        &[A, "line 10 removed or changed"],
    );
}

#[test]
fn an_ignore_added_above_an_old_test_counts() {
    assert_words(
        judged(&insert(12, &["#[ignore]"])),
        &[A, "only lines added (line 13)", "second"],
    );
}

#[test]
fn a_line_added_inside_an_old_test_body_counts() {
    assert_words(
        judged(&insert(10, &["    return;"])),
        &[A, "only lines added (line 11)", "first"],
    );
}

#[test]
fn a_comment_or_a_blank_line_added_inside_an_old_test_body_counts() {
    assert_words(
        judged(&insert(8, &["    // a note"])),
        &[A, "only lines added (line 9)", "first"],
    );
    assert_words(
        judged(&insert(15, &[""])),
        &[A, "only lines added (line 16)", "second"],
    );
}

#[test]
fn an_inner_attribute_added_at_the_top_counts() {
    assert_words(
        judged(&insert(0, &["#![cfg(any())]"])),
        &[A, "only lines added (line 1)", "inner attributes"],
    );
}

#[test]
fn an_appended_use_impl_or_macro_counts() {
    for (lines, line) in [
        (vec!["", "use std::collections::BTreeSet;"], "lines 25-26"),
        (
            vec![
                "",
                "struct Fresh;",
                "impl Fresh {",
                "    fn go(&self) {}",
                "}",
            ],
            "lines 25-29",
        ),
        (
            vec!["", "macro_rules! check {", "    () => {};", "}"],
            "lines 25-28",
        ),
    ] {
        assert_words(
            judged(&appended(&lines)),
            &[A, &format!("only lines added ({line})"), "use, impl"],
        );
    }
}

#[test]
fn a_new_item_named_like_an_old_name_counts() {
    // The old `second` calls `is_empty`; an item of that name could stand in its place.
    assert_words(
        judged(&appended(&["", "fn is_empty() {}"])),
        &[A, "only lines added", "is_empty"],
    );
}

#[test]
fn an_impl_inside_a_new_module_or_a_new_function_body_counts() {
    assert_words(
        judged(&appended(&[
            "",
            "mod fresh {",
            "    struct Fresh;",
            "    impl Fresh {",
            "        fn go(&self) {}",
            "    }",
            "}",
        ])),
        &[A, "only lines added", "use, impl"],
    );
    assert_words(
        judged(&appended(&[
            "",
            "#[allow(dead_code)]",
            "fn never_called() {",
            "    struct Fresh;",
            "    impl Fresh {",
            "        fn go(&self) {}",
            "    }",
            "}",
        ])),
        &[A, "only lines added", "use, impl"],
    );
}

#[test]
fn a_deleted_file_counts() {
    let r = base();
    let head = r.commit("delete", &[(A, None)]);
    assert_words(one(&r, &head, A), &[A, "deleted or moved"]);
}

#[test]
fn a_changed_mode_counts() {
    let r = base();
    let head = r.chmod_exec(A);
    assert_words(one(&r, &head, A), &[A, "mode changed"]);
}

#[test]
fn a_file_whose_last_line_had_no_newline_counts_when_lines_follow() {
    let mut o = old();
    o.pop();
    let r = Repo::new(&[(A, Some(&o))]);
    let mut new = o.clone();
    new.push_str("\n\n#[test]\nfn third() {\n    assert_eq!(helper(3), 4);\n}\n");
    let head = r.commit("append", &[(A, Some(&new))]);
    assert_words(one(&r, &head, A), &[A, "line 24 removed or changed"]);
}

#[test]
fn a_python_test_that_only_gained_a_test_counts() {
    let r = base();
    let head = r.commit(
        "append",
        &[(
            "tests/test_x.py",
            Some("def test_x():\n    assert 1 == 1\n\n\ndef test_y():\n    assert 2 == 2\n"),
        )],
    );
    assert_words(
        one(&r, &head, "tests/test_x.py"),
        &[
            "tests/test_x.py",
            "only lines added (lines 3-6)",
            "does not read item by item",
        ],
    );
}

// ---- with a test commit ----------------------------------------------------------------------------

/// The base's `src/lib.rs`: production code and a test module.
const LIB_OLD: &str = "pub fn add(a: u32, b: u32) -> u32 {\n    a - b\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn adds_zero() {\n        assert_eq!(super::add(2, 0), 2);\n    }\n}\n";
/// `LIB_OLD` with a new test inside its test module (lines 11-15).
const LIB_APPENDED: &str = "pub fn add(a: u32, b: u32) -> u32 {\n    a - b\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn adds_zero() {\n        assert_eq!(super::add(2, 0), 2);\n    }\n\n    #[test]\n    fn adds_two() {\n        assert_eq!(super::add(2, 2), 4);\n    }\n}\n";

impl Repo {
    /// A test commit that changes `files` and declares `declared`, then a fix of nothing else;
    /// the test commit and the head.
    fn test_commit(&self, declared: &str, files: &[(&str, Option<&str>)]) -> (String, String) {
        let m = self.commit(
            &format!("test: failing test\n\nAcceptance-Test: {declared}"),
            files,
        );
        let head = self.commit("fix", &[("src/fix.rs", Some("pub fn f() {}\n"))]);
        (m, head)
    }

    fn lines_with(&self, head: &str, m: &str, declared: &[&str]) -> Vec<(String, String)> {
        let d: Vec<String> = declared.iter().map(|s| s.to_string()).collect();
        let edited = gate::edited_tests(&self.dir, "main", head, Some(m), &d).unwrap();
        let lines = gate::edited_test_lines(&self.dir, "main", head, Some(m), &d).unwrap();
        let paths: Vec<&String> = lines.iter().map(|(p, _)| p).collect();
        assert_eq!(edited.iter().collect::<Vec<_>>(), paths);
        lines
    }
}

#[test]
fn a_declared_existing_test_the_test_commit_only_appends_to_is_no_edited_test() {
    let r = base();
    let (m, head) = r.test_commit(A, &[(A, Some(&appended(&NEW_TEST)))]);
    assert_eq!(r.lines_with(&head, &m, &[A]), vec![]);
}

#[test]
fn a_declared_existing_test_the_test_commit_changes_is_named_with_its_line() {
    let r = base();
    let new = replace(10, Some("    assert_eq!(helper(1), 3);"));
    let (m, head) = r.test_commit(A, &[(A, Some(&new))]);
    let lines = r.lines_with(&head, &m, &[A]);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_words(Some(lines[0].1.clone()), &[A, "line 10 removed or changed"]);
}

#[test]
fn a_declared_source_file_whose_test_module_only_gains_a_test_is_no_edited_test() {
    let r = base();
    let (m, head) = r.test_commit("src/lib.rs", &[("src/lib.rs", Some(LIB_APPENDED))]);
    assert_eq!(r.lines_with(&head, &m, &["src/lib.rs"]), vec![]);
}

#[test]
fn a_declared_source_file_whose_production_line_changes_is_named_with_that_line() {
    let r = base();
    let changed = LIB_APPENDED.replace("    a - b\n", "    a - b + 0\n");
    let (m, head) = r.test_commit("src/lib.rs", &[("src/lib.rs", Some(&changed))]);
    let lines = r.lines_with(&head, &m, &["src/lib.rs"]);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_words(
        Some(lines[0].1.clone()),
        &["src/lib.rs", "line 2 removed or changed"],
    );
    assert!(!lines[0].1.contains("inside a test item"), "{lines:?}");
}

#[test]
fn an_undeclared_test_target_appended_to_after_the_test_commit_is_no_edited_test() {
    let r = base();
    let m = r.commit(
        "test: failing test\n\nAcceptance-Test: tests/new.rs",
        &[(
            "tests/new.rs",
            Some("#[test]\nfn fails() {\n    assert!(false);\n}\n"),
        )],
    );
    let head = r.commit("more tests", &[(B, Some(&appended(&NEW_TEST)))]);
    assert_eq!(r.lines_with(&head, &m, &["tests/new.rs"]), vec![]);
    let changed = r.commit(
        "and a change",
        &[(B, Some(&replace(10, Some("    assert_eq!(helper(1), 9);"))))],
    );
    let lines = r.lines_with(&changed, &m, &["tests/new.rs"]);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_words(Some(lines[0].1.clone()), &[B, "line 10 removed or changed"]);
}

// ---- through the door ------------------------------------------------------------------------------

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";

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
    /// A case whose base holds the bug, a pyproject, a workflow and the Rust test `tests/a.rs`.
    fn new(name: &str) -> Case {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        run_git(&origin, &["init", "-q", "-b", "main"]);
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
        let o = old();
        c.base = c.commit(
            "base",
            &[
                ("calc.py", Some(BUGGY)),
                ("pyproject.toml", Some("[project]\nname = 'x'\n")),
                (".github/workflows/ci.yml", Some("on: push\n")),
                (A, Some(&o)),
            ],
        );
        let clone = home.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        run_git(
            &home.join("repos"),
            &["clone", "-q", c.origin.to_str().unwrap(), name],
        );
        run_git(
            &clone,
            &[
                "remote",
                "set-url",
                "origin",
                &format!("https://github.com/o/{name}"),
            ],
        );
        run_git(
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
        run_git(&self.origin, args)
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
        let _ = std::fs::remove_file(self.origin.join(".git/index"));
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

    /// A clean diff review of `head` that the worker of `t1` ran, recorded as the door records it.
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

    /// The `tests` stops makibad wrote: (status, question), oldest first.
    fn tests_stops(&self) -> Vec<(String, String)> {
        let db = Connection::open(&self.db).unwrap();
        let mut st = db
            .prepare(
                "SELECT status, question FROM pending
                 WHERE json_extract(context_json, '$.by') = 'makibad'
                   AND json_extract(context_json, '$.stop_line') = 'tests' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The questions of the hand-merge requests, oldest first.
    fn hand_questions(&self) -> Vec<String> {
        let db = Connection::open(&self.db).unwrap();
        let mut st = db
            .prepare(
                "SELECT question FROM pending
                 WHERE json_extract(context_json, '$.hand') = 1 ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// Issue 2021: the PR watch's `queue_readiness` `ready` of `head` of PR `pr`.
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

    /// The test commit (changing `tests/a.rs` to `new` and declaring it) and the fix; PR 7 with
    /// passed CI, tied to `t1`, its head reviewed clean. The head.
    fn declares_a(&self, new: &str) -> String {
        self.commit(
            &format!("test: failing test\n\nAcceptance-Test: {A}"),
            &[(A, Some(new))],
        );
        self.commit("fix", &[("calc.py", Some(FIXED))]);
        let head = self.ci_all(7);
        self.tie(7, &head, "code");
        self.clean_review(&head);
        head
    }
}

#[test]
fn through_the_door_an_appending_test_commit_lands_under_acceptance() {
    if !in_mode(
        "acceptance",
        "through_the_door_an_appending_test_commit_lands_under_acceptance",
    ) {
        return;
    }
    let c = Case::new("aoland");
    let head = c.declares_a(&appended(&NEW_TEST));
    let v = c.request(&head);
    assert_eq!(v["status"], json!("accepted"), "{v}");
    let e = c.events("acceptance_gate").pop().unwrap();
    assert_eq!(e["edited_tests"], Value::Null, "no edited test: {e}");
    assert_eq!(c.events("merge_attempted").len(), 1);
    assert!(c.hand_questions().is_empty());
}

#[test]
fn through_the_door_a_changed_line_is_named_in_the_hand_merge_request() {
    if !in_mode(
        "acceptance",
        "through_the_door_a_changed_line_is_named_in_the_hand_merge_request",
    ) {
        return;
    }
    let c = Case::new("aohand");
    let mut new = replace(10, Some("    assert_eq!(helper(1), 3);"));
    new.push_str(&NEW_TEST.map(|l| format!("{l}\n")).concat());
    let head = c.declares_a(&new);
    let v = c.request(&head);
    assert_eq!(
        (&v["status"], &v["verdict"]),
        (&json!("refused"), &json!("tests_edited")),
        "{v}"
    );
    let e = c.events("acceptance_gate").pop().unwrap();
    assert_eq!(e["edited_tests"], json!([A]), "{e}");
    assert!(
        e["edited_lines"][A]
            .as_str()
            .is_some_and(|w| w.contains("line 10 removed or changed")),
        "{e}"
    );
    let q = c.hand_questions();
    assert_eq!(q.len(), 1, "{q:?}");
    assert!(
        q[0].contains(&format!("{A}: line 10 removed or changed")),
        "{q:?}"
    );
}

#[test]
fn in_a_range_a_changed_line_is_named_in_the_tests_stop() {
    if !in_mode(
        "acceptance",
        "in_a_range_a_changed_line_is_named_in_the_tests_stop",
    ) {
        return;
    }
    let c = Case::new("aorange");
    c.in_range("acceptance");
    let head = c.declares_a(&replace(10, Some("    assert_eq!(helper(1), 3);")));
    let v = c.request(&head);
    assert_eq!(v["verdict"], json!("tests_edited"), "{v}");
    let stops = c.tests_stops();
    assert_eq!(stops.len(), 1, "{stops:?}");
    assert_eq!(stops[0].0, "escalated");
    assert!(
        stops[0]
            .1
            .contains(&format!("{A} (line 10 removed or changed)")),
        "{stops:?}"
    );
}

#[test]
fn in_a_range_an_appending_test_commit_writes_no_tests_stop() {
    if !in_mode(
        "acceptance",
        "in_a_range_an_appending_test_commit_writes_no_tests_stop",
    ) {
        return;
    }
    let c = Case::new("aorangeok");
    c.in_range("acceptance");
    let head = c.declares_a(&appended(&NEW_TEST));
    let v = c.request(&head);
    assert_eq!(v["status"], json!("accepted"), "{v}");
    assert!(c.tests_stops().is_empty(), "{:?}", c.tests_stops());
}
