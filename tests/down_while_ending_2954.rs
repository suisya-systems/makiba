//! Issue 2954: while an earlier `makibad` is still ending, a second `makiba down` waits for it: it
//! says neither `makibad: not running` nor `makibad: stopped` before the process has ended.
//!
//! The `makibad` of the first two cases is this test program run again: it runs the real
//! `makibad` on the stub base in folders of its own, with no door for agents, and stays alive for a
//! while after its stop. The third case is a stand-in that holds `makibad.lock` with no pid in it,
//! as a `makibad` in the last part of its ending does.

mod common;

use common::makibad;
use rusqlite::{Connection, OpenFlags};
use std::fs::{self, File};
use std::path::Path;
use std::process::{Child, Command, Output};
use std::time::{Duration, Instant};

const FOLDER: &str = "MAKIBA_TEST_ENDING_FOLDER";
const LINGER: &str = "MAKIBA_TEST_ENDING_LINGER_SECS";
/// Written by the child when its `makibad` has returned from its stop.
const RETURNED: &str = "makibad-returned";
/// Written by the child after it lingered, as the last thing before it ends.
const LINGERED: &str = "makibad-lingered";
const HELD: &str = "stand-in-holds-the-lock";

fn told() -> Option<(std::path::PathBuf, u64)> {
    let dir = std::env::var_os(FOLDER)?;
    let linger = std::env::var(LINGER).ok()?.parse().ok()?;
    Some((dir.into(), linger))
}

/// Not a test: the process of a real `makibad` that is slow to end. Without its variables it does
/// nothing.
#[test]
fn slow_ending_makibad() {
    let Some((dir, linger)) = told() else {
        return;
    };
    let _ = makibad::main();
    fs::write(dir.join(RETURNED), "").unwrap();
    std::thread::sleep(Duration::from_secs(linger));
    fs::write(dir.join(LINGERED), "").unwrap();
}

/// Not a test: the process that holds the lock with no pid in the file. Without its variables it
/// does nothing.
#[test]
fn lock_holder_without_pid() {
    let Some((dir, linger)) = told() else {
        return;
    };
    let lock = File::create(dir.join("makibad.lock")).unwrap();
    lock.try_lock().unwrap();
    fs::write(dir.join(HELD), "").unwrap();
    std::thread::sleep(Duration::from_secs(linger));
}

/// Kills the child if it has not ended.
struct StandIn(Child);

impl Drop for StandIn {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `command` with only what is set here in its environment, all of it under `dir`.
fn apart<'a>(command: &'a mut Command, dir: &Path) -> &'a mut Command {
    command.env_clear().env("PATH", "/usr/bin:/bin");
    if let Some(tmp) = std::env::var_os("TMPDIR") {
        command.env("TMPDIR", tmp);
    }
    command
        .env("HOME", dir)
        .env("MAKIBA_STATE_DIR", dir)
        .env("MAKIBA_BASE", "stub")
        .env("MAKIBA_DOOR", "none")
        .env("MAKIBA_PORT", "0")
}

/// This program run again as `test`, which lives `linger` seconds.
fn child(dir: &Path, test: &str, linger: u64) -> StandIn {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", test, "--nocapture"]);
    apart(&mut command, dir)
        .env(FOLDER, dir)
        .env(LINGER, linger.to_string());
    StandIn(command.spawn().unwrap())
}

/// Wait until `what` is true; the limit is only a hang watchdog.
fn wait_for(child: &mut StandIn, said: &str, what: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(60);
    while !what() {
        let ended = child.0.try_wait().unwrap();
        assert!(ended.is_none(), "the child ended before {said}: {ended:?}");
        assert!(Instant::now() < until, "not seen: {said}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Whether the `makibad` of `dir` has recorded that it started.
fn started(dir: &Path) -> bool {
    let read = || -> rusqlite::Result<i64> {
        let conn =
            Connection::open_with_flags(dir.join("state.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.query_row(
            "SELECT count(*) FROM events WHERE kind = 'dispatcher_started'",
            [],
            |r| r.get(0),
        )
    };
    read().is_ok_and(|n| n > 0)
}

/// A real `makibad` that has been told to stop, has finished its stop, and lives `linger` seconds
/// more.
fn ending_makibad(dir: &Path, linger: u64) -> StandIn {
    let mut makibad = child(dir, "slow_ending_makibad", linger);
    wait_for(&mut makibad, "makibad started", || {
        started(dir) || dir.join(RETURNED).exists()
    });
    assert!(started(dir), "makibad returned without starting");
    let pid = i32::try_from(makibad.0.id()).unwrap();
    // SAFETY: a plain kill(2) of this test's own child.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    wait_for(&mut makibad, "makibad stopped", || {
        dir.join(RETURNED).exists()
    });
    makibad
}

/// `makiba down` on the folder `dir`.
fn down(dir: &Path) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_makiba"));
    command.arg("down");
    apart(&mut command, dir).output().unwrap()
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[test]
fn a_second_down_returns_after_the_ending_makibad_has_ended() {
    let tmp = tempfile::tempdir().unwrap();
    let _makibad = ending_makibad(tmp.path(), 5);
    let out = down(tmp.path());
    let lingered = tmp.path().join(LINGERED).exists();
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("makibad: stopped"), "{}", text(&out));
    assert!(lingered, "down returned while makibad still ran");
}

#[test]
fn a_second_down_says_so_when_the_ending_makibad_outlasts_the_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let _makibad = ending_makibad(tmp.path(), 60);
    let out = down(tmp.path());
    let said = text(&out);
    assert!(!out.status.success(), "{said}");
    assert!(said.contains("makibad holds its lock"), "{said}");
    assert!(!said.contains("makibad: not running"), "{said}");
    assert!(!said.contains("makibad: stopped"), "{said}");
}

#[test]
fn down_waits_for_a_lock_held_with_no_pid_in_the_file() {
    let tmp = tempfile::tempdir().unwrap();
    let mut holder = child(tmp.path(), "lock_holder_without_pid", 3);
    wait_for(&mut holder, "the lock was taken", || {
        tmp.path().join(HELD).exists()
    });
    let out = down(tmp.path());
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("makibad: stopped"), "{}", text(&out));
}
