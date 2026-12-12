//! Issue 2052 (line L-K14): the code run's git hooks refuse what raises a known private string's
//! count, as the push does (Issue 2010's delta rule), and a commit message holding one.
//! `pre-commit` and `pre-applypatch` check the staged change against `HEAD` and each
//! `MERGE_HEAD`; an automatic merge's tree is recorded by `pre-merge-commit` and checked against
//! both parents by `commit-msg`; `commit-msg` and `applypatch-msg` check the message. A refusal
//! names the kind and redacts paths; no known value is printed. The list is read through
//! `core.hooksPath`.
//!
//! The hook scripts are the ones `makiba::hooks::git_hook::install` writes, copied into place
//! through `tests/common/exe.rs`; the list is written there by `private_strings::write`. Every
//! known value here is a stand-in (a stand-in home path, name and e-mail); commits are made as
//! `t <t@example.com>`, and an occurrence is put on a branch by a commit with the hooks off.

mod common;

use makiba::hooks::private_strings;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

const HOME_V: &str = "/home/standin-person";
const NAME_V: &str = "Standin Person";
const EMAIL_V: &str = "standin@example.com";

const HOME_W: &str = "the home folder path";
const NAME_W: &str = "git's user.name";
const EMAIL_W: &str = "git's user.email";

struct Repo {
    _dir: tempfile::TempDir,
    root: PathBuf,
    wt: PathBuf,
    hooks: PathBuf,
}

impl Repo {
    fn new() -> Repo {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let wt = root.join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        let hooks = root.join("hooks");
        let repo = Repo {
            _dir: dir,
            root,
            wt,
            hooks,
        };
        repo.git(&["init", "-q", "-b", "main"]);
        repo.commit_off("README", "readme\n", "init");
        let staging = repo.root.join("staging");
        makiba::hooks::git_hook::install(&staging, Path::new(MAKIBA)).unwrap();
        std::fs::create_dir_all(&repo.hooks).unwrap();
        for e in std::fs::read_dir(&staging).unwrap().flatten() {
            common::exe::copy(&e.path(), &repo.hooks.join(e.file_name()));
        }
        let list = private_strings::derive(
            Some(Path::new(HOME_V)),
            Some(NAME_V.to_string()),
            Some(EMAIL_V.to_string()),
            None,
        );
        assert_eq!(list.len(), 3, "{list:?}");
        private_strings::write(&repo.hooks, &list).unwrap();
        repo.git(&["config", "core.hooksPath", repo.hooks.to_str().unwrap()]);
        repo
    }

