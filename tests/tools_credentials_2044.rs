//! Issue 2044: a tool place never reopens a credential-named file inside it. A manager's folder
//! (`~/.rustup`, `~/.nvm`, `~/.volta`, `~/.local/share/fnm`, `~/.pyenv`, `~/go`, `~/sdk`,
//! `~/.local/share/pnpm`) is reopened as the parts its tools read, a bin folder as one entry or,
//! when it holds a credential-named entry or a folder, as its plain files, and a tree that holds
//! a manager or a bin location is left out. Lib folders and package caches stay whole (a recorded
//! residual: they are not searched).
//!
//! Each case builds a fixture home of its own and reads the lists makibad builds for it through
//! the public entry points (`read_scope::tools` for the curator, `read_scope::reads` for a worker,
//! then `read_scope::allowed`), judged as the hook judges a read (`Lists::may_read`); one case runs
//! the hook `makiba hook worker-boundary` itself. No network and no socket.

use makiba::agents::PRIVATE_PLACES;
use makiba::agents::read_scope::{self, Lists};
use serde_json::{Value, json};
use std::io::Write;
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

/// The read scope makibad writes for the tool places `tools` under `home`, with no own places:
/// the hook's lists, the settings and the `allowRead` entries.
fn scope(home: &Path, tools: &[PathBuf]) -> (Lists, Value, Vec<PathBuf>) {
    let deny = deny();
    let kept = read_scope::allowed(&[], tools, &deny, home, Path::new(read_scope::MOUNT_ROOT)).kept;
    let settings = json!({"sandbox": {"filesystem": {
        "allowRead": kept.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
        "denyRead": deny,
    }}});
    (Lists::of(&settings, home), settings, kept)
}

/// The curator's read scope for `home`.
fn curator(home: &Path) -> (Lists, Value, Vec<PathBuf>) {
    scope(home, &read_scope::tools(home))
}

/// A worker's read scope for `home`, the tool groups `groups` shown and nothing kept.
fn worker(home: &Path, groups: &[&str]) -> (Lists, Value, Vec<PathBuf>) {
    scope(home, &read_scope::reads(home, groups, &[]).0)
}

/// Assert that `lists` let each of `readable` be read and none of `refused`, paths under `home`.
fn assert_reads(
    who: &str,
    home: &Path,
    lists: &Lists,
    readable: &[&str],
    refused: &[&str],
    shown: &Value,
) {
    for rel in readable {
        assert!(
            lists.may_read(&home.join(rel)),
            "{who}: ~/{rel} is not readable: {shown}"
        );
    }
    for rel in refused {
        assert!(
            !lists.may_read(&home.join(rel)),
            "{who}: ~/{rel} is readable: {shown}"
        );
    }
}

/// The home of the definition of done's first item.
fn item_one_home() -> PathBuf {
    let home = new_dir();
    for f in [
        ".cargo/bin/cargo",
        ".cargo/bin/credentials.toml",
        ".nvm/nvm.sh",
        ".nvm/.npmrc",
        ".nvm/x/.npmrc",
        ".nvm/versions/node/v1/bin/node",
    ] {
        touch(&home.join(f));
    }
    home
}

const ITEM_ONE_READABLE: [&str; 3] = [
    ".cargo/bin/cargo",
    ".nvm/nvm.sh",
    ".nvm/versions/node/v1/bin/node",
];
const ITEM_ONE_REFUSED: [&str; 3] = [
    ".cargo/bin/credentials.toml",
    ".nvm/.npmrc",
    ".nvm/x/.npmrc",
];

#[test]
fn the_sandbox_lists_refuse_a_credential_inside_a_tools_entry() {
    let home = item_one_home();
    let (lists, settings, _) = curator(&home);
    assert_reads(
        "the curator",
        &home,
        &lists,
        &ITEM_ONE_READABLE,
        &ITEM_ONE_REFUSED,
        &settings,
    );
}

#[test]
fn a_worker_launch_list_refuses_it_too() {
    let home = item_one_home();
    let (lists, settings, _) = worker(&home, &["rust", "node"]);
    assert_reads(
        "a worker",
        &home,
        &lists,
        &ITEM_ONE_READABLE,
        &ITEM_ONE_REFUSED,
        &settings,
    );
}

