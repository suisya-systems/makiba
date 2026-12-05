//! Issue 810: a worker's rules name the form of `rm` that removes its leftovers. In a worker's
//! shell `rm` may be an alias of `rm -i`, which, with no answer, removes nothing and exits 0; so
//! the rules say `rm -f` for a file and `rm -rf` for a folder, by literal paths, and to list the
//! folder afterwards. Read from the rules as the worker reads them (`write_rules` into a share
//! folder of the test's own), not from the repository file.

use makiba::agents::{Role, rules_path, write_rules};

#[test]
fn the_installed_worker_rules_name_the_rm_forms_that_remove() {
    let share = tempfile::tempdir().unwrap();
    // SAFETY: this file's only test, which reads no other variable of the process.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    write_rules(Role::Worker).unwrap();
    let installed = std::fs::read_to_string(rules_path(Role::Worker)).unwrap();
    let text = installed.split_whitespace().collect::<Vec<_>>().join(" ");
    for phrase in [
        "`rm -f <path>` for a file",
        "`rm -rf <path>` for a folder, one literal path each",
        "`rm` may be `rm -i`",
        "removes nothing and still exits 0",
        "list the folder to see that each path is gone",
    ] {
        assert!(
            text.contains(phrase),
            "the worker's rules do not say {phrase:?}"
        );
    }
}
