//! Issue 1794: an approved edit of an existing test that keeps it passing at the test commit is
//! declared `Acceptance-Kept: <path>` beside the proof's `Acceptance-Test: <path>`. For the merge
//! gate a kept path is a declared path: the manifest holds it, the rule of what a test commit may
//! change (`gate::test_commit_refusals`, which makibad's push runs as well, Issue 1490) takes it as
//! declared, and it is still an edited existing test (`gate::edited_tests`, Issue 1233), so the
//! person's approval of existing-test edits stays as it was. The worker's rules, as the worker
//! reads them, say how to declare such an edit.

use makiba::agents::{Role, rules_path, write_rules};
use makiba::daemon::gate;
use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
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

fn commit(dir: &Path, msg: &str, files: &[(&str, &str)]) -> String {
    for (p, text) in files {
        let path = dir.join(p);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        git(dir, &["add", p]);
    }
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A base with an existing test `tests/old.rs`, then a test commit that adds the proof
/// `tests/new.rs` and edits `tests/old.rs` as kept: (dir guard, base, test commit).
fn scratch() -> (tempfile::TempDir, String, String) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git(dir, &["init", "-q", "-b", "main"]);
    let base = commit(
        dir,
        "base",
        &[
            ("src/lib.rs", "pub fn answer() -> u32 { 1 }\n"),
            ("tests/old.rs", "#[test]\nfn old() { assert!(1 >= 1); }\n"),
        ],
    );
    git(dir, &["checkout", "-q", "-b", "feature"]);
    let test = commit(
        dir,
        "test: the answer\n\nAcceptance-Test: tests/new.rs\nAcceptance-Kept: tests/old.rs\nCo-Authored-By: t <t@example.com>",
        &[
            ("tests/new.rs", "#[test]\nfn new() { assert_eq!(2, 2); }\n"),
            (
                "tests/old.rs",
                "#[test]\nfn old() { assert!(1 >= 1); assert!(1 < 10); }\n",
            ),
        ],
    );
    (tmp, base, test)
}

#[test]
fn the_gate_reads_a_kept_path_as_declared() {
    let (tmp, base, test) = scratch();
    let dir = tmp.path();
    let found = gate::find_manifest(dir, &base, &test).unwrap();
    assert_eq!(
        found,
        Some((
            test.clone(),
            vec!["tests/new.rs".to_string(), "tests/old.rs".to_string()]
        ))
    );
    assert_eq!(gate::KEPT_TRAILER, "Acceptance-Kept");
}

#[test]
fn the_test_commit_rule_takes_a_kept_edit_as_declared() {
    let (tmp, _, test) = scratch();
    assert_eq!(
        gate::test_commit_refusals(tmp.path(), &test).unwrap(),
        Vec::<String>::new()
    );
}

#[test]
fn a_kept_edit_is_still_an_edited_existing_test() {
    let (tmp, base, test) = scratch();
    let dir = tmp.path();
    let head = commit(
        dir,
        "fix",
        &[("src/lib.rs", "pub fn answer() -> u32 { 2 }\n")],
    );
    let (_, manifest) = gate::find_manifest(dir, &base, &head).unwrap().unwrap();
    let edited = gate::edited_tests(dir, &base, &head, Some(&test), &manifest).unwrap();
    assert_eq!(edited, vec!["tests/old.rs".to_string()]);
}

#[test]
fn the_worker_rules_say_how_to_declare_a_kept_edit() {
    let share = tempfile::tempdir().unwrap();
    // SAFETY: the only test of this file that reads or sets the variable.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    write_rules(Role::Worker).unwrap();
    let installed = std::fs::read_to_string(rules_path(Role::Worker)).unwrap();
    let text = installed.split_whitespace().collect::<Vec<_>>().join(" ");
    for phrase in [
        "`Acceptance-Kept: <path>`",
        "still passes at the test commit",
        "is never the proof",
    ] {
        assert!(
            text.contains(phrase),
            "the worker's rules do not say {phrase:?}"
        );
    }
}
