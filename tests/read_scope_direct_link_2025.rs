//! Issue 2025, diff review round 1: a tool link in `~/.local/bin` or `~/bin` whose target is
//! itself a credential-named file reopens nothing.

use makiba::agents::read_scope::tools;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

/// Whether an entry of `list` reopens `path`.
fn holds(list: &[PathBuf], path: &Path) -> bool {
    list.iter().any(|e| path.starts_with(e))
}

#[test]
fn a_link_to_a_credential_file_reopens_nothing() {
    let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    let home = root.join("home");
    for d in [".cargo", "bin", ".local/bin"] {
        std::fs::create_dir_all(home.join(d)).unwrap();
    }
    std::fs::write(home.join(".cargo/credentials.toml"), b"x").unwrap();
    std::fs::write(home.join(".npmrc"), b"x").unwrap();
    symlink(home.join(".cargo/credentials.toml"), home.join("bin/c")).unwrap();
    symlink(home.join(".npmrc"), home.join(".local/bin/n")).unwrap();

    let list = tools(&home);

    assert!(
        !holds(&list, &home.join(".cargo/credentials.toml")),
        "a link to .cargo/credentials.toml reopened it: {list:?}"
    );
    assert!(
        !holds(&list, &home.join(".npmrc")),
        "a link to .npmrc reopened it: {list:?}"
    );
}
