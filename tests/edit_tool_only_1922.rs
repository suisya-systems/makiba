//! Issue 1922: a worker changes a tracked file, and an existing test above all, only with the edit
//! tools, never by a script run through Bash; an existing test only with the Edit tool, and only
//! once it may change it (the worker rules' **What you ask first**).
//!
//! The rule lives in the worker rules, which makibad compiles into its binary and writes out at
//! launch. This test reads them as written into a share folder, the text the agent reads.

use makiba::agents::{Role, rules_path, write_rules};

/// What the worker rules say, whitespace collapsed.
const PHRASES: [&str; 5] = [
    "This holds for every tracked file",
    "no `sed`, redirect, heredoc or other script run through Bash edits one",
    "An existing test changes only with the Edit tool",
    "only once you may change it (**What you ask first**)",
    // The question that gives the yes is the same as before.
    "Before you change an existing test, a file under `.github/`",
];

#[test]
fn the_installed_worker_rules_keep_scripts_off_tracked_files() {
    let share = tempfile::tempdir().unwrap();
    // SAFETY: this file's only test; nothing else of the process reads the variable meanwhile.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    write_rules(Role::Worker).unwrap();
    let text = std::fs::read_to_string(rules_path(Role::Worker)).unwrap();
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for phrase in PHRASES {
        assert!(
            flat.contains(phrase),
            "the installed worker rules miss {phrase:?}"
        );
    }
}
