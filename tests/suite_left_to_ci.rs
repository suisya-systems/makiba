//! Issue 837 (G2): CI at the final head stands in for the full suite; no task waits on a local run.
//!
//! CI's `tests` job runs the whole suite at every head that is not a test commit alone
//! (docs/design/test-commit-scoped-ci.md 3.2), and `real-base` runs it again on the real base.
//! Workers were told to run the full suite once per task at their final head, and queued for the
//! full-suite grant (Issue 667) while their pull requests sat with CI passed. The owner decided that
//! a passing CI at the final head stands in for it. This test reads makiba's own texts only: the
//! delegate skill's guidance on the brief, the conveyor skill's guidance on the brief head, and the
//! worker rules, which keep the `suite` tool for a worker with a reason of its own.

use std::path::Path;

/// The owner's sentence for a brief head (Issue 837, the owner's comment of 2026-11-30).
const BRIEF_HEAD_SENTENCE: &str = "CI at your final head runs the whole suite and stands in for it; do not run the full suite locally.";

/// What the delegate skill's guidance on the brief says a worker's own check runs.
const DELEGATE_SAYS: [&str; 3] = [
    "only the targets the task touches",
    "CI at the final head runs the whole suite and stands in for it",
    "does not run the full suite locally",
];

/// The old step 3: the brief had the worker run the suite.
const DELEGATE_NO_LONGER_SAYS: &str = "the worker runs the suite with";

/// The old range brief head: no text of makiba's proposes it again.
const OLD_HEAD: &str = "full suite once per task";

fn read(rel: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// The section of `rel` that starts with the heading line `heading`, up to the next heading of
/// level two, with every run of whitespace collapsed to one space, so that line wrapping does not
/// matter.
fn section(rel: &str, heading: &str) -> String {
    let text = read(rel);
    let start = text
        .find(&format!("\n{heading}\n"))
        .unwrap_or_else(|| panic!("{rel} has no section {heading:?}"));
    let end = text[start + 1..]
        .find("\n## ")
        .map_or(text.len(), |i| start + 1 + i);
    text[start..end]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Every file under `dir` (relative to the crate), recursively.
fn files_under(dir: &str) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let mut todo = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join(dir)];
    while let Some(d) = todo.pop() {
        for entry in std::fs::read_dir(&d).unwrap_or_else(|e| panic!("{}: {e}", d.display())) {
            let path = entry.expect("a directory entry").path();
            if path.is_dir() {
                todo.push(path);
            } else {
                out.push(path);
            }
        }
    }
    out
}

#[test]
fn the_delegate_brief_leaves_the_whole_suite_to_ci() {
    let brief = section("skills/delegate/SKILL.md", "## The brief");
    for phrase in DELEGATE_SAYS {
        assert!(
            brief.contains(phrase),
            "the delegate skill's guidance on the brief does not say {phrase:?}"
        );
    }
    assert!(
        !brief.contains(DELEGATE_NO_LONGER_SAYS),
        "the delegate skill's guidance on the brief still has the worker run the suite"
    );
}

#[test]
fn the_conveyor_brief_head_carries_the_owners_sentence() {
    let drafting = section("skills/conveyor/SKILL.md", "## 1. Drafting the range");
    assert!(
        drafting.contains(BRIEF_HEAD_SENTENCE),
        "the conveyor skill's guidance on the brief head does not carry {BRIEF_HEAD_SENTENCE:?}"
    );
}

#[test]
fn no_text_asks_for_the_full_suite_once_per_task() {
    for dir in ["skills", "roles", "docs"] {
        for path in files_under(dir) {
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let text = text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
            assert!(
                !text.contains(OLD_HEAD),
                "{} still asks for the full suite once per task",
                path.display()
            );
        }
    }
}

#[test]
fn the_worker_rules_keep_the_suite_tool() {
    let rules = read("roles/worker/rules.md");
    assert!(
        rules.contains("call `suite` with state `ask`"),
        "roles/worker/rules.md no longer names the suite tool (Issue 667 keeps it)"
    );
}
