//! Issue 923: an out-of-scope Major goes to the done report, not a fix commit
//! (docs/design/task-cut.md, section 5.2, third row).
//!
//! The worker rules, section "The review", bullet "After the test commit": a finding that asks for
//! a behaviour the declared test does not claim and does not need goes into the done report as a
//! proposed follow-up, not into the diff; a Blocker of that kind is a blocked report. The bullet
//! "After your last commit" fixes only what stays by it (Issue 1738).

use std::path::Path;

/// The file at `rel` in the repository, with every run of whitespace collapsed to one space, so
/// that line wrapping does not matter.
fn read(rel: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    let text =
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()));
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The part of `text` from `start` up to the first `end` after it (or the end of `text`).
fn between<'a>(what: &str, text: &'a str, start: &str, end: &str) -> &'a str {
    let at = text
        .find(start)
        .unwrap_or_else(|| panic!("{what} has no {start:?}"));
    let rest = &text[at + start.len()..];
    &rest[..rest.find(end).unwrap_or(rest.len())]
}

#[test]
fn an_out_of_scope_major_goes_to_the_done_report_not_a_fix_commit() {
    let rel = "roles/worker/rules.md";
    let text = read(rel);
    let review = between(rel, &text, "## The review", " ## ");
    for (start, phrases) in [
        (
            "- After the test commit, a review finding",
            &[
                "asks for a behaviour the declared test does not claim, and that the declared test does not need",
                "goes into your done report as a proposed follow-up, not into the diff",
                "a Blocker of that kind, or a declared test that itself needs a concern that should leave, is a `report` `blocked`",
            ][..],
        ),
        (
            "- After your last commit, before `report` `done`",
            &["Fix each Blocker or Major that stays by the bullet above in a new commit"][..],
        ),
    ] {
        let bullet = between(
            "the section \"The review\" of roles/worker/rules.md",
            review,
            start,
            " - ",
        );
        for phrase in phrases {
            assert!(
                bullet.contains(phrase),
                "the bullet {start:?} of roles/worker/rules.md does not send an out-of-scope \
                 Major to the done report: {phrase:?} is missing in {bullet:?}"
            );
        }
    }
}
