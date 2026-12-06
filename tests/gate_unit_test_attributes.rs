//! Issue 965: in a Rust source file under `src/`, the gate's reading of test items (Issue 928)
//! opens an item on other test attributes too: an attribute whose path ends in `test`
//! (`#[tokio::test]`, `#[rstest]`), a `#[cfg(..)]` whose predicate holds `test` (`all(test, ..)`,
//! `any(test, ..)`, also written over several lines) and a `#[cfg_attr(..)]` whose condition holds
//! it. A `test` under `not(..)`, inside a string (`feature = "test"`) or as part of a longer
//! identifier (`test_utils`) does not open one. When the file cannot be lexed, the gate counts
//! every line from the first such attribute on, a multi-line one included, and not the blank line
//! above it.
//!
//! Each case builds a scratch repository as `tests/gate_unit_test_items.rs` does: the base `main`
//! holds `src/lib.rs`, the branch `pr` rewrites one string of it, and `gate::edited_tests` reads
//! the branch against the base, as the gate does for a pull request with no test commit. A
//! non-empty answer is what the door refuses as `tests_edited` under `acceptance`.

use makiba::daemon::gate;
use std::path::Path;
use std::process::Command;

/// A source file whose test items are all under the attributes Issue 965 names, each after a
/// production function, then production functions under `cfg` predicates that are not tests.
const LIB: &str = r##"pub fn one() -> i32 {
    1
}

#[tokio::test]
async fn tokio_one() {
    assert_eq!(one(), 1);
}

pub fn after_tokio() -> i32 {
    20
}

#[tokio::test(flavor = "multi_thread")]
async fn tokio_flavor() {
    assert_eq!(one() + 1, 2);
}

#[rstest]
fn r_one() {
    assert_eq!(one() * 3, 3);
}

#[cfg_attr(test, test)]
fn attr_one() {
    assert_eq!(one() * 4, 4);
}

#[cfg(all(test, feature = "x"))]
mod all_tests {
    fn five() -> i32 {
        50
    }
}

#[cfg(any(
    test,
    feature = "x"
))]
mod any_tests {
    fn six() -> i32 {
        60
    }
}

#[cfg(not(test))]
pub fn not_test() -> i32 {
    70
}

#[cfg(feature = "test")]
pub fn feature_test() -> i32 {
    80
}

#[cfg(test_utils)]
pub fn utils() -> i32 {
    90
}
"##;

/// A file the lexing cannot close (an unclosed block comment) whose first test attribute is
/// `#[tokio::test]`.
const BROKEN_TOKIO: &str = "pub fn a() -> i32 {\n    1\n}\n\n#[tokio::test]\nasync fn t() {}\n\n/* open\n\npub fn b() -> i32 {\n    2\n}\n";

/// As `BROKEN_TOKIO`, with a `#[cfg(any(..))]` over four lines as its first test attribute.
const BROKEN_ANY: &str = "pub fn a() -> i32 {\n    1\n}\n\n#[cfg(any(\n    test,\n    feature = \"x\"\n))]\nmod t {}\n\n/* open\n\npub fn b() -> i32 {\n    2\n}\n";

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

/// The files `gate::edited_tests` names when the pull request leaves `src/lib.rs`, held as `base`
/// by the base, with `from` (which must be there once) replaced by `to`.
fn edited_in(base: &str, from: &str, to: &str) -> Vec<String> {
    assert_eq!(
        base.matches(from).count(),
        1,
        "{from:?} is not once in the file"
    );
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git(dir, &["init", "-q"]);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/lib.rs"), base).unwrap();
    git(dir, &["add", "src/lib.rs"]);
    git(dir, &["commit", "-q", "-m", "base"]);
    git(dir, &["checkout", "-q", "-b", "pr"]);
    std::fs::write(dir.join("src/lib.rs"), base.replacen(from, to, 1)).unwrap();
    git(dir, &["commit", "-q", "-am", "change"]);
    let head = git(dir, &["rev-parse", "pr"]);
    let base = git(dir, &["rev-parse", "main"]);
    gate::edited_tests(dir, &base, &head, None, &[]).unwrap()
}

fn edited_with(from: &str, to: &str) -> Vec<String> {
    edited_in(LIB, from, to)
}

fn lib() -> Vec<String> {
    vec!["src/lib.rs".to_string()]
}

fn none() -> Vec<String> {
    Vec::new()
}

#[test]
fn a_line_of_a_tokio_test_is_an_edited_test() {
    assert_eq!(
        edited_with("    assert_eq!(one(), 1);\n", "    assert!(one() > 0);\n"),
        lib()
    );
}

#[test]
fn a_line_of_a_tokio_test_with_arguments_is_an_edited_test() {
    assert_eq!(
        edited_with(
            "    assert_eq!(one() + 1, 2);\n",
            "    assert!(one() > 0);\n"
        ),
        lib()
    );
}

#[test]
fn a_line_of_an_rstest_is_an_edited_test() {
    assert_eq!(
        edited_with(
            "    assert_eq!(one() * 3, 3);\n",
            "    assert!(one() > 0);\n"
        ),
        lib()
    );
}

#[test]
fn a_line_under_cfg_attr_test_is_an_edited_test() {
    assert_eq!(
        edited_with(
            "    assert_eq!(one() * 4, 4);\n",
            "    assert!(one() > 0);\n"
        ),
        lib()
    );
}

#[test]
fn a_line_of_a_cfg_all_test_module_is_an_edited_test() {
    assert_eq!(edited_with("        50\n", "        5\n"), lib());
}

#[test]
fn a_line_of_a_module_under_a_multi_line_cfg_any_test_is_an_edited_test() {
    assert_eq!(edited_with("        60\n", "        6\n"), lib());
}

#[test]
fn a_production_line_after_a_tokio_test_is_not_an_edited_test() {
    assert_eq!(edited_with("    20\n", "    2\n"), none());
}

#[test]
fn a_line_under_cfg_not_test_is_not_an_edited_test() {
    assert_eq!(edited_with("    70\n", "    7\n"), none());
}

#[test]
fn a_line_under_a_feature_named_test_is_not_an_edited_test() {
    assert_eq!(edited_with("    80\n", "    8\n"), none());
}

#[test]
fn a_line_under_a_longer_identifier_is_not_an_edited_test() {
    assert_eq!(edited_with("    90\n", "    9\n"), none());
}

#[test]
fn a_file_the_lexing_cannot_close_counts_from_its_first_tokio_test_on() {
    assert_eq!(edited_in(BROKEN_TOKIO, "    2\n", "    3\n"), lib());
    assert_eq!(edited_in(BROKEN_TOKIO, "    1\n", "    0\n"), none());
}

#[test]
fn a_file_the_lexing_cannot_close_counts_from_its_first_multi_line_cfg_on() {
    assert_eq!(edited_in(BROKEN_ANY, "    2\n", "    3\n"), lib());
    assert_eq!(edited_in(BROKEN_ANY, "    1\n", "    0\n"), none());
    // The blank line above the attribute is not part of it.
    assert_eq!(
        edited_in(BROKEN_ANY, "}\n\n#[cfg(any(", "}\n#[cfg(any("),
        none()
    );
}