    fn git_in(&self, dir: &Path, args: &[&str]) -> Output {
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn git_out(&self, args: &[&str]) -> Output {
        self.git_in(&self.wt, args)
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

    /// git with the hooks off: to put an occurrence on a branch.
    fn off(&self, args: &[&str]) -> String {
        let mut all = vec!["-c", "core.hooksPath=/dev/null"];
        all.extend_from_slice(args);
        self.git(&all)
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.wt.join(name), text).unwrap();
    }

    fn commit_off(&self, name: &str, text: &str, message: &str) {
        self.write(name, text);
        self.off(&["add", name]);
        self.off(&["commit", "-q", "-m", message]);
    }

    /// Write and stage `name`, then commit with the hooks on.
    fn commit(&self, name: &str, text: &str, message: &str) -> Output {
        self.write(name, text);
        self.git(&["add", name]);
        self.git_out(&["commit", "-q", "-m", message])
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    fn parents(&self) -> usize {
        self.git(&["rev-list", "--parents", "-1", "HEAD"])
            .split_whitespace()
            .count()
            - 1
    }

    fn merging(&self) -> bool {
        let path = self.git(&["rev-parse", "--git-path", "MERGE_HEAD"]);
        self.wt.join(path).exists()
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn assert_ok(out: &Output, what: &str) {
    assert!(out.status.success(), "{what} was refused: {}", stderr(out));
}

/// Refused by hook `hook`, naming `words`, and no known value printed.
fn assert_refused(out: &Output, hook: &str, words: &str) -> String {
    let err = stderr(out);
    assert!(
        !out.status.success(),
        "not refused ({hook}, {words}): {err}"
    );
    assert!(
        err.contains(&format!("refused by hook {hook} ")),
        "not refused by {hook}: {err}"
    );
    assert!(
        err.contains(words),
        "the refusal does not name {words:?}: {err}"
    );
    for v in [HOME_V, NAME_V, EMAIL_V] {
        assert!(!err.contains(v), "the refusal shows a known value: {err}");
    }
    err
}

#[test]
fn pre_commit_refuses_a_staged_file_or_path_adding_a_known_value() {
    let r = Repo::new();
    let before = r.head();
    let out = r.commit("notes.txt", &format!("first\nsee {HOME_V}/x\n"), "notes");
    let err = assert_refused(&out, "pre-commit", HOME_W);
    assert!(err.contains("notes.txt"), "the file is not named: {err}");
    assert!(err.contains("line 2"), "the line is not named: {err}");
    assert_eq!(r.head(), before);
    r.git(&["rm", "-q", "--cached", "notes.txt"]);
    std::fs::remove_file(r.wt.join("notes.txt")).unwrap();

    let named = format!("{EMAIL_V}.txt");
    let out = r.commit(&named, "clean\n", "a file");
    let err = assert_refused(&out, "pre-commit", EMAIL_W);
    assert!(
        err.contains("<git's user.email>.txt"),
        "the path is not shown redacted: {err}"
    );
    assert_eq!(r.head(), before);
}

#[test]
fn a_change_that_raises_no_count_commits() {
    let r = Repo::new();
    r.commit_off("kept.txt", &format!("{EMAIL_V}\nother\n"), "kept");
    let out = r.commit("kept.txt", &format!("{EMAIL_V}\nchanged\n"), "edit");
    assert_ok(&out, "an edit of another line");
    r.git(&["mv", "kept.txt", "moved.txt"]);
    assert_ok(&r.git_out(&["commit", "-q", "-m", "move"]), "a rename");
    r.git(&["rm", "-q", "moved.txt"]);
    assert_ok(&r.git_out(&["commit", "-q", "-m", "remove"]), "a removal");
    assert!(!r.wt.join("moved.txt").exists());
}

#[test]
fn commit_msg_refuses_a_message_holding_a_known_value() {
    let r = Repo::new();
    let before = r.head();
    let out = r.commit("a.txt", "clean\n", &format!("subject\n\nby {NAME_V}"));
    let err = assert_refused(&out, "commit-msg", NAME_W);
    assert!(err.contains("line 3"), "the line is not named: {err}");
    assert_eq!(r.head(), before);
}

#[test]
fn an_automatic_merge_of_divergent_branches_is_checked_against_both_parents() {
    let r = Repo::new();
    // An occurrence one side holds: the merge brings it, and is not refused.
    r.git(&["checkout", "-q", "-b", "side"]);
    r.commit_off("side.txt", &format!("{HOME_V}/a\n"), "side");
    r.git(&["checkout", "-q", "main"]);
    assert_ok(&r.commit("main.txt", "clean\n", "main"), "a clean commit");
    assert_ok(
        &r.git_out(&["merge", "-q", "--no-edit", "side"]),
        "a merge bringing one side's occurrence",
    );
    assert_eq!(r.parents(), 2, "not a merge commit");

    // Each side adds another occurrence: the merge raises the count against both parents.
    r.git(&["checkout", "-q", "-b", "side2"]);
    r.commit_off("side2.txt", &format!("{HOME_V}/b\n"), "side2");
    r.git(&["checkout", "-q", "main"]);
    r.commit_off("main2.txt", &format!("{HOME_V}/c\n"), "main2");
    let before = r.head();
    let out = r.git_out(&["merge", "-q", "--no-edit", "side2"]);
    assert_refused(&out, "commit-msg", HOME_W);
    assert_eq!(r.head(), before);
    assert_ok(&r.git_out(&["merge", "--abort"]), "merge --abort");
    assert!(!r.merging());

    // A merge whose message holds a known value (not a fast-forward, which makes no commit).
    r.git(&["checkout", "-q", "-b", "side3"]);
    r.commit_off("side3.txt", "clean\n", "side3");
    r.git(&["checkout", "-q", "main"]);
    let message = format!("Merge for {EMAIL_V}");
    let out = r.git_out(&["merge", "-q", "--no-ff", "-m", &message, "side3"]);
    assert_refused(&out, "commit-msg", EMAIL_W);
    assert_eq!(r.head(), before);
    assert_ok(&r.git_out(&["merge", "--abort"]), "merge --abort");
}

#[test]
fn a_project_hook_staging_during_a_merge_does_not_change_what_is_checked() {
    let r = Repo::new();
    r.git(&["checkout", "-q", "-b", "side"]);
    r.commit_off("side.txt", &format!("{HOME_V}/b\n"), "side");
    r.git(&["checkout", "-q", "main"]);
    r.commit_off("main.txt", &format!("{HOME_V}/c\n"), "main");
    // The project's own pre-merge-commit unstages main's file after makiba's first scan; git has
    // written the merge's tree already, so the merge commit would still hold it.
    let project = r.root.join("project-hooks");
    std::fs::create_dir_all(&project).unwrap();
    common::exe::write(
        &project.join("pre-merge-commit"),
        "#!/bin/sh\ngit rm -q --cached main.txt\n",
    );
    r.git(&[
        "config",
        makiba::hooks::git_hook::PROJECT_KEY,
        project.to_str().unwrap(),
    ]);
    let before = r.head();
    let out = r.git_out(&["merge", "-q", "--no-edit", "side"]);
    assert_refused(&out, "commit-msg", HOME_W);
    assert_eq!(r.head(), before);
}

#[test]
fn a_merge_concluded_by_git_commit_is_checked_against_both_parents() {
    let r = Repo::new();
    r.git(&["checkout", "-q", "-b", "side"]);
    r.commit_off("side.txt", &format!("{EMAIL_V}\n"), "side");
    r.git(&["checkout", "-q", "main"]);
    assert_ok(&r.commit("main.txt", "clean\n", "main"), "a clean commit");
    r.git(&["merge", "-q", "--no-commit", "--no-ff", "side"]);
    assert_ok(
        &r.git_out(&["commit", "-q", "--no-edit"]),
        "a merge concluded by git commit bringing one side's occurrence",
    );
    assert_eq!(r.parents(), 2, "not a merge commit");

    r.git(&["checkout", "-q", "-b", "side2"]);
    r.commit_off("side2.txt", "clean\n", "side2");
    r.git(&["checkout", "-q", "main"]);
    r.commit_off("main2.txt", "clean\n", "main2");
    let before = r.head();
    r.git(&["merge", "-q", "--no-commit", "--no-ff", "side2"]);
    r.write("added.txt", &format!("by {EMAIL_V}\n"));
    r.git(&["add", "added.txt"]);
    let out = r.git_out(&["commit", "-q", "--no-edit"]);
    let err = assert_refused(&out, "pre-commit", EMAIL_W);
    assert!(err.contains("added.txt"), "the file is not named: {err}");
    assert_eq!(r.head(), before);
    assert_ok(&r.git_out(&["merge", "--abort"]), "merge --abort");
}

#[test]
fn git_am_refuses_a_patch_adding_a_value_and_a_message_holding_one() {
    let r = Repo::new();
    let src = r.root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    let in_src = |args: &[&str]| {
        let out = r.git_in(&src, args);
        assert!(out.status.success(), "git {args:?}: {}", stderr(&out));
        String::from_utf8(out.stdout).unwrap()
    };
    in_src(&["init", "-q", "-b", "main"]);
    std::fs::write(src.join("README"), "readme\n").unwrap();
    in_src(&["add", "README"]);
    in_src(&["commit", "-q", "-m", "init"]);
    std::fs::write(src.join("home.txt"), format!("{HOME_V}/x\n")).unwrap();
    in_src(&["add", "home.txt"]);
    in_src(&["commit", "-q", "-m", "home"]);
    let adding = r.root.join("adding.patch");
    std::fs::write(&adding, in_src(&["format-patch", "-1", "--stdout"])).unwrap();
    std::fs::write(src.join("plain.txt"), "plain\n").unwrap();
    in_src(&["add", "plain.txt"]);
    in_src(&["commit", "-q", "-m", &format!("plain\n\nby {EMAIL_V}")]);
    let message = r.root.join("message.patch");
    std::fs::write(&message, in_src(&["format-patch", "-1", "--stdout"])).unwrap();

    let before = r.head();
    let out = r.git_out(&["am", "-q", adding.to_str().unwrap()]);
    let err = assert_refused(&out, "pre-applypatch", HOME_W);
    assert!(err.contains("home.txt"), "the file is not named: {err}");
    assert_eq!(r.head(), before);
    assert_ok(&r.git_out(&["am", "--abort"]), "am --abort");

    let out = r.git_out(&["am", "-q", message.to_str().unwrap()]);
    assert_refused(&out, "applypatch-msg", EMAIL_W);
    assert_eq!(r.head(), before);
    assert_ok(&r.git_out(&["am", "--abort"]), "am --abort");
}

#[test]
fn a_token_refusal_shows_no_known_value() {
    let r = Repo::new();
    let before = r.head();
    let token = format!("{}{}", "AKIA", "Z".repeat(16));
    let out = r.commit(&format!("{EMAIL_V}.txt"), &format!("{token}\n"), "token");
    let err = stderr(&out);
    assert!(!out.status.success(), "a token was committed: {err}");
    assert!(err.contains("AWS access key"), "not the token scan: {err}");
    assert!(
        err.contains("<git's user.email>.txt"),
        "the path is not shown redacted: {err}"
    );
    assert!(
        !err.contains(EMAIL_V),
        "the refusal shows a known value: {err}"
    );
    assert_eq!(r.head(), before);
}

#[test]
fn a_list_that_is_not_the_list_refuses_and_an_absent_one_refuses_nothing() {
    let r = Repo::new();
    let file = r.hooks.join(private_strings::FILE);
    std::fs::write(&file, "not json").unwrap();
    let before = r.head();
    let out = r.commit("clean.txt", "clean\n", "clean");
    let err = stderr(&out);
    assert!(!out.status.success(), "committed with a broken list: {err}");
    assert!(
        err.contains("known private strings"),
        "the list is not named: {err}"
    );
    assert!(
        !err.contains(&r.hooks.display().to_string()),
        "the refusal names the hooks folder: {err}"
    );
    assert_eq!(r.head(), before);

    // No list: the commit is not refused here; the push refuses every job then
    // (tests/push_private_strings_2010.rs, a_missing_list_refuses_the_push).
    std::fs::remove_file(&file).unwrap();
    let out = r.commit("home.txt", &format!("{HOME_V}/x\n"), "home");
    assert_ok(&out, "a commit with no list");
}
