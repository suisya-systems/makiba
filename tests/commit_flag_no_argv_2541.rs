//! Issue 2541 (line L-K3): git's hook `prepare-commit-msg` refuses a commit whose git shows no
//! argv, on Linux and on macOS alike, since the flag that skips the hooks cannot be ruled out
//! then: for a process that ended and is not yet reaped (it still has its id, and shows no
//! argument), and for one that is gone.
//!
//! The real commits, with the flag and with a message that holds its letters, are in
//! tests/commit_flag_git_side.rs and tests/rebase_continue_flag.rs, for both systems.
//!
//! Not run on macOS by this change's author: see the pull request.

use std::process::{Child, Command, Stdio};

/// The exit code and standard error of `makiba hook prepare-commit-msg <pid> <message file>` in a
/// repository of its own with a hooks path, as a worker's has, where nothing but the flag check
/// refuses.
fn flag_hook(pid: u32) -> (i32, String) {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "core.hooksPath", "no-hooks"],
    ] {
        let status = Command::new("git")
            .args(args)
            .env("HOME", dir.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(dir.path())
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?}");
    }
    let message = dir.path().join("COMMIT_EDITMSG");
    std::fs::write(&message, "a message\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "prepare-commit-msg", &pid.to_string()])
        .arg(&message)
        .env("HOME", dir.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(dir.path())
        .stdin(Stdio::null())
        .output()
        .expect("run makiba");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// A child that has ended and is not reaped.
fn ended() -> Child {
    // SAFETY: an all-zero siginfo_t is a valid value.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let child = Command::new("true").spawn().expect("run true");
    // SAFETY: `info` is owned by this frame; WNOWAIT leaves the child to be reaped by `wait`.
    let rc = unsafe {
        libc::waitid(
            libc::P_PID,
            child.id() as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOWAIT,
        )
    };
    assert_eq!(rc, 0, "waitid: {}", std::io::Error::last_os_error());
    child
}

fn refused(what: &str, (code, err): (i32, String)) {
    assert_eq!(code, 1, "{what} was not refused: {err}");
    assert!(
        err.contains("makiba: refused by hook prepare-commit-msg (line L-K3: ")
            && err.contains("Matched: \"the argv of git\""),
        "{what}: {err}"
    );
}

#[test]
fn a_git_that_shows_an_empty_argv_is_refused() {
    let mut child = ended();
    let answer = flag_hook(child.id());
    child.wait().unwrap();
    refused("a process that shows no argument", answer);
}

#[test]
fn a_git_that_is_gone_is_refused() {
    let mut child = ended();
    child.wait().unwrap();
    refused("a process that is gone", flag_hook(child.id()));
}
