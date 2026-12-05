//! Issue 973: the merge gate reads the test items of a Rust source file with a parser, and falls
//! back to the lexing of Issue 928 where the file does not parse or a test attribute lies where
//! the parser reads no item (a macro's body, an expression). A test attribute is what the lexing
//! reads as one since Issue 965 (`#[test]`, `#[cfg(test)]`, `#[tokio::test]`,
//! `#[cfg(all(test, ..))]` and the like, not `#[cfg(not(test))]`), wherever it stands.
//!
//! The lexing sees an item only where its test attribute begins a line. A file rustfmt never
//! formatted (in a project that does not run it, or an item under `#[rustfmt::skip]`) may put
//! the attribute after another one on the same line: the lexing then misses the item, and an
//! edit of its lines passes the gate as production code.
//!
//! Each case builds a scratch repository, as `tests/gate_unit_test_items.rs` does: the base `main`
//! holds `src/lib.rs`, the branch `pr` rewrites one line of it, and `gate::edited_tests` reads the
//! branch against the base. A non-empty answer is what the door refuses as `tests_edited` under
//! `acceptance`.

use makiba::daemon::gate;
use std::path::Path;
use std::process::Command;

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

/// A test function whose `#[test]` follows another attribute on its line, and production code.
const SECOND_ON_ITS_LINE: &str = "pub fn one() -> i32 {
    1
}

#[allow(unused)] #[test]
fn one_is_one() {
    assert_eq!(one(), 1);
}

pub fn two() -> i32 {
    2
}
";

/// A test module under a spaced `#[cfg( test )]`, whose helper has no attribute of its own.
const SPACED_CFG: &str = "pub fn one() -> i32 {
    1
}

#[cfg( test )]
mod tests {
    fn expected() -> i32 {
        1
    }
}

pub fn two() -> i32 {
    2
}
";

/// Issue 965's attributes in a file that parses: a `#[tokio::test]` after another attribute on
/// its line, a module under `#[cfg(all(test, unix))]`, and production code under
/// `#[cfg(not(test))]`.
const WIDER_ATTRIBUTES: &str = "pub fn one() -> i32 {
    1
}

#[allow(unused)] #[tokio::test]
async fn one_is_one() {
    assert_eq!(one(), 1);
}

#[cfg(all(test, unix))]
mod unix_tests {
    fn expected() -> i32 {
        1
    }
}

#[cfg(not(test))]
pub fn two() -> i32 {
    2
}
";

/// A test inside a macro's body: the parser reads no item there, so the file is lexed.
const IN_A_MACRO: &str = "macro_rules! tests {
    () => {
        #[test]
        fn t() {
            assert!(true);
        }
    };
}

pub fn two() -> i32 {
    2
}
";

/// A test inside a macro's body whose attribute shares its line with a parsed test item: the line
/// alone does not tell that the attribute lies outside the item, its column does.
const IN_A_MACRO_AFTER_A_TEST: &str = "#[test] fn a() {} macro_rules! tests { () => { #[test]
fn t() {
    assert!(true);
}
}; }
";

/// A file that does not parse (an operand is missing) but lexes: it is lexed.
const NOT_PARSED: &str = "pub fn one() -> i32 {
    1 +
}

#[test]
fn t() {
    assert!(true);
}

pub fn two() -> i32 {
    2
}
";

#[test]
fn a_test_attribute_after_another_on_its_line_holds_an_edited_test() {
    assert_eq!(
        edited_in(
            SECOND_ON_ITS_LINE,
            "    assert_eq!(one(), 1);\n",
            "    assert!(one() > 0);\n"
        ),
        lib()
    );
}

#[test]
fn a_spaced_cfg_test_module_holds_an_edited_test() {
    assert_eq!(
        edited_in(SPACED_CFG, "        1\n    }\n}", "        0\n    }\n}"),
        lib()
    );
}

#[test]
fn production_lines_beside_the_parsed_items_are_not_an_edited_test() {
    for base in [SECOND_ON_ITS_LINE, SPACED_CFG] {
        assert_eq!(edited_in(base, "    2\n", "    3\n"), Vec::<String>::new());
        assert_eq!(
            edited_in(
                base,
                "pub fn one() -> i32 {\n    1\n",
                "pub fn one() -> i32 {\n    0\n"
            ),
            Vec::<String>::new()
        );
    }
}

#[test]
fn the_wider_test_attributes_hold_edited_tests_in_a_parsed_file() {
    assert_eq!(
        edited_in(
            WIDER_ATTRIBUTES,
            "    assert_eq!(one(), 1);\n",
            "    assert!(one() > 0);\n"
        ),
        lib()
    );
    assert_eq!(
        edited_in(
            WIDER_ATTRIBUTES,
            "        1\n    }\n}",
            "        0\n    }\n}"
        ),
        lib()
    );
}

#[test]
fn production_under_cfg_not_test_in_a_parsed_file_is_not_an_edited_test() {
    assert_eq!(
        edited_in(WIDER_ATTRIBUTES, "    2\n", "    3\n"),
        Vec::<String>::new()
    );
    assert_eq!(
        edited_in(
            WIDER_ATTRIBUTES,
            "pub fn one() -> i32 {\n    1\n",
            "pub fn one() -> i32 {\n    0\n"
        ),
        Vec::<String>::new()
    );
}

#[test]
fn a_test_in_a_macro_body_is_read_by_the_lexing() {
    assert_eq!(
        edited_in(IN_A_MACRO, "assert!(true);", "assert!(false);"),
        lib()
    );
    assert_eq!(
        edited_in(IN_A_MACRO, "    2\n", "    3\n"),
        Vec::<String>::new()
    );
}

#[test]
fn a_test_in_a_macro_body_on_the_line_of_a_parsed_test_is_read_by_the_lexing() {
    assert_eq!(
        edited_in(IN_A_MACRO_AFTER_A_TEST, "assert!(true);", "assert!(false);"),
        lib()
    );
}

#[test]
fn a_file_that_does_not_parse_is_read_by_the_lexing() {
    assert_eq!(
        edited_in(NOT_PARSED, "assert!(true);", "assert!(false);"),
        lib()
    );
    assert_eq!(
        edited_in(NOT_PARSED, "    2\n", "    3\n"),
        Vec::<String>::new()
    );
}
