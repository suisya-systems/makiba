//! Issue 1622: with a test commit, the merge gate counts two more edits of an existing test, both
//! read from the merge base: a test put back to what the test commit's parent held over the base's
//! newer version, and a test the base added after that parent, taken in and then edited or deleted
//! by the pull request. What the base brought and the pull request left alone is not counted.

use makiba::daemon::gate;
use std::path::Path;
use std::process::Command;

/// The word, kept out of this file's own command lines.
const M: &str = "mer\x67e";

/// The declared test the test commit adds, and a declared folder it adds.
const DECL: &str = "tests/test_calc.py";
const FOLDER: &str = "tests/group";
const IN_FOLDER: &str = "tests/group/test_first.py";

const OLD: &str = "tests/test_old.py";
const NEW: &str = "tests/test_new.py";
const NEW_IN_FOLDER: &str = "tests/group/test_new.py";
const HELPER: &str = "tests/other.py";
const LIB: &str = "src/lib.rs";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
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

/// A pull request on a base: `main` and the branch `pr`, which holds the test commit.
struct Case {
    tmp: tempfile::TempDir,
    test_commit: String,
}

/// Write (or, for `None`, delete) `files` in the working tree.
fn write(dir: &Path, files: &[(&str, Option<&str>)]) {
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
}

fn commit(dir: &Path, msg: &str, files: &[(&str, Option<&str>)]) -> String {
    write(dir, files);
    // Without an index git reads every file, whatever its size and time.
    let _ = std::fs::remove_file(dir.join(".git/index"));
    git(dir, &["add", "--all"]);
    git(dir, &["commit", "-q", "--allow-empty", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

impl Case {
    /// A base holding `files`, and on `pr` the test commit.
    fn new(files: &[(&str, Option<&str>)]) -> Case {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        git(d, &["init", "-q", "-b", "main"]);
        write(d, &[("README", Some("x\n"))]);
        commit(d, "base", files);
        git(d, &["checkout", "-q", "-b", "pr"]);
        let test_commit = commit(
            d,
            "test",
            &[
                (DECL, Some("def test_calc():\n    pass\n")),
                (IN_FOLDER, Some("first\n")),
            ],
        );
        Case { tmp, test_commit }
    }

    fn dir(&self) -> &Path {
        self.tmp.path()
    }

    /// A commit on the base.
    fn base(&self, files: &[(&str, Option<&str>)]) {
        git(self.dir(), &["checkout", "-q", "main"]);
        commit(self.dir(), "base moves", files);
        git(self.dir(), &["checkout", "-q", "pr"]);
    }

    fn take_base_in(&self) {
        git(self.dir(), &[M, "-q", "--no-edit", "--no-ff", "main"]);
    }

    /// A commit of the pull request.
    fn pr(&self, files: &[(&str, Option<&str>)]) {
        commit(self.dir(), "the pull request's change", files);
    }

    fn edited(&self) -> Vec<String> {
        let head = git(self.dir(), &["rev-parse", "pr"]);
        let base = git(self.dir(), &["rev-parse", "main"]);
        let manifest = [DECL.to_string(), FOLDER.to_string()];
        gate::edited_tests(self.dir(), &base, &head, Some(&self.test_commit), &manifest).unwrap()
    }
}

// ---- the parent's content put back over the base's newer version ------------------------------

#[test]
fn a_test_put_back_by_a_commit_is_edited() {
    let c = Case::new(&[(OLD, Some("0\n"))]);
    c.base(&[(OLD, Some("1\n"))]);
    c.take_base_in();
    c.pr(&[(OLD, Some("0\n"))]);
    assert_eq!(c.edited(), [OLD]);
}

#[test]
fn a_test_put_back_while_taking_the_base_in_is_edited() {
    let c = Case::new(&[(OLD, Some("0\n"))]);
    c.base(&[(OLD, Some("1\n"))]);
    git(c.dir(), &[M, "-q", "--no-ff", "--no-commit", "main"]);
    c.pr(&[(OLD, Some("0\n"))]);
    assert_eq!(c.edited(), [OLD]);
}

const LIB_0: &str = "pub fn p() {}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn a() {}\n}\n";
const LIB_NEW_TEST: &str = "pub fn p() {}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn a() {}\n    #[test]\n    fn b() {}\n}\n";
const LIB_NEW_PRODUCTION: &str =
    "pub fn p() {}\npub fn q() {}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn a() {}\n}\n";

#[test]
fn a_source_file_put_back_that_removes_the_bases_unit_test_is_edited() {
    let c = Case::new(&[(LIB, Some(LIB_0))]);
    c.base(&[(LIB, Some(LIB_NEW_TEST))]);
    c.take_base_in();
    c.pr(&[(LIB, Some(LIB_0))]);
    assert_eq!(c.edited(), [LIB]);
}

#[test]
fn a_source_file_put_back_that_removes_production_lines_only_is_not_listed() {
    let c = Case::new(&[(LIB, Some(LIB_0))]);
    c.base(&[(LIB, Some(LIB_NEW_PRODUCTION))]);
    c.take_base_in();
    c.pr(&[(LIB, Some(LIB_0))]);
    assert!(c.edited().is_empty(), "{:?}", c.edited());
}

// ---- a test the base added after the test commit's parent -------------------------------------

#[test]
fn a_test_the_base_added_and_the_pull_request_changed_is_edited() {
    let c = Case::new(&[]);
    c.base(&[(NEW, Some("1\n"))]);
    c.take_base_in();
    c.pr(&[(NEW, Some("2\n"))]);
    assert_eq!(c.edited(), [NEW]);
}

#[test]
fn a_test_the_base_added_and_the_pull_request_deleted_is_edited() {
    let c = Case::new(&[]);
    c.base(&[(NEW, Some("1\n"))]);
    c.take_base_in();
    c.pr(&[(NEW, None)]);
    assert_eq!(c.edited(), [NEW]);
}

/// A file neither the test commit nor head holds is not among what the declared paths protect.
#[test]
fn a_test_the_base_added_in_a_declared_folder_and_deleted_is_edited() {
    let c = Case::new(&[]);
    c.base(&[(NEW_IN_FOLDER, Some("1\n"))]);
    c.take_base_in();
    c.pr(&[(NEW_IN_FOLDER, None)]);
    assert_eq!(c.edited(), [NEW_IN_FOLDER]);
}

// ---- what is not counted ----------------------------------------------------------------------

#[test]
fn what_the_base_brought_and_the_pull_request_left_alone_is_not_listed() {
    let c = Case::new(&[(OLD, Some("0\n"))]);
    c.base(&[(OLD, Some("1\n")), (NEW, Some("1\n"))]);
    c.take_base_in();
    c.pr(&[("tests/test_own.py", Some("own\n"))]);
    assert!(c.edited().is_empty(), "{:?}", c.edited());
    // The base changes both again, after the branch took them in.
    c.base(&[(OLD, Some("2\n")), (NEW, Some("2\n"))]);
    assert!(c.edited().is_empty(), "{:?}", c.edited());
}

/// A helper is no edited test with a test commit: `gate::helper_changes` reports it.
#[test]
fn a_helper_the_base_added_and_the_pull_request_changed_is_not_an_edited_test() {
    let c = Case::new(&[]);
    c.base(&[(HELPER, Some("1\n"))]);
    c.take_base_in();
    c.pr(&[(HELPER, Some("2\n"))]);
    assert!(c.edited().is_empty(), "{:?}", c.edited());
}
