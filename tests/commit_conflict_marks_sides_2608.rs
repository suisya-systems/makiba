//! Issue 2608 (line S-27), beside `commit_conflict_marks_2608.rs`: what the commit hook compares a
//! leftover conflict mark with. A line both the conflict and a side of it may have written, such as
//! `=======` under a heading, counts as often as the sides explain it and no more; and a mark's
//! length is the one git used when it met the conflict, whatever `.gitattributes` says since.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

struct Repo {
    _dir: tempfile::TempDir,
    wt: PathBuf,
}

impl Repo {
    /// `base` on `main`, then `theirs` on `side` and `ours` on `main`, merged into a conflict; the
    /// hooks are on from there. Each is the text of `doc.txt`; `attributes` is `.gitattributes`.
    fn in_conflict(attributes: &str, base: &str, ours: &str, theirs: &str) -> Repo {
        Repo::moved(attributes, base, ("doc.txt", ours), ("doc.txt", theirs))
    }

    /// As `in_conflict`, each side with the name it moves `doc.txt` to.
    fn moved(attributes: &str, base: &str, ours: (&str, &str), theirs: (&str, &str)) -> Repo {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let (wt, staging, hooks) = (root.join("wt"), root.join("staging"), root.join("hooks"));
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::create_dir_all(&hooks).unwrap();
        let makiba = Path::new(env!("CARGO_BIN_EXE_makiba"));
        makiba::hooks::git_hook::install(&staging, makiba).unwrap();
        for e in std::fs::read_dir(&staging).unwrap().flatten() {
            common::exe::copy(&e.path(), &hooks.join(e.file_name()));
        }
        let r = Repo { _dir: dir, wt };
        r.git(&["init", "-q", "-b", "main"]);
        r.write(".gitattributes", attributes);
        r.write("doc.txt", base);
        r.commit_all("base");
        r.git(&["checkout", "-q", "-b", "side"]);
        std::fs::remove_file(r.wt.join("doc.txt")).unwrap();
        r.write(theirs.0, theirs.1);
        r.commit_all("theirs");
        r.git(&["checkout", "-q", "main"]);
        std::fs::remove_file(r.wt.join("doc.txt")).unwrap();
        r.write(ours.0, ours.1);
        r.commit_all("ours");
        r.git(&["config", "core.hooksPath", hooks.to_str().unwrap()]);
        let out = r.git_out(&["merge", "-q", "side"]);
        assert!(!out.status.success(), "the merge met no conflict");
        r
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

    fn git(&self, args: &[&str]) {
        let out = self.git_out(args);
        assert!(out.status.success(), "git {args:?}: {}", said(&out));
    }

    fn commit_all(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-qm", message]);
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.wt.join(name), text).unwrap();
    }

    /// Stage everything and commit with the hooks on.
    fn commit(&self) -> Output {
        self.git(&["add", "-A"]);
        self.git_out(&["commit", "-qm", "a merge"])
    }
}

