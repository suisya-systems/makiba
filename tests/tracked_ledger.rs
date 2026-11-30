//! Issue 706: the repository holds no copy of a goal ledger. A ledger is a file on the operator's
//! machine, placed with the goal verb (`docs/goals.md`); a tracked copy fell out of step with the
//! placed one and misled a worker. So nothing is tracked under `goals/`, and no tracked file
//! names a ledger inside the repository (`$REPO/goals/...`, a link `../goals/...`).

use std::path::Path;
use std::process::Command;

fn git(args: &[&str]) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .expect("git runs");
    // git grep exits 1 when nothing matches; any other failure is an error.
    let code = out.status.code();
    assert!(
        code == Some(0) || (args[0] == "grep" && code == Some(1)),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("utf-8 output")
}

#[test]
fn no_ledger_is_tracked_under_goals() {
    let tracked = git(&["ls-files", "--", "goals"]);
    assert!(
        tracked.trim().is_empty(),
        "tracked under goals/ (a ledger lives on the operator's machine, docs/goals.md):\n{tracked}"
    );
}

#[test]
fn no_tracked_file_names_a_ledger_in_the_repository() {
    // The needles are built here so this file does not match itself.
    let repo_path = format!("$REPO/{}/", "goals");
    let link = format!("../{}/", "goals");
    let hits = git(&[
        "grep",
        "-nF",
        "-e",
        &repo_path,
        "-e",
        &link,
        "--",
        ".",
        ":!tests/tracked_ledger.rs",
    ]);
    assert!(
        hits.trim().is_empty(),
        "tracked files name a ledger inside the repository:\n{hits}"
    );
}
