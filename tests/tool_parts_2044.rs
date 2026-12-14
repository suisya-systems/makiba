//! Issue 2044, the edges of reopening a tool place as its parts: an alias gets the narrowing of
//! the place it really is; a manager's part keeps the kind its table gives it (pnpm's home, which
//! is its own bin folder, ends); a version child that is no plain name, or whose path the sandbox
//! would read as a pattern, is left out; a bin folder is split only when it must be, and a link
//! in it is read where it leads; a kept `read_paths` line is narrowed the same way when it names a
//! manager, kept whole otherwise, and left out when it holds a tool location; the curator's
//! places meet `read_scope::crossing` too.
//!
//! Each case builds a fixture home of its own and reads the lists through the public entry points
//! (`read_scope::tools`, `read_scope::reads`, `read_scope::allowed`, `agents::set_read_scope`, as
//! `prepare` calls them), judged as the hook judges a read (`Lists::may_read`) and by the hook
//! `makiba hook worker-boundary` itself. No network and no socket.

use makiba::agents::read_scope::{self, Lists};
use makiba::agents::{self, PRIVATE_PLACES};
use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"x").unwrap();
}

/// A link at `home/at` to `home/target` (absolute).
fn link(home: &Path, target: &str, at: &str) {
    let at = home.join(at);
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(home.join(target), at).unwrap();
}

/// A new folder, by its real path.
fn new_dir() -> PathBuf {
    std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap()
}

/// The `denyRead` entries a launch's settings hold before its read scope is set.
fn deny() -> Vec<String> {
    let mut deny: Vec<String> = vec!["~".into()];
    deny.extend(PRIVATE_PLACES.iter().map(|p| p.to_string()));
    deny.extend([
        "~/.git-credentials".into(),
        "~/.config/git/credentials".into(),
    ]);
    deny
}

/// The settings `prepare` writes for the tool places `tools` under `home`, with no own places:
/// `read_scope::allowed`, then `agents::set_read_scope` into a settings file (prepare.rs, the
/// worker's and the curator's read scope). Returns the file and its settings.
fn written(home: &Path, tools: &[PathBuf]) -> (PathBuf, Value) {
    let deny = deny();
    let mount = Path::new(read_scope::MOUNT_ROOT);
    let kept = read_scope::allowed(&[], tools, &deny, home, mount).kept;
    let file = new_dir().join("settings.json");
    std::fs::write(
        &file,
        json!({"sandbox": {"filesystem": {"denyRead": deny}}}).to_string(),
    )
    .unwrap();
    agents::set_read_scope(&file, home, mount, &kept).unwrap();
    let settings = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    (file, settings)
}

/// The `allowRead` entries of `settings`.
fn allow(settings: &Value) -> Vec<PathBuf> {
    settings["sandbox"]["filesystem"]["allowRead"]
        .as_array()
        .unwrap_or_else(|| panic!("no allowRead: {settings}"))
        .iter()
        .filter_map(Value::as_str)
        .map(PathBuf::from)
        .collect()
}

/// The exit code and standard error of `makiba hook worker-boundary` on a Read of `path`, with
/// the settings file `file` as its read scope and `HOME` set to `home`.
fn hook_read(home: &Path, file: &Path, path: &Path) -> (i32, String) {
    let dir = new_dir();
    let project = dir.join("work");
    std::fs::create_dir_all(&project).unwrap();
    let payload = json!({"tool_name": "Read", "tool_input": {"file_path": path}});
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "worker-boundary"])
        .env("HOME", home)
        .env("CLAUDE_PROJECT_DIR", &project)
        .env("MAKIBA_WORKERS_DIR", dir.join("workers"))
        .env("MAKIBA_DOCS_DIR", dir.join("docs"))
        .env(read_scope::VAR, file)
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn makiba");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().expect("wait for makiba");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Assert that the hook and the lists of the settings file `file` agree on each path of `paths`
/// (relative to `home`) and say `readable`.
fn assert_both(home: &Path, file: &Path, paths: &[&str], readable: bool) {
    let settings: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let lists = Lists::of(&settings, home);
    for rel in paths {
        let path = home.join(rel);
        // The lists judge the path the hook resolves (a link is read where it leads).
        let real = std::fs::canonicalize(&path).unwrap_or(path.clone());
        assert_eq!(
            lists.may_read(&real),
            readable,
            "the lists on ~/{rel}: {settings}"
        );
        let (code, err) = hook_read(home, file, &path);
        assert_eq!(
            code,
            if readable { 0 } else { 2 },
            "the hook on ~/{rel}: {err} {settings}"
        );
    }
}

