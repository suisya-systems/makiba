//! Issue 2025, diff review round 2: a tool link that goes through a credential-named link
//! (`~/bin/tool -> ~/.npmrc -> ~/private/token`) reopens nothing, though the chain's end has a
//! plain name.

use makiba::agents::read_scope::tools;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

/// Whether an entry of `list` reopens `path`.
fn holds(list: &[PathBuf], path: &Path) -> bool {
    list.iter().any(|e| path.starts_with(e))
}

#[test]
fn a_link_through_a_credential_named_link_reopens_nothing() {
    let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    let home = root.join("home");
    for d in ["private", "secrets", "bin", ".local/bin"] {
        std::fs::create_dir_all(home.join(d)).unwrap();
    }
    // An absolute chain to a file.
    std::fs::write(home.join("private/token"), b"x").unwrap();
    symlink(home.join("private/token"), home.join(".npmrc")).unwrap();
    symlink(home.join(".npmrc"), home.join("bin/tool")).unwrap();
    // A relative chain to a folder.
    std::fs::write(home.join("secrets/key"), b"x").unwrap();
    symlink("secrets", home.join("credentials")).unwrap();
    symlink("../../credentials", home.join(".local/bin/c")).unwrap();

    let list = tools(&home);

    assert!(
        !holds(&list, &home.join("private/token")),
        "a link through .npmrc reopened its end: {list:?}"
    );
    assert!(
        !holds(&list, &home.join("secrets/key")),
        "a link through credentials reopened its end: {list:?}"
    );
}
