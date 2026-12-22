//! Issue 2676: where no sandbox starts, `makiba up` refuses before it lists what is missing on the
//! machine, so none of the listing's programs runs (`gh` writes under `$XDG_STATE_HOME`, seen on
//! Linux). The cases on every system drive the function with a stand-in for `sandbox-exec`; the
//! macOS case drives `makiba up` itself and pins where `up` asks.

#[cfg(target_os = "macos")]
mod common;

use makiba::agents::SandboxTrial;
use makiba::spec::ErrorKind;
use makiba::up::listed_where_a_sandbox_starts;
use std::path::Path;

/// What the function gives with a trial that starts `program`, and whether the listing ran.
fn asked(program: Option<&str>) -> (Result<u8, ErrorKind>, bool) {
    let tmp = tempfile::tempdir().unwrap();
    let trial = program.map(|p| SandboxTrial::of(Path::new(p)));
    let mut ran = false;
    let got = listed_where_a_sandbox_starts(trial.as_ref(), &tmp.path().join("state"), || {
        ran = true;
        7
    });
    (got.map_err(|(kind, _)| kind), ran)
}

#[test]
fn nothing_is_listed_where_no_sandbox_starts() {
    assert_eq!(
        asked(Some("/usr/bin/false")),
        (Err(ErrorKind::Denied), false)
    );
}

#[test]
fn the_listing_runs_where_a_sandbox_starts_or_none_is_asked() {
    assert_eq!(asked(Some("/usr/bin/true")), (Ok(7), true));
    assert_eq!(asked(None), (Ok(7), true));
}

#[cfg(target_os = "macos")]
#[test]
fn up_runs_no_gh_where_the_system_refuses_a_sandbox() {
    use common::makibad;
    use std::process::Command;

    const REFUSES_ONE: &str =
        "(version 1)(allow default)(deny process-exec* (literal \"/usr/bin/sandbox-exec\"))";

    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let (a, b, c) = makiba::agents::version::LOWEST;
    common::exe::write(
        &bin.join("claude"),
        format!("#!/bin/sh\necho '{a}.{b}.{c} (Claude Code)'\n"),
    );
    let ran = root.join("gh-ran");
    common::exe::write(
        &bin.join("gh"),
        format!("#!/bin/sh\necho \"$@\" >> '{}'\n", ran.display()),
    );
    let path = std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    let out = Command::new("/usr/bin/sandbox-exec")
        .args(["-p", REFUSES_ONE, env!("CARGO_BIN_EXE_makiba"), "up"])
        .env_clear()
        .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(&root))
        .env("PATH", path)
        .env("MAKIBA_GH", bin.join("gh"))
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_RUNTIME_DIR", &root)
        .env("MAKIBA_BASE", "stub")
        .env("MAKIBA_DOOR", "none")
        .env("MAKIBA_PORT", "0")
        .env("LANG", "ja_JP.UTF-8")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{said}");
    let ja = makiba::words::Words::doctor("ja");
    assert!(said.contains(&ja.get("seatbelt_up")), "{said}");
    assert!(
        !ran.exists(),
        "gh was run: {}",
        std::fs::read_to_string(&ran).unwrap_or_default()
    );
    assert!(!root.join("state").exists(), "a state folder was made");
}
