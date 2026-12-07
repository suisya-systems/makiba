//! Issue 1431: a `makibad` of another build that starts while `makiba upgrade` runs the new file's
//! `up` is not reported as the new one. `up` accepts a `makibad` that already runs, so the release
//! here starts one of the commit `OLD` first thing in its own `up`, after `upgrade` looked.

mod common;

use common::makibad;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const OLD: &str = "0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a";
const NEW: &str = "1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b";

fn script(path: &Path, body: &str) {
    common::exe::write(path, format!("#!/bin/sh\n{body}\n"));
}

/// Ends the `makibad` whose lock file this is.
struct End(std::path::PathBuf);

impl Drop for End {
    fn drop(&mut self) {
        let pid: i32 = fs::read_to_string(&self.0)
            .ok()
            .and_then(|p| p.trim().parse().ok())
            .unwrap_or(0);
        let held = || fs::File::open(&self.0).is_ok_and(|f| f.try_lock().is_err());
        if pid > 1 && held() {
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let until = Instant::now() + Duration::from_secs(10);
            while held() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

#[test]
fn a_makibad_started_during_the_new_files_up_is_not_taken_for_the_new_one() {
    refused(":");
}

/// As an `up` that says something else of the running makibad (that it is stalled) and succeeds.
#[test]
fn an_up_that_does_not_say_it_started_makibad_is_not_a_success() {
    refused("echo 'makibad: stalled'; exit 0");
}

/// `upgrade` to a release whose `up` starts a makibad of `OLD`, runs `then` and goes on.
fn refused(then: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let release = root.join("rel/latest/download");
    for d in ["shims", "prefix/bin", "tmp", "stage", "rel/latest/download"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    let (a, b, c) = makiba::agents::version::LOWEST;
    script(
        &root.join("shims/claude"),
        &format!("echo '{a}.{b}.{c} (Claude Code)'"),
    );
    script(&root.join("shims/hc"), ":");
    let file = root.join("prefix/bin/makiba");
    common::exe::copy(Path::new(MAKIBA), &file);
    script(
        &root.join("stage/makiba"),
        &format!(
            "case \"$1\" in --version) echo 'makiba 9.8.7'; exit 0 ;;\n\
             up) MAKIBA_BUILD_COMMIT={OLD} '{MAKIBA}' up --no-secretary >/dev/null 2>&1; {then} ;; esac\n\
             MAKIBA_BUILD_COMMIT={NEW} exec '{MAKIBA}' \"$@\""
        ),
    );
    for t in [
        "linux-x86_64",
        "linux-aarch64",
        "macos-aarch64",
        "macos-x86_64",
    ] {
        let st = Command::new("tar")
            .arg("czf")
            .arg(release.join(format!("makiba-9.8.7-{t}.tar.gz")))
            .arg("-C")
            .arg(root.join("stage"))
            .arg("makiba")
            .status()
            .unwrap();
        assert!(st.success());
    }
    let st = Command::new("sh")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/release-manifest.sh"))
        .args(["make", "9.8.7", &format!("file://{}", release.display())])
        .arg(&release)
        .status()
        .unwrap();
    assert!(st.success());

    // `makiba upgrade` with no makibad running: its `down` finds none to stop.
    let _end = End(root.join("state/makiba/makibad.lock"));
    fs::create_dir_all(root.join("state/makiba")).unwrap();
    let path = std::env::var("PATH").unwrap();
    let out = Command::new(&file)
        .arg("upgrade")
        .env_clear()
        .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(&root))
        .env("PATH", format!("{}:{path}", root.join("shims").display()))
        .env("TMPDIR", root.join("tmp"))
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("HC_BIN", root.join("shims/hc"))
        .env("MAKIBA_BASE", "stub")
        .env("MAKIBA_DOOR", "none")
        .env("MAKIBA_PORT", "0")
        .env(
            "MAKIBA_RELEASES_URL",
            format!("file://{}", root.join("rel").display()),
        )
        .output()
        .unwrap();
    let said = format!(
        "{:?}\n{}{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!out.status.success(), "{said}");
    assert!(said.contains("a makibad was started meanwhile"), "{said}");
    assert!(!said.contains("build: "), "{said}");
    assert!(
        said.contains(&format!("run {} down", file.display())),
        "{said}"
    );
}
