//! Issue 1849, the edges of `gate::after_review_resolved`: every path merge-tree names in conflict
//! is checked, whether or not the merge commit changed it, and anything the check cannot read as a
//! text conflict resolved inside git's own markers keeps the merge unread.
//!
//! - A plain text conflict resolved inside the markers is a merge (the control).
//! - Not a merge: a modify/delete conflict kept as merge-tree left it, a binary conflict kept as
//!   merge-tree left it, markers committed unresolved, a conflict in a declared test kept as
//!   merge-tree left it, an edit between marker-like lines the file already held, and a submodule
//!   moved in the merge commit though `.gitmodules` sets it `ignore = all`.
//!
//! Plain git repositories in a temporary folder; the gate's public reader is called directly.

use makiba::daemon::gate;
use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "init.defaultBranch=main",
            "-c",
            "merge.conflictStyle=merge",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = git(dir, args);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Write `files` (`None` removes one) and commit them with `msg`; the commit.
fn commit(dir: &Path, msg: &str, files: &[(&str, Option<&[u8]>)]) -> String {
    for (path, content) in files {
        let p = dir.join(path);
        match content {
            Some(bytes) => {
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(&p, bytes).unwrap();
                ok(dir, &["add", "--", path]);
            }
            None => {
                ok(dir, &["rm", "-q", "--", path]);
            }
        }
    }
    ok(dir, &["commit", "-q", "--allow-empty", "-m", msg]);
    ok(dir, &["rev-parse", "HEAD"])
}

/// A repository whose base holds `start`; the branch `feature` commits `branch` (the reviewed
/// head), `main` commits `main`, and the branch merges main, which conflicts; the merge commit
/// holds the working tree after `resolution` (`None` leaves merge-tree's file as git wrote it).
/// Whether the reader lists the merge as read by no review.
fn unread(
    start: &[(&str, Option<&[u8]>)],
    branch: &[(&str, Option<&[u8]>)],
    main: &[(&str, Option<&[u8]>)],
    resolution: &[(&str, Option<&[u8]>)],
) -> bool {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    ok(dir, &["init", "-q", "-b", "main"]);
    commit(dir, "base", start);
    ok(dir, &["checkout", "-q", "-b", "feature"]);
    let read = commit(dir, "branch", branch);
    ok(dir, &["checkout", "-q", "main"]);
    commit(dir, "main moves", main);
    ok(dir, &["checkout", "-q", "feature"]);
    let out = git(dir, &["merge", "-q", "--no-edit", "main"]);
    assert!(!out.status.success(), "the merge conflicts");
    for (path, content) in resolution {
        if let Some(bytes) = content {
            std::fs::write(dir.join(path), bytes).unwrap();
        }
    }
    // Stage every conflicted path as it now stands (present or removed).
    ok(dir, &["add", "-A", "--", "."]);
    ok(dir, &["commit", "-q", "--no-edit"]);
    let head = ok(dir, &["rev-parse", "HEAD"]);
    let (all, not_merges) = gate::after_review_resolved(dir, "main", &read, &head).unwrap();
    assert_eq!(all, vec![head.clone()]);
    !not_merges.is_empty()
}

const START: &[u8] = b"a\nb\nc\n";

#[test]
fn a_text_conflict_resolved_inside_the_markers_is_a_merge() {
    assert!(!unread(
        &[("f.txt", Some(START))],
        &[("f.txt", Some(b"a\nB\nc\n"))],
        &[("f.txt", Some(b"a\nX\nc\n"))],
        &[("f.txt", Some(b"a\nBX\nc\n"))],
    ));
}

#[test]
fn a_modify_delete_conflict_kept_as_merge_tree_left_it_is_unread() {
    assert!(unread(
        &[("f.txt", Some(START))],
        &[("f.txt", Some(b"a\nB\nc\n"))],
        &[("f.txt", None)],
        &[],
    ));
}

#[test]
fn a_binary_conflict_kept_as_merge_tree_left_it_is_unread() {
    assert!(unread(
        &[("f.bin", Some(b"\0one\0"))],
        &[("f.bin", Some(b"\0two\0"))],
        &[("f.bin", Some(b"\0three\0"))],
        &[],
    ));
}

#[test]
fn markers_committed_unresolved_are_unread() {
    assert!(unread(
        &[("f.txt", Some(START))],
        &[("f.txt", Some(b"a\nB\nc\n"))],
        &[("f.txt", Some(b"a\nX\nc\n"))],
        &[],
    ));
}

