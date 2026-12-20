//! Issue 2463 (line L-K13): a commit made while a design-first task waits for the person's yes is
//! refused when it is made, not only a test commit. On 2026-12-20 a worker committed its design
//! document alone so the person could read it; after the yes its test commit landed second, the
//! push refused it (line L-K9, Issue 1487) and the branch had to be rebuilt.
//!
//! The worker's git runs makiba's `commit-msg` hook (`git_hook::install`), which reads makibad's
//! marker `<hooks path>/design-wait/<task>`, the task being the name of the run's git folder. The
//! marker is written here by hand, as `prepare::design_markers` writes it while the design waits,
//! and removed as it is on the person's yes.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

const TASK: &str = "t2463";

const TEST_COMMIT: &str =
    "test: declare\n\nAcceptance-Test: tests/t.rs\nCo-Authored-By: t <t@example.com>\n";

struct Repo {
    _dir: tempfile::TempDir,
    root: PathBuf,
    wt: PathBuf,
    marker: PathBuf,
}

impl Repo {
    /// A work tree whose git folder is `<root>/git/<TASK>`, as a run's is, with makiba's hooks; a
    /// branch `base` at its first commit stands for the project's base.
    fn new() -> Repo {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let wt = root.join("wt");
        std::fs::create_dir_all(wt.join("tests")).unwrap();
        let gitdir = root.join("git").join(TASK);
        std::fs::create_dir_all(root.join("git")).unwrap();
        let out = Command::new("git")
            .args(["init", "-q", "--separate-git-dir"])
            .arg(&gitdir)
            .arg(&wt)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        assert!(out.status.success(), "git init: {}", stderr(&out));
        let hooks = root.join("hooks");
        let repo = Repo {
            _dir: dir,
            marker: hooks.join("design-wait").join(TASK),
            root,
            wt,
        };
        std::fs::write(repo.wt.join("README"), "a\n").unwrap();
        repo.git(&["add", "README"]);
        repo.git(&["commit", "-q", "--no-verify", "-m", "init"]);
        repo.git(&["branch", "base"]);
        let staging = repo.root.join("staging");
        makiba::hooks::git_hook::install(&staging, Path::new(MAKIBA)).unwrap();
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
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn git(&self, args: &[&str]) -> String {
        let out = self.git_out(args);
        assert!(out.status.success(), "git {args:?}: {}", stderr(&out));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    fn wait(&self) {
        std::fs::create_dir_all(self.marker.parent().unwrap()).unwrap();
        std::fs::write(
            &self.marker,
            format!("task {TASK} was dispatched design-first and its design entries hold no yes by the person"),
        )
        .unwrap();
    }

    fn approve(&self) {
        std::fs::remove_file(&self.marker).unwrap();
    }

    /// Stage `path` holding `body` and commit it with `message`, given through a file.
    fn commit(&self, path: &str, body: &str, message: &str) -> Output {
        let file = self.wt.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, body).unwrap();
        self.git(&["add", "--", path]);
        let msg = self.root.join("message");
        std::fs::write(&msg, message).unwrap();
        self.git_out(&["commit", "-q", "-F", msg.to_str().unwrap()])
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn a_commit_while_the_design_waits_is_refused_and_the_test_commit_comes_first() {
    let repo = Repo::new();
    let start = repo.head();
    repo.wait();

    // The incident: the design document committed alone, first, while the design waits.
    let out = repo.commit("docs/plan.md", "# the design\n", "docs: the design");
    let err = stderr(&out);
    assert!(
        !out.status.success(),
        "a docs-only first commit was made while the design waits"
    );
    assert!(err.contains("L-K13"), "the refusal names no L-K13: {err}");
    assert!(
        err.contains(".makiba-keep"),
        "the refusal does not say where the document waits: {err}"
    );
    assert_eq!(repo.head(), start, "the design document was committed");
    repo.git(&["reset", "-q", "--", "docs/plan.md"]);

    // The base moves on. A merge commit of it is refused as well: its parent would not be in the
    // base, and the later test commit would not be the branch's first.
    repo.git(&["switch", "-q", "base"]);
    std::fs::write(repo.wt.join("README"), "b\n").unwrap();
    // The base's own commit is not the task's: made where makiba's hooks do not run.
    let none = repo.root.join("no-hooks");
    repo.git(&[
        "-c",
        &format!("core.hooksPath={}", none.display()),
        "commit",
        "-q",
        "-am",
        "the base moves on",
    ]);
    let base = repo.head();
    repo.git(&["switch", "-q", "-"]);
    assert_eq!(repo.head(), start);
    let out = repo.git_out(&["merge", "--no-ff", "--no-edit", "base"]);
    assert!(
        !out.status.success(),
        "a merge commit was made while the design waits"
    );
    assert!(
        stderr(&out).contains("L-K13"),
        "the merge's refusal names no L-K13: {}",
        stderr(&out)
    );
    assert_eq!(repo.head(), start, "the merge commit was made");
    repo.git(&["merge", "--abort"]);
    // Taking the base in still goes: a fast-forward makes no commit.
    repo.git(&["merge", "--no-edit", "base"]);
    assert_eq!(repo.head(), base, "the base was not taken in");

    // The person's yes: the test commit is made, first, then the document.
    repo.approve();
    let out = repo.commit("tests/t.rs", "#[test]\nfn t() {}\n", TEST_COMMIT);
    assert!(
        out.status.success(),
        "the test commit was refused after the yes: {}",
        stderr(&out)
    );
    let test_commit = repo.head();
    let out = repo.commit("docs/plan.md", "# the design\n", "docs: the design");
    assert!(
        out.status.success(),
        "the document was refused after the test commit: {}",
        stderr(&out)
    );
    let head = repo.head();
    let own = repo.git(&["rev-list", "--reverse", &format!("base..{head}")]);
    assert_eq!(
        own.lines().next(),
        Some(test_commit.as_str()),
        "the branch's first commit is not its test commit"
    );
    makiba::daemon::gate::check_first(&repo.wt, &test_commit, &base, &head)
        .unwrap_or_else(|e| panic!("the merge gate refuses the order: {}", e.0));
}

/// The worker's rules, as makibad writes them, say where such a document waits and when it is
/// committed.
#[test]
fn the_worker_rules_keep_a_design_for_the_person_until_after_the_test_commit() {
    let share = tempfile::tempdir().unwrap();
    // SAFETY: the other test of this binary reads no MAKIBA_SHARE_DIR: its hooks read their lists
    // from the hooks folder git names.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    makiba::agents::write_rules(makiba::agents::Role::Worker).unwrap();
    let rules =
        std::fs::read_to_string(makiba::agents::rules_path(makiba::agents::Role::Worker)).unwrap();
    let flat = rules.split_whitespace().collect::<Vec<_>>().join(" ");
    let sentence = "A design or a document the person must decide on waits there too, with its text in your blocked report: it goes into a commit only after the test commit";
    assert!(
        flat.contains(sentence),
        "the worker's rules lack: {sentence}"
    );
}
