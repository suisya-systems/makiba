//! Issue 1102: the conveyor skill tells the secretary to draft the next range when 3 or fewer
//! candidates of the running range are left, how to read that count from `ranges[]`, when to read
//! it, and that the draft carries what the running range still holds (an approval replaces it).

use std::path::Path;

fn skill() -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/conveyor/SKILL.md");
    let text =
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()));
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The bullet of section 2 that names Issue 1102, whitespace collapsed.
fn bullet() -> String {
    let text = skill();
    let start = text
        .find("(Issue 1102)")
        .expect("the conveyor skill names no bullet for Issue 1102");
    let from = text[..start].rfind("- ").unwrap_or(0);
    let end = text[start..].find(" - ").map_or(text.len(), |e| start + e);
    text[from..end].to_string()
}

#[test]
fn the_skill_drafts_the_next_range_at_three_or_fewer_and_tells_the_person() {
    let b = bullet();
    for phrase in [
        "remaining candidates are 3 or fewer",
        "draft the next range's proposal",
        "before the range runs out",
        "tell the person",
        "makiba range approve <id>",
        "admitted and not yet dispatched",
    ] {
        assert!(b.contains(phrase), "missing {phrase:?} in: {b}");
    }
}

#[test]
fn the_skill_says_how_to_read_the_count_from_ranges() {
    let b = bullet();
    for phrase in [
        "mcp__makiba__status",
        "`items[]` with `place` `not_in`",
        "`admitted` true in `candidates[]`",
        "`places.not_in` counts the left-out ones too",
    ] {
        assert!(b.contains(phrase), "missing {phrase:?} in: {b}");
    }
}

#[test]
fn the_skill_reads_the_count_at_each_dispatch_and_close() {
    let b = bullet();
    for phrase in ["at each dispatch", "`report start`", "at each close"] {
        assert!(b.contains(phrase), "missing {phrase:?} in: {b}");
    }
}

#[test]
fn the_draft_carries_what_the_range_still_holds() {
    let b = bullet();
    for phrase in [
        "replaces the active range at once",
        "the draft takes every Issue the range still holds",
        "`waits_for`",
        "the follow-ups the range would take",
    ] {
        assert!(b.contains(phrase), "missing {phrase:?} in: {b}");
    }
}
