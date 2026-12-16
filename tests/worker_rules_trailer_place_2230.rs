//! Issue 2230: the worker rules say where the `Refactor-Only:` and `Acceptance-Test:` lines
//! stand: in the message's last paragraph, with the other trailers and no blank line between
//! them, where git reads trailers; and how to check it.
//!
//! The rules are read as the agent reads them: written by `write_rules` into a temporary share
//! folder, with every run of whitespace collapsed to one space so that line wrapping does not
//! matter.

use makiba::agents::{Role, rules_path, write_rules};

#[test]
fn the_worker_rules_say_where_the_trailer_stands() {
    let share = tempfile::tempdir().unwrap();
    // SAFETY: this file has one test, and nothing else in its process reads the environment.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    write_rules(Role::Worker).unwrap();
    let text = std::fs::read_to_string(rules_path(Role::Worker)).unwrap();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let (_, rest) = text
        .split_once("## Test first ")
        .expect("the installed worker rules have no section \"Test first\"");
    let section = rest.split(" ## ").next().unwrap();

    for phrase in [
        "Git reads trailers only from a message's last paragraph: put each such line there, with \
         the other trailers and no blank line between them",
        "`Refactor-Only: <what is restructured and why behaviour is unchanged>` in its message's \
         last paragraph, with the other trailers and no blank line between them",
        "`git log -1 --format='%(trailers)'`",
    ] {
        assert!(
            section.contains(phrase),
            "the section \"Test first\" of the installed worker rules lacks {phrase:?}"
        );
    }
}
