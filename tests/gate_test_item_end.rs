//! Issue 971: a test item of a Rust source file ends at a line at its depth that begins another
//! item only while the item's last token so far is a `}` at its depth. A `{ }` closed inside the
//! item's header or initializer, with more tokens after it, does not end the item: a rewrite of a
//! later line of the same item is an edited test (`tests_edited`).
//!
//! Each case builds a scratch repository: the base `main` holds `src/lib.rs`, the branch `pr`
//! rewrites one line of it, and `gate::edited_tests` reads the branch against the base, as the
//! gate does for a pull request with no test commit.

use makiba::daemon::gate;
use std::path::Path;
use std::process::Command;

/// A `#[cfg(test)]` constant whose initializer closes a block and goes on to a line that begins
/// with an item word.
const CONST_INIT: &str = "pub fn f() -> i32 {
    1
}

#[cfg(test)]
const X: i32 = { 1 } +
    unsafe { f() };

pub fn after() -> i32 {
    2
}
";

/// A `#[cfg(test)]` function whose header holds a `{ }` and goes on to a line that begins with an
/// item word before its body.
const HEADER: &str = "pub struct Wrapper<const N: usize, F>(F);

#[cfg(test)]
fn make() -> Wrapper<{ N },
    impl Fn()> {
    Wrapper(|| ())
}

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
fn a_line_after_a_block_closed_in_an_initializer_stays_in_the_item() {
    assert_eq!(
        edited_in(
            CONST_INIT,
            "    unsafe { f() };\n",
            "    unsafe { f() + 1 };\n"
        ),
        lib()
    );
}

#[test]
fn a_body_after_a_block_closed_in_a_header_stays_in_the_item() {
    assert_eq!(
        edited_in(HEADER, "    Wrapper(|| ())\n", "    Wrapper(|| {})\n"),
        lib()
    );
}

#[test]
fn production_after_such_items_is_still_not_an_edited_test() {
    assert_eq!(
        edited_in(CONST_INIT, "    2\n", "    3\n"),
        Vec::<String>::new()
    );
    assert_eq!(
        edited_in(HEADER, "    2\n", "    3\n"),
        Vec::<String>::new()
    );
}
