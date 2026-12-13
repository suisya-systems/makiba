//! Issue 2034: a `TOOLS` entry that is itself a link reopens no credential file of its target.
//! `~/.cargo/bin -> ~/.cargo` and `~/.local/bin -> ~/.cargo` (with no `~/.cargo/bin` beside it)
//! leave `~/.cargo/credentials.toml` and `~/.cargo/credentials` refused, and an entry whose target
//! lies outside home reopens nothing under home, not even through a link in that target.
//!
//! Each case builds a fixture home of its own and reads the lists makibad builds for it through
//! the public entry points (`read_scope::tools` for the curator, `read_scope::reads` for a worker,
//! then `read_scope::allowed`), judged as the hook judges a read (`Lists::may_read`) and by the
//! hook `makiba hook worker-boundary` itself. No network and no socket.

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

/// A link at `at` to `target`, both absolute.
fn link(target: &Path, at: &Path) {
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(target, at).unwrap();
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
/// the hook's lists and the settings.
fn scope(home: &Path, tools: &[PathBuf]) -> (Lists, Value) {
    let deny = deny();
    let kept = read_scope::allowed(&[], tools, &deny, home, Path::new(read_scope::MOUNT_ROOT)).kept;
    let settings = json!({"sandbox": {"filesystem": {
        "allowRead": kept.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
        "denyRead": deny,
    }}});
    (Lists::of(&settings, home), settings)
}

/// The curator's and a worker's (group `rust`) read scopes for `home`.
fn both(home: &Path) -> [(&'static str, (Lists, Value)); 2] {
    [
        ("the curator", scope(home, &read_scope::tools(home))),
        (
            "a worker",
            scope(home, &read_scope::reads(home, &["rust"], &[]).0),
        ),
    ]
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

/// Assert that, for the curator and a worker, the lists and the hook refuse each of `refused`
/// and let each of `readable` be read (absolute paths).
fn assert_refused(case: &str, home: &Path, readable: &[PathBuf], refused: &[PathBuf]) {
    for (who, (lists, settings)) in both(home) {
        for p in refused {
            assert!(
                !lists.may_read(p),
                "{case}: {who}: {} is readable: {settings}",
                p.display()
            );
            let (code, err) = hook_read(home, &settings, p);
            assert_eq!(
                code,
                2,
                "{case}: {who}: the hook let {} be read: {err} {settings}",
                p.display()
            );
        }
        for p in readable {
            assert!(
                lists.may_read(p),
                "{case}: {who}: {} is not readable: {settings}",
                p.display()
            );
        }
    }
}

/// A `~/.cargo` holding credential files beside a plain one.
fn cargo_home() -> PathBuf {
    let home = new_dir();
    for f in [
        ".cargo/credentials.toml",
        ".cargo/credentials",
        ".cargo/env",
        ".cargo/registry/src/c/lib.rs",
    ] {
        touch(&home.join(f));
    }
    home
}

fn credentials(home: &Path) -> Vec<PathBuf> {
    vec![
        home.join(".cargo/credentials.toml"),
        home.join(".cargo/credentials"),
    ]
}

#[test]
fn cargo_bin_linked_to_cargo_keeps_the_credentials_refused() {
    let home = cargo_home();
    link(&home.join(".cargo"), &home.join(".cargo/bin"));
    assert_refused("~/.cargo/bin -> ~/.cargo", &home, &[], &credentials(&home));
}

#[test]
fn local_bin_linked_to_cargo_keeps_the_credentials_refused() {
    let home = cargo_home();
    link(&home.join(".cargo"), &home.join(".local/bin"));
    assert_refused("~/.local/bin -> ~/.cargo", &home, &[], &credentials(&home));
}

#[test]
fn a_target_outside_home_reopens_nothing_under_home() {
    // `~/.local/bin` and `~/.cache/sccache` lead outside home, to folders that hold a link to
    // the credential file and a credential file of their own.
    let home = cargo_home();
    let outside = new_dir();
    touch(&outside.join("bin/tool"));
    touch(&outside.join("bin/credentials.toml"));
    link(
        &home.join(".cargo/credentials.toml"),
        &outside.join("bin/key"),
    );
    touch(&outside.join("cache/blob"));
    link(
        &home.join(".cargo/credentials.toml"),
        &outside.join("cache/key"),
    );
    link(&outside.join("bin"), &home.join(".local/bin"));
    link(&outside.join("cache"), &home.join(".cache/sccache"));
    for (who, (_, settings)) in both(&home) {
        let allow: Vec<PathBuf> = settings["sandbox"]["filesystem"]["allowRead"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| PathBuf::from(v.as_str().unwrap()))
            .collect();
        // The fixture home holds no tool place but `~/.cargo/registry`.
        for a in allow.iter().filter(|a| a.starts_with(&home)) {
            assert_eq!(
                *a,
                home.join(".cargo/registry"),
                "{who}: a target outside home reopens {} under home: {settings}",
                a.display()
            );
        }
        // The lists compare paths as spelled; the hook resolves a link before it asks them.
        for key in [outside.join("bin/key"), outside.join("cache/key")] {
            let (code, err) = hook_read(&home, &settings, &key);
            assert_eq!(
                code,
                2,
                "{who}: the hook let {} (a link to the credential file) be read: {err} {settings}",
                key.display()
            );
        }
    }
    assert_refused(
        "a target outside home",
        &home,
        &[outside.join("bin/tool"), outside.join("cache/blob")],
        &credentials(&home),
    );
}
