//! Issue 2735: the secretary reads the default branch's files from the project's clone, which
//! `makibad` has just refreshed, and never with the GitHub CLI.
//!
//! - `skill-audit` and `goal-setup` call `mcp__makiba__project` first, end the turn and wait for
//!   its notice, which names the default branch and its commit or why it failed;
//! - every read is `git show <commit>:<path>` or `git ls-tree` at that commit;
//! - when it failed, nothing is read from the clone and the person is told the reason;
//! - the audit's list names the commit.

use std::path::Path;

fn skill(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("skills")
        .join(name)
        .join("SKILL.md");
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

#[test]
fn both_skills_read_the_clone_at_the_notices_commit() {
    for name in ["skill-audit", "goal-setup"] {
        let text = skill(name);
        for part in [
            "call mcp__makiba__project with the project's `slug` and `repo`",
            "end the turn and wait for its notice",
            "the default branch and its commit, or why it failed",
            "read nothing from the clone and tell the person the reason",
            "`git -C <clone> show <commit>:<path>`",
            "`git -C <clone> ls-tree",
            "`~/makiba-repos/<slug>`",
        ] {
            assert!(text.contains(part), "{name} lacks {part:?}");
        }
        let gh = text
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| word == "gh");
        assert!(!gh, "{name} still names gh");
    }
    assert!(
        skill("skill-audit").contains("then the commit the skills were read at"),
        "the audit's list does not name the commit"
    );
}
