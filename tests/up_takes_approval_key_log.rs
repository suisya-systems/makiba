//! Issue 1034: a line of `approval-key.log` written while `makibad` keeps running is taken into
//! the ledger by `makiba up` beside that running `makibad`, through the same take-in as at
//! `makibad`'s start: one `approval_key_made` event that says it was taken from the file; the file
//! keeps its lines, and another `up` takes nothing again.
//!
//! The base is a stand-in `hc`, `claude` a stand-in that prints a version, every folder a
//! temporary one; `makibad` runs on the in-process stand-in base without a socket
//! (`MAKIBA_DOOR=none`) and is ended by the test. The first `up` returns once its `makibad` is
//! subscribed, which is after that start's take-in; the line is written only then. No wall clock
//! is the condition: the stop at the end waits at most 10 s as a hang watchdog.

mod common;

use common::makibad;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

fn in_range() -> String {
    let (a, b, c) = makiba::agents::version::LOWEST;
    format!("{a}.{b}.{c} (Claude Code)")
}

struct Setup {
    root: tempfile::TempDir,
}

impl Setup {
    fn new() -> Setup {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        script(&bin.join("claude"), &format!("echo '{}'", in_range()));
        script(&bin.join("hc"), "exit 0");
        Setup { root }
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.path().join(p)
    }

    fn state(&self) -> PathBuf {
        self.path("state/makiba")
    }

    fn up(&self) -> Output {
        let mut c = makibad::up(self.root.path());
        c.arg("--no-secretary")
            .env_clear()
            .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(self.root.path()))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("HC_BIN", self.path("bin/hc"))
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0");
        c.output().unwrap()
    }

    fn daemon_pid(&self) -> Option<i32> {
        fs::read_to_string(self.state().join("makibad.lock"))
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    /// The payloads of the `approval_key_made` events taken from the file, oldest first.
    fn taken(&self) -> Vec<Value> {
        let c = Connection::open_with_flags(
            self.state().join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let mut s = c
            .prepare("SELECT payload_json FROM events WHERE kind = 'approval_key_made' ORDER BY id")
            .unwrap();
        s.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str::<Value>(&p.unwrap()).unwrap())
            .filter(|v| !v["from_log"].is_null())
            .collect()
    }
}

impl Drop for Setup {
    /// A `makibad` this test started is ended by this test.
    fn drop(&mut self) {
        if let Some(pid) = self.daemon_pid() {
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let until = Instant::now() + Duration::from_secs(10);
            while Instant::now() < until && unsafe { libc::kill(pid, 0) } == 0 {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

fn script(path: &Path, body: &str) {
    common::exe::write(path, format!("#!/bin/sh\n{body}\n"));
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[test]
fn up_beside_a_running_makibad_takes_a_line_of_the_log_in_once() {
    let s = Setup::new();
    let first = s.up();
    assert!(first.status.success(), "{}", text(&first));
    let pid = s.daemon_pid().expect("makibad is not running");
    assert!(s.taken().is_empty(), "{:?}", s.taken());

    // A line written while makibad keeps running, as `approval-key --make` writes it.
    let log = s.state().join("approval-key.log");
    let line = json!({
        "kind": "approval_key_made",
        "path": s.path("config/makiba/approval.key").to_string_lossy(),
        "scan": null,
        "public": null,
        "at": "2026-12-04T00:00:00Z",
        "ledger_error": "the ledger was busy",
    })
    .to_string();
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .unwrap();
    writeln!(f, "{line}").unwrap();
    drop(f);
    let written = fs::read(&log).unwrap();

    let again = s.up();
    assert!(again.status.success(), "{}", text(&again));
    assert!(text(&again).contains("already running"), "{}", text(&again));
    assert_eq!(s.daemon_pid(), Some(pid), "a second makibad was started");
    let taken = s.taken();
    assert_eq!(taken.len(), 1, "{taken:?}\n{}", text(&again));
    assert_eq!(
        taken[0]["from_log"],
        json!({"file": log.to_string_lossy(), "line": line}),
        "{taken:?}"
    );
    assert_eq!(taken[0]["ledger_error"], "the ledger was busy");
    assert_eq!(fs::read(&log).unwrap(), written, "the file was changed");

    // Another up beside the same makibad takes nothing again.
    let third = s.up();
    assert!(third.status.success(), "{}", text(&third));
    assert_eq!(s.taken(), taken);
    assert_eq!(s.daemon_pid(), Some(pid));
}
