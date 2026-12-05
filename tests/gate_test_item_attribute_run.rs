//! Issue 972: a test item of a Rust source file takes in the whole run of outer attributes above
//! its `#[test]` or `#[cfg(test)]`, including an attribute split over several lines (a
//! `#[should_panic(` whose `expected = ...` sits on a line of its own). A rewrite of a line inside
//! such an attribute is an edited test (`tests_edited`); an attribute of a production item next
//! to a test item is still not.
//!
//! Each case builds a scratch repository: the base `main` holds `src/lib.rs`, the branch `pr`
//! rewrites one line of it, and `gate::edited_tests` reads the branch against the base, as the
//! gate does for a pull request with no test commit.

use makiba::daemon::gate;
use std::path::Path;
use std::process::Command;

/// A `#[test]` under a `#[should_panic]` split over three lines, after another test.
const SHOULD_PANIC: &str = "pub fn f() -> i32 {
    1
}

#[test]
fn first() {
    assert_eq!(f(), 1);
}

#[should_panic(
    expected = \"boom\"
)]
#[test]
fn second() {
    panic!(\"boom\");
}
";

/// A `#[test]` under a split attribute, a comment and another attribute.
const MIXED_RUN: &str = "pub fn f() -> i32 {
    1
}

#[should_panic(
    expected = \"boom\",
)]
// The panic comes from the body.
#[ignore]
#[test]
fn t() {
    panic!(\"boom\");
}
";

/// A `#[cfg(test)]` module under a split attribute above it.
const MODULE: &str = "pub fn f() -> i32 {
    1
}

#[allow(
    dead_code,
)]
#[cfg(test)]
mod tests {
    fn helper() {}
}
";

/// Production items with split attributes, right after and right before a test item.
const PRODUCTION: &str = "#[allow(
    dead_code,
)]
pub fn before() -> i32 {
    1
}

#[test]
fn t() {
    assert_eq!(before(), 1);
}

#[allow(
    unused_variables,
)]
pub fn after() -> i32 {
    2
}
";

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

/// The files `gate::edited_tests` names when the pull request leaves `src/lib.rs` as `base` with
/// `from` (which must be there once) replaced by `to`.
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

fn lib() -> Vec<String> {
    vec!["src/lib.rs".to_string()]
}

#[test]
fn a_line_inside_a_split_attribute_above_test_is_an_edited_test() {
    assert_eq!(
        edited_in(
            SHOULD_PANIC,
            "    expected = \"boom\"\n",
            "    expected = \"bang\"\n"
        ),
        lib()
    );
    assert_eq!(
        edited_in(SHOULD_PANIC, "#[should_panic(\n", "#[should_panic (\n"),
        lib()
    );
}

#[test]
fn the_run_crosses_comments_and_other_attributes() {
    assert_eq!(
        edited_in(
            MIXED_RUN,
            "    expected = \"boom\",\n",
            "    expected = \"bang\",\n"
        ),
        lib()
    );
}

#[test]
fn a_split_attribute_above_cfg_test_belongs_to_the_module() {
    assert_eq!(
        edited_in(MODULE, "    dead_code,\n", "    unused,\n"),
        lib()
    );
}

#[test]
fn split_attributes_of_production_items_are_still_not_an_edited_test() {
    assert_eq!(
        edited_in(PRODUCTION, "    dead_code,\n", "    unused,\n"),
        Vec::<String>::new()
    );
    assert_eq!(
        edited_in(PRODUCTION, "    unused_variables,\n", "    unused,\n"),
        Vec::<String>::new()
    );
}
