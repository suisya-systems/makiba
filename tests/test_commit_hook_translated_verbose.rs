//! Issue 988: under a translated git, the note git writes below its scissors line in the editor
//! (`git commit -v`) is in another language, so the commit-msg hook (line L-K9 of
//! docs/design/lines.md) does not recognise git's own block. git still cuts at the scissors line
//! and drops the diff below it; the hook must not count the diff either, from its first
//! `diff --git` line on, or a context line of the diff that holds `Acceptance-Test:` is counted as
//! a key line written by hand and an ordinary commit is refused.
//!
//! A stand-in editor plays the translated git: it rewrites git's two English note lines to other
//! text and leaves the scissors line and the diff as git wrote them. The hook scripts are the ones
//! `makiba::hooks::git_hook::install` writes, copied into place through `tests/common/exe.rs`.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

/// git's scissors line, as it writes it with the comment character `#`.
const SCISSORS: &str = "# ------------------------ >8 ------------------------";

/// A repository whose hooks folder holds the scripts makibad writes for a code run.
struct Repo {
    _dir: tempfile::TempDir,
    root: PathBuf,
    wt: PathBuf,
}

impl Repo {
    /// A repository whose first commit holds `notes.txt` = `notes`.
    fn new(notes: &str) -> Repo {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let wt = root.join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        let repo = Repo {
            _dir: dir,
            root,
            wt,
        };
        repo.git(&["init", "-q"]);
        std::fs::write(repo.wt.join("notes.txt"), notes).unwrap();
        repo.git(&["add", "notes.txt"]);
        repo.git(&["commit", "-q", "--no-verify", "-m", "init"]);
        // The scripts as makibad writes them, staged outside the hooks folder and never run there.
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

    fn command(&self) -> Command {
        let mut c = Command::new("git");
        c.arg("-C")
            .arg(&self.wt)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env("LC_ALL", "C")
            .env("LANGUAGE", "C")
            .stdin(Stdio::null());
        c
    }

    fn git(&self, args: &[&str]) -> String {
        let out = self.command().args(args).output().unwrap();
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

    /// `git commit -v` with a stand-in editor that plays a translated git: it puts `subject` on
    /// top, rewrites git's English note lines below the scissors line to other text, and copies
    /// the message it hands back to `seen`. The commit's output.
    fn commit_verbose_translated(&self, subject: &str, seen: &Path) -> Output {
        let editor = self.root.join("editor");
        common::exe::write(
            &editor,
            format!(
                "#!/bin/sh\nset -e\n{{ printf '{subject}\\n'; \
                 sed -e 's/^# Do not modify or remove the line above\\.$/# (note one, translated)/' \
                 -e 's/^# Everything below it will be ignored\\.$/# (note two, translated)/' \"$1\"; \
                 }} > \"$1.new\"\nmv \"$1.new\" \"$1\"\ncat \"$1\" > '{}'\n",
                seen.display()
            ),
        );
        self.command()
            .args(["commit", "-q", "-v"])
            .env("GIT_EDITOR", &editor)
            .output()
            .unwrap()
    }
}

/// A `-v` commit under a translated git, whose diff holds a context line `Acceptance-Test: ...`,
/// passes the hook: git drops the diff, and the hook does not count it.
#[test]
fn a_translated_gits_verbose_diff_is_not_counted() {
    let repo = Repo::new("a\nAcceptance-Test: tests/other.rs\nb\n");
    let before = repo.head();
    std::fs::write(
        repo.wt.join("notes.txt"),
        "c\nAcceptance-Test: tests/other.rs\nb\n",
    )
    .unwrap();
    repo.git(&["add", "notes.txt"]);
    let seen = repo.root.join("seen");
    let out = repo.commit_verbose_translated("fix: change notes", &seen);

    // The hook saw a block it does not recognise as git's, with the key line in the diff.
    let message = std::fs::read_to_string(&seen).unwrap();
    let lines: Vec<&str> = message.lines().collect();
    let cut = lines.iter().position(|l| *l == SCISSORS);
    let diff = lines.iter().position(|l| l.starts_with("diff --git "));
    let context = lines
        .iter()
        .position(|l| *l == " Acceptance-Test: tests/other.rs");
    assert!(
        cut.is_some() && cut < diff && diff < context,
        "the editor did not hand back a scissors line, then a diff, then the context line: {message}"
    );
    assert!(
        !message.contains("Do not modify"),
        "git's English note is still there: {message}"
    );

    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "the commit was refused: {err}");
    assert!(!err.contains("refused"), "{err}");
    assert_ne!(repo.head(), before, "no commit was made");
    let body = repo.git(&["log", "-1", "--format=%B"]);
    assert_eq!(body, "fix: change notes", "git kept more than the subject");
}
