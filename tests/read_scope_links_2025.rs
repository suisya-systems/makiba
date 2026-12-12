//! Issue 2025, rule (i): a link in `~/bin` or `~/.local/bin` reopens nothing beyond the `TOOLS`
//! entries. A link whose target is a file beside a credential, a folder that holds one, or a
//! credential file itself puts nothing in `allowRead`, so the credential stays refused; the
//! `TOOLS` entries present still open.

use makiba::agents::read_scope::{self, Lists};
use serde_json::json;
use std::path::{Path, PathBuf};

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"x").unwrap();
}

/// A home with build tools, credential files beside and away from them, and links to them in both
/// link folders.
fn home() -> PathBuf {
    let home = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    for f in [
        ".cargo/bin/cargo",
        ".cargo/credentials.toml",
        ".cargo/tool",
        "vault/token",
    ] {
        touch(&home.join(f));
    }
    std::fs::create_dir_all(home.join("bin")).unwrap();
    std::fs::create_dir_all(home.join(".local/bin")).unwrap();
    let link = |target: &str, at: &str| {
        std::os::unix::fs::symlink(home.join(target), home.join(at)).unwrap();
    };
    link(".cargo/tool", "bin/tool");
    link("vault", ".local/bin/vault");
    link("vault/token", ".local/bin/token");
    home
}

#[test]
fn a_tool_link_reopens_nothing_beyond_the_tools_entries() {
    let home = home();
    let tools = read_scope::tools(&home);

    let entries: Vec<PathBuf> = read_scope::TOOLS.iter().map(|t| home.join(t)).collect();
    for t in &tools {
        assert!(
            entries.contains(t),
            "tools() opens {}, which is no TOOLS entry: {tools:?}",
            t.display()
        );
    }
    for want in [".cargo/bin", ".local/bin", "bin"] {
        assert!(
            tools.contains(&home.join(want)),
            "tools() lacks the TOOLS entry {want}: {tools:?}"
        );
    }

    let scope = read_scope::allowed(
        &[],
        &tools,
        &["~".to_string()],
        &home,
        Path::new(read_scope::MOUNT_ROOT),
    );
    let settings = json!({
        "sandbox": {"filesystem": {
            "allowRead": scope.kept.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
            "denyRead": ["~"],
        }}
    });
    let lists = Lists::of(&settings, &home);
    for refused in [".cargo/credentials.toml", ".cargo/tool", "vault/token"] {
        assert!(
            !lists.may_read(&home.join(refused)),
            "{refused} is readable through a tool link: {settings}"
        );
    }
    assert!(
        lists.may_read(&home.join(".cargo/bin/cargo")),
        ".cargo/bin/cargo is not readable: {settings}"
    );
}
