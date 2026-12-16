//! Issue 2261: the Refactor-Only contract says what a reader counts as observable, in words that
//! hold for any repository: a change that only moves where a log records its source location is
//! not behaviour by that alone, and in a repository whose own instructions say nothing outside it
//! builds against its code, a moved item's old internal path need not stay re-exported. Both the
//! diff reader's prompt and the worker rule for the trailer say so.
//!
//! The prompt is the text a refactor-only diff round gives its reader (`diff_prompt`); the rules
//! are read as the agent reads them, written by `write_rules` into a temporary share folder. Every
//! run of whitespace is collapsed to one space so that line wrapping does not matter.

use makiba::agents::{Role, rules_path, write_rules};
use makiba::daemon::review::diff_prompt;

/// The two statements, as both the prompt and the rules carry them.
const STATEMENTS: [&str; 3] = [
    "a change that only moves where a log records its source location (file and line), such as a \
     moved call site or calls routed through one function that reports its caller (Rust \
     `#[track_caller]` and the like), is not observable behaviour by that alone; what the log \
     line says besides the location still counts",
    "in a repository whose own instructions (AGENTS.md or CLAUDE.md) state that nothing outside \
     it builds against its code, a moved item's old internal path need not stay re-exported",
    "as long as no file of the repository still names the old path",
];

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn the_refactor_round_prompt_says_what_counts_as_observable() {
    let text = collapse(&diff_prompt(
        None,
        false,
        Some("f is written otherwise"),
        false,
    ))
    .to_lowercase();
    for phrase in STATEMENTS.iter().map(|s| s.to_lowercase()).chain(
        [
            "list every change of behaviour you find as a [blocker]",
            "`refactor:`",
        ]
        .map(String::from),
    ) {
        assert!(
            text.contains(&phrase),
            "the refactor round's prompt lacks {phrase:?}"
        );
    }
    let plain = collapse(&diff_prompt(None, false, None, false));
    assert!(
        !plain.contains("source location"),
        "a round with no refactor claim names the contract: {plain}"
    );
}

#[test]
fn the_worker_rules_say_what_the_reader_counts_as_observable() {
    let share = tempfile::tempdir().unwrap();
    // SAFETY: only this test of the file reads the environment.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    write_rules(Role::Worker).unwrap();
    let text = collapse(&std::fs::read_to_string(rules_path(Role::Worker)).unwrap());
    let (_, rest) = text
        .split_once("## Test first ")
        .expect("the installed worker rules have no section \"Test first\"");
    let section = rest.split(" ## ").next().unwrap().to_lowercase();
    for phrase in STATEMENTS
        .iter()
        .map(|s| s.to_lowercase())
        .chain(["the diff reader is told that".to_string()])
    {
        assert!(
            section.contains(&phrase),
            "the section \"Test first\" of the installed worker rules lacks {phrase:?}"
        );
    }
}
