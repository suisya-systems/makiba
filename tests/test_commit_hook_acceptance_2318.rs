//! Issue 2318: the commit-msg hook makibad writes for a code run refuses a test commit that the
//! acceptance checker's `--test-commit` mode would refuse at the push (Issue 1490), naming the
//! paths it names. On 2026-12-17 a worker's test commit deleted an existing test; the commit was
//! made and only the push refused it, leaving an unpushable test commit to rebuild.
//!
//! The hook builds a throwaway commit of the index's tree with HEAD as parent and the trailers git
//! reads from the message, and runs the push's own runner (`gate::test_commit_refusals`) on it.
//! The hook scripts are the ones `makiba::hooks::git_hook::install` writes, copied into place
//! through `tests/common/exe.rs`, as in `tests/test_commit_hook.rs`.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

/// The start of every refusal of the test commit's check.
const REFUSED: &str = "makiba: refused by hook commit-msg (line L-K9: A merge needs CI on the exact head and the acceptance gate.)";

const CO: &str = "Co-Authored-By: t <t@example.com>";

const TEST: &str = "#[test]\nfn t() {\n    assert_eq!(1, 1);\n}\n";

/// A repository whose hooks folder holds the scripts makibad writes for a code run, and whose
/// first commit holds `README`, `tests/old.rs` and `tests/gone.rs`.
struct Repo {
    _dir: tempfile::TempDir,
    root: PathBuf,
    wt: PathBuf,
    /// Extra environment for every git run (a configuration given through the environment).
    env: Vec<(String, String)>,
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
            env: Vec::new(),
        };
        repo.git(&["init", "-q"]);
        std::fs::write(repo.wt.join("README"), "a\n").unwrap();
        std::fs::write(repo.wt.join("tests/old.rs"), TEST).unwrap();
        std::fs::write(repo.wt.join("tests/gone.rs"), TEST).unwrap();
        repo.git(&["add", "README", "tests/old.rs", "tests/gone.rs"]);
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
        let mut c = Command::new("git");
        c.arg("-C")
            .arg(&self.wt)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .stdin(Stdio::null());
        for (k, v) in &self.env {
            c.env(k, v);
        }
        c.output().unwrap()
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

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    fn write(&self, rel: &str, text: &str) {
        std::fs::write(self.wt.join(rel), text).unwrap();
        self.git(&["add", "--", rel]);
    }

    fn remove(&self, rel: &str) {
        self.git(&["rm", "-q", "--", rel]);
    }

    /// Commit the index with `message` (through a file, with `extra` options); the output.
    fn commit(&self, message: &str, extra: &[&str]) -> Output {
        let msg = self.root.join("message");
        std::fs::write(&msg, message).unwrap();
        let mut args = vec!["commit", "-q"];
        args.extend_from_slice(extra);
        args.extend(["-F", msg.to_str().unwrap()]);
        self.git_out(&args)
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Assert that `out` was refused by the test commit's check, that its standard error names each
/// of `named` and none of `not_named`, and that no commit was made.
fn refused(repo: &Repo, before: &str, out: &Output, named: &[&str], not_named: &[&str]) {
    let err = stderr(out);
    assert!(!out.status.success(), "the commit was made: {err}");
    assert!(err.contains(REFUSED), "not refused by the check: {err}");
    assert!(
        err.contains("Issue 1490"),
        "the refusal does not say it is the push's check: {err}"
    );
    for p in named {
        assert!(err.contains(p), "the refusal does not name {p:?}: {err}");
    }
    for p in not_named {
        assert!(!err.contains(p), "the refusal names {p:?}: {err}");
    }
    assert_eq!(repo.head(), before, "a commit was made");
}

fn passed(repo: &Repo, before: &str, out: &Output) {
    let err = stderr(out);
    assert!(out.status.success(), "the commit was refused: {err}");
    assert!(!err.contains("refused"), "{err}");
    assert_ne!(repo.head(), before, "no commit was made");
}

/// The Issue's case: a test commit that deletes an existing test is refused when it is made,
/// naming the file.
#[test]
fn a_test_commit_that_deletes_an_existing_test_is_refused_naming_it() {
    let repo = Repo::new();
    let before = repo.head();
    repo.write("tests/new.rs", TEST);
    repo.remove("tests/old.rs");
    let out = repo.commit(
        &format!("test: declare\n\nAcceptance-Test: tests/new.rs\n{CO}\n"),
        &[],
    );
    refused(&repo, &before, &out, &["tests/old.rs"], &["tests/gone.rs"]);
}

/// Without the hook's check the same commit is made, and the push's check
/// (`gate::test_commit_refusals`, Issue 1490) names the same file.
#[test]
fn the_push_check_refuses_the_same_commit_the_hook_now_refuses() {
    let repo = Repo::new();
    // No hook: the commit is made as it was before the hook's check.
    let none = repo.root.join("no-hooks");
    std::fs::create_dir_all(&none).unwrap();
    repo.git(&["config", "core.hooksPath", none.to_str().unwrap()]);
    repo.write("tests/new.rs", TEST);
    repo.remove("tests/old.rs");
    let out = repo.commit(
        &format!("test: declare\n\nAcceptance-Test: tests/new.rs\n{CO}\n"),
        &[],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let sha = repo.head();
    assert_eq!(
        makiba::daemon::gate::test_commit_refusals(&repo.wt, &sha),
        Ok(vec!["tests/old.rs".to_string()])
    );
}

#[test]
fn a_test_commit_changing_a_plain_file_is_refused_naming_it() {
    let repo = Repo::new();
    let before = repo.head();
    repo.write("tests/new.rs", TEST);
    repo.write("README", "b\n");
    let out = repo.commit(
        &format!("test: declare\n\nAcceptance-Test: tests/new.rs\n{CO}\n"),
        &[],
    );
    refused(&repo, &before, &out, &["README"], &["tests/new.rs,"]);
}

/// A declared test, a helper and a kept edit of an existing test are what a test commit may hold.
#[test]
fn a_declared_test_with_a_helper_and_a_kept_test_passes() {
    let repo = Repo::new();
    let before = repo.head();
    std::fs::create_dir_all(repo.wt.join("tests/common")).unwrap();
    repo.write("tests/new.rs", TEST);
    repo.write("tests/common/h.rs", "pub fn h() {}\n");
    repo.write("tests/old.rs", &format!("{TEST}// kept\n"));
    let out = repo.commit(
        &format!(
            "test: declare\n\nAcceptance-Test: tests/new.rs\nAcceptance-Kept: tests/old.rs\n{CO}\n"
        ),
        &[],
    );
    passed(&repo, &before, &out);
}

/// The trailers under `=`, the only separator the repository's git reads.
fn declared_with_equals() -> String {
    "test: declare\n\nAcceptance-Test= tests/new.rs\nAcceptance-Kept= tests/old.rs\nCo-Authored-By= t <t@example.com>\n".to_string()
}

/// A clean commit under `=` is made; one that also deletes tests/gone.rs is refused naming it
/// alone: the declarations reach the checker as the commit will hold them.
fn separator_cases(repo: &Repo) {
    let before = repo.head();
    repo.write("tests/new.rs", TEST);
    repo.write("tests/old.rs", &format!("{TEST}// kept\n"));
    repo.remove("tests/gone.rs");
    let out = repo.commit(&declared_with_equals(), &[]);
    refused(
        repo,
        &before,
        &out,
        &["tests/gone.rs"],
        &["tests/new.rs,", "tests/old.rs"],
    );
    repo.git(&["reset", "-q", "--", "tests/gone.rs"]);
    repo.git(&["checkout", "-q", "--", "tests/gone.rs"]);
    let out = repo.commit(&declared_with_equals(), &[]);
    passed(repo, &before, &out);
}

#[test]
fn trailers_under_a_configured_separator_reach_the_checker() {
    let repo = Repo::new();
    repo.git(&["config", "trailer.separators", "="]);
    separator_cases(&repo);
}

#[test]
fn a_separator_from_git_config_count_reaches_the_checker() {
    let mut repo = Repo::new();
    repo.env = vec![
        ("GIT_CONFIG_COUNT".into(), "1".into()),
        ("GIT_CONFIG_KEY_0".into(), "trailer.separators".into()),
        ("GIT_CONFIG_VALUE_0".into(), "=".into()),
    ];
    separator_cases(&repo);
}

#[test]
fn an_ordinary_commit_is_untouched() {
    let repo = Repo::new();
    let before = repo.head();
    repo.remove("tests/old.rs");
    let out = repo.commit(
        &format!("chore: drop a test\n\nNo declaration here.\n\n{CO}\n"),
        &[],
    );
    passed(&repo, &before, &out);
}
