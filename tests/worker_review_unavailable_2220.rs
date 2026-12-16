//! Issue 2220 (G3): since Issue 2214, makibad's `review` tool can answer verdict `unavailable`
//! (the reader was still at capacity after the round's retries, and the round was not counted).
//! The worker rules, as the worker reads them, say what to do then: the round was not spent; call
//! `review` again once, later in the turn; and only a second `unavailable` is reported blocked,
//! with its reason. The rule's text is read where the agent reads it (`write_rules` into a
//! temporary share folder), with whitespace collapsed so line wrapping does not matter.

use makiba::agents::{Role, rules_path, write_rules};

fn installed_worker_rules() -> String {
    let share = tempfile::tempdir().unwrap();
    // SAFETY: this file's only test sets the variable before any read of it.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    write_rules(Role::Worker).unwrap();
    let text = std::fs::read_to_string(rules_path(Role::Worker)).unwrap();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn the_worker_rules_say_what_to_do_with_a_review_answered_unavailable() {
    let rules = installed_worker_rules();
    let start = rules
        .find("- `unavailable`:")
        .expect("the worker rules have no bullet for a review answered `unavailable`");
    let review = rules.find("## The review").expect("no section The review");
    let blocked = rules.find("## Blocked").expect("no section Blocked");
    assert!(
        review < start && start < blocked,
        "the `unavailable` bullet is not in the section The review"
    );
    let rest = &rules[start + 2..];
    let bullet = &rest[..rest.find(" - ").unwrap_or(rest.len())];
    for phrase in [
        "the round was not counted",
        "it spent none of your rounds",
        "call `review` again once, later in the turn",
        "only if that call is also `unavailable`, `report` `blocked` with its `reason`",
    ] {
        assert!(
            bullet.contains(phrase),
            "the `unavailable` bullet lacks {phrase:?}: {bullet}"
        );
    }
}
