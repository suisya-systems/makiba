//! Issue 2044 (#1996 slice C): a tool place never reopens a credential-named file inside it. The
//! read lists makibad builds (`read_scope::tools` for the curator and the secretary's Bash,
//! `read_scope::reads` for a worker launch) leave out each credential-named entry inside a tool
//! place, and the place a credential-named link inside one leads to, while the rest of the place
//! stays readable; the hook `worker-boundary`, which reads the same lists, refuses them too. A
//! place that cannot be read whole, or holds more entries than the walk reads, is left out; a
//! source file named `credentials.*` narrows nothing.

use makiba::agents::PRIVATE_PLACES;
use makiba::agents::read_scope::{self, Lists};
use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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

/// A new folder, by its real path.
fn new_dir() -> PathBuf {
    std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap()
}

/// A home with a credential file inside `.cargo/bin` and inside `.nvm`, home's own `.npmrc`, and
/// the files beside them that must stay readable.
fn home() -> PathBuf {
    let home = new_dir();
    for f in [
        ".cargo/bin/cargo",
        ".cargo/bin/credentials.toml",
        ".nvm/x/node",
        ".nvm/x/.npmrc",
        ".nvm/nvm.sh",
        ".npmrc",
    ] {
        touch(&home.join(f));
    }
    home
}

/// The denies a worker's settings carry: home, then the private places and git's credential files.
fn deny() -> Vec<String> {
    let mut deny: Vec<String> = vec!["~".into()];
    deny.extend(PRIVATE_PLACES.iter().map(|p| p.to_string()));
    deny.extend([
        "~/.git-credentials".into(),
        "~/.config/git/credentials".into(),
    ]);
    deny
}

/// The settings a launch with the tool places `tools` gets under `home`, as makibad writes them.
fn settings(home: &Path, tools: &[PathBuf]) -> Value {
    let deny = deny();
    let scope = read_scope::allowed(&[], tools, &deny, home, Path::new(read_scope::MOUNT_ROOT));
    json!({"sandbox": {"filesystem": {
        "allowRead": scope.kept.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
        "denyRead": deny,
    }}})
}

fn allow_read(settings: &Value) -> Vec<PathBuf> {
    settings["sandbox"]["filesystem"]["allowRead"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| PathBuf::from(v.as_str().unwrap()))
        .collect()
}

/// The worker launch's tool places for a project of the rust and node groups.
fn worker_tools(home: &Path) -> (Vec<PathBuf>, Vec<(String, String)>) {
    read_scope::reads(home, &["rust", "node"], &[])
}

/// Asserts, for the settings `s` under `home`, that each of `refused` (relative to home) is not
/// readable and no `allowRead` entry is or holds it, and that each of `readable` is readable.
fn assert_lists(what: &str, home: &Path, s: &Value, refused: &[&str], readable: &[&str]) {
    let lists = Lists::of(s, home);
    let allow = allow_read(s);
    for r in refused {
        let p = home.join(r);
        assert!(!lists.may_read(&p), "{what}: {r} is readable: {s}");
        assert!(
            !allow.iter().any(|a| p.starts_with(a)),
            "{what}: an allowRead entry is or holds {r}: {s}"
        );
    }
    for r in readable {
        assert!(
            lists.may_read(&home.join(r)),
            "{what}: {r} is not readable: {s}"
        );
    }
}

/// The exit code and standard error of `makiba hook worker-boundary` on a Read of `file`, with the
/// lists of the settings `s` written to a file the hook is pointed at, and `HOME` at `home`.
fn hook_read(home: &Path, s: &Value, file: &Path) -> (i32, String) {
    let dir = new_dir();
    let project = dir.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let scope = dir.join("settings.json");
    std::fs::write(&scope, s.to_string()).unwrap();
    let payload =
        json!({"tool_name": "Read", "tool_input": {"file_path": file.display().to_string()}});
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "worker-boundary"])
        .env("HOME", home)
        .env("MAKIBA_WORKERS_DIR", dir.join("workers"))
        .env("MAKIBA_DOCS_DIR", dir.join("docs"))
        .env("CLAUDE_PROJECT_DIR", &project)
        .env(read_scope::VAR, &scope)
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

