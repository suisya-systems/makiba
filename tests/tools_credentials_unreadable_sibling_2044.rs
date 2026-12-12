//! Issue 2044, diff review round 5: a folder that cannot be read does not end the walk of its tool
//! place. The readable folders beside it are still read, so a credential link there closes its
//! target in another tool place; the place with the unreadable folder is still left out.

use makiba::agents::read_scope;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"x").unwrap();
}

#[test]
fn a_credential_link_beside_an_unreadable_folder_closes_its_target() {
    let home = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    touch(&home.join(".cargo/bin/cargo"));
    touch(&home.join(".cargo/bin/token"));
    // Folders `a` to `e` beside the locked one, each with a credential link to the token, so that
    // one of them is read after the locked folder whatever order the folder is listed in.
    for d in ["a", "b", "c", "d", "e"] {
        let at = home.join(".nvm").join(d).join("credentials");
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(home.join(".cargo/bin/token"), at).unwrap();
    }
    let locked = home.join(".nvm/locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let readable = std::fs::read_dir(&locked).is_ok();
    let cargo = home.join(".cargo/bin");
    let nvm = home.join(".nvm");
    let places: Vec<PathBuf> = vec![cargo.clone(), nvm.clone()];
    let narrowed = (!readable).then(|| read_scope::narrow(&places, read_scope::WALK_CAP));
    // not an executable: a folder's mode given back so the folder can be removed, nothing runs it
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        !readable,
        "{} can be read at mode 000 (run as root?): the case cannot be judged",
        locked.display()
    );
    let (kept, left) = narrowed.unwrap();
    assert!(
        !kept
            .iter()
            .any(|k| home.join(".cargo/bin/token").starts_with(k)),
        "the token a credential link beside the unreadable folder leads to is kept: {kept:?}"
    );
    assert!(
        kept.contains(&cargo.join("cargo")),
        "the rest of .cargo/bin is not kept: {kept:?} {left:?}"
    );
    assert!(
        !kept.iter().any(|k| k.starts_with(&nvm)) && left.iter().any(|(p, _)| *p == nvm),
        "the place with the unreadable folder is not left out: {kept:?} {left:?}"
    );
}
