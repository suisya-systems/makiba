//! Issue 1807: makibad updates a branch itself when a wait for the entries ahead in the merge
//! queue ends, so no text the secretary reads (its rules, the skills the binary carries) still
//! tells it to call update once that wait has ended; the pull-request skill says makibad does it.

use makiba::agents::{Role, SKILLS, rules_path, write_rules};

/// Text with every run of white space made one space, lower case.
fn flat(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

const OLD: &str = "call update only once the notice that its wait has ended asks you to";

#[test]
fn no_text_the_secretary_reads_asks_it_to_update_after_the_wait() {
    let share = tempfile::tempdir().unwrap();
    // SAFETY: this file's only test; nothing else of the process reads the variable meanwhile.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    write_rules(Role::Secretary).unwrap();
    let rules = flat(&std::fs::read_to_string(rules_path(Role::Secretary)).unwrap());
    assert!(!rules.contains(OLD), "the secretary's rules name the step");
    let mut skill = None;
    for (path, body) in SKILLS {
        let text = flat(&String::from_utf8_lossy(body));
        assert!(!text.contains(OLD), "{path} names the step");
        if path.ends_with("pull-request/SKILL.md") {
            skill = Some(text);
        }
    }
    let skill = skill.expect("the binary carries the pull-request skill");
    let line = skill
        .split("- **\"makibad took ... out of the merge queue ...\"**")
        .nth(1)
        .expect("the skill has the bullet on makibad's dequeue notice");
    let line = line.split(" - **").next().unwrap_or_default();
    assert!(line.contains("do not call update"), "{line}");
    assert!(line.contains("makibad updates the branch itself"), "{line}");
}
