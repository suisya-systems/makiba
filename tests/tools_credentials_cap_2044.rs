//! Issue 2044, diff review round 4: a tool place whose walk stops at the cap may hold, in what was
//! not read, a credential link into another place of the launch. So a capped walk leaves every
//! tool place of the launch out, each named with why, while an unreadable folder still leaves out
//! only its own place (the agent, the same user, cannot read it either).

use makiba::agents::read_scope;
use std::path::{Path, PathBuf};

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"x").unwrap();
}

#[test]
fn a_capped_walk_leaves_every_tool_place_of_the_launch_out() {
    let home = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    // `.cargo/bin` holds 2 entries, within the cap; `.nvm` holds 5, past it.
    touch(&home.join(".cargo/bin/cargo"));
    touch(&home.join(".cargo/bin/token"));
    for f in [".nvm/a", ".nvm/b", ".nvm/c", ".nvm/d", ".nvm/e"] {
        touch(&home.join(f));
    }
    let cargo = home.join(".cargo/bin");
    let nvm = home.join(".nvm");
    let places: Vec<PathBuf> = vec![cargo.clone(), nvm.clone()];

    let (kept, left) = read_scope::narrow(&places, 3);
    assert!(
        kept.is_empty(),
        "a capped walk left places of the launch open: {kept:?} {left:?}"
    );
    for p in [&cargo, &nvm] {
        let why = left
            .iter()
            .find(|(l, _)| l == p)
            .map(|(_, w)| w.clone())
            .unwrap_or_else(|| panic!("{} is not named left out: {left:?}", p.display()));
        assert!(
            why.contains("more than 3 entries") && why.contains(&nvm.display().to_string()),
            "{} is left out without the capped place as why: {why}",
            p.display()
        );
    }

    // Within the cap, both places stay.
    let (kept, left) = read_scope::narrow(&places, 1000);
    assert!(
        kept.contains(&cargo) && kept.contains(&nvm),
        "places within the cap are not kept: {kept:?} {left:?}"
    );
}
