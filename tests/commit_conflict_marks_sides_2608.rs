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
        r.write("doc.txt", theirs);
        r.commit_all("theirs");
        r.git(&["checkout", "-q", "main"]);
        r.write("doc.txt", ours);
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
