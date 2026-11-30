//! Issue 923: an out-of-scope Major goes to the done report, not a fix commit
//! (docs/design/task-cut.md, section 5.2, third row).
//!
//! The worker rules, section "The review", bullet "After your last commit": a Major that asks for
//! a behaviour the declared test does not claim and does not need goes into the done report as a
//! proposed follow-up, not into a fix commit; a Blocker of that kind stays a blocked report.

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
    let bullet = between(
        "the section \"The review\" of roles/worker/rules.md",
        review,
        "- After your last commit, before `report` `done`",
        " - ",
    );
    for phrase in [
        "A Major that asks for a behaviour the declared test does not claim and does not need is not fixed",
        "goes into your done report as a proposed follow-up, not into a fix commit",
        "a Blocker of that kind stays a `report` `blocked`",
    ] {
        assert!(
            bullet.contains(phrase),
            "the bullet \"After your last commit\" of roles/worker/rules.md does not send an \
             out-of-scope Major to the done report: {phrase:?} is missing in {bullet:?}"
        );
    }
}
