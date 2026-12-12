//! Issue 2044, diff review round 9: a whole tool place, not only a piece, may resolve to a path
//! that holds a character the sandbox reads as a pattern (`tools*`), which would match a
//! credential place the walk closed (`tools-secret`). Every kept path with such a character is left
//! out.

use makiba::agents::read_scope;
use std::path::{Path, PathBuf};

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"x").unwrap();
}

#[test]
fn a_whole_tool_place_whose_path_holds_a_pattern_is_left_out() {
    let home = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    // The credential place, the target of a credential link.
    let secret = home.join("tools-secret");
    touch(&secret.join("key"));
    std::fs::create_dir_all(home.join(".nvm")).unwrap();
    std::os::unix::fs::symlink(&secret, home.join(".nvm/credentials")).unwrap();
    touch(&home.join(".cargo/bin/cargo"));
    for name in ["tools*", "tools?", "tools[x]"] {
        let place = home.join(name);
        touch(&place.join("tool"));
        let places: Vec<PathBuf> = vec![place.clone(), home.join(".nvm"), home.join(".cargo/bin")];
        let (kept, left) = read_scope::narrow(&places, read_scope::WALK_CAP);
        assert!(
            !kept.contains(&place),
            "a tool place whose path holds a pattern is kept: {kept:?}"
        );
        assert!(
            left.iter().any(|(p, _)| *p == place),
            "{} is not named left out: {left:?}",
            place.display()
        );
        assert!(
            kept.contains(&home.join(".cargo/bin")),
            ".cargo/bin is not kept: {kept:?} {left:?}"
        );
    }
}
