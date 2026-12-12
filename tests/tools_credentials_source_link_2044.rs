//! Issue 2044, diff review round 1: the source-file exception of the walk (a `credentials.rs` in a
//! package cache narrows nothing) spares regular files only. A link named `credentials.<source
//! extension>` is a credential-named link like any other: the place it leads to, a folder or a
//! file, is closed by the read lists makibad builds and by the hook's reading of them.

use makiba::agents::PRIVATE_PLACES;
use makiba::agents::read_scope::{self, Lists};
use serde_json::json;
use std::path::{Path, PathBuf};

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"x").unwrap();
}

/// A link at `home/at` to `home/target`.
fn link(home: &Path, target: &str, at: &str) {
    let at = home.join(at);
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(home.join(target), at).unwrap();
}

/// The lists a launch with the tool places `tools` gets under `home`, as the hook applies them.
fn lists(home: &Path, tools: &[PathBuf]) -> (Lists, serde_json::Value) {
    let mut deny: Vec<String> = vec!["~".into()];
    deny.extend(PRIVATE_PLACES.iter().map(|p| p.to_string()));
    let scope = read_scope::allowed(&[], tools, &deny, home, Path::new(read_scope::MOUNT_ROOT));
    let settings = json!({"sandbox": {"filesystem": {
        "allowRead": scope.kept.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
        "denyRead": deny,
    }}});
    (Lists::of(&settings, home), settings)
}

#[test]
fn a_credential_named_link_with_a_source_extension_closes_its_target() {
    let home = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    touch(&home.join(".cargo/bin/cargo"));
    touch(&home.join(".cargo/bin/secrets/token"));
    touch(&home.join(".cargo/bin/key"));
    touch(&home.join(".nvm/x/node"));
    link(&home, ".cargo/bin/secrets", ".nvm/credentials.rs");
    link(&home, ".cargo/bin/key", ".nvm/x/credentials.py");
    touch(&home.join(".cargo/registry/src/c/src/credentials.rs"));
    for (what, tools) in [
        ("tools", read_scope::tools(&home)),
        ("reads", read_scope::reads(&home, &["rust", "node"], &[]).0),
    ] {
        let (lists, settings) = lists(&home, &tools);
        for refused in [".cargo/bin/secrets/token", ".cargo/bin/key"] {
            assert!(
                !lists.may_read(&home.join(refused)),
                "{what}: {refused} is readable through a link named as a source file: {settings}"
            );
        }
        for readable in [
            ".cargo/bin/cargo",
            ".nvm/x/node",
            ".cargo/registry/src/c/src/credentials.rs",
        ] {
            assert!(
                lists.may_read(&home.join(readable)),
                "{what}: {readable} is not readable: {settings}"
            );
        }
    }
}
