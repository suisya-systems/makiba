//! Issue 2025: a tool link in `~/.local/bin` or `~/bin` whose target lies in a folder that could
//! expose a credential file (one `TOOLS` reopens only in part, or one that holds a
//! credential-named file) reopens the target file alone, never its folder.

use makiba::agents::read_scope::{Lists, tools};
use serde_json::json;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"x").unwrap();
}

/// A link at `home/link` to the file `home/target`, the file made.
fn link(home: &Path, link: &str, target: &str) {
    touch(&home.join(target));
    let at = home.join(link);
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    symlink(home.join(target), at).unwrap();
}

/// Whether an entry of `list` reopens `path`.
fn holds(list: &[PathBuf], path: &Path) -> bool {
    list.iter().any(|e| path.starts_with(e))
}

fn temp_home() -> PathBuf {
    let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    home
}

#[test]
fn a_link_into_a_folder_with_a_credential_file_reopens_only_the_linked_file() {
    let home = temp_home();

    // The Issue's case: a link into `.cargo`, beside its credentials.
    link(&home, "bin/tool", ".cargo/tool");
    touch(&home.join(".cargo/credentials.toml"));
    // A folder `TOOLS` reopens only in part, with no credential file in it.
    link(&home, ".local/bin/b", ".bun/b");
    // Folders of the person's own that hold a credential-named file, directly or below.
    link(&home, "bin/n", "kit/n");
    touch(&home.join("kit/.npmrc"));
    link(&home, "bin/d", "deep/d");
    touch(&home.join("deep/sub/credentials"));
    // A folder with an unreadable folder in it.
    link(&home, "bin/u", "locked/u");
    touch(&home.join("locked/other"));
    let locked = home.join("locked/sub");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let unreadable = std::fs::read_dir(&locked).is_err();
    // A folder too large to walk.
    link(&home, "bin/w", "wide/w");
    for i in 0..5000 {
        std::fs::write(home.join(format!("wide/f{i}")), b"").unwrap();
    }
    // A plain tools folder.
    link(&home, "bin/p", "plain/p");
    touch(&home.join("plain/other"));

    let list = tools(&home);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert!(holds(&list, &home.join(".cargo/tool")), "{list:?}");
    assert!(
        !holds(&list, &home.join(".cargo/credentials.toml")),
        "a link into .cargo reopened its credentials: {list:?}"
    );
    let allow: Vec<String> = list.iter().map(|p| p.to_string_lossy().into()).collect();
    let lists = Lists::of(
        &json!({"sandbox": {"filesystem": {"denyRead": ["~"], "allowRead": allow}}}),
        &home,
    );
    assert!(!lists.may_read(&home.join(".cargo/credentials.toml")));
    assert!(lists.may_read(&home.join(".cargo/tool")));

    assert!(holds(&list, &home.join(".bun/b")), "{list:?}");
    assert!(!holds(&list, &home.join(".bun")), "{list:?}");

    assert!(holds(&list, &home.join("kit/n")), "{list:?}");
    assert!(!holds(&list, &home.join("kit/.npmrc")), "{list:?}");
    assert!(holds(&list, &home.join("deep/d")), "{list:?}");
    assert!(
        !holds(&list, &home.join("deep/sub/credentials")),
        "{list:?}"
    );

    if unreadable {
        assert!(holds(&list, &home.join("locked/u")), "{list:?}");
        assert!(!holds(&list, &home.join("locked")), "{list:?}");
        assert!(!holds(&list, &home.join("locked/other")), "{list:?}");
    } else {
        eprintln!("skipped the unreadable-folder case: a folder of mode 000 can be read here");
    }

    assert!(holds(&list, &home.join("wide/w")), "{list:?}");
    assert!(!holds(&list, &home.join("wide")), "{list:?}");
    assert!(!holds(&list, &home.join("wide/f0")), "{list:?}");

    assert!(list.contains(&home.join("plain")), "{list:?}");
}

/// A link at `home/link` to the folder `home/target`, the folder made.
fn link_dir(home: &Path, link: &str, target: &str) {
    std::fs::create_dir_all(home.join(target)).unwrap();
    let at = home.join(link);
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    symlink(home.join(target), at).unwrap();
}

#[test]
fn a_link_to_a_folder_with_a_credential_file_reopens_none_of_it() {
    let home = temp_home();

    // A link to `.cargo` itself, beside its credentials.
    link_dir(&home, "bin/c", ".cargo");
    touch(&home.join(".cargo/credentials.toml"));
    // A link to a folder `TOOLS` reopens only in part, with no credential file in it.
    link_dir(&home, ".local/bin/bd", ".bun");
    touch(&home.join(".bun/other"));
    // A folder of the person's own whose tree holds a credential-named file.
    link_dir(&home, "bin/kd", "kitd");
    touch(&home.join("kitd/sub/.pypirc"));
    // A folder with an unreadable folder in it.
    link_dir(&home, "bin/ld", "lockd");
    touch(&home.join("lockd/other"));
    let locked = home.join("lockd/sub");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let unreadable = std::fs::read_dir(&locked).is_err();
    // A folder too large to walk.
    link_dir(&home, "bin/wd", "wided");
    for i in 0..5000 {
        std::fs::write(home.join(format!("wided/f{i}")), b"").unwrap();
    }
    // A plain tools folder.
    link_dir(&home, "bin/pd", "plaind");
    touch(&home.join("plaind/tool"));

    let list = tools(&home);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert!(
        !holds(&list, &home.join(".cargo/credentials.toml")),
        "a link to .cargo reopened its credentials: {list:?}"
    );
    let allow: Vec<String> = list.iter().map(|p| p.to_string_lossy().into()).collect();
    let lists = Lists::of(
        &json!({"sandbox": {"filesystem": {"denyRead": ["~"], "allowRead": allow}}}),
        &home,
    );
    assert!(!lists.may_read(&home.join(".cargo/credentials.toml")));

    assert!(!holds(&list, &home.join(".bun/other")), "{list:?}");
    assert!(!holds(&list, &home.join("kitd/sub/.pypirc")), "{list:?}");
    if unreadable {
        assert!(!holds(&list, &home.join("lockd/other")), "{list:?}");
    } else {
        eprintln!("skipped the unreadable-folder case: a folder of mode 000 can be read here");
    }
    assert!(!holds(&list, &home.join("wided/f0")), "{list:?}");

    assert!(list.contains(&home.join("plaind")), "{list:?}");
}
