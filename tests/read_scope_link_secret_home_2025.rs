//! Issue 2025, diff review round 4: a credential file that lives under a plain name, reached from
//! a credential-named place (`~/.npmrc -> ~/private/token`, the dotfile-manager layout), is never
//! exposed through a tool link into its folder, whether or not another tool link goes through the
//! credential-named place.

use makiba::agents::read_scope::tools;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

/// Whether an entry of `list` reopens `path`.
fn holds(list: &[PathBuf], path: &Path) -> bool {
    list.iter().any(|e| path.starts_with(e))
}

/// A home whose `.npmrc` and `.cargo/credentials.toml` are links to plain-named files in
/// `private/` and `dots/`, with a tool link to a file beside each, a folder link to each folder,
/// and, when `through` holds, a tool link through `.npmrc` too.
fn home_with(through: bool) -> (PathBuf, Vec<PathBuf>) {
    let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    let home = root.join("home");
    for d in ["private", "dots/cargo", ".cargo", "bin", ".local/bin"] {
        std::fs::create_dir_all(home.join(d)).unwrap();
    }
    for f in [
        "private/token",
        "private/tool",
        "dots/cargo/creds",
        "dots/cargo/tool",
    ] {
        std::fs::write(home.join(f), b"x").unwrap();
    }
    symlink(home.join("private/token"), home.join(".npmrc")).unwrap();
    symlink(
        home.join("dots/cargo/creds"),
        home.join(".cargo/credentials.toml"),
    )
    .unwrap();
    symlink(home.join("private/tool"), home.join("bin/tool")).unwrap();
    symlink(home.join("dots/cargo/tool"), home.join(".local/bin/ctool")).unwrap();
    symlink(home.join("private"), home.join("bin/pdir")).unwrap();
    symlink(home.join("dots"), home.join("bin/ddir")).unwrap();
    if through {
        symlink(home.join(".npmrc"), home.join("bin/c")).unwrap();
    }
    let list = tools(&home);
    (home, list)
}

#[test]
fn a_credential_file_under_a_plain_name_is_never_exposed_through_a_tool_link() {
    for through in [false, true] {
        let (home, list) = home_with(through);
        for secret in ["private/token", "dots/cargo/creds"] {
            assert!(
                !holds(&list, &home.join(secret)),
                "{secret} exposed (link through .npmrc: {through}): {list:?}"
            );
        }
        // The tool files themselves stay reopened, alone.
        assert!(holds(&list, &home.join("private/tool")), "{list:?}");
        assert!(holds(&list, &home.join("dots/cargo/tool")), "{list:?}");
    }
}
