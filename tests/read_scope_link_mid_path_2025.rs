//! Issue 2025, diff review round 3: a tool link whose path goes through a credential-named link
//! in its middle (`~/bin/tool -> ~/credentials/tool`, `~/credentials -> ~/secrets`) reopens
//! nothing, for a file target and a folder target.

use makiba::agents::read_scope::tools;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

/// Whether an entry of `list` reopens `path`.
fn holds(list: &[PathBuf], path: &Path) -> bool {
    list.iter().any(|e| path.starts_with(e))
}

#[test]
fn a_link_through_a_credential_named_link_mid_path_reopens_nothing() {
    let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    let home = root.join("home");
    for d in ["secrets/kit", "vault/sub", "bin", ".local/bin"] {
        std::fs::create_dir_all(home.join(d)).unwrap();
    }
    // A file target, the credential-named link in the middle of an absolute path.
    std::fs::write(home.join("secrets/tool"), b"x").unwrap();
    std::fs::write(home.join("secrets/key"), b"x").unwrap();
    symlink(home.join("secrets"), home.join("credentials")).unwrap();
    symlink(home.join("credentials/tool"), home.join("bin/tool")).unwrap();
    // A folder target, the credential-named link in the middle of a relative path.
    std::fs::write(home.join("vault/sub/key"), b"x").unwrap();
    symlink("vault", home.join(".netrc")).unwrap();
    symlink("../../.netrc/sub", home.join(".local/bin/v")).unwrap();

    let list = tools(&home);

    assert!(
        !holds(&list, &home.join("secrets/key")),
        "a file link through credentials/ reopened its folder: {list:?}"
    );
    assert!(
        !holds(&list, &home.join("secrets/tool")),
        "a file link through credentials/ reopened its target: {list:?}"
    );
    assert!(
        !holds(&list, &home.join("vault/sub/key")),
        "a folder link through .netrc/ reopened its folder: {list:?}"
    );
}
