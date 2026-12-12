//! Issue 2044, diff review round 8: a whole tool place, not only a piece, may resolve to a path
//! that is not UTF-8, and the settings would write it with U+FFFD in place of its bytes, naming a
//! credential place the walk closed. Every kept path that is not UTF-8 is left out.

use makiba::agents::PRIVATE_PLACES;
use makiba::agents::read_scope::{self, Lists};
use serde_json::json;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"x").unwrap();
}

#[test]
fn a_whole_tool_place_whose_path_is_not_utf8_is_left_out() {
    let home = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    // The credential place: a folder whose name holds U+FFFD, the target of a credential link.
    let vault = home.join("tools\u{FFFD}");
    touch(&vault.join("secret"));
    std::fs::create_dir_all(home.join(".nvm")).unwrap();
    std::os::unix::fs::symlink(&vault, home.join(".nvm/credentials")).unwrap();
    // A tool place whose real path is the bytes `tools\xff`, which reads as `tools\u{FFFD}`.
    let raw = home.join(OsStr::from_bytes(b"tools\xff"));
    if std::fs::create_dir_all(&raw).is_err() {
        panic!(
            "this file system refuses a name that is not UTF-8: the case cannot be judged at {}",
            home.display()
        );
    }
    touch(&raw.join("tool"));
    touch(&home.join(".cargo/bin/cargo"));
    let places: Vec<PathBuf> = vec![raw.clone(), home.join(".nvm"), home.join(".cargo/bin")];
    let (kept, left) = read_scope::narrow(&places, read_scope::WALK_CAP);
    assert!(
        kept.iter().all(|k| k.to_str().is_some()),
        "a tool place whose path is not UTF-8 is kept: {kept:?}"
    );
    assert!(
        left.iter().any(|(p, _)| *p == raw),
        "the tool place whose path is not UTF-8 is not named left out: {left:?}"
    );
    assert!(
        kept.contains(&home.join(".cargo/bin")),
        ".cargo/bin is not kept: {kept:?} {left:?}"
    );

    // As the settings file holds them (text), the lists do not reach the secret.
    let mut deny: Vec<String> = vec!["~".into()];
    deny.extend(PRIVATE_PLACES.iter().map(|p| p.to_string()));
    let scope = read_scope::allowed(&[], &kept, &deny, &home, Path::new(read_scope::MOUNT_ROOT));
    let settings = json!({"sandbox": {"filesystem": {
        "allowRead": scope.kept.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        "denyRead": deny,
    }}});
    let lists = Lists::of(&settings, &home);
    assert!(
        !lists.may_read(&vault.join("secret")),
        "the credential place is readable through a lossy tool place: {settings}"
    );
}
