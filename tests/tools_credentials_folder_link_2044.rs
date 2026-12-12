//! Issue 2044, diff review round 2: inside a credential-named folder of a tool place, every link
//! is a credential, whatever its own name (as `review::credential_entries` reads it for the review
//! reader): the file or folder it leads to, in the same or another tool place, is closed by the
//! read lists makibad builds and by the hook's reading of them, while the rest stays readable.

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
fn a_link_inside_a_credential_named_folder_closes_its_target() {
    let home = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    touch(&home.join(".cargo/bin/cargo"));
    touch(&home.join(".cargo/bin/secret"));
    touch(&home.join(".cargo/bin/keys/k1"));
    touch(&home.join(".nvm/x/node"));
    touch(&home.join(".nvm/y/token"));
    touch(&home.join(".nvm/y/other"));
    link(&home, ".cargo/bin/secret", ".nvm/credentials/token");
    link(&home, ".cargo/bin/keys", ".nvm/credentials/deep/keys");
    link(&home, ".nvm/y/token", ".nvm/credentials/near");
    for (what, tools) in [
        ("tools", read_scope::tools(&home)),
        ("reads", read_scope::reads(&home, &["rust", "node"], &[]).0),
    ] {
        let (lists, settings) = lists(&home, &tools);
        for refused in [
            ".cargo/bin/secret",
            ".cargo/bin/keys/k1",
            ".nvm/y/token",
            ".nvm/credentials/token",
        ] {
            assert!(
                !lists.may_read(&home.join(refused)),
                "{what}: {refused} is readable: {settings}"
            );
        }
        for readable in [".cargo/bin/cargo", ".nvm/x/node", ".nvm/y/other"] {
            assert!(
                lists.may_read(&home.join(readable)),
                "{what}: {readable} is not readable: {settings}"
            );
        }
    }
}