fn assert_hook(home: &Path, s: &Value, refused: &[&str], readable: &[&str]) {
    for r in refused {
        let (code, err) = hook_read(home, s, &home.join(r));
        assert_eq!(code, 2, "the hook let a Read of {r} through: {err} {s}");
    }
    for r in readable {
        let (code, err) = hook_read(home, s, &home.join(r));
        assert_eq!(code, 0, "the hook refused a Read of {r}: {err} {s}");
    }
}

#[test]
fn the_sandbox_lists_refuse_a_credential_inside_a_tools_entry() {
    let home = home();
    let s = settings(&home, &read_scope::tools(&home));
    assert_lists(
        "tools",
        &home,
        &s,
        &[".cargo/bin/credentials.toml", ".nvm/x/.npmrc", ".npmrc"],
        &[".cargo/bin/cargo", ".nvm/x/node", ".nvm/nvm.sh"],
    );
}

#[test]
fn a_worker_launch_list_refuses_it_too() {
    let home = home();
    let (tools, left) = worker_tools(&home);
    assert!(
        !left.iter().any(|(_, why)| why.contains("cannot be read")),
        "a readable place was left out: {left:?}"
    );
    let s = settings(&home, &tools);
    assert_lists(
        "reads",
        &home,
        &s,
        &[".cargo/bin/credentials.toml", ".nvm/x/.npmrc", ".npmrc"],
        &[".cargo/bin/cargo", ".nvm/x/node", ".nvm/nvm.sh"],
    );
}

#[test]
fn the_hook_refuses_it() {
    let home = home();
    for tools in [read_scope::tools(&home), worker_tools(&home).0] {
        let s = settings(&home, &tools);
        assert_hook(
            &home,
            &s,
            &[".cargo/bin/credentials.toml", ".nvm/x/.npmrc"],
            &[".cargo/bin/cargo", ".nvm/x/node"],
        );
    }
}

#[test]
fn an_unreadable_folder_in_the_walk_leaves_the_entry_out() {
    let home = home();
    let locked = home.join(".nvm/x/locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let readable = std::fs::read_dir(&locked).is_ok();
    let built = (!readable).then(|| (read_scope::tools(&home), worker_tools(&home)));
    // not an executable: a folder's mode given back so the folder can be removed, nothing runs it
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        !readable,
        "{} can be read at mode 000 (run as root?): the case cannot be judged",
        locked.display()
    );
    let (tools, (worker, left)) = built.unwrap();
    for (what, t) in [("tools", &tools), ("reads", &worker)] {
        let s = settings(&home, t);
        let allow = allow_read(&s);
        assert!(
            !allow.iter().any(|a| a.starts_with(home.join(".nvm"))),
            "{what}: a piece of the unreadable .nvm is kept: {s}"
        );
        assert_lists(
            what,
            &home,
            &s,
            &[".nvm/x/node", ".nvm/nvm.sh", ".nvm/x/.npmrc"],
            &[".cargo/bin/cargo"],
        );
    }
    let nvm = home.join(".nvm").display().to_string();
    assert!(
        left.iter().any(|(p, _)| *p == nvm),
        "reads does not name .nvm as left out: {left:?}"
    );
}

#[test]
fn a_stray_source_file_leaves_the_cache_whole() {
    let home = home();
    touch(&home.join(".cargo/registry/src/c/src/credentials.rs"));
    touch(&home.join(".cargo/registry/src/c/src/lib.rs"));
    let tools = read_scope::tools(&home);
    assert!(
        tools.contains(&home.join(".cargo/registry")),
        "a credentials.rs narrowed the registry: {tools:?}"
    );

    touch(&home.join(".cargo/registry/src/c/credentials.json"));
    for (what, t) in [
        ("tools", read_scope::tools(&home)),
        ("reads", worker_tools(&home).0),
    ] {
        let s = settings(&home, &t);
        assert_lists(
            what,
            &home,
            &s,
            &[".cargo/registry/src/c/credentials.json"],
            &[
                ".cargo/registry/src/c/src/lib.rs",
                ".cargo/registry/src/c/src/credentials.rs",
            ],
        );
    }
}

