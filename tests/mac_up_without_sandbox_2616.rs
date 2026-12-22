//! Issue 2616, on macOS only: `makiba up`, run where the system refuses the start of
//! `/usr/bin/sandbox-exec` (inside a sandbox that denies only that, as the probe
//! `scripts/probes/agent-sandbox-reach.py` does), refuses and makes no state folder.
#![cfg(target_os = "macos")]

mod common;

use common::makibad;
use std::process::Command;

const REFUSES_ONE: &str =
    "(version 1)(allow default)(deny process-exec* (literal \"/usr/bin/sandbox-exec\"))";

#[test]
fn up_starts_nothing_where_the_system_refuses_a_sandbox() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let (a, b, c) = makiba::agents::version::LOWEST;
    common::exe::write(
        &bin.join("claude"),
        format!("#!/bin/sh\necho '{a}.{b}.{c} (Claude Code)'\n"),
    );
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    let out = Command::new("/usr/bin/sandbox-exec")
        .args(["-p", REFUSES_ONE, env!("CARGO_BIN_EXE_makiba"), "up"])
        .env_clear()
        .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(&root))
        .env("PATH", path)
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
    for key in ["seatbelt", "seatbelt_up"] {
        assert!(said.contains(&ja.get(key)), "{key}: {said}");
    }
    assert!(!root.join("state").exists(), "a state folder was made");
}
