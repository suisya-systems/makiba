//! Issue 2652: a worker on macOS is told that `git init` and `git clone` fail in its worktree, and
//! that a new repository is made under `$TMPDIR`. A worker on Linux, where both pass there, reads
//! the rules as they were.
//!
//! That both pass under `$TMPDIR` on macOS was seen on one Intel Mac; this test runs no git.

use makiba::agents::{Role, rules_for, rules_path, write_rules};

const LINUX: &str = include_str!("../roles/worker/rules.md");

#[test]
fn only_the_worker_on_macos_is_told_where_a_new_repository_is_made() {
    assert_eq!(rules_for(Role::Worker, false).unwrap(), LINUX);

    let mac = rules_for(Role::Worker, true).unwrap();
    let added: Vec<&str> = mac
        .lines()
        .filter(|line| !LINUX.lines().any(|l| l == *line))
        .collect();
    assert_eq!(added.len(), 1, "one line is added: {added:?}");
    assert_eq!(mac.replacen(&format!("{}\n", added[0]), "", 1), LINUX);
    let (_, rest) = mac
        .split_once("## Your worktree\n")
        .expect("the worker rules have no section \"Your worktree\"");
    let section = rest.split("\n## ").next().unwrap();
    assert!(section.contains(added[0]), "the line is not in the section");
    for phrase in [
        "On macOS",
        "A new repository is made under `$TMPDIR`, not in your worktree",
        "in the worktree `git init` and `git clone` fail",
        "the sandbox keeps a repository's hooks and config read-only, on purpose",
        "`git init` and `git clone` under `$TMPDIR` work",
    ] {
        assert!(added[0].contains(phrase), "the line lacks {phrase:?}");
    }

    for role in [Role::Secretary, Role::Curator] {
        assert_eq!(rules_for(role, true), rules_for(role, false));
    }

    // What is written for the agent to read is the text of the system the binary was built for.
    let share = tempfile::tempdir().unwrap();
    // SAFETY: this file has one test, and nothing else in its process reads the environment.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    write_rules(Role::Worker).unwrap();
    assert_eq!(
        std::fs::read_to_string(rules_path(Role::Worker)).unwrap(),
        rules_for(Role::Worker, cfg!(target_os = "macos")).unwrap()
    );
}
