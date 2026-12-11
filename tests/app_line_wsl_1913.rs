//! Issue 1913: the line that adds the organization to the app names the app's `hc.exe` and a WSL
//! machine, so `makiba up` and `makiba setup` (also with `--read`) print it only in a WSL shell,
//! one with `WSL_DISTRO_NAME` or `WSL_INTEROP` set and not empty.
//!
//! Each run is a child with a cleared environment, so the variables of the host that runs the test
//! count for nothing. `setup` runs with the door off (`MAKIBA_DOOR=none`): it fails before it
//! reads anything, and the line follows its error as it follows every end of `setup`.

mod common;

use common::makibad;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const SESSION: &str = "makiba-app-1913";

/// A shell's variables, and whether it is a WSL one.
const SHELLS: [(&[(&str, &str)], bool); 5] = [
    (&[], false),
    (&[("WSL_DISTRO_NAME", ""), ("WSL_INTEROP", "")], false),
    (&[("WSL_DISTRO_NAME", "Ubuntu")], true),
    (&[("WSL_INTEROP", "/run/WSL/1_interop")], true),
    (
        &[
            ("WSL_DISTRO_NAME", "Ubuntu"),
            ("WSL_INTEROP", "/run/WSL/1_interop"),
        ],
        true,
    ),
];

/// `stdout` holds the line once for a WSL shell, and no word of it for another.
fn check(out: &Output, wsl: bool, what: &str) {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let all = format!("{what}\n{stdout}{}", String::from_utf8_lossy(&out.stderr));
    let want = format!(
        "app: to see this organization in the app, run on the app's machine: hc.exe machine add \
         wsl --name {SESSION} --session {SESSION}"
    );
    if wsl {
        assert_eq!(stdout.lines().filter(|l| *l == want).count(), 1, "{all}");
    } else {
        assert!(!stdout.contains("app: to see this organization"), "{all}");
        assert!(!stdout.contains("hc.exe"), "{all}");
    }
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Ends the `makibad` that `makiba up` started under `root`, passed or failed.
struct Makibad(PathBuf);

impl Drop for Makibad {
    fn drop(&mut self) {
        let lock = self.0.join("state/makiba/makibad.lock");
        let Some(pid) = std::fs::read_to_string(lock)
            .ok()
            .and_then(|p| p.trim().parse::<i32>().ok())
        else {
            return;
        };
        unsafe { libc::kill(pid, libc::SIGTERM) };
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until && unsafe { libc::kill(pid, 0) } == 0 {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
fn makiba_up_prints_the_app_line_only_in_a_wsl_shell() {
    for (vars, wsl) in SHELLS {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let _makibad = Makibad(root.clone());
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let (major, minor, patch) = makiba::agents::version::LOWEST;
        script(
            &bin.join("claude"),
            &format!("echo '{major}.{minor}.{patch} (Claude Code)'"),
        );
        script(&bin.join("hc"), "exit 0");
        let mut up = makibad::up(&root);
        up.arg("--no-secretary")
            .env_clear()
            .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(&root))
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("HOME", root.join("home"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("HC_BIN", bin.join("hc"))
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE_SESSION", SESSION)
            .stdin(Stdio::null());
        for (k, v) in vars {
            up.env(k, v);
        }
        let out = up.output().unwrap();
        assert!(out.status.success(), "{vars:?}: {out:?}");
        check(&out, wsl, &format!("up with {vars:?}"));
    }
}

#[test]
fn makiba_setup_prints_the_app_line_only_in_a_wsl_shell() {
    let plain: &[&str] = &["setup", "acme/shop"];
    let kept: &[&str] = &["setup", "acme/shop", "--slug", "shop", "--read", "1"];
    for args in [plain, kept] {
        for (vars, wsl) in SHELLS {
            let tmp = tempfile::tempdir().unwrap();
            let mut setup = Command::new(MAKIBA);
            setup
                .args(args)
                .env_clear()
                .env("HOME", tmp.path())
                .env("MAKIBA_DOOR", "none")
                .env("MAKIBA_GH", tmp.path().join("no-gh"))
                .env("MAKIBA_BASE_SESSION", SESSION)
                .envs(vars.iter().copied())
                .stdin(Stdio::null());
            let out = setup.output().unwrap();
            let what = format!("{args:?} with {vars:?}");
            // The door is off, so `setup` ends in its error; the line comes all the same.
            assert_eq!(
                out.status.code(),
                Some(makiba::spec::ErrorKind::Unavailable.exit_code()),
                "{what}: {out:?}"
            );
            check(&out, wsl, &what);
        }
    }
}
