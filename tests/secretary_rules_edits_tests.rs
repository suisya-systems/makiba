//! Issue 887 (G9, follow-up of Issue 863): the secretary's rules point a design entry that edits
//! existing tests at the escalation skill's `edits_tests` instruction (Issue 843), so a secretary
//! that writes a design entry without loading the escalation or delegate skill still hears of it.
//!
//! The rule lives in text the secretary reads: `roles/secretary/rules.md`, installed by
//! `write_rules`. This test pins the pointer there, and that the instruction it points at is still
//! in `skills/escalation/SKILL.md`.

use makiba::agents::{Role, rules_path, write_rules};
use std::path::Path;

/// The file at `rel` in the repository, with every run of whitespace collapsed to one space, so
/// that line wrapping does not matter.
fn read(rel: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    let text =
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()));
    flat(&text)
}

fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The bullet or paragraph of `text` (split on its blank lines and its list items) that names
/// `edits_tests`.
fn edits_tests_line(text: &str) -> Option<String> {
    text.split("\n\n")
        .flat_map(|para| para.split("\n- "))
        .map(flat)
        .find(|line| line.contains("`edits_tests`"))
}

#[test]
fn the_secretary_rules_point_a_design_entry_at_edits_tests() {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("roles/secretary/rules.md");
    let text = std::fs::read_to_string(&p).unwrap();
    let line = edits_tests_line(&text)
        .expect("roles/secretary/rules.md does not mention `edits_tests` (Issue 843)");
    for phrase in [
        "design entry",
        "`stop_kind` `design`",
        "`makiba:escalation`",
        "their own shell",
    ] {
        assert!(
            line.contains(phrase),
            "the `edits_tests` line of roles/secretary/rules.md lacks {phrase:?}: {line}"
        );
    }
}

#[test]
fn the_installed_secretary_rules_carry_edits_tests() {
    let share = tempfile::tempdir().unwrap();
    // SAFETY: the other tests of this file read no environment variable of the process.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    write_rules(Role::Secretary).unwrap();
    let installed = std::fs::read_to_string(rules_path(Role::Secretary)).unwrap();
    assert!(
        flat(&installed).contains("`edits_tests`"),
        "the installed secretary rules do not mention `edits_tests`"
    );
}

#[test]
fn the_escalation_skill_holds_the_instruction_pointed_at() {
    let skill = read("skills/escalation/SKILL.md");
    assert!(
        skill.contains("add also `edits_tests`"),
        "skills/escalation/SKILL.md no longer holds the `edits_tests` instruction"
    );
}
