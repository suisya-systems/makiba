//! Issue 928: in a Rust source file under `src/` that holds `#[cfg(test)]` items, the gate counts
//! the file as an edited existing test only when the pull request's own diff removes or rewrites a
//! line inside a test item: a `#[cfg(test)]` module or item, or an item under `#[test]`. A change
//! to production code alone does not, even when that code lies after the first `#[cfg(test)]` of
//! the file (as in `src/daemon/prwatch.rs`, whose first `#[cfg(test)]` is a helper function near
//! its top: PR 915 and PR 926 were stopped as `tests_edited` for production lines below it).
//!
//! Each case builds a scratch repository: the base `main` holds `src/lib.rs` as `LIB`, the branch
//! `pr` rewrites one line of it, and `gate::edited_tests` reads the branch against the base, as the
//! gate does for a pull request with no test commit. A non-empty answer is what the door refuses
//! as `tests_edited` under `acceptance` (`tests/gate_unit_test_edits.rs` holds that mapping).

use makiba::daemon::gate;
use std::path::Path;
use std::process::Command;

/// A source file shaped like `src/daemon/prwatch.rs`: unit tests outside any module (one under a
/// `#[should_panic]` above its `#[test]`), a `#[cfg(test)]` helper function with closing braces
/// in literals and comments before its last line, production code after it (with braces in a
/// string and in a character literal), a `#[cfg(test)]` module, and production code after the
/// module. The tests outside a module come before the first `#[cfg(test)]` line.
const LIB: &str = r##"pub fn one() -> i32 {
    1
}

#[test]
fn one_is_one() {
    assert_eq!(one(), 1);
}

#[should_panic]
#[test]
fn panics() {
    panic!("boom");
}

/// `one` for the tests.
#[cfg(test)]
fn helper() -> i32 {
    let _ = ('}', "}", r#"}"#, b'}', "\"}");
    /* } */
    // }
    one()
}

pub fn braces(x: &str) -> String {
    format!("{{{x}")
}

pub fn open() -> char {
    '{'
}

pub fn quoted() -> &'static str {
    r#"}"#
}

pub fn production() -> i32 {
    one() + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO: i32 = 2;

    fn expected() -> i32 {
        TWO
    }

    #[test]
    fn production_is_two() {
        assert_eq!(production(), 2);
        assert_eq!(production(), expected());
    }
}

pub fn after() -> i32 {
    3
}
"##;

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

/// The files `gate::edited_tests` names when the pull request leaves `src/lib.rs` as `LIB` with
/// `from` (which must be there once) replaced by `to`.
fn edited_with(from: &str, to: &str) -> Vec<String> {
    edited_in(LIB, from, to)
}

/// As `edited_with`, for a base that holds `src/lib.rs` as `base`.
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
fn production_lines_after_a_cfg_test_helper_are_not_an_edited_test() {
    assert_eq!(
        edited_with("    one() + 1\n", "    one() + one()\n"),
        Vec::<String>::new()
    );
}

#[test]
fn production_lines_after_the_test_module_are_not_an_edited_test() {
    assert_eq!(edited_with("    3\n", "    1 + 2\n"), Vec::<String>::new());
}

#[test]
fn braces_in_strings_and_characters_do_not_hide_production_code() {
    assert_eq!(edited_with("    '{'\n", "    '['\n"), Vec::<String>::new());
    assert_eq!(
        edited_with("    r#\"}\"#\n", "    \"]\"\n"),
        Vec::<String>::new()
    );
    assert_eq!(
        edited_with("    format!(\"{{{x}\")\n", "    format!(\"[{x}\")\n"),
        Vec::<String>::new()
    );
}

#[test]
fn a_line_inside_the_test_module_is_an_edited_test() {
    assert_eq!(
        edited_with(
            "        assert_eq!(production(), 2);\n",
            "        assert!(production() > 0);\n"
        ),
        lib()
    );
}

#[test]
fn a_line_of_a_plain_helper_inside_the_test_module_is_an_edited_test() {
    // No attribute of its own: the module's `#[cfg(test)]` holds it.
    assert_eq!(edited_with("        TWO\n", "        1\n"), lib());
}

#[test]
fn a_line_of_a_cfg_test_function_is_an_edited_test() {
    assert_eq!(
        edited_with("    one()\n}\n\npub fn braces", "    1\n}\n\npub fn braces"),
        lib()
    );
}

#[test]
fn a_line_of_a_test_function_outside_a_module_is_an_edited_test() {
    assert_eq!(
        edited_with("    assert_eq!(one(), 1);\n", "    assert!(one() > 0);\n"),
        lib()
    );
}

#[test]
fn an_attribute_removed_above_a_test_is_an_edited_test() {
    assert_eq!(
        edited_with("#[should_panic]\n#[test]\n", "#[test]\n"),
        lib()
    );
}

#[test]
fn a_file_the_lexing_cannot_close_counts_from_its_first_test_attribute_on() {
    // An unclosed block comment: the items cannot be told, so every line from the first
    // `#[cfg(test)]` on counts, as before Issue 928; a line before it does not.
    let broken = "pub fn a() -> i32 {\n    1\n}\n\n#[cfg(test)]\nfn t() {}\n\n/* open\n\npub fn b() -> i32 {\n    2\n}\n";
    assert_eq!(edited_in(broken, "    2\n", "    3\n"), lib());
    assert_eq!(
        edited_in(broken, "    1\n", "    0\n"),
        Vec::<String>::new()
    );
}

#[test]
fn a_test_module_switched_off_is_an_edited_test() {
    assert_eq!(
        edited_with("#[cfg(test)]\nmod tests", "#[cfg(any())]\nmod tests"),
        lib()
    );
}
