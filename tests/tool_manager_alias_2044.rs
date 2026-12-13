//! Issue 2044: a manager's own folder keeps its kind when another tool location is an alias of
//! it. With `~/.volta/bin` -> `~/.nvm`, `~/.nvm` is still reopened as nvm's parts, not listed as
//! a bin folder (which its version's `bin` would then leave out whole).

use makiba::agents::read_scope;
use std::path::{Path, PathBuf};

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"x").unwrap();
}

/// A new folder, by its real path.
fn new_dir() -> PathBuf {
    std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap()
}

#[test]
fn a_manager_aliased_by_another_bin_part_keeps_its_parts() {
    let home = new_dir();
    for f in [".nvm/nvm.sh", ".nvm/versions/node/v1/bin/node"] {
        touch(&home.join(f));
    }
    std::fs::create_dir_all(home.join(".volta")).unwrap();
    std::os::unix::fs::symlink(home.join(".nvm"), home.join(".volta/bin")).unwrap();
    for (who, kept) in [
        ("a worker", read_scope::reads(&home, &["node"], &[]).0),
        ("the curator", read_scope::tools(&home)),
    ] {
        for want in [".nvm/nvm.sh", ".nvm/versions/node/v1/bin"] {
            assert!(
                kept.contains(&home.join(want)),
                "{who}: ~/{want} is not reopened: {kept:?}"
            );
        }
        assert!(
            !kept.contains(&home.join(".nvm")),
            "{who}: ~/.nvm is reopened whole: {kept:?}"
        );
    }
}

/// Two managers' folders that are one place: `~/.nvm` is still reopened as nvm's parts.
#[test]
fn a_manager_aliased_by_another_manager_keeps_its_parts() {
    let home = new_dir();
    for f in [".nvm/nvm.sh", ".nvm/versions/node/v1/bin/node"] {
        touch(&home.join(f));
    }
    std::os::unix::fs::symlink(home.join(".nvm"), home.join(".volta")).unwrap();
    for (who, kept) in [
        ("a worker", read_scope::reads(&home, &["node"], &[]).0),
        ("the curator", read_scope::tools(&home)),
    ] {
        for want in [".nvm/nvm.sh", ".nvm/versions/node/v1/bin"] {
            assert!(
                kept.contains(&home.join(want)),
                "{who}: ~/{want} is not reopened: {kept:?}"
            );
        }
        assert!(
            !kept.contains(&home.join(".nvm")),
            "{who}: ~/.nvm is reopened whole: {kept:?}"
        );
    }
}
