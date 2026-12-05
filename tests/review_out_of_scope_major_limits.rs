//! Issue 936: the limits of the out-of-scope Major rule (Follow-up of Issue 923).
//!
//! The worker rules, section "The review", bullet "After your last commit": a Major that asks for
//! a behaviour the declared test does not claim and does not need is not fixed, unless it is a
//! defect of what the task adds or work that #N's definition of done names; both stay, as the
//! bullet "After the test commit" says. tests/review_out_of_scope_major.rs pins the rule itself;
//! this test pins its two limits, and the text of the bullet they point to.
//!
//! The rules are read as the agent reads them: written by `write_rules` into a temporary share
//! folder, with every run of whitespace collapsed to one space so that line wrapping does not
//! matter.

use makiba::agents::{Role, rules_path, write_rules};

/// The part of `text` from `start` up to the first `end` after it (or the end of `text`).
fn between<'a>(what: &str, text: &'a str, start: &str, end: &str) -> &'a str {
    let at = text
        .find(start)
        .unwrap_or_else(|| panic!("{what} has no {start:?}"));
    let rest = &text[at + start.len()..];
    &rest[..rest.find(end).unwrap_or(rest.len())]
}

fn assert_bullet_carries(review: &str, opening: &str, phrases: &[&str]) {
    let bullet = between(
        "the section \"The review\" of the installed worker rules",
        review,
        opening,
        " - ",
    );
    for phrase in phrases {
        assert!(
            bullet.contains(phrase),
            "the bullet {opening:?} of the installed worker rules lost a limit of the \
             out-of-scope Major rule: {phrase:?} is missing in {bullet:?}"
        );
    }
}

#[test]
fn an_out_of_scope_major_keeps_its_two_limits() {
    let share = tempfile::tempdir().unwrap();
    // SAFETY: this file has one test, and nothing else in its process reads the environment.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    write_rules(Role::Worker).unwrap();
    let text = std::fs::read_to_string(rules_path(Role::Worker)).unwrap();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let review = between("the installed worker rules", &text, "## The review", " ## ");

    // The two limits stay attached to the out-of-scope Major, and say that both stay.
    assert_bullet_carries(
        review,
        "- After your last commit, before `report` `done`",
        &[
            "is not fixed, unless it is a defect of what the task adds or work that #N's \
           definition of done names (both stay, as the bullet above says)",
        ],
    );
    // The bullet the limits point to still says both stay.
    assert_bullet_carries(
        review,
        "- After the test commit, a review finding",
        &[
            "A defect of what the task adds is fixed in place",
            "Work that #N's definition of done names stays in the task",
        ],
    );
}
