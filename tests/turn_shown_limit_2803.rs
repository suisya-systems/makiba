//! Issue 2803: what the turn program writes for the screen never costs a command its place. Under the
//! lowest limit of open files with which a command that shows nothing waits, takes its place and
//! runs, and under those just above it, one that has a folder to write in does so too.
//!
//! The real makiba binary runs as `cargo` with a stand-in behind it. The test itself holds the only
//! place until the command says that it waits. No port and no socket is used; `CAP` only ends a hang.

mod common;

use makiba::agents::turn::{SECONDS_ENV, Turn};
use std::fs::File;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const CAP: Duration = Duration::from_secs(60);

fn until(what: &str, mut is: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is() {
        assert!(start.elapsed() < CAP, "still waiting: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Whether a command waits and then runs in its turn, with at most `limit` open files; what it said
/// where it did not.
fn takes_its_turn(root: &Path, limit: usize, shows: bool) -> Result<(), String> {
    let place = File::open(root.join("turn/place-1")).unwrap();
    until("the place is free", || place.try_lock().is_ok());
    let err = root.join("err");
    let mut command = Command::new("/bin/bash");
    command
        .args([
            "-c",
            &format!(". \"$ENV_SH\"; ulimit -n {limit}; exec cargo test"),
        ])
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.join("bin").display()),
        )
        .env("HOME", root)
        .env("ENV_SH", root.join("turn/env.sh"))
        .env(SECONDS_ENV, "0,60,1,3600")
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(File::create(&err).unwrap());
    if shows {
        command.env("MAKIBA_RUN_GIT", root.join("git"));
    }
    let mut child = command.spawn().unwrap();
    let said = || std::fs::read_to_string(&err).unwrap_or_default();
    let mut ended = None;
    until("the command waits or ends", || {
        ended = child.try_wait().unwrap();
        ended.is_some() || said().contains("waiting for its turn")
    });
    place.unlock().unwrap();
    until("the command ends", || {
        ended = child.try_wait().unwrap();
        ended.is_some()
    });
    match ended.unwrap().code() == Some(0) && said().contains("its turn came") {
        true => Ok(()),
        false => Err(said()),
    }
}

#[test]
fn a_command_near_its_limit_of_open_files_still_takes_its_place() {
    let tmp = common::exe::private_folder("limit-");
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    for d in ["bin", "git", "managed"] {
        std::fs::create_dir(root.join(d)).unwrap();
    }
    common::exe::write(&root.join("bin/cargo"), "#!/bin/sh\nexit 0\n");
    Turn::of(
        root.join("turn"),
        Some(MAKIBA.into()),
        root.join("managed"),
        1,
    )
    .make()
    .unwrap();
    let least = (4..64)
        .find(|limit| takes_its_turn(&root, *limit, false).is_ok())
        .expect("a limit with which a command runs in its turn");
    for limit in least..least + 6 {
        let said = takes_its_turn(&root, limit, true);
        assert_eq!(said, Ok(()), "a limit of {limit}, {least} is enough");
    }
}
