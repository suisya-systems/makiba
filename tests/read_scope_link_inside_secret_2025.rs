//! Issue 2025, diff review round 5: when a credential place is a folder (`~/credentials ->
//! ~/secrets`), a tool link to a file or a folder inside it reopens nothing.

use makiba::agents::read_scope::tools;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

/// Whether an entry of `list` reopens `path`.
fn holds(list: &[PathBuf], path: &Path) -> bool {
    list.iter().any(|e| path.starts_with(e))
}

#[test]
fn a_link_inside_a_credential_folder_reopens_nothing() {
    let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    let home = root.join("home");
    for d in ["secrets/sub", "bin", ".local/bin"] {
        std::fs::create_dir_all(home.join(d)).unwrap();
    }
    std::fs::write(home.join("secrets/key"), b"x").unwrap();
    std::fs::write(home.join("secrets/sub/k2"), b"x").unwrap();
    symlink(home.join("secrets"), home.join("credentials")).unwrap();
    symlink(home.join("secrets/key"), home.join("bin/tool")).unwrap();
    symlink(home.join("secrets/sub"), home.join(".local/bin/sub")).unwrap();

    let list = tools(&home);

    assert!(
        !holds(&list, &home.join("secrets/key")),
        "a file link inside the credential folder reopened it: {list:?}"
    );
    assert!(
        !holds(&list, &home.join("secrets/sub/k2")),
        "a folder link inside the credential folder reopened it: {list:?}"
    );
}
