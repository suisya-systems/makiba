//! Issue 2260: a unit test item (as the gate's `test_items` reads it) that the merge base holds is
//! no edit of an existing test when head holds the same item, unchanged, in any `.rs` file: a
//! test-only helper or a test module moved with the code when a file is split. Indentation may
//! differ only outside literals. An item whose text changed, or that is gone, is still an edit,
//! and so is a file with any other removed test line.
//!
//! Each case builds a scratch repository: the base `main` holds the files of `base`, the branch
//! `pr` writes or removes the files of `head`, and `gate::edited_tests` reads the branch against
//! the base, as the gate does for a pull request with no test commit. A non-empty answer is what
//! the door refuses as `tests_edited` under `acceptance` (`tests/gate_unit_test_edits.rs` holds
//! that mapping).

use makiba::daemon::gate;
use std::path::Path;
use std::process::Command;

const PRODUCTION: &str = "pub fn one() -> i32 {\n    1\n}\n";

/// A test-only helper function.
const HELPER: &str = "#[cfg(test)]\nfn helper() -> i32 {\n    one() + 1\n}\n";

/// A unit test outside any module.
const TEST_FN: &str =
    "#[test]\nfn one_is_one() {\n    assert_eq!(one(), 1);\n    assert_eq!(helper(), 2);\n}\n";

/// A test module.
const MOD_TESTS: &str = "#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn helper_is_two() {\n        assert_eq!(helper(), 2);\n    }\n}\n";

/// `src/a.rs` at the base: production code, the helper, the unit test and the test module, each
/// after a blank line.
fn a_rs() -> String {
    [PRODUCTION, HELPER, TEST_FN, MOD_TESTS].join("\n")
}

/// `a_rs` without `part` (which must be there once).
fn a_without(part: &str) -> String {
    let a = a_rs();
    assert_eq!(a.matches(part).count(), 1, "{part:?} is not once in a.rs");
    a.replacen(&format!("\n{part}"), "", 1)
}

fn git(dir: &Path, args: &[&str]) -> String {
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
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// The files `gate::edited_tests` names when the base holds `base` and the pull request writes
/// each file of `head` with its text, or removes it (`None`).
fn edited(base: &[(&str, &str)], head: &[(&str, Option<&str>)]) -> Vec<String> {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git(dir, &["init", "-q"]);
    let write = |path: &str, text: &str| {
        let p = dir.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    };
    for (path, text) in base {
        write(path, text);
    }
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "base"]);
    git(dir, &["checkout", "-q", "-b", "pr"]);
    for (path, text) in head {
        match text {
            Some(t) => write(path, t),
            None => std::fs::remove_file(dir.join(path)).unwrap(),
        }
    }
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "change"]);
    let head = git(dir, &["rev-parse", "pr"]);
    let base = git(dir, &["rev-parse", "main"]);
    gate::edited_tests(dir, &base, &head, None, &[]).unwrap()
}

fn a() -> Vec<String> {
    vec!["src/a.rs".to_string()]
}

fn none() -> Vec<String> {
    Vec::new()
}

#[test]
fn a_cfg_test_helper_moved_unchanged_to_another_file_is_no_edited_test() {
    let b = format!("use super::one;\n\n{HELPER}");
    assert_eq!(
        edited(
            &[("src/a.rs", &a_rs())],
            &[
                ("src/a.rs", Some(&a_without(HELPER))),
                ("src/a/b.rs", Some(&b))
            ],
        ),
        none()
    );
}

#[test]
fn a_cfg_test_helper_moved_with_one_character_changed_is_an_edited_test() {
    let b = format!(
        "use super::one;\n\n{}",
        HELPER.replace("one() + 1", "one() + 2")
    );
    assert_eq!(
        edited(
            &[("src/a.rs", &a_rs())],
            &[
                ("src/a.rs", Some(&a_without(HELPER))),
                ("src/a/b.rs", Some(&b))
            ],
        ),
        a()
    );
}

