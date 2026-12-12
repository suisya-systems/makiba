//! Issue 2044, diff review round 7: the settings file holds paths as text, so a piece whose name is
//! not UTF-8 would be written with U+FFFD in place of its bytes, and could then name a credential
//! place the walk closed (a file whose name really holds U+FFFD). A piece whose path is not UTF-8
//! is left out instead.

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
fn a_piece_whose_name_is_not_utf8_is_left_out() {
    let home = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    let bin = home.join(".cargo/bin");
    touch(&bin.join("cargo"));
    // The credential place: a file whose name holds U+FFFD, the target of a credential link.
    let secret = bin.join("token\u{FFFD}");
    touch(&secret);
    std::fs::create_dir_all(home.join(".nvm")).unwrap();
    std::os::unix::fs::symlink(&secret, home.join(".nvm/credentials")).unwrap();
    // A sibling whose name is the bytes `token\xff`, which reads as `token\u{FFFD}` when lossy.
    let raw = bin.join(OsStr::from_bytes(b"token\xff"));
    if std::fs::write(&raw, b"x").is_err() {
        panic!(
            "this file system refuses a name that is not UTF-8: the case cannot be judged at {}",
            bin.display()
        );
    }
    let places: Vec<PathBuf> = vec![bin.clone(), home.join(".nvm")];
    let (kept, left) = read_scope::narrow(&places, read_scope::WALK_CAP);
    assert!(
        kept.iter().all(|k| k.to_str().is_some()),
        "a piece whose path is not UTF-8 is kept: {kept:?}"
    );
    assert!(
        left.iter().any(|(p, _)| *p == raw),
        "the piece whose name is not UTF-8 is not named left out: {left:?}"
    );
    assert!(
        kept.contains(&bin.join("cargo")),
        "the rest of .cargo/bin is not kept: {kept:?} {left:?}"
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
        !lists.may_read(&secret),
        "the credential place is readable through a lossy piece: {settings}"
    );
}
