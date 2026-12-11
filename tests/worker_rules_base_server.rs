//! Issue 1914: auto mode refused a worker's one call that started and stopped a throwaway base
//! server to see where its socket goes; so the worker's rules say not to start one. Read from the
//! rules as the worker reads them (`write_rules` into a share folder of the test's own), not from
//! the repository file.

use makiba::agents::{Role, rules_path, write_rules};

#[test]
fn the_installed_worker_rules_say_not_to_start_a_base_server() {
    let share = tempfile::tempdir().unwrap();
    // SAFETY: this file's only test, which reads no other variable of the process.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    write_rules(Role::Worker).unwrap();
    let installed = std::fs::read_to_string(rules_path(Role::Worker)).unwrap();
    let text = installed.split_whitespace().collect::<Vec<_>>().join(" ");
    for phrase in [
        "Do not start a base server (`herdr-core`)",
        "not even a throwaway one with a `HOME` and a session name of its own",
        "Learn where it goes by reading the code, not by running the server",
    ] {
        assert!(
            text.contains(phrase),
            "the worker's rules do not say {phrase:?}"
        );
    }
}