/// The exit code and standard error of `makiba hook worker-boundary` on a Read of `path`, with
/// the read scope `settings` written to a file of its own and `HOME` set to `home`.
fn hook_read(home: &Path, settings: &Value, path: &Path) -> (i32, String) {
    let dir = new_dir();
    let file = dir.join("settings.json");
    std::fs::write(&file, settings.to_string()).unwrap();
    let project = dir.join("work");
    std::fs::create_dir_all(&project).unwrap();
    let payload = json!({"tool_name": "Read", "tool_input": {"file_path": path}});
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "worker-boundary"])
        .env("HOME", home)
        .env("CLAUDE_PROJECT_DIR", &project)
        .env("MAKIBA_WORKERS_DIR", dir.join("workers"))
        .env("MAKIBA_DOCS_DIR", dir.join("docs"))
        .env(read_scope::VAR, &file)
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

#[test]
fn the_hook_refuses_it() {
    let home = item_one_home();
    for (who, settings) in [
        ("the curator", curator(&home).1),
        ("a worker", worker(&home, &["rust", "node"]).1),
    ] {
        for rel in ITEM_ONE_REFUSED {
            let (code, err) = hook_read(&home, &settings, &home.join(rel));
            assert_eq!(
                code, 2,
                "{who}: the hook let ~/{rel} be read: {err} {settings}"
            );
        }
        for rel in ITEM_ONE_READABLE {
            let (code, err) = hook_read(&home, &settings, &home.join(rel));
            assert_eq!(code, 0, "{who}: the hook refused ~/{rel}: {err} {settings}");
        }
    }
}

#[test]
fn each_manager_is_narrowed_to_its_parts() {
    let home = new_dir();
    for f in [
        ".rustup/settings.toml",
        ".rustup/x",
        ".rustup/toolchains/stable/bin/rustc",
        ".rustup/toolchains/stable/lib/librustc.so",
        ".nvm/nvm.sh",
        ".nvm/x",
        ".nvm/alias/default",
        ".volta/bin/volta",
        ".volta/layout.v4",
        ".volta/x",
        ".volta/tools/image/node/22/bin/node",
        ".local/share/fnm/fnm",
        ".local/share/fnm/x",
        ".local/share/fnm/node-versions/v22/installation/bin/node",
        ".pyenv/bin/pyenv",
        ".pyenv/shims/python",
        ".pyenv/version",
        ".pyenv/x",
        ".pyenv/versions/3.12/bin/python",
        "go/bin/gopls",
        "go/pkg/mod/m",
        "go/x",
        "sdk/go1.22/src/fmt/print.go",
        "sdk/x",
        ".local/share/pnpm/pnpm",
        ".local/share/pnpm/.npmrc",
        ".local/share/pnpm/store/v3/s",
        ".local/share/pnpm/global/5/g",
    ] {
        touch(&home.join(f));
    }
    let readable = [
        ".rustup/settings.toml",
        ".rustup/toolchains/stable/bin/rustc",
        ".rustup/toolchains/stable/lib/librustc.so",
        ".nvm/nvm.sh",
        ".nvm/alias/default",
        ".volta/bin/volta",
        ".volta/layout.v4",
        ".volta/tools/image/node/22/bin/node",
        ".local/share/fnm/fnm",
        ".local/share/fnm/node-versions/v22/installation/bin/node",
        ".pyenv/bin/pyenv",
        ".pyenv/shims/python",
        ".pyenv/version",
        ".pyenv/versions/3.12/bin/python",
        "go/bin/gopls",
        "go/pkg/mod/m",
        "sdk/go1.22/src/fmt/print.go",
        ".local/share/pnpm/pnpm",
        ".local/share/pnpm/store/v3/s",
        ".local/share/pnpm/global/5/g",
    ];
    let refused = [
        ".rustup/x",
        ".nvm/x",
        ".volta/x",
        ".local/share/fnm/x",
        ".pyenv/x",
        "go/x",
        "sdk/x",
        ".local/share/pnpm/.npmrc",
    ];
    let (lists, settings, kept) = curator(&home);
    assert_reads("the curator", &home, &lists, &readable, &refused, &settings);
    for manager in [
        ".rustup",
        ".nvm",
        ".volta",
        ".local/share/fnm",
        ".pyenv",
        "go",
        "sdk",
        ".local/share/pnpm",
    ] {
        assert!(
            !kept.contains(&home.join(manager)),
            "the curator reopens ~/{manager} whole: {settings}"
        );
    }
    let (lists, settings, _) = worker(&home, &["rust", "node", "pnpm", "python", "go"]);
    assert_reads("a worker", &home, &lists, &readable, &refused, &settings);
}

