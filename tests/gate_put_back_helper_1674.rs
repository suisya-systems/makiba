//! Issue 1674: with a test commit, the merge gate counts a test helper or a test setting that the
//! pull request put back to what the test commit's parent held over the base's newer version, and
//! one the base added after that parent that the pull request then deleted. What the base brought
//! and the pull request left alone is not counted.

use makiba::daemon::gate;
use std::path::Path;
use std::process::Command;

/// The word, kept out of this file's own command lines.
const M: &str = "mer\x67e";

/// The declared test the test commit adds, and a declared folder it adds.
const DECL: &str = "tests/test_calc.py";
const FOLDER: &str = "tests/group";
const IN_FOLDER: &str = "tests/group/test_first.py";

const HELPER: &str = "tests/other.py";
const HELPER_IN_FOLDER: &str = "tests/group/data.txt";
const SETTINGS: [&str; 3] = ["pyproject.toml", "package.json", ".github/workflows/ci.yml"];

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
        let message = format!("test\n\nAcceptance-Test: {DECL}\nAcceptance-Test: {FOLDER}");
        let test_commit = commit(
            d,
            &message,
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

    fn ends(&self) -> (String, String) {
        (
            git(self.dir(), &["rev-parse", "main"]),
            git(self.dir(), &["rev-parse", "pr"]),
        )
    }

    /// The helpers the gate says the pull request changed after the test commit.
    fn helpers(&self) -> Vec<String> {
        let (base, head) = self.ends();
        let manifest = [DECL.to_string(), FOLDER.to_string()];
        let (changed, _) =
            gate::helper_changes(self.dir(), &base, &head, &self.test_commit, &manifest).unwrap();
        changed.into_iter().map(|c| c.path).collect()
    }

    /// Whether the gate refuses the head over a protected path, and its reason. No failed CI run
    /// is recorded, so a head that passes that check is refused next, and GitHub is not read.
    fn protected(&self) -> (bool, String) {
        let (base, head) = self.ends();
        let mut ci = gate::Ci::new("false");
        let mut v = gate::Verdict::default();
        let reason = gate::evaluate(
            self.dir(),
            &base,
            &head,
            "o/r",
            None,
            &mut ci,
            &|_| Ok(false),
            &mut v,
        )
        .unwrap_err()
        .0;
        (v.protected_path, reason)
    }

    fn assert_refused_over(&self, path: &str) {
        let (protected, reason) = self.protected();
        assert!(protected && reason.contains(path), "{path}: {reason}");
    }

    fn assert_not_refused(&self) {
        let (protected, reason) = self.protected();
        assert!(
            !protected && reason.contains("no failed CI run"),
            "{reason}"
        );
    }
}

// ---- the parent's content put back over the base's newer version ------------------------------

#[test]
fn a_helper_put_back_by_a_commit_is_changed() {
    let c = Case::new(&[(HELPER, Some("0\n"))]);
    c.base(&[(HELPER, Some("1\n"))]);
    c.take_base_in();
    c.pr(&[(HELPER, Some("0\n"))]);
    assert_eq!(c.helpers(), [HELPER]);
}

#[test]
fn a_helper_put_back_while_taking_the_base_in_is_changed() {
    let c = Case::new(&[(HELPER, Some("0\n"))]);
    c.base(&[(HELPER, Some("1\n"))]);
    git(c.dir(), &[M, "-q", "--no-ff", "--no-commit", "main"]);
    c.pr(&[(HELPER, Some("0\n"))]);
    assert_eq!(c.helpers(), [HELPER]);
}

#[test]
fn a_setting_put_back_is_refused() {
    for path in SETTINGS {
        let c = Case::new(&[(path, Some("0\n"))]);
        c.base(&[(path, Some("1\n"))]);
        c.take_base_in();
        c.pr(&[(path, Some("0\n"))]);
        c.assert_refused_over(path);
    }
}

/// A helper under a declared folder is held by the protected paths, not by the helper list.
#[test]
fn a_helper_in_a_declared_folder_put_back_is_refused() {
    let c = Case::new(&[(HELPER_IN_FOLDER, Some("0\n"))]);
    c.base(&[(HELPER_IN_FOLDER, Some("1\n"))]);
    c.take_base_in();
    c.pr(&[(HELPER_IN_FOLDER, Some("0\n"))]);
    assert!(c.helpers().is_empty(), "{:?}", c.helpers());
    c.assert_refused_over(HELPER_IN_FOLDER);
}

// ---- what the base added after the test commit's parent, and the pull request deleted ---------

#[test]
fn a_helper_the_base_added_and_the_pull_request_deleted_is_changed() {
    for path in [HELPER, HELPER_IN_FOLDER] {
        let c = Case::new(&[]);
        c.base(&[(path, Some("1\n"))]);
        c.take_base_in();
        c.pr(&[(path, None)]);
        assert_eq!(c.helpers(), [path]);
    }
}

#[test]
fn a_setting_the_base_added_and_the_pull_request_deleted_is_refused() {
    for path in SETTINGS {
        let c = Case::new(&[]);
        c.base(&[(path, Some("1\n"))]);
        c.take_base_in();
        c.pr(&[(path, None)]);
        c.assert_refused_over(path);
    }
}

// ---- what is not counted ----------------------------------------------------------------------

#[test]
fn what_the_base_brought_and_the_pull_request_left_alone_is_not_counted() {
    let [setting, other, added] = SETTINGS;
    let c = Case::new(&[
        (HELPER, Some("0\n")),
        (setting, Some("0\n")),
        (other, Some("0\n")),
    ]);
    c.base(&[
        (HELPER, Some("1\n")),
        (HELPER_IN_FOLDER, Some("1\n")),
        (setting, Some("1\n")),
        (other, None),
        (added, Some("1\n")),
    ]);
    // Before the branch takes the base in, and after.
    for taken in [false, true] {
        if taken {
            c.take_base_in();
        }
        c.pr(&[("tests/own.txt", Some(if taken { "b\n" } else { "a\n" }))]);
        assert_eq!(c.helpers(), ["tests/own.txt"], "taken: {taken}");
        c.assert_not_refused();
    }
    // The base changes them again, after the branch took them in.
    c.base(&[(HELPER, Some("2\n")), (setting, Some("2\n")), (added, None)]);
    assert_eq!(c.helpers(), ["tests/own.txt"]);
    c.assert_not_refused();
}