#[test]
fn a_conflict_in_a_declared_test_is_unread_however_it_is_left() {
    // The branch's first commit declares the test; it conflicts with main's own change.
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    ok(dir, &["init", "-q", "-b", "main"]);
    commit(dir, "base", &[("tests/t.py", Some(START))]);
    ok(dir, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(dir.join("tests/t.py"), b"a\nB\nc\n").unwrap();
    ok(dir, &["add", "--", "tests/t.py"]);
    ok(
        dir,
        &["commit", "-q", "-m", "test\n\nAcceptance-Test: tests/t.py"],
    );
    let read = commit(dir, "fix", &[("calc.py", Some(b"x\n"))]);
    ok(dir, &["checkout", "-q", "main"]);
    commit(dir, "main moves", &[("tests/t.py", Some(b"a\nX\nc\n"))]);
    ok(dir, &["checkout", "-q", "feature"]);
    assert!(
        !git(dir, &["merge", "-q", "--no-edit", "main"])
            .status
            .success()
    );
    // Resolved to the branch's own text, or left with its markers as merge-tree's file is.
    for resolved in [Some(&b"a\nB\nc\n"[..]), None] {
        let dir2 = tempfile::tempdir().unwrap();
        ok(dir2.path(), &["clone", "-q", dir.to_str().unwrap(), "w"]);
        let w = dir2.path().join("w");
        ok(&w, &["checkout", "-q", "main"]);
        ok(&w, &["checkout", "-q", "feature"]);
        assert!(
            !git(&w, &["merge", "-q", "--no-edit", "main"])
                .status
                .success()
        );
        if let Some(bytes) = resolved {
            std::fs::write(w.join("tests/t.py"), bytes).unwrap();
        }
        ok(&w, &["add", "--", "tests/t.py"]);
        ok(&w, &["commit", "-q", "--no-edit"]);
        let head = ok(&w, &["rev-parse", "HEAD"]);
        let (_, not_merges) = gate::after_review_resolved(&w, "main", &read, &head).unwrap();
        assert_eq!(not_merges, vec![head], "{resolved:?}");
    }
}

#[test]
fn an_edit_between_marker_like_lines_the_file_held_is_unread() {
    let start: &[u8] = b"a\n<<<<<<< not git\nmid\n>>>>>>> not git\nb\n";
    assert!(unread(
        &[("f.txt", Some(start))],
        &[(
            "f.txt",
            Some(b"a\n<<<<<<< not git\nmid\n>>>>>>> not git\nB\n")
        )],
        &[(
            "f.txt",
            Some(b"a\n<<<<<<< not git\nmid\n>>>>>>> not git\nX\n")
        )],
        &[(
            "f.txt",
            Some(b"a\n<<<<<<< not git\nevil\n>>>>>>> not git\nBX\n"),
        )],
    ));
}

#[test]
fn a_submodule_moved_beside_the_resolution_is_unread_though_set_ignore_all() {
    let gitlink = |dir: &Path, id: &str| {
        ok(
            dir,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{id},s"),
            ],
        );
    };
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    ok(dir, &["init", "-q", "-b", "main"]);
    std::fs::write(
        dir.join(".gitmodules"),
        "[submodule \"s\"]\n\tpath = s\n\turl = ./x\n\tignore = all\n",
    )
    .unwrap();
    ok(dir, &["add", "--", ".gitmodules"]);
    gitlink(dir, &"1".repeat(40));
    commit(dir, "base", &[("f.txt", Some(START))]);
    ok(dir, &["checkout", "-q", "-b", "feature"]);
    let read = commit(dir, "branch", &[("f.txt", Some(b"a\nB\nc\n"))]);
    ok(dir, &["checkout", "-q", "main"]);
    commit(dir, "main moves", &[("f.txt", Some(b"a\nX\nc\n"))]);
    ok(dir, &["checkout", "-q", "feature"]);
    assert!(
        !git(dir, &["merge", "-q", "--no-edit", "main"])
            .status
            .success()
    );
    std::fs::write(dir.join("f.txt"), b"a\nBX\nc\n").unwrap();
    ok(dir, &["add", "--", "f.txt"]);
    gitlink(dir, &"2".repeat(40));
    ok(dir, &["commit", "-q", "--no-edit"]);
    let head = ok(dir, &["rev-parse", "HEAD"]);
    let (_, not_merges) = gate::after_review_resolved(dir, "main", &read, &head).unwrap();
    assert_eq!(not_merges, vec![head]);
}