#[test]
fn a_bin_folder_with_a_credential_keeps_its_other_files() {
    let home = new_dir();
    for f in [
        ".cargo/bin/cargo",
        ".cargo/bin/rustup",
        ".cargo/bin/credentials.toml",
        ".cargo/bin/sub/x",
    ] {
        touch(&home.join(f));
    }
    link(&home, ".cargo/bin/rustup", ".cargo/bin/cargo-fmt");
    for (who, (lists, settings, kept)) in [
        ("the curator", curator(&home)),
        ("a worker", worker(&home, &["rust"])),
    ] {
        assert_reads(
            who,
            &home,
            &lists,
            &[".cargo/bin/cargo", ".cargo/bin/rustup"],
            &[".cargo/bin/credentials.toml", ".cargo/bin/sub/x"],
            &settings,
        );
        for not in [".cargo/bin", ".cargo/bin/cargo-fmt", ".cargo/bin/sub"] {
            assert!(
                !kept.contains(&home.join(not)),
                "{who}: allowRead holds ~/{not}: {settings}"
            );
        }
        // A link of a split bin folder is read where it leads: rustup's proxy runs.
        let (code, err) = hook_read(&home, &settings, &home.join(".cargo/bin/cargo-fmt"));
        assert_eq!(
            code, 0,
            "{who}: the hook refused the proxy cargo-fmt: {err} {settings}"
        );
    }

    // A bin location that cannot be listed (here a file) is left out, with words.
    let home = new_dir();
    touch(&home.join(".bun/bin"));
    touch(&home.join(".bun/install/cache/c"));
    let (kept, left) = read_scope::reads(&home, &["bun"], &[]);
    assert!(
        !kept.contains(&home.join(".bun/bin")),
        "an unlistable bin location is kept: {kept:?}"
    );
    assert!(
        left.iter().any(|(s, _)| s == "~/.bun/bin"),
        "an unlistable bin location is left out with no words: {left:?}"
    );
    assert!(
        kept.contains(&home.join(".bun/install")),
        "the unlistable bin location took its neighbours with it: {kept:?}"
    );
    let tools = read_scope::tools(&home);
    assert!(
        !tools.contains(&home.join(".bun/bin")),
        "the curator keeps an unlistable bin location: {tools:?}"
    );
}

#[test]
fn a_tree_holding_a_tool_location_is_left_out() {
    let home = new_dir();
    for f in [".cargo/bin/cargo", ".cargo/credentials.toml", ".cargo/env"] {
        touch(&home.join(f));
    }
    link(&home, ".cargo", ".cache/node");
    for (who, (lists, settings, kept)) in [
        ("the curator", curator(&home)),
        ("a worker", worker(&home, &["rust", "node"])),
    ] {
        assert!(
            !kept.contains(&home.join(".cargo")),
            "{who}: ~/.cache/node -> ~/.cargo reopens ~/.cargo: {settings}"
        );
        assert_reads(
            who,
            &home,
            &lists,
            &[".cargo/bin/cargo"],
            &[".cargo/credentials.toml", ".cargo/env"],
            &settings,
        );
    }
    let (_, left) = read_scope::reads(&home, &["node"], &[]);
    assert!(
        left.iter().any(|(s, _)| s == "~/.cache/node"),
        "the tree holding a bin location is left out with no words: {left:?}"
    );
}

#[test]
fn lib_folders_and_caches_stay_whole() {
    let home = new_dir();
    for f in [
        ".cargo/registry/src/c/lib.rs",
        ".nvm/nvm.sh",
        ".nvm/versions/node/v1/bin/node",
        ".nvm/versions/node/v1/lib/node_modules/npm/.npmrc",
        ".nvm/versions/node/v1/lib/node_modules/npm/index.js",
    ] {
        touch(&home.join(f));
    }
    for (who, (lists, settings, kept)) in [
        ("the curator", curator(&home)),
        ("a worker", worker(&home, &["rust", "node"])),
    ] {
        assert_reads(
            who,
            &home,
            &lists,
            &[
                ".cargo/registry/src/c/lib.rs",
                ".nvm/versions/node/v1/lib/node_modules/npm/.npmrc",
                ".nvm/versions/node/v1/lib/node_modules/npm/index.js",
            ],
            &[],
            &settings,
        );
        for whole in [".cargo/registry", ".nvm/versions/node/v1/lib"] {
            assert!(
                kept.contains(&home.join(whole)),
                "{who}: ~/{whole} is not one entry: {settings}"
            );
        }
    }
}
