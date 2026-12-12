//! Issue 2044, diff review round 3: a credential-named link that leads to a folder makes that
//! folder a credential folder, read as one (as `review::credential_entries` reads it): every link
//! inside it, at any depth and through further linked folders, closes the place it leads to. Links
//! that lead back into a folder already read end the walk there.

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
fn links_inside_a_folder_a_credential_named_link_leads_to_close_their_targets() {
    let home = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    touch(&home.join(".cargo/bin/cargo"));
    touch(&home.join(".cargo/bin/secret"));
    touch(&home.join(".cargo/bin/deeper"));
    touch(&home.join(".nvm/x/node"));
    std::fs::create_dir_all(home.join("vault/sub")).unwrap();
    link(&home, "vault", ".nvm/credentials");
    link(&home, ".cargo/bin/secret", "vault/token");
    // A further linked folder, and a loop back into the vault.
    link(&home, "other", "vault/sub/more");
    link(&home, ".cargo/bin/deeper", "other/key");
    link(&home, "vault", "other/back");
    for (what, tools) in [
        ("tools", read_scope::tools(&home)),
        ("reads", read_scope::reads(&home, &["rust", "node"], &[]).0),
    ] {
        let (lists, settings) = lists(&home, &tools);
        for refused in [".cargo/bin/secret", ".cargo/bin/deeper"] {
            assert!(
                !lists.may_read(&home.join(refused)),
                "{what}: {refused} is readable: {settings}"
            );
        }
        for readable in [".cargo/bin/cargo", ".nvm/x/node"] {
            assert!(
                lists.may_read(&home.join(readable)),
                "{what}: {readable} is not readable: {settings}"
            );
        }
    }
}
