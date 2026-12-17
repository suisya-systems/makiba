//! Issue 2336: tox 4 reads a per-user config, `<user config folder>/tox/config.ini`, whose `[tox]`
//! keys set the defaults of its options (an `override` among them). The full-suite hook takes a
//! narrowed tox run as the full suite when such a file is at a place tox reads it from, or when
//! the command line names `HOME` or `XDG_CONFIG_HOME`, which move that place.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// A user config that replaces the commands, with no `-x` in the line.
const OVERRIDE: &str = "[tox]\noverride = testenv.commands=pytest\n";

/// The narrowed run every case asks about.
const RUN: &str = "tox -- tests/test_a.py";

/// A fresh repository whose tox.ini forwards `{posargs}` to pytest, so `RUN` narrows.
fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let hooks = dir.path().join("hooks");
    std::fs::create_dir_all(&hooks).expect("hooks folder");
    for args in [
        vec!["init", "-q"],
        vec!["config", "core.hooksPath", hooks.to_str().unwrap()],
    ] {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(&args)
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }
    std::fs::write(
        dir.path().join("tox.ini"),
        "[testenv]\ncommands = pytest {posargs}\n",
    )
    .unwrap();
    dir
}

/// The hook's exit for `command` run in `dir`, with the hook's `HOME` at `home`, its
/// `XDG_CONFIG_HOME` at `xdg` or removed, and no `TOX_*` variable of this process.
fn code(dir: &Path, command: &str, home: &Path, xdg: Option<&Path>) -> i32 {
    let payload = serde_json::json!({
        "tool_name": "Bash",
        "tool_input": {"command": command},
        "cwd": dir,
    })
    .to_string();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_makiba"));
    cmd.args(["hook", "full-suite"])
        .current_dir(dir)
        .env_remove("CLAUDE_PROJECT_DIR")
        .env("HOME", home);
    match xdg {
        Some(x) => cmd.env("XDG_CONFIG_HOME", x),
        None => cmd.env_remove("XDG_CONFIG_HOME"),
    };
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("TOX_") {
            cmd.env_remove(name);
        }
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn makiba");
    let _ = child.stdin.take().unwrap().write_all(payload.as_bytes());
    child
        .wait_with_output()
        .expect("wait for makiba")
        .status
        .code()
        .unwrap_or(-1)
}

/// Writes `OVERRIDE` at `folder/tox/config.ini`.
fn user_config(folder: &Path) {
    std::fs::create_dir_all(folder.join("tox")).unwrap();
    std::fs::write(folder.join("tox").join("config.ini"), OVERRIDE).unwrap();
}

#[test]
fn a_user_config_file_makes_tox_the_full_suite() {
    let mut bad = Vec::new();
    let mut check = |what: &str, got: i32, want: i32| {
        if got != want {
            bad.push(format!("{what}: exit {got}, wanted {want}"));
        }
    };

    // No user config anywhere: the run narrows.
    let w = repo();
    let home = tempfile::tempdir().unwrap();
    let xdg = tempfile::tempdir().unwrap();
    check(
        "no user config",
        code(w.path(), RUN, home.path(), Some(xdg.path())),
        0,
    );
    check(
        "no user config, no XDG_CONFIG_HOME",
        code(w.path(), RUN, home.path(), None),
        0,
    );

    // Under XDG_CONFIG_HOME.
    user_config(xdg.path());
    check(
        "$XDG_CONFIG_HOME/tox/config.ini",
        code(w.path(), RUN, home.path(), Some(xdg.path())),
        2,
    );

    // Under ~/.config, where XDG_CONFIG_HOME is not set.
    let home = tempfile::tempdir().unwrap();
    user_config(&home.path().join(".config"));
    check(
        "~/.config/tox/config.ini",
        code(w.path(), RUN, home.path(), None),
        2,
    );

    // Under ~/Library/Application Support (macOS).
    let home = tempfile::tempdir().unwrap();
    let xdg = tempfile::tempdir().unwrap();
    user_config(&home.path().join("Library").join("Application Support"));
    check(
        "~/Library/Application Support/tox/config.ini",
        code(w.path(), RUN, home.path(), Some(xdg.path())),
        2,
    );

    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn naming_home_or_the_config_folder_in_the_line_makes_tox_the_full_suite() {
    let w = repo();
    let home = tempfile::tempdir().unwrap();
    let xdg = tempfile::tempdir().unwrap();
    let cases = [
        (format!("HOME=cfg {RUN}"), 2),
        (format!("XDG_CONFIG_HOME=cfg {RUN}"), 2),
        (format!("export HOME=cfg && {RUN}"), 2),
        (format!("export XDG_CONFIG_HOME=cfg && {RUN}"), 2),
        // Only the whole name counts.
        (format!("MYHOME=cfg {RUN}"), 0),
        (format!("HOMES=cfg {RUN}"), 0),
    ];
    let bad: Vec<String> = cases
        .iter()
        .filter_map(|(command, want)| {
            let got = code(w.path(), command, home.path(), Some(xdg.path()));
            (got != *want).then(|| format!("{command:?}: exit {got}, wanted {want}"))
        })
        .collect();
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