#[test]
fn an_alias_gets_the_narrowing_of_the_place_it_really_is() {
    // An alias of a manager is expanded as that manager.
    let home = new_dir();
    for f in [".nvm/nvm.sh", ".nvm/x/y"] {
        touch(&home.join(f));
    }
    link(&home, ".nvm", ".cache/node");
    let (kept, _) = read_scope::reads(&home, &[], &["~/.cache/node".to_string()]);
    assert!(
        !kept.contains(&home.join(".nvm")),
        "~/.cache/node -> ~/.nvm reopens ~/.nvm whole: {kept:?}"
    );
    assert!(
        kept.contains(&home.join(".nvm/nvm.sh")),
        "~/.cache/node -> ~/.nvm is not expanded as ~/.nvm: {kept:?}"
    );

    // An alias of a bin folder is listed as one.
    let home = new_dir();
    for f in [".cargo/bin/cargo", ".cargo/bin/credentials.toml"] {
        touch(&home.join(f));
    }
    link(&home, ".cargo/bin", ".local/bin");
    let (file, settings) = written(&home, &read_scope::reads(&home, &[], &[]).0);
    assert!(
        !allow(&settings).contains(&home.join(".cargo/bin")),
        "~/.local/bin -> ~/.cargo/bin reopens it whole: {settings}"
    );
    assert_both(&home, &file, &[".cargo/bin/cargo"], true);
    assert_both(&home, &file, &[".cargo/bin/credentials.toml"], false);

    // An alias of a bin folder that holds a bin location is left out.
    let home = new_dir();
    for f in [".cargo/bin/cargo", ".cargo/env"] {
        touch(&home.join(f));
    }
    link(&home, ".cargo", ".local/bin");
    let (kept, left) = read_scope::reads(&home, &["rust"], &[]);
    assert!(
        left.iter().any(|(s, _)| s == "~/.local/bin"),
        "~/.local/bin -> ~/.cargo is not left out: {kept:?} {left:?}"
    );
    for k in kept.iter().filter(|k| k.starts_with(home.join(".cargo"))) {
        assert!(
            k.starts_with(home.join(".cargo/bin")),
            "~/.local/bin -> ~/.cargo reopens {}: {kept:?}",
            k.display()
        );
    }
}

#[test]
fn a_version_child_that_is_no_plain_name_is_left_out() {
    let home = new_dir();
    let toolchains = home.join(".rustup/toolchains");
    for f in ["stable/bin/rustc", "w*z/bin/x", "credentials/bin/x"] {
        touch(&toolchains.join(f));
    }
    let odd = toolchains.join(std::ffi::OsStr::from_bytes(b"n\xffu"));
    touch(&odd.join("bin/x"));
    touch(&home.join(".rustup/settings.toml"));
    // A version child that is a link to a folder elsewhere is read where it leads.
    touch(&home.join("elsewhere/v2/bin/node"));
    touch(&home.join("elsewhere/secret"));
    link(&home, "elsewhere/v2", ".nvm/versions/node/v2");
    let (kept, _) = read_scope::reads(&home, &["rust", "node"], &[]);
    let (file, settings) = written(&home, &kept);
    for a in allow(&settings) {
        let s = a.as_os_str().as_bytes();
        assert!(
            std::str::from_utf8(s).is_ok()
                && !a.to_string_lossy().contains(['*', '?', '[', ']'])
                && !a
                    .strip_prefix(&home)
                    .is_ok_and(|r| r.to_string_lossy().contains("credentials")),
            "allowRead holds {}: {settings}",
            a.display()
        );
    }
    assert!(
        !allow(&settings).contains(&home.join(".rustup")),
        "~/.rustup is reopened whole: {settings}"
    );
    assert_both(
        &home,
        &file,
        &[
            ".rustup/toolchains/stable/bin/rustc",
            "elsewhere/v2/bin/node",
        ],
        true,
    );
    assert_both(
        &home,
        &file,
        &[
            ".rustup/toolchains/w*z/bin/x",
            ".rustup/toolchains/credentials/bin/x",
            "elsewhere/secret",
        ],
        false,
    );
    let settings: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert!(
        !Lists::of(&settings, &home).may_read(&odd.join("bin/x")),
        "a version child whose name is not UTF-8 is readable: {settings}"
    );
}

