//! Issue 2635: the commit-msg hook makibad writes for a code run says, when a test commit is made,
//! that a Rust file it declares (`Acceptance-Test`) or keeps (`Acceptance-Kept`) holds an ignored
//! test, naming each, and what follows: the acceptance check fails at the head, by when the file
//! may not change. It refuses nothing, since some tests are ignored on purpose.
//!
//! The hook scripts are the ones `makiba::hooks::git_hook::install` writes, copied into place
//! through `tests/common/exe.rs`, as in `tests/test_commit_hook_acceptance_2318.rs`.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

/// The start of the note.
const NOTE: &str = "makiba: note of hook commit-msg";

const CO: &str = "Co-Authored-By: t <t@example.com>";

const TEST: &str = "#[test]\nfn t() {\n    assert_eq!(1, 1);\n}\n";

/// `TEST` and one ignored test, `later`, whose attribute is on line 6.
const IGNORED: &str =
    "#[test]\nfn t() {\n    assert_eq!(1, 1);\n}\n#[test]\n#[ignore]\nfn later() {}\n";

/// A repository whose hooks folder holds the scripts makibad writes for a code run, and whose
/// first commit holds `tests/old.rs`.
struct Repo {
    _dir: tempfile::TempDir,
    root: PathBuf,
    wt: PathBuf,
}

impl Repo {
    fn new() -> Repo {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let wt = root.join("wt");
        std::fs::create_dir_all(wt.join("tests")).unwrap();
        let repo = Repo {
            _dir: dir,
            root,
            wt,
        };
        repo.git(&["init", "-q"]);
        repo.write("tests/old.rs", TEST);
        repo.git(&["commit", "-q", "-m", "init"]);
        let staging = repo.root.join("staging");
        makiba::hooks::git_hook::install(&staging, Path::new(MAKIBA)).unwrap();
        let hooks = repo.root.join("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        for e in std::fs::read_dir(&staging).unwrap().flatten() {
            common::exe::copy(&e.path(), &hooks.join(e.file_name()));
        }
        repo.git(&["config", "core.hooksPath", hooks.to_str().unwrap()]);
        repo
    }

    fn git_out(&self, args: &[&str]) -> Output {
        Command::new("git")
            .arg("-C")
            .arg(&self.wt)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn git(&self, args: &[&str]) -> String {
        let out = self.git_out(args);
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.wt.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        self.git(&["add", "--", rel]);
    }

    /// Commit the index with `trailers`, assert that the commit was made, and answer what the
    /// hook said on standard error.
    fn commit(&self, trailers: &str) -> String {
        let before = self.git(&["rev-parse", "HEAD"]);
        let msg = self.root.join("message");
        std::fs::write(&msg, format!("a commit\n\n{trailers}{CO}\n")).unwrap();
        let out = self.git_out(&["commit", "-q", "-F", msg.to_str().unwrap()]);
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "the commit was refused: {err}");
        assert_ne!(self.git(&["rev-parse", "HEAD"]), before, "no commit: {err}");
        err
    }
}

/// The Issue's fixture: the declared file holds one ignored test.
#[test]
fn a_declared_file_with_an_ignored_test_gets_the_note_and_the_commit_is_made() {
    let repo = Repo::new();
    repo.write("tests/new.rs", IGNORED);
    let said = repo.commit("Acceptance-Test: tests/new.rs\n");
    assert!(said.contains(NOTE), "{said}");
    // The test by its place and name, and not the test that is not ignored.
    assert!(said.contains("tests/new.rs:6 (later)"), "{said}");
    assert!(!said.contains("(t)"), "{said}");
    // What follows and when, with the case no approval lifts, and the way out.
    for words in [
        "Where Cargo builds such a test into a declared or kept target and reports it ignored",
        "signed approval, which is possible only when another test of that target passes and none fails",
        "a target whose every test is ignored cannot be approved",
        "neither holds nor declares",
    ] {
        assert!(said.contains(words), "{words:?} is not said: {said}");
    }
}

