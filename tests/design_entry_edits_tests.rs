//! Issue 863 (G2): Issue 843 lets the person's design-stage yes to a pending entry that names the
//! existing test files a design edits (`edits_tests`) pass the merge gate. The record is written
//! only when the secretary fills `edits_tests` as it adds the design entry, and only the person's
//! own yes (their key) counts. The rule lives in the secretary skills that write a design entry:
//! the escalation skill and the delegate skill (its `design_first` item). This test pins it there,
//! so that removing it from either file fails.

use std::path::Path;

/// What a skill that writes a design entry says: fill `edits_tests` with the existing test files
/// the design edits, each named word for word in the question's first line.
const FILL: [&str; 3] = [
    "`edits_tests`",
    "the existing test files the design edits",
    "word for word in the question's first line",
];

/// What the escalation skill says of the answer: an entry with `edits_tests` is answered by the
/// person in their own shell, since the gate reads only the person's yes (Issue 843).
const ANSWER: &str =
    "or an entry with `edits_tests`: ask the person to answer it in their own shell";

/// The file at `rel` in the repository, with every run of whitespace collapsed to one space, so
/// that line wrapping does not matter.
fn read(rel: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    let text =
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()));
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn assert_carries(rel: &str, phrases: &[&str]) {
    let text = read(rel);
    for phrase in phrases {
        assert!(
            text.contains(phrase),
            "{rel} does not say to fill `edits_tests` on a design entry: {phrase:?} is missing"
        );
    }
}

#[test]
fn the_escalation_skill_fills_edits_tests_on_a_design_entry() {
    assert_carries("skills/escalation/SKILL.md", &FILL);
}

#[test]
fn the_escalation_skill_has_the_person_answer_an_edits_tests_entry() {
    assert_carries("skills/escalation/SKILL.md", &[ANSWER]);
}

#[test]
fn the_delegate_skill_fills_edits_tests_on_a_design_entry() {
    assert_carries("skills/delegate/SKILL.md", &FILL);
}
