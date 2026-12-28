//! Issue 2928: `makiba down` says `makibad: stopped` only when the process has ended, and says so
//! when the limit of its wait is reached.
//!
//! The stand-in `makibad` is this test program run again: it holds `makibad.lock` with its pid in
//! it, and on SIGTERM lets the lock go and stays alive for a while, as a `makibad` whose last steps
//! after the lock are slow. It listens nowhere and is alone in a temporary state folder.

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process::{Child, Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const FOLDER: &str = "MAKIBA_TEST_STAND_IN_FOLDER";
const LINGER: &str = "MAKIBA_TEST_STAND_IN_LINGER_SECS";
const READY: &str = "stand-in-ready";

/// Not a test: the stand-in's process. Without its variables it does nothing.
#[test]
fn stand_in_makibad() {
    let (Some(dir), Ok(linger)) = (std::env::var_os(FOLDER), std::env::var(LINGER)) else {
        return;
    };
    let dir = Path::new(&dir);
    let mut lock = File::create(dir.join("makibad.lock")).unwrap();
    lock.try_lock().unwrap();
    write!(lock, "{}", std::process::id()).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(libc::SIGTERM, Arc::clone(&stop)).unwrap();
    fs::write(dir.join(READY), "").unwrap();
    let until = Instant::now() + Duration::from_secs(60);
    while !stop.load(Ordering::Relaxed) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(lock);
    std::thread::sleep(Duration::from_secs(linger.parse().unwrap()));
}

/// Kills the stand-in if it has not ended.
struct StandIn(Child);

impl Drop for StandIn {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A stand-in that lives `linger` seconds past its lock, holding it already.
fn stand_in(dir: &Path, linger: u64) -> StandIn {
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "stand_in_makibad", "--nocapture"])
        .env(FOLDER, dir)
        .env(LINGER, linger.to_string())
        .spawn()
        .unwrap();
    let child = StandIn(child);
    let until = Instant::now() + Duration::from_secs(30);
    while !dir.join(READY).exists() {
        assert!(Instant::now() < until, "the stand-in did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
    child
}

/// `makiba down` on the folder `dir`, with only what is set here in its environment.
fn down(dir: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_makiba"))
        .arg("down")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("MAKIBA_STATE_DIR", dir)
        .env("MAKIBA_BASE", "stub")
        .env("MAKIBA_DOOR", "none")
        .output()
        .unwrap()
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[test]
fn down_returns_after_the_process_has_ended_not_only_its_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let mut makibad = stand_in(tmp.path(), 5);
    let out = down(tmp.path());
    let ended = makibad.0.try_wait().unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("makibad: stopped"), "{}", text(&out));
    assert!(ended.is_some(), "makibad still runs after down");
}

#[test]
fn down_says_so_when_the_process_outlasts_the_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let _makibad = stand_in(tmp.path(), 60);
    let out = down(tmp.path());
    let said = text(&out);
    assert!(!out.status.success(), "{said}");
    assert!(said.contains("is still running after 20 s"), "{said}");
    assert!(!said.contains("makibad: stopped"), "{said}");
}
