//! Issue 1914: a worker does not start a base server, not even a throwaway one: auto mode has
//! refused such a probe. Where the server puts its socket is read from the code.
//!
//! The rules are read as the agent reads them: written by `write_rules` into a temporary share
//! folder, with every run of whitespace collapsed to one space so that line wrapping does not
//! matter.

use makiba::agents::{Role, rules_path, write_rules};

#[test]
fn the_worker_rules_say_not_to_start_a_base_server() {
    let share = tempfile::tempdir().unwrap();
    // SAFETY: this file has one test, and nothing else in its process reads the environment.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    write_rules(Role::Worker).unwrap();
    let text = std::fs::read_to_string(rules_path(Role::Worker)).unwrap();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let (_, rest) = text
        .split_once("## Checks ")
        .expect("the installed worker rules have no section \"Checks\"");
    let checks = rest.split(" ## ").next().unwrap();

    for phrase in [
        "Do not start a base server, not even a throwaway one with a `HOME` and a session name \
         of its own",
        "Learn where it goes by reading the code, not by running the server",
    ] {
        assert!(
            checks.contains(phrase),
            "the section \"Checks\" of the installed worker rules lacks {phrase:?}"
        );
    }
}
