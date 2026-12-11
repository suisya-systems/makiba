//! Issue 1907: auto mode refused one Bash call of a worker that joined a test run, a size count of
//! built executables and a search of a manifest, and nothing in it ran. The worker's rules say to
//! give a test run a call of its own. Read from the rules as the worker reads them (`write_rules`
//! into a share folder of the test's own), not from the repository file.

use makiba::agents::{Role, rules_path, write_rules};

#[test]
fn the_installed_worker_rules_give_a_test_run_a_call_of_its_own() {
    let share = tempfile::tempdir().unwrap();
    // SAFETY: this file's only test, which reads no other variable of the process.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    write_rules(Role::Worker).unwrap();
    let installed = std::fs::read_to_string(rules_path(Role::Worker)).unwrap();
    let text = installed.split_whitespace().collect::<Vec<_>>().join(" ");
    let sentence = "Give each test run a Bash call of its own: join no other check, count or \
                    search to it (only what sets up its shell, such as `cd` or `unset`, goes with \
                    it).";
    assert!(
        text.contains(sentence),
        "the worker's rules do not say {sentence:?}"
    );
}