fn said(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn assert_refused(out: &Output, what: &str) {
    let err = said(out);
    assert!(!out.status.success(), "{what} was not refused");
    assert!(err.contains("(line S-27"), "{what}: {err}");
    assert!(err.contains("doc.txt, line "), "{what}: {err}");
}

#[test]
fn a_separator_left_beside_one_on_purpose_is_refused() {
    let r = Repo::in_conflict(
        "",
        "Heading\n=======\na\n",
        "Heading\n=======\nours\n",
        "Heading\n=======\ntheirs\n",
    );
    r.write("doc.txt", "Heading\n=======\nours\n=======\ntheirs\n");
    assert_refused(&r.commit(), "one separator more than any side holds");
    r.write("doc.txt", "Heading\n=======\nours\ntheirs\n");
    let out = r.commit();
    assert!(out.status.success(), "{}", said(&out));
}

/// Each side adds a heading of its own, and the resolution keeps both.
#[test]
fn the_separators_both_sides_added_commit() {
    let r = Repo::in_conflict(
        "",
        "a\n",
        "a\nSummary\n=======\nours\n",
        "a\nLicense\n=======\ntheirs\n",
    );
    r.write(
        "doc.txt",
        "a\nSummary\n=======\nours\nLicense\n=======\ntheirs\n",
    );
    let out = r.commit();
    assert!(out.status.success(), "{}", said(&out));
}

/// Both sides rename the file, each to another name: git records its own merge, not the sides.
#[test]
fn lines_like_marks_stay_in_a_file_renamed_on_both_sides() {
    let text = |line: &str| {
        format!(
            "Heading\n=======\n{line}\n1\n2\n3\n4\n5\n6\n<<<<<<< shown\nx\n>>>>>>> shown\n7\n8\n"
        )
    };
    let (ours, theirs) = (text("ours"), text("theirs"));
    let r = Repo::moved("", &text("b"), ("one.txt", &ours), ("two.txt", &theirs));
    let marked = r.commit();
    assert!(!marked.status.success(), "the conflict's own marks passed");
    for name in ["one.txt", "two.txt"] {
        assert!(
            said(&marked).contains(&format!("{name}, line 3")),
            "{}",
            said(&marked)
        );
        r.write(name, &text("both"));
    }
    let out = r.commit();
    assert!(out.status.success(), "{}", said(&out));
}

#[test]
fn a_file_moved_after_it_was_staged_with_its_marks_is_refused() {
    let r = Repo::in_conflict("", "a\nb\nc\n", "a\nours\nc\n", "a\ntheirs\nc\n");
    r.git(&["add", "doc.txt"]);
    r.git(&["mv", "doc.txt", "moved.txt"]);
    let out = r.commit();
    assert!(!out.status.success(), "the moved file was not refused");
    assert!(said(&out).contains("moved.txt, line 2"), "{}", said(&out));
    r.write("moved.txt", "a\nboth\nc\n");
    let out = r.commit();
    assert!(out.status.success(), "{}", said(&out));
}

/// The file in conflict is deleted; another new file shows marks on purpose.
#[test]
fn marks_on_purpose_commit_beside_a_file_deleted_to_end_the_conflict() {
    let r = Repo::in_conflict("", "a\nb\nc\n", "a\nours\nc\n", "a\ntheirs\nc\n");
    r.git(&["rm", "-qf", "doc.txt"]);
    r.write(
        "guide.txt",
        "how a conflict looks:\n<<<<<<< ours\nx\n=======\ny\n>>>>>>> theirs\n",
    );
    let out = r.commit();
    assert!(out.status.success(), "{}", said(&out));
}

/// The new file shares lines with the deleted one: those both sides hold, or one side's own.
#[test]
fn a_new_file_that_shares_lines_with_a_deleted_one_is_not_taken_for_it() {
    for shared in ["a\n", "a\nc\n", "ours\n", "a\nours\nc\n", "a\ntheirs\nc\n"] {
        let r = Repo::in_conflict("", "a\nb\nc\n", "a\nours\nc\n", "a\ntheirs\nc\n");
        r.git(&["rm", "-qf", "doc.txt"]);
        let shown = "<<<<<<< example\n=======\n>>>>>>> example\n";
        r.write("guide.txt", &format!("{shared}{shown}"));
        let out = r.commit();
        assert!(out.status.success(), "{shared:?}: {}", said(&out));
    }
}

/// One side only took a line out, so the conflict holds lines of the other side alone.
#[test]
fn a_moved_file_is_known_where_one_side_only_removed_lines() {
    let r = Repo::in_conflict("", "a\nb\nc\n", "a\nc\n", "a\ntheirs\nc\n");
    r.git(&["add", "doc.txt"]);
    r.git(&["mv", "doc.txt", "moved.txt"]);
    let out = r.commit();
    assert!(!out.status.success(), "the moved file was not refused");
    assert!(said(&out).contains("moved.txt, line 2"), "{}", said(&out));
}

/// Both sides hold the same lines in another order, so neither has a line of its own.
#[test]
fn a_moved_file_is_known_where_the_sides_differ_in_order_alone() {
    let r = Repo::in_conflict("", "b\n", "x\ny\n", "y\nx\n");
    r.git(&["add", "doc.txt"]);
    r.git(&["mv", "doc.txt", "moved.txt"]);
    let out = r.commit();
    assert!(!out.status.success(), "the moved file was not refused");
    assert!(said(&out).contains("moved.txt, line 1"), "{}", said(&out));
}

/// `HEAD` holds a submodule where the other side changed a file: its commit is no text to compare
/// with, and the resolution commits.
#[test]
fn a_conflict_with_a_submodule_commits_once_resolved() {
    let r = Repo::in_conflict("", "a\nb\n", "a\nours\n", "a\ntheirs\n");
    r.git(&["merge", "--abort"]);
    let link = format!("160000,{},doc.txt", "1".repeat(40));
    r.git(&["update-index", "--cacheinfo", &link]);
    r.git(&["commit", "-qm", "a submodule"]);
    std::fs::remove_file(r.wt.join("doc.txt")).unwrap();
    std::fs::create_dir(r.wt.join("doc.txt")).unwrap();
    let out = r.git_out(&["merge", "-q", "side"]);
    assert!(!out.status.success(), "the merge met no conflict");
    r.git(&["rm", "-q", "--cached", "doc.txt"]);
    std::fs::remove_dir(r.wt.join("doc.txt")).unwrap();
    r.write("doc.txt", "a\nboth\n");
    let out = r.commit();
    assert!(out.status.success(), "{}", said(&out));
}

#[test]
fn a_mark_size_changed_during_the_resolution_hides_no_mark() {
    for (before, after) in [(7, 32), (4, 7), (12, 7)] {
        let attributes = |size: u32| format!("doc.txt conflict-marker-size={size}\n");
        let r = Repo::in_conflict(&attributes(before), "a\nb\n", "a\nours\n", "a\ntheirs\n");
        r.write(".gitattributes", &attributes(after));
        assert_refused(&r.commit(), &format!("marks of {before}, now {after}"));
        // The separator alone too: it carries no name that would tell it.
        let separator = "=".repeat(before as usize);
        r.write("doc.txt", &format!("a\nours\n{separator}\ntheirs\n"));
        assert_refused(
            &r.commit(),
            &format!("a separator of {before}, now {after}"),
        );
        r.write("doc.txt", "a\nours\ntheirs\n");
        let out = r.commit();
        assert!(out.status.success(), "{}", said(&out));
    }
}