#[test]
fn a_bin_folder_is_split_only_when_it_must_be() {
    // Split: a credential-named entry and a folder. Only its plain files are written.
    let home = new_dir();
    for f in [
        ".cargo/bin/cargo",
        ".cargo/bin/credentials.toml",
        ".cargo/bin/w*z",
        ".cargo/bin/sub/x",
        ".cargo/credentials.toml",
    ] {
        touch(&home.join(f));
    }
    link(&home, ".cargo/bin/cargo", ".cargo/bin/plain-link");
    link(&home, ".cargo/bin/cargo", ".cargo/bin/credentials-a");
    link(&home, ".cargo/credentials.toml", ".cargo/bin/credentials");
    let (file, settings) = written(&home, &read_scope::tools(&home));
    let under: Vec<PathBuf> = allow(&settings)
        .into_iter()
        .filter(|a| a.starts_with(home.join(".cargo/bin")))
        .collect();
    assert_eq!(
        under,
        vec![home.join(".cargo/bin/cargo")],
        "the split bin folder writes more than its plain files: {settings}"
    );
    // A link is read where it leads: to a kept file it reads that file, to a credential file it
    // is refused.
    assert_both(
        &home,
        &file,
        &[
            ".cargo/bin/cargo",
            ".cargo/bin/plain-link",
            ".cargo/bin/credentials-a",
        ],
        true,
    );
    assert_both(
        &home,
        &file,
        &[
            ".cargo/bin/credentials.toml",
            ".cargo/bin/credentials",
            ".cargo/credentials.toml",
            ".cargo/bin/sub/x",
        ],
        false,
    );

    // Whole: no credential-named entry and no folder. Its links are kept with it, and a link's
    // target outside the tool places stays refused (Issue 2025).
    let home = new_dir();
    touch(&home.join("tools/real-tool"));
    touch(&home.join(".local/bin/mine"));
    link(&home, "tools/real-tool", ".local/bin/tool");
    let (file, settings) = written(&home, &read_scope::tools(&home));
    assert!(
        allow(&settings).contains(&home.join(".local/bin")),
        "a bin folder with nothing to split is not one entry: {settings}"
    );
    assert_both(&home, &file, &[".local/bin/mine"], true);
    assert_both(&home, &file, &["tools/real-tool"], false);
}

#[test]
fn a_kept_read_paths_line_is_narrowed_only_when_it_names_a_tool_location() {
    let home = new_dir();
    for f in [
        ".nvm/nvm.sh",
        ".nvm/x/y",
        "work/notes",
        ".local/bin/mine",
        ".local/state/s",
    ] {
        touch(&home.join(f));
    }
    let listed = |l: &str| read_scope::reads(&home, &[], &[l.to_string()]);
    let (kept, _) = listed("~/.nvm");
    assert!(
        !kept.contains(&home.join(".nvm")) && kept.contains(&home.join(".nvm/nvm.sh")),
        "the kept line ~/.nvm is not expanded: {kept:?}"
    );
    let (kept, _) = listed("~/work");
    assert!(
        kept.contains(&home.join("work")),
        "the kept line ~/work is not whole: {kept:?}"
    );
    let (kept, left) = listed("~/.local");
    assert!(
        !kept.contains(&home.join(".local")) && left.iter().any(|(s, _)| s == "~/.local"),
        "the kept line ~/.local, which holds ~/.local/bin, is not left out: {kept:?} {left:?}"
    );
}