#[test]
fn a_credential_named_folder_and_link_and_pattern_names() {
    let home = home();
    touch(&home.join(".nvm/x/credentials/token"));
    link(&home, ".npmrc", ".nvm/x/alias");
    touch(&home.join(".nvm/x/a*b"));
    touch(&home.join(".nvm/w*z/.npmrc"));
    touch(&home.join(".nvm/w*z/node"));
    touch(&home.join(".nvm/wAz/.npmrc"));
    for (what, t) in [
        ("tools", read_scope::tools(&home)),
        ("reads", worker_tools(&home).0),
    ] {
        let s = settings(&home, &t);
        let allow = allow_read(&s);
        assert!(
            !allow
                .iter()
                .any(|a| a.to_string_lossy().contains(['*', '?', '[', ']'])),
            "{what}: an allowRead entry holds a pattern character: {s}"
        );
        assert_lists(
            what,
            &home,
            &s,
            &[
                ".nvm/x/credentials/token",
                ".npmrc",
                ".nvm/w*z/node",
                ".nvm/w*z/.npmrc",
                ".nvm/wAz/.npmrc",
            ],
            &[".nvm/x/node", ".nvm/nvm.sh", ".cargo/bin/cargo"],
        );
    }
}

#[test]
fn a_credential_named_link_closes_its_target() {
    let home = home();
    touch(&home.join(".nvm/y/token"));
    touch(&home.join(".nvm/y/other"));
    link(&home, ".nvm/y/token", ".nvm/y/.npmrc");
    touch(&home.join(".cargo/bin/secret"));
    link(&home, ".cargo/bin/secret", ".nvm/z/credentials");
    touch(&home.join(".cargo/bin/secret2"));
    link(&home, ".cargo/bin/secret2", ".nvm/credentials/.npmrc");
    let refused = [
        ".nvm/y/token",
        ".nvm/y/.npmrc",
        ".cargo/bin/secret",
        ".nvm/z/credentials",
        ".cargo/bin/secret2",
        ".nvm/credentials/.npmrc",
    ];
    let readable = [".cargo/bin/cargo", ".nvm/y/other", ".nvm/x/node"];
    for (what, t) in [
        ("tools", read_scope::tools(&home)),
        ("reads", worker_tools(&home).0),
    ] {
        let s = settings(&home, &t);
        let lists = Lists::of(&s, &home);
        for r in refused {
            assert!(
                !lists.may_read(&home.join(r)),
                "{what}: {r} is readable: {s}"
            );
        }
        for r in readable {
            assert!(
                lists.may_read(&home.join(r)),
                "{what}: {r} is not readable: {s}"
            );
        }
        assert_hook(&home, &s, &refused, &readable);
    }
}

#[test]
fn the_walk_is_capped() {
    let home = home();
    let nvm = home.join(".nvm");
    let (kept, left) = read_scope::narrow(std::slice::from_ref(&nvm), 3);
    assert!(
        !kept.iter().any(|k| k.starts_with(&nvm)),
        "a place past the cap is kept: {kept:?}"
    );
    assert!(
        left.iter().any(|(p, _)| *p == nvm),
        "a place past the cap is not named left out: {left:?}"
    );
    let (kept, left) = read_scope::narrow(std::slice::from_ref(&nvm), 1000);
    assert!(
        kept.contains(&nvm.join("nvm.sh")) && kept.contains(&nvm.join("x/node")),
        "a place within the cap is not split into pieces: {kept:?} {left:?}"
    );
    const { assert!(read_scope::WALK_CAP >= 1_000_000) };
}
