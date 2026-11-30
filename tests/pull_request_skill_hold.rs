//! Issue 870: the pull-request skill says how the secretary uses `hold` and `lift` (Issue 844,
//! docs/design/auto-merge.md section 4) and that makibad's "asked for ... itself" notice asks
//! nothing of the secretary.
//!
//! The skill text is read from `skills/pull-request/SKILL.md`; the section is the one whose
//! heading names makibad's own merge request.

use std::path::Path;

fn skill() -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/pull-request/SKILL.md");
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// The text of the `## ` section whose heading contains `needle`, up to the next `## ` heading.
fn section(text: &str, needle: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for line in text.lines() {
        if line.starts_with("## ") {
            inside = line.contains(needle);
        }
        if inside {
            out.push_str(line);
            out.push('\n');
        }
    }
    assert!(
        !out.is_empty(),
        "skills/pull-request/SKILL.md has no `## ` section whose heading contains {needle:?}"
    );
    out
}

fn the_section() -> String {
    section(&skill(), "makibad's own merge request")
}

fn assert_has(text: &str, phrase: &str, why: &str) {
    assert!(
        text.contains(phrase),
        "the section on makibad's own merge request lacks {phrase:?} ({why}):\n{text}"
    );
}

#[test]
fn the_section_names_the_set_time_and_the_design() {
    let s = the_section();
    assert_has(&s, "MAKIBA_AUTO_MERGE_AFTER_MS", "the set time");
    assert_has(&s, "15 minutes", "the default set time");
    assert_has(&s, "docs/design/auto-merge.md", "the design");
}

#[test]
fn the_asked_itself_notice_asks_nothing_of_the_secretary() {
    let s = the_section();
    assert_has(
        &s,
        "\"makibad asked for the merge of <repo>#<pr> at <head> itself",
        "the notice as makibad writes it",
    );
    assert_has(&s, "asks nothing of you", "the notice asks nothing");
    assert_has(
        &s,
        "not call merge for that head",
        "no second request of that head",
    );
}

#[test]
fn the_section_says_when_to_hold() {
    let s = the_section();
    assert_has(&s, "`action` `hold`", "the hold action");
    assert_has(&s, "`reason`", "a hold needs a reason");
    assert_has(&s, "land first", "a hold is for landing another one first");
    assert_has(
        &s,
        "before the set time ends",
        "a hold after makibad asked comes too late",
    );
    assert_has(
        &s,
        "stops only makibad's own request",
        "a hold does not stop the secretary's request",
    );
    assert_has(
        &s,
        "any head recorded after it",
        "a hold ends by itself at a new head",
    );
}

#[test]
fn the_section_says_when_to_lift() {
    let s = the_section();
    assert_has(&s, "`action` `lift`", "the lift action");
    assert_has(&s, "landing notice", "lift once the other one landed");
    assert_has(
        &s,
        "set time starts again at the lift",
        "the wait starts again at a lift",
    );
}