#[test]
fn a_part_keeps_the_kind_its_table_gives_it() {
    // pnpm's home is its own bin folder: listed once, and the call ends.
    let home = new_dir();
    for f in [".local/share/pnpm/pnpm", ".local/share/pnpm/store/v3/s"] {
        touch(&home.join(f));
    }
    let (kept, _) = read_scope::reads(&home, &["pnpm"], &[]);
    assert!(
        !kept.contains(&home.join(".local/share/pnpm"))
            && kept.contains(&home.join(".local/share/pnpm/pnpm"))
            && kept.contains(&home.join(".local/share/pnpm/store")),
        "pnpm's home is not narrowed to its parts: {kept:?}"
    );

    // A bin part linked to another manager is listed, not expanded as that manager.
    let home = new_dir();
    for f in [".nvm/nvm.sh", ".nvm/other", ".nvm/alias/default"] {
        touch(&home.join(f));
    }
    link(&home, ".nvm", ".volta/bin");
    let (kept, _) = read_scope::reads(&home, &[], &["~/.volta".to_string()]);
    assert!(
        kept.contains(&home.join(".nvm/other")) && !kept.contains(&home.join(".nvm/alias")),
        "~/.volta/bin -> ~/.nvm is not listed as a bin folder: {kept:?}"
    );

    // A tree part linked to a manager is left out.
    let home = new_dir();
    for f in [".nvm/nvm.sh", ".nvm/x", ".rustup/toolchains/t/bin/rustc"] {
        touch(&home.join(f));
    }
    link(&home, ".nvm", ".rustup/toolchains/t/lib");
    let (kept, left) = read_scope::reads(&home, &[], &["~/.rustup".to_string()]);
    assert!(
        !kept.contains(&home.join(".nvm")) && !kept.contains(&home.join(".rustup")),
        "a tree part linked to ~/.nvm reopens it: {kept:?}"
    );
    assert!(
        left.iter()
            .any(|(s, _)| s.contains(".rustup/toolchains/t/lib")),
        "the tree part linked to ~/.nvm is left out with no words: {left:?}"
    );
}

#[test]
fn no_path_the_sandbox_reads_as_a_pattern_is_written() {
    let home = new_dir();
    touch(&home.join("w*z/v/bin/node"));
    touch(&home.join("a?b/c"));
    touch(&home.join("x[1]/d/e"));
    touch(&home.join(".nvm/nvm.sh"));
    link(&home, "w*z/v", ".nvm/versions/node/v3");
    link(&home, "a?b", ".cache/node");
    link(&home, "x[1]/d", "lnk");
    let (kept, left) = read_scope::reads(&home, &["node"], &["~/lnk".to_string()]);
    for named in ["~/.cache/node", "~/lnk"] {
        assert!(
            left.iter().any(|(s, _)| s == named),
            "{named} is not left out with words: {left:?}"
        );
    }
    for (who, tools) in [
        ("a worker", kept),
        ("the curator", read_scope::tools(&home)),
    ] {
        let (_, settings) = written(&home, &tools);
        for a in allow(&settings) {
            let s = a.to_string_lossy();
            assert!(
                !s.contains(['*', '?', '[', ']', '{', '}', '\\'])
                    && !s.chars().any(char::is_control),
                "{who}: allowRead holds {s}, which the sandbox reads as a pattern: {settings}"
            );
        }
    }
}

#[test]
fn the_curators_places_meet_the_crossing_check() {
    let home = new_dir();
    touch(&home.join(".npmrc/token"));
    link(&home, ".npmrc", ".local/bin");
    let tools = read_scope::tools(&home);
    assert!(
        !tools.iter().any(|t| t.starts_with(home.join(".npmrc"))),
        "the curator reopens ~/.local/bin -> ~/.npmrc: {tools:?}"
    );
}
