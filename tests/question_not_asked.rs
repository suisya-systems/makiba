//! Issue 1544 (G2): a question that changes nothing the person would notice is not put to them.
//!
//! The rule lives in text the agents read: the escalation skill (the rule, what is still asked,
//! the one case of a changed word, and examples), the secretary's rules (a pointer to it) and the
//! worker's rules. The text is read as `makibad` installs it, from a share folder of the test's
//! own.

use makiba::agents::{Role, place_skills, plugin_dir, rules_path, write_rules};
use std::path::Path;

/// The file at `path` with every run of whitespace collapsed to one space, so that line wrapping
/// does not matter.
fn flat(path: &Path) -> String {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn assert_carries(what: &str, text: &str, phrases: &[&str]) {
    for phrase in phrases {
        assert!(text.contains(phrase), "{what} does not carry {phrase:?}");
    }
}

#[test]
fn the_installed_text_says_which_question_is_not_asked() {
    let share = tempfile::tempdir().unwrap();
    // SAFETY: this is the only test of this file, and no other thread reads the environment yet.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    write_rules(Role::Secretary).unwrap();
    write_rules(Role::Worker).unwrap();
    place_skills().unwrap();

    let skill = flat(&plugin_dir().join("skills/escalation/SKILL.md"));
    let section = skill
        .split_once("## A question that is not asked")
        .expect("the escalation skill has no section \"A question that is not asked\"")
        .1;
    let section = section.split(" ## ").next().unwrap();

    assert_carries(
        "the rule",
        section,
        &[
            "what the person would notice after a yes and after a no",
            "When they would notice no difference, add no entry",
            "tell the person in one line what you chose",
            "When you are not sure, ask",
        ],
    );
    assert_carries(
        "what is still asked",
        section,
        &[
            "Ask as today, whatever yes and no lead to",
            "edits an existing test",
            "a merge despite a warning",
            "a step auto mode refused",
            "a key, a hook, the merge gate, the acceptance checker, the sandbox, a deny rule or \
             a network host",
            "loosens any rule",
            "removes or abandons work or history",
            "a design the task waits for a yes to",
            "a yes that a rule or `makibad` requires",
            "changes what was approved, except as below",
            "An entry `makibad` wrote itself goes to the person as today",
        ],
    );
    assert_carries(
        "the case of a changed word",
        section,
        &[
            "A changed word the person reads is a difference they notice, and is asked, unless \
             all of these hold",
            "approved for this task and is not on the base branch yet",
            "an existing check refuses it",
            "states the same facts",
            "nothing added, dropped, made stronger or weaker",
            "no number, name, command, button or answer changed",
            "the languages still say the same as each other",
            "also where a brief calls such words the owner's",
            "tell the person the old and the new word",
        ],
    );
    assert_carries(
        "the examples",
        section,
        &[
            "Not asked:",
            "uses a word an existing test forbids",
            "which of two names a function nobody reads gets",
            "Asked:",
            "a name added to a list inside an existing test",
            "deleting a superseded local branch",
            "rewording a word already landed",
            "closing a landed run over a Blocker as completed",
            "this was not tested",
        ],
    );

    assert_carries(
        "the secretary's rules",
        &flat(&rules_path(Role::Secretary)),
        &[
            "changes nothing the person would notice is not put to them",
            "A question that is not asked",
        ],
    );
    assert_carries(
        "the worker's rules",
        &flat(&rules_path(Role::Worker)),
        &[
            "changes nothing the person would notice, and that no rule or brief tells you to \
             stop on, is not a question",
            "name it in your done report",
            "Where a rule or a brief says to stop, or the choice changes what was approved",
            "the secretary decides whether it reaches the person",
        ],
    );
}