#[test]
fn a_deleted_test_item_is_an_edited_test() {
    assert_eq!(
        edited(
            &[("src/a.rs", &a_rs())],
            &[("src/a.rs", Some(&a_without(TEST_FN)))],
        ),
        a()
    );
}

#[test]
fn a_test_moved_with_one_assertion_changed_is_an_edited_test() {
    let b = format!(
        "use super::*;\n\n{}",
        TEST_FN.replace("assert_eq!(one(), 1);", "assert!(one() > 0);")
    );
    assert_eq!(
        edited(
            &[("src/a.rs", &a_rs())],
            &[
                ("src/a.rs", Some(&a_without(TEST_FN))),
                ("src/a/b.rs", Some(&b))
            ],
        ),
        a()
    );
}

#[test]
fn a_whole_test_module_moved_unchanged_is_no_edited_test() {
    let b = format!("use super::*;\n\n{MOD_TESTS}");
    assert_eq!(
        edited(
            &[("src/a.rs", &a_rs())],
            &[
                ("src/a.rs", Some(&a_without(MOD_TESTS))),
                ("src/a/b.rs", Some(&b))
            ],
        ),
        none()
    );
}

#[test]
fn a_deleted_copy_of_an_item_the_base_holds_twice_is_an_edited_test() {
    // The base holds the helper in two files; the pull request deletes one copy and touches the
    // file of the other. Head holds one copy where the base held two.
    let c = format!("{PRODUCTION}\n{HELPER}");
    let c_touched = format!("{c}\npub fn two() -> i32 {{\n    2\n}}\n");
    assert_eq!(
        edited(
            &[("src/a.rs", &a_rs()), ("src/c.rs", &c)],
            &[
                ("src/a.rs", Some(&a_without(HELPER))),
                ("src/c.rs", Some(&c_touched))
            ],
        ),
        a()
    );
}

/// An inline module `b` at the end of `a.rs`, holding `inner` indented one level.
fn with_inline_b(inner: &str) -> String {
    let indented: String = inner
        .lines()
        .map(|l| {
            if l.is_empty() {
                "\n".to_string()
            } else {
                format!("    {l}\n")
            }
        })
        .collect();
    format!("{}\npub mod b {{\n{indented}}}\n", a_rs())
}

#[test]
fn an_inline_module_moved_to_its_own_file_one_level_less_indented_is_no_edited_test() {
    let inner = "#[cfg(test)]\nfn helper2() -> i32 {\n    2\n}\n";
    assert_eq!(
        edited(
            &[("src/a.rs", &with_inline_b(inner))],
            &[
                ("src/a.rs", Some(&format!("{}\npub mod b;\n", a_rs()))),
                ("src/a/b.rs", Some(inner))
            ],
        ),
        none()
    );
}

#[test]
fn a_dedent_that_changes_a_string_literal_over_two_lines_is_an_edited_test() {
    // At the base the literal's second line holds eight spaces before `second`; after the move
    // one level less indented it holds four: the same lines, another string.
    let inner = "#[cfg(test)]\nfn text() -> &'static str {\n    \"first\n    second\"\n}\n";
    assert_eq!(
        edited(
            &[("src/a.rs", &with_inline_b(inner))],
            &[
                ("src/a.rs", Some(&format!("{}\npub mod b;\n", a_rs()))),
                ("src/a/b.rs", Some(inner))
            ],
        ),
        a()
    );
}

#[test]
fn a_test_module_moved_into_a_file_of_its_own_is_an_edited_test() {
    // `#[cfg(test)] mod tests;` and `tests.rs`: the module's attribute and braces leave the moved
    // text, so the item is not held unchanged (and the gate does not read such a file whole).
    let a_head = a_rs().replace(MOD_TESTS, "#[cfg(test)]\nmod tests;\n");
    let tests_rs =
        "use super::*;\n\n#[test]\nfn helper_is_two() {\n    assert_eq!(helper(), 2);\n}\n";
    assert_eq!(
        edited(
            &[("src/a.rs", &a_rs())],
            &[
                ("src/a.rs", Some(&a_head)),
                ("src/a/tests.rs", Some(tests_rs))
            ],
        ),
        a()
    );
}
