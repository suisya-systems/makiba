//! Issue 2608 (line S-27): a code run's `pre-commit` refuses a commit in which a file that was in
//! conflict still holds git's conflict marks, and names the file and the line. On 2026-12-22 a
//! worker's Write of a resolution was refused, the `git add` and `git commit` queued behind it ran,
//! and the merge went into the history with its marks; the push then refused the branch.
//!
//! The hook scripts are the ones `makiba::hooks::git_hook::install` writes, copied into place
//! through `tests/common/exe.rs`. Branches are prepared with the hooks off.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

struct Repo {
    _dir: tempfile::TempDir,
    wt: PathBuf,
}

impl Repo {
    fn new() -> Repo {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let wt = root.join("wt");
        let staging = root.join("staging");
        let hooks = root.join("hooks");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::create_dir_all(&hooks).unwrap();
        makiba::hooks::git_hook::install(&staging, Path::new(MAKIBA)).unwrap();
        for e in std::fs::read_dir(&staging).unwrap().flatten() {
            common::exe::copy(&e.path(), &hooks.join(e.file_name()));
        }
        let repo = Repo { _dir: dir, wt };
        repo.git(&["init", "-q", "-b", "main"]);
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
            .env("GIT_EDITOR", "true")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn git(&self, args: &[&str]) -> String {
        let out = self.git_out(args);
        assert!(out.status.success(), "git {args:?}: {}", stderr(&out));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.wt.join(name), text).unwrap();
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.wt.join(name)).unwrap()
    }

    /// Write `files` and commit everything with the hooks off.
    fn commit_off(&self, files: &[(&str, &str)], message: &str) {
        for (name, text) in files {
            self.write(name, text);
        }
        self.git(&["add", "-A"]);
        self.git(&["-c", "core.hooksPath=/dev/null", "commit", "-qm", message]);
    }

    /// `base` on `main`, then `theirs` on `side` and `ours` on `main`, which is checked out.
    fn diverged(base: &[(&str, &str)], ours: &[(&str, &str)], theirs: &[(&str, &str)]) -> Repo {
        let r = Repo::new();
        r.commit_off(base, "base");
        r.git(&["checkout", "-q", "-b", "side"]);
        r.commit_off(theirs, "theirs");
        r.git(&["checkout", "-q", "main"]);
        r.commit_off(ours, "ours");
        r
    }

    /// Run `args`, which must stop at a conflict that leaves marks of `size` in `name`.
    fn conflict_of(&self, args: &[&str], name: &str, size: usize) {
        let out = self.git_out(args);
        assert!(!out.status.success(), "git {args:?} met no conflict");
        let mark = format!("\n{} ", "<".repeat(size));
        assert!(
            self.read(name).contains(&mark),
            "git {args:?} left no marks of {size} in {name}: {}",
            stderr(&out)
        );
    }

    fn conflict(&self, args: &[&str], name: &str) {
        self.conflict_of(args, name, 7);
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    /// `args` (a commit) is refused by `hook`, which names `name` at `line`; `HEAD` stays.
    fn refused(&self, args: &[&str], hook: &str, name: &str, line: usize) {
        let before = self.head();
        let out = self.git_out(args);
        let err = stderr(&out);
        assert!(!out.status.success(), "git {args:?} was not refused: {err}");
        assert!(
            err.contains(&format!("refused by hook {hook} (line S-27")),
            "{err}"
        );
        assert!(err.contains(&format!("{name}, line {line}")), "{err}");
        assert_eq!(self.head(), before, "a commit was made");
    }

    /// Each of the four marks of `size`, left alone at line 4 of `name`, is refused.
    fn each_mark_alone_is_refused(&self, name: &str, size: usize) {
        for (c, label) in [("<", " HEAD"), ("|", " base"), ("=", ""), (">", " side")] {
            let mark = format!("{}{label}", c.repeat(size));
            self.write(name, &format!("a\nours\r\ntheirs\n{mark}\r\n"));
            self.git(&["add", "-A"]);
            self.refused(COMMIT, "pre-commit", name, 4);
        }
    }

    /// The staged state commits with the hooks on.
    fn commits(&self, what: &str) {
        let before = self.head();
        let out = self.git_out(COMMIT);
        assert!(out.status.success(), "{what} was refused: {}", stderr(&out));
        assert_ne!(self.head(), before, "{what}: no commit was made");
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

const COMMIT: &[&str] = &["commit", "-q", "--no-edit", "-m", "a commit"];

/// One file both sides change: the marks begin at line 2.
fn one_file() -> Repo {
    Repo::diverged(
        &[("list.txt", "a\nb\n")],
        &[("list.txt", "a\nours\n")],
        &[("list.txt", "a\ntheirs\n")],
    )
}

#[test]
fn a_merge_staged_with_its_marks_is_refused_and_commits_once_resolved() {
    let r = one_file();
    r.conflict(&["merge", "-q", "side"], "list.txt");
    r.git(&["add", "list.txt"]);
    r.refused(&["commit", "-q", "--no-edit"], "pre-commit", "list.txt", 2);
    r.write("list.txt", "a\nours\ntheirs\n");
    r.git(&["add", "list.txt"]);
    r.commits("a resolved merge");
}

#[test]
fn a_merge_staged_by_the_commit_itself_is_refused() {
    let r = one_file();
    r.conflict(&["merge", "-q", "side"], "list.txt");
    r.refused(&["commit", "-qam", "merge"], "pre-commit", "list.txt", 2);
}

/// A part of the marks left behind is a mark left behind, at the length git gives the file's marks.
#[test]
fn one_mark_left_is_refused_at_the_files_own_mark_size() {
    let attributes = "*.short conflict-marker-size=4\n*.long conflict-marker-size=12\n";
    for (name, size) in [("a.txt", 7), ("a.short", 4), ("a.long", 12)] {
        let r = Repo::diverged(
            &[(".gitattributes", attributes), (name, "a\nb\n")],
            &[(name, "a\nours\n")],
            &[(name, "a\ntheirs\n")],
        );
        r.conflict_of(&["merge", "-q", "side"], name, size);
        r.git(&["add", "-A"]);
        r.refused(COMMIT, "pre-commit", name, 2);
        r.each_mark_alone_is_refused(name, size);
    }
}

/// git's own check for leftover marks reads neither a file whose `diff` attribute is unset (lock
/// files are often marked so) nor one with a NUL byte.
#[test]
fn the_marks_are_seen_whatever_the_files_name_attributes_and_bytes() {
    for name in ["app.lock", "a name é.txt", "[x]*.txt"] {
        let r = Repo::diverged(
            &[(".gitattributes", "*.lock -diff\n"), (name, "a\nb\n")],
            &[(name, "a\nours\n")],
            &[(name, "a\ntheirs\n")],
        );
        r.conflict(&["merge", "-q", "side"], name);
        r.git(&["add", "-A"]);
        r.refused(COMMIT, "pre-commit", name, 2);
    }
    let r = one_file();
    r.conflict(&["merge", "-q", "side"], "list.txt");
    r.write("list.txt", &format!("{}\0\n", r.read("list.txt")));
    r.git(&["add", "list.txt"]);
    r.refused(COMMIT, "pre-commit", "list.txt", 2);
}

/// `old.txt`, renamed to `theirs` on `side` and to `ours` on `main`, with a line both change.
fn renamed(ours: &str, theirs: &str) -> Repo {
    let text = |line: &str| format!("a\n{line}\n1\n2\n3\n4\n5\n6\n7\n8\n");
    let r = Repo::new();
    r.commit_off(&[("old.txt", &text("b"))], "base");
    r.git(&["checkout", "-q", "-b", "side"]);
    r.git(&["mv", "old.txt", theirs]);
    r.commit_off(&[(theirs, &text("theirs"))], "theirs");
    r.git(&["checkout", "-q", "main"]);
    if ours != "old.txt" {
        r.git(&["mv", "old.txt", ours]);
    }
    r.commit_off(&[(ours, &text("ours"))], "ours");
    r
}

#[test]
fn renamed_files_are_refused_at_their_new_names() {
    let r = renamed("old.txt", "new.txt");
    r.conflict(&["merge", "-q", "side"], "new.txt");
    r.git(&["add", "-A"]);
    r.refused(COMMIT, "pre-commit", "new.txt", 2);

    // Renamed on both sides: git marks both files, one longer than elsewhere, and every marked
    // file is named, not the first alone.
    let r = renamed("one.txt", "two.txt");
    r.conflict_of(&["merge", "-q", "side"], "one.txt", 8);
    r.git(&["add", "-A"]);
    r.refused(COMMIT, "pre-commit", "one.txt", 2);
    r.refused(COMMIT, "pre-commit", "two.txt", 2);
    r.write("one.txt", "a\nboth\n");
    r.each_mark_alone_is_refused("two.txt", 8);
    r.write("two.txt", "a\nboth\n");
    r.git(&["add", "-A"]);
    r.commits("a resolved rename on both sides");
}

#[test]
fn every_step_that_can_conflict_is_read() {
    for step in [
        &["merge", "--squash", "side"][..],
        &["cherry-pick", "side"],
        &["cherry-pick", "-n", "side"],
        &["rebase", "-q", "side"],
    ] {
        let r = one_file();
        r.conflict(step, "list.txt");
        r.git(&["add", "list.txt"]);
        r.refused(COMMIT, "pre-commit", "list.txt", 2);
    }

    let r = one_file();
    r.conflict(&["cherry-pick", "side"], "list.txt");
    r.git(&["add", "list.txt"]);
    r.refused(&["cherry-pick", "--continue"], "pre-commit", "list.txt", 2);

    let r = one_file();
    r.commit_off(&[("list.txt", "a\nlater\n")], "later");
    r.conflict(&["revert", "--no-edit", "HEAD~1"], "list.txt");
    r.git(&["add", "list.txt"]);
    r.refused(COMMIT, "pre-commit", "list.txt", 2);

    let r = one_file();
    let patch = r.git(&["format-patch", "-1", "--stdout", "side"]);
    let file = r.wt.with_file_name("side.patch");
    std::fs::write(&file, format!("{patch}\n")).unwrap();
    r.conflict(&["am", "-3", file.to_str().unwrap()], "list.txt");
    r.git(&["add", "list.txt"]);
    r.refused(&["am", "--continue"], "pre-applypatch", "list.txt", 2);
}

const ON_PURPOSE: &str = "how a conflict looks:\n<<<<<<< ours\nx\n=======\ny\n>>>>>>> theirs\n";

#[test]
fn marks_written_on_purpose_commit() {
    // With no merge at all.
    let r = one_file();
    r.write("doc.txt", ON_PURPOSE);
    r.git(&["add", "doc.txt"]);
    r.commits("a new file with marks");

    // Beside a file in conflict, in one that was not.
    r.conflict(&["merge", "-q", "side"], "list.txt");
    r.write("list.txt", "a\nboth\n");
    r.write("other.txt", ON_PURPOSE);
    r.git(&["add", "-A"]);
    r.commits("a merge with marks in a file that was not in conflict");
}

/// git remembers a conflict after its commit; the command the refusal names makes it forget.
#[test]
fn marks_on_purpose_after_a_committed_conflict_have_a_way_through() {
    let r = one_file();
    r.conflict(&["merge", "-q", "side"], "list.txt");
    r.write("list.txt", "a\nboth\n");
    r.git(&["add", "list.txt"]);
    r.commits("a resolved merge");
    r.write("list.txt", ON_PURPOSE);
    r.git(&["add", "list.txt"]);
    r.refused(COMMIT, "pre-commit", "list.txt", 2);
    let said = stderr(&r.git_out(COMMIT));
    assert!(
        said.contains("git update-index --clear-resolve-undo"),
        "{said}"
    );
    r.git(&["update-index", "--clear-resolve-undo"]);
    r.commits("marks in a file whose conflict was committed before");
}

/// The marks one side already held are not left over from this merge, whichever side it is.
#[test]
fn marks_a_side_already_held_commit() {
    let held = format!("a\nmine\n{ON_PURPOSE}");
    let plain = "a\nyours\nz\n".to_string();
    for (ours, theirs) in [(&held, &plain), (&plain, &held)] {
        let r = Repo::diverged(
            &[("doc.txt", "a\nb\nz\n")],
            &[("doc.txt", ours)],
            &[("doc.txt", theirs)],
        );
        r.conflict(&["merge", "-q", "side"], "doc.txt");
        r.write("doc.txt", &format!("a\nboth\n{ON_PURPOSE}"));
        r.git(&["add", "doc.txt"]);
        r.commits("a resolution that keeps one side's marks");
    }
}
