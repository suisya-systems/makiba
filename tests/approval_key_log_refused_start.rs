//! Issue 1033 (follow-up of 701): `makibad` reads `approval-key.log` into the ledger at its start
//! and refuses a log that is not a regular file. A link or a folder in the log's place is refused
//! and leaves the start intact: `makibad` starts, records `dispatcher_started`, takes in nothing,
//! says on stderr that the log was not taken, and stops cleanly.
//!
//! `makibad` is started through tests/common/makibad.rs with a cleared environment and the
//! stand-in base (`MAKIBA_BASE=stub`). The test waits on the recorded `dispatcher_started` event;
//! the time cap is only a hang watchdog. The test makes no executable.

mod common;

use common::makibad;
use rusqlite::{Connection, OpenFlags};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// A line as `approval-key --make` writes it: taken in, if the log were followed or read.
const LINE: &str = "{\"kind\":\"approval_key_made\",\"path\":\"/x/approval.key\",\
                    \"scan\":\"s\",\"public\":\"p\",\"at\":\"2026-01-01T00:00:00Z\"}\n";

/// The environment of `makibad`: the test's own folders, no door, the stand-in base.
fn env(c: &mut Command, root: &Path) {
    c.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("MAKIBA_STATE_DIR", state(root))
        .env("MAKIBA_PERSON_KEY", root.join("key/person.key"))
        .env("MAKIBA_BASE", "stub")
        .env("MAKIBA_DOOR", "none")
        .env("MAKIBA_PORT", "0")
        .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(root))
        .stdin(Stdio::null());
}

fn state(root: &Path) -> PathBuf {
    root.join("state/makiba")
}

fn count(root: &Path, kind: &str) -> i64 {
    Connection::open_with_flags(
        state(root).join("state.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
    .query_row("SELECT count(*) FROM events WHERE kind = ?1", [kind], |r| {
        r.get(0)
    })
    .unwrap()
}

/// A `makibad` killed when the test ends, so a failed test leaves nothing running.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A root whose state folder holds a ledger and nothing in the log's place yet.
fn root() -> PathBuf {
    let root = fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    let dir = state(&root);
    fs::create_dir_all(&dir).unwrap();
    makiba::db::writer::StateWriter::open(&dir.join("state.db")).unwrap();
    root
}

/// Start `makibad`, wait for its `dispatcher_started`, check that it still runs and took nothing
/// in, stop it with SIGTERM and check the stop; its stderr.
fn start_and_stop(root: &Path) -> String {
    assert_eq!(count(root, "dispatcher_started"), 0);
    let err_path = root.join("makibad.stderr");
    let child = makibad::daemon(root)
        .with(|c| env(c, root))
        .stdout(Stdio::null())
        .stderr(File::create(&err_path).unwrap())
        .spawn()
        .unwrap();
    let mut d = Daemon(child);
    // A hang watchdog only; the condition is the recorded event.
    let watchdog = Instant::now() + Duration::from_secs(60);
    while count(root, "dispatcher_started") == 0 {
        if let Some(s) = d.0.try_wait().unwrap() {
            panic!(
                "makibad exited before it started: {s}: {}",
                fs::read_to_string(&err_path).unwrap_or_default()
            );
        }
        assert!(Instant::now() < watchdog, "makibad did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(count(root, "dispatcher_started"), 1);
    assert!(d.0.try_wait().unwrap().is_none(), "makibad stopped");
    assert_eq!(count(root, "approval_key_made"), 0, "a line was taken in");
    let ok = Command::new("kill")
        .args(["-TERM", &d.0.id().to_string()])
        .status()
        .unwrap()
        .success();
    assert!(ok, "kill -TERM failed");
    let status = d.0.wait().unwrap();
    let err = fs::read_to_string(&err_path).unwrap();
    assert!(status.success(), "makibad stopped with {status}: {err}");
    assert_eq!(count(root, "approval_key_made"), 0, "a line was taken in");
    err
}

/// The start's refusal line for the log at `log`, with `why` (the error take_in gave) in it.
fn assert_refused(err: &str, log: &Path, why: &str) {
    let line = err
        .lines()
        .find(|l| l.starts_with("makibad: approval-key.log was not taken into the ledger: "))
        .unwrap_or_else(|| panic!("no refusal on stderr: {err}"));
    assert!(line.contains(why), "{line}");
    assert!(line.contains(&log.display().to_string()), "{line}");
    assert!(line.ends_with("it stays for the next start"), "{line}");
}

#[test]
fn a_link_in_the_logs_place_is_not_followed_and_the_start_goes_on() {
    let root = root();
    let target = root.join("elsewhere.log");
    fs::write(&target, LINE).unwrap();
    let log = state(&root).join("approval-key.log");
    std::os::unix::fs::symlink(&target, &log).unwrap();

    let err = start_and_stop(&root);
    assert_refused(&err, &log, "cannot open ");
    assert_eq!(
        fs::read_to_string(&target).unwrap(),
        LINE,
        "the target was changed"
    );
    assert!(fs::symlink_metadata(&log).unwrap().file_type().is_symlink());
}

#[test]
fn a_folder_in_the_logs_place_is_refused_and_the_start_goes_on() {
    let root = root();
    let log = state(&root).join("approval-key.log");
    fs::create_dir(&log).unwrap();
    fs::write(log.join("inside.log"), LINE).unwrap();

    let err = start_and_stop(&root);
    assert_refused(&err, &log, "is not a regular file");
    assert!(fs::metadata(&log).unwrap().is_dir());
}
