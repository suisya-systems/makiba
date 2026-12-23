//! Issue 541: the secretary files the slices of an approved cut and keeps dependents in order
//! (docs/design/task-cut.md, sections 5.1, 5.4 and 5.5).
//!
//! - `skills/issue/SKILL.md`, section "Slices of a cut": a build Issue a design proposes is one
//!   slice and names its declared test's claim; a slice of #N is a followup with
//!   `Follow-up of #N`, #N gets a comment narrowing its definition of done to the first slice,
//!   which closes it; once the split is approved, every open Issue that depends on #N has its
//!   dependency lines rewritten to the slices it needs, from the Cut section's map.
//! - `skills/conveyor/SKILL.md`, section 2: a design's approved split is filed at once, and the
//!   belt takes it with `follow_ups` `inside`.
//! - `roles/secretary/rules.md`, section "Delegate": the secretary does not cut; it approves the
//!   cut with the design.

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
            "{what} does not say how the slices of a cut are filed: {phrase:?} is missing"
        );
    }
}

#[test]
fn the_issue_skill_files_each_slice_and_narrows_the_cut_issue() {
    let rel = "skills/issue/SKILL.md";
    let text = read(rel);
    let slices = section(rel, &text, "## Slices of a cut");
    assert_carries(
        "the section \"Slices of a cut\" of skills/issue/SKILL.md",
        slices,
        &[
            "You do not cut work: a design does, and you file what it proposes",
            "A build Issue proposed by a design is one slice: it names its declared test's claim",
            "A slice of #N that leaves its task is a followup with `Follow-up of #N`",
            "#N gets a comment narrowing its definition of done to the first slice",
            "the first slice's pull request closes #N",
        ],
    );
}

#[test]
fn the_issue_skill_rewrites_the_dependents_of_the_cut_issue() {
    let rel = "skills/issue/SKILL.md";
    let text = read(rel);
    let slices = section(rel, &text, "## Slices of a cut");
    assert_carries(
        "the section \"Slices of a cut\" of skills/issue/SKILL.md",
        slices,
        &[
            "When the split is approved, before the first slice's test commit is pushed, every open Issue that depends on #N has its dependency line rewritten to the slices it needs, from the Cut section's map",
            "keep #N only where the first slice is enough",
            "list every open Issue",
            "`mcp__makiba__issue`, `action` `list` with `depends_on`",
            "every dependency line (`Blocked by`, `Depends on`, `Requires`",
            "A dependent you cannot judge goes to the designer of #N as a question before the landing.",
        ],
    );
}

#[test]
fn the_conveyor_skill_files_an_approved_split_at_once() {
    let rel = "skills/conveyor/SKILL.md";
    let text = read(rel);
    let running = section(rel, &text, "## 2. While the range runs");
    assert_carries(
        "section 2 of skills/conveyor/SKILL.md",
        running,
        &[
            "A design's approved split is filed at once",
            "the belt takes each slice with `follow_ups` `inside`",
        ],
    );
}

#[test]
fn the_secretary_rules_approve_the_cut_with_the_design() {
    let rel = "roles/secretary/rules.md";
    let text = read(rel);
    let delegate = section(rel, &text, "## Delegate");
    assert_carries(
        "the section \"Delegate\" of roles/secretary/rules.md",
        delegate,
        &[
            "You do not cut a task: the worker who writes its design cuts its work",
            "you approve the cut with the design, in the same answer",
        ],
    );
}
