//! Issue 540: a design names its cut (docs/design/task-cut.md, section 5.2, second and third
//! rows).
//!
//! The worker rules, section "The review", ask for a section Cut in the design, with the proposed
//! Issue texts of the slices that leave, and send a behaviour the declared test does not claim,
//! found after the test commit, to the done report as a proposed follow-up. The delegate skill's
//! item 7 of the brief points to those rules.

use std::path::Path;

/// The file at `rel` in the repository, with every run of whitespace collapsed to one space, so
/// that line wrapping does not matter.
fn read(rel: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    let text =
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()));
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The part of `text` from `start` up to the next second-level heading.
fn section<'a>(what: &str, text: &'a str, start: &str) -> &'a str {
    let at = text
        .find(start)
        .unwrap_or_else(|| panic!("{what} has no {start:?}"));
    let rest = &text[at + start.len()..];
    let end = rest.find(" ## ").unwrap_or(rest.len());
    &rest[..end]
}

fn assert_carries(what: &str, text: &str, phrases: &[&str]) {
    for phrase in phrases {
        assert!(
            text.contains(phrase),
            "{what} does not name the design's cut: {phrase:?} is missing"
        );
    }
}

#[test]
fn the_worker_rules_ask_the_design_for_a_section_cut() {
    let rel = "roles/worker/rules.md";
    let text = read(rel);
    let review = section(rel, &text, "## The review");
    assert_carries(
        "the section \"The review\" of roles/worker/rules.md",
        review,
        &[
            "The design has a section **Cut**: the concerns you found in the code, by the signals of a split",
            "either \"one slice\" with the reason, or the split",
            "for each other slice that leaves a proposed Issue text (followup kind, `Follow-up of #N`)",
            "the map of each item of #N's definition of done to the slice that carries it",
            "With a split, `report` `blocked` with the design and its proposed Issue texts before the test commit",
            "Build only your slice.",
        ],
    );
}

#[test]
fn the_worker_rules_send_an_unclaimed_behaviour_to_the_done_report() {
    let rel = "roles/worker/rules.md";
    let text = read(rel);
    let review = section(rel, &text, "## The review");
    assert_carries(
        "the section \"The review\" of roles/worker/rules.md",
        review,
        &[
            "After the test commit, a review finding or a CI failure that asks for a behaviour the declared test does not claim",
            "goes into your done report as a proposed follow-up, not into the diff",
            "A defect of what the task adds is fixed in place.",
            "Work that #N's definition of done names stays in the task once its pull request exists",
        ],
    );
}

#[test]
fn the_delegate_skill_item_7_points_to_the_cut() {
    let rel = "skills/delegate/SKILL.md";
    let text = read(rel);
    let item = section(
        rel,
        &text,
        " 7. When the branch is to declare an acceptance test",
    );
    let item = &item[..item.find(" 8. ").unwrap_or(item.len())];
    assert_carries(
        "item 7 of the brief in skills/delegate/SKILL.md",
        item,
        &[
            "The design before it names its cut: the worker rules, section \"The review\", ask for a section Cut",
            "the proposed Issue texts of the slices that leave",
            "a behaviour the declared test does not claim goes to the done report as a proposed follow-up",
        ],
    );
}
