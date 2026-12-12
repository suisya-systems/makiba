//! Issue 2044, diff review round 6: a folder that can be entered but not listed (search permission
//! without read) may hold credential links the agent reaches by name, which the walk cannot see.
//! So it leaves every tool place of the launch out, each named with why; a folder that cannot be
//! entered at all still leaves out only its own place.

use makiba::agents::read_scope;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"x").unwrap();
}

#[test]
fn a_folder_that_can_be_entered_but_not_listed_closes_every_tool_place() {
    let home = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    touch(&home.join(".cargo/bin/cargo"));
    touch(&home.join(".cargo/bin/token"));
    touch(&home.join(".nvm/x/node"));
    let hidden = home.join(".nvm/hidden");
    std::fs::create_dir_all(&hidden).unwrap();
    std::os::unix::fs::symlink(home.join(".cargo/bin/token"), hidden.join("credentials")).unwrap();
    // not an executable: a folder made enterable but not listable, nothing runs it
    std::fs::set_permissions(&hidden, std::fs::Permissions::from_mode(0o111)).unwrap();
    let listable = std::fs::read_dir(&hidden).is_ok();
    let cargo = home.join(".cargo/bin");
    let nvm = home.join(".nvm");
    let places: Vec<PathBuf> = vec![cargo.clone(), nvm.clone()];
    let narrowed = (!listable).then(|| read_scope::narrow(&places, read_scope::WALK_CAP));
    // not an executable: a folder's mode given back so the folder can be removed, nothing runs it
    std::fs::set_permissions(&hidden, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        !listable,
        "{} can be listed at mode 111 (run as root?): the case cannot be judged",
        hidden.display()
    );
    let (kept, left) = narrowed.unwrap();
    assert!(
        kept.is_empty(),
        "a folder that can be entered but not listed left places open: {kept:?} {left:?}"
    );
    for p in [&cargo, &nvm] {
        let why = left
            .iter()
            .find(|(l, _)| l == p)
            .map(|(_, w)| w.clone())
            .unwrap_or_else(|| panic!("{} is not named left out: {left:?}", p.display()));
        assert!(
            why.contains(&hidden.display().to_string()),
            "{} is left out without the unlisted folder as why: {why}",
            p.display()
        );
    }
}

#[test]
fn a_folder_that_cannot_be_entered_leaves_only_its_place_out() {
    let home = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    touch(&home.join(".cargo/bin/cargo"));
    touch(&home.join(".nvm/x/node"));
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
        kept.contains(&cargo),
        ".cargo/bin is not kept: {kept:?} {left:?}"
    );
    assert!(
        !kept.iter().any(|k| k.starts_with(&nvm)) && left.iter().any(|(p, _)| *p == nvm),
        ".nvm is not left out alone: {kept:?} {left:?}"
    );
}
