//! Issue 1793 (after Issue 1102): makibad drafts the next range itself when 3 or fewer admitted
//! candidates of the running range are left, so no rule or skill tells an agent to draft it or to
//! count for it any more; the conveyor skill says makibad drafts it and the secretary tells the
//! person, who approves it with their key.

use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// A file's text, whitespace collapsed.
fn collapsed(p: &Path) -> String {
    let text =
        std::fs::read_to_string(p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()));
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Every Markdown file under `dir`.
fn markdown(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let p = e.unwrap().path();
        if p.is_dir() {
            markdown(&p, out);
        } else if p.extension().is_some_and(|x| x == "md") {
            out.push(p);
        }
    }
}

/// The conveyor skill's bullet that names Issue 1793, whitespace collapsed.
fn bullet() -> String {
    let text = collapsed(&root().join("skills/conveyor/SKILL.md"));
    let start = text
        .find("(Issue 1793)")
        .expect("the conveyor skill names no bullet for Issue 1793");
    let from = text[..start].rfind("- ").unwrap_or(0);
    let end = text[start..].find(" - ").map_or(text.len(), |e| start + e);
    text[from..end].to_string()
}

#[test]
fn no_rule_or_skill_tells_an_agent_to_draft_the_next_range() {
    let mut files = Vec::new();
    markdown(&root().join("skills"), &mut files);
    markdown(&root().join("roles"), &mut files);
    assert!(!files.is_empty());
    for f in files {
        let text = collapsed(&f);
        for phrase in [
            "draft the next range's proposal",
            "remaining candidates are 3 or fewer",
            "Read it at the approval, at each dispatch",
            "(Issue 1102)",
        ] {
            assert!(
                !text.contains(phrase),
                "{} still names the moved step: {phrase:?}",
                f.display()
            );
        }
    }
}

#[test]
fn the_conveyor_says_makibad_drafts_it_and_the_secretary_tells_the_person() {
    let b = bullet();
    for phrase in [
        "`makibad` drafts the next range itself",
        "3 or fewer",
        "once per range",
        "tell the person",
        "makiba range approve <id>",
        "You do not draft it",
    ] {
        assert!(b.contains(phrase), "missing {phrase:?} in: {b}");
    }
}
