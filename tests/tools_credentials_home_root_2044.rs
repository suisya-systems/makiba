//! Issue 2044, diff review round 10: a tool place that resolves to home (or holds another place no
//! read list reaches) must be left out whole before it is split around its credential places, or
//! its pieces, each beside the credential, would reopen the rest of home that `allowed` refused as
//! a whole root.

use makiba::agents::PRIVATE_PLACES;
use makiba::agents::read_scope::{self, Lists};
use serde_json::json;
use std::path::Path;

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"x").unwrap();
}

#[test]
fn a_tool_place_that_is_home_reopens_no_piece_of_home() {
    let home = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    touch(&home.join(".npmrc"));
    touch(&home.join("Documents/notes"));
    touch(&home.join(".cargo/bin/cargo"));
    std::fs::create_dir_all(home.join(".local")).unwrap();
    std::os::unix::fs::symlink(&home, home.join(".local/bin")).unwrap();

    let tools = read_scope::tools(&home);
    assert!(
        !tools
            .iter()
            .any(|t| home.join("Documents/notes").starts_with(t)),
        "a piece of home is a tool place: {tools:?}"
    );
    assert!(
        tools.contains(&home.join(".cargo/bin")),
        ".cargo/bin is not a tool place: {tools:?}"
    );

    let mut deny: Vec<String> = vec!["~".into()];
    deny.extend(PRIVATE_PLACES.iter().map(|p| p.to_string()));
    let scope = read_scope::allowed(&[], &tools, &deny, &home, Path::new(read_scope::MOUNT_ROOT));
    let settings = json!({"sandbox": {"filesystem": {
        "allowRead": scope.kept.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        "denyRead": deny,
    }}});
    let lists = Lists::of(&settings, &home);
    assert!(
        !lists.may_read(&home.join("Documents/notes")),
        "a file of home is readable through a tool place that is home: {settings}"
    );
    assert!(
        lists.may_read(&home.join(".cargo/bin/cargo")),
        ".cargo/bin/cargo is not readable: {settings}"
    );
}