/// A file whose every test is ignored: the note names each and says that no approval lifts it.
#[test]
fn a_declared_file_whose_every_test_is_ignored_is_told_it_cannot_be_approved() {
    let repo = Repo::new();
    repo.write(
        "tests/new.rs",
        "#[test]\n#[ignore]\nfn one() {}\n#[test]\n#[ignore]\nfn two() {}\n",
    );
    let said = repo.commit("Acceptance-Test: tests/new.rs\n");
    assert!(
        said.contains("tests/new.rs:2 (one), tests/new.rs:5 (two)"),
        "{said}"
    );
    assert!(
        said.contains("a target whose every test is ignored cannot be approved"),
        "{said}"
    );
}

#[test]
fn a_declared_file_without_an_ignored_test_gets_no_note() {
    let repo = Repo::new();
    // The words in a comment, a string, a name and another attribute ignore nothing.
    repo.write(
        "tests/new.rs",
        "// #[ignore]\n#[test]\n#[cfg_attr(ignore, should_panic)]\nfn ignore() {\n    assert_eq!(\"#[ignore]\", \"\");\n}\n",
    );
    let said = repo.commit("Acceptance-Test: tests/new.rs\n");
    assert!(!said.contains(NOTE), "{said}");
}

#[test]
fn a_kept_file_with_an_ignored_test_gets_the_note() {
    let repo = Repo::new();
    repo.write("tests/new.rs", TEST);
    repo.write("tests/old.rs", IGNORED);
    let said = repo.commit("Acceptance-Test: tests/new.rs\nAcceptance-Kept: tests/old.rs\n");
    assert!(said.contains(NOTE), "{said}");
    assert!(said.contains("tests/old.rs:6 (later)"), "{said}");
    assert!(!said.contains("tests/new.rs"), "{said}");
}

/// Every ignored test is named: with a reason, under a `cfg_attr`, in a module, in a macro call,
/// and in a file of a declared folder.
#[test]
fn each_ignored_test_of_a_declared_folder_is_named() {
    let repo = Repo::new();
    repo.write(
        "tests/new/main.rs",
        "mod part;\n#[ignore = \"by hand\"]\n#[test]\nfn reason() {}\n#[test]\n#[cfg_attr(unix, ignore)]\nfn under_cfg() {}\n",
    );
    repo.write(
        "tests/new/part.rs",
        "mod inner {\n    #[test]\n    #[ignore]\n    fn nested() {}\n}\nwrap! {\n    #[test]\n    #[ignore]\n    fn wrapped() {}\n}\n",
    );
    let said = repo.commit("Acceptance-Test: tests/new\n");
    for name in [
        "tests/new/main.rs:2 (reason)",
        "tests/new/main.rs:6 (under_cfg)",
        "tests/new/part.rs:3 (nested)",
        "tests/new/part.rs:8 (wrapped)",
    ] {
        assert!(said.contains(name), "{name} is not named: {said}");
    }
}

/// A file the commit does not declare, and a commit that declares nothing, are not spoken of.
#[test]
fn an_ignored_test_outside_the_declared_files_gets_no_note() {
    let repo = Repo::new();
    repo.write("tests/old.rs", IGNORED);
    let said = repo.commit("");
    assert!(!said.contains(NOTE), "{said}");
    repo.write("tests/new.rs", TEST);
    let said = repo.commit("Acceptance-Test: tests/new.rs\n");
    assert!(!said.contains(NOTE), "{said}");
}

/// A declared file that is no readable Rust is named as such, and the commit is still made.
#[test]
fn a_declared_file_that_cannot_be_read_as_rust_is_said_and_not_refused() {
    let repo = Repo::new();
    repo.write("tests/new.rs", "fn broken( {\n");
    let said = repo.commit("Acceptance-Test: tests/new.rs\n");
    assert!(said.contains(NOTE), "{said}");
    assert!(
        said.contains("whether tests/new.rs holds an ignored test could not be read"),
        "{said}"
    );
}
