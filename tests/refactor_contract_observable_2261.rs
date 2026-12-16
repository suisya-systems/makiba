//! Issue 2261: the Refactor-Only contract says what a reader counts as observable: a logged
//! `#[track_caller]` location is not behaviour, and a moved item's old path inside its crate need
//! not stay re-exported when the repository's own instructions say nothing outside builds against
//! the crate. Both the diff reader's prompt and the worker rule for the trailer say so.
//!
//! The prompt is the text a refactor-only diff round gives its reader (`diff_prompt`); the rules
//! are read as the agent reads them, written by `write_rules` into a temporary share folder. Every
//! run of whitespace is collapsed to one space so that line wrapping does not matter.

use makiba::agents::{Role, rules_path, write_rules};
use makiba::daemon::review::diff_prompt;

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
    ));
    for phrase in [
        "The `file:line` a log records for a call of a `#[track_caller]` function is not \
         observable behaviour",
        "a change that only moves such a call site, or routes calls through one \
         `#[track_caller]` function, changes no behaviour by that alone",
        "A moved or removed item's old path inside its own crate need not stay re-exported when \
         the repository's own instructions (its AGENTS.md or CLAUDE.md) state that nothing \
         outside the repository builds against that crate and no file of the repository still \
         names the old path",
        "otherwise a public path that is gone is a change a caller of a public item can observe",
        "List every change of behaviour you find as a [Blocker]",
        "`REFACTOR:`",
    ] {
        assert!(
            text.contains(phrase),
            "the refactor round's prompt lacks {phrase:?}"
        );
    }
    let plain = collapse(&diff_prompt(None, false, None, false));
    assert!(
        !plain.contains("#[track_caller]"),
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
    let section = rest.split(" ## ").next().unwrap();
    for phrase in [
        "The diff reader is told that a moved `#[track_caller]` call site's logged `file:line` is \
         not behaviour",
        "a moved or removed item's old path inside its crate need not stay re-exported when the \
         repository's own instructions (its AGENTS.md or CLAUDE.md) state that nothing outside \
         the repository builds against that crate and no file of the repository still names the \
         old path",
    ] {
        assert!(
            section.contains(phrase),
            "the section \"Test first\" of the installed worker rules lacks {phrase:?}"
        );
    }
}
