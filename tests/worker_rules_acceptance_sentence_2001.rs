//! Issue 2001: makibad judges a test commit's declared tests before it pushes it (a declared test
//! that already passes there is not pushed, and the worker is told), so the worker's rules no
//! longer carry the warning of Issue 1964 that the declared paths cannot be changed afterwards.
//!
//! The rules are read as the agent reads them: written by `write_rules` into a temporary share
//! folder, with every run of whitespace collapsed to one space so that line wrapping does not
//! matter. They lack the warning, and still say that a kept test is never the proof.

use makiba::agents::{Role, rules_path, write_rules};

#[test]
fn the_worker_rules_no_longer_warn_that_declared_paths_cannot_change() {
    let share = tempfile::tempdir().unwrap();
    // SAFETY: this file has one test, and nothing else in its process reads the environment.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    write_rules(Role::Worker).unwrap();
    let text = std::fs::read_to_string(rules_path(Role::Worker)).unwrap();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for gone in [
        "declare a test that already passes there",
        "the declared paths cannot be changed afterwards",
    ] {
        assert!(
            !text.contains(gone),
            "the installed worker rules still say {gone:?}"
        );
    }
    assert!(
        text.contains("it is never the proof."),
        "the installed worker rules lost the sentence on kept tests"
    );
}
