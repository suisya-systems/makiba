//! Issue 701: an act of `makiba approval-key --make` recorded only in `approval-key.log` (the
//! ledger could not be written: a stalled `makibad`) is taken into the ledger at `makibad`'s next
//! start, as one `approval_key_made` event that says it was taken from the file; the file keeps
//! its lines, and a second start takes nothing again.
//!
//! The test runs the `makiba` binary with a cleared environment and the stand-in base
//! (`MAKIBA_BASE=stub`); `makibad` is started through tests/common/makibad.rs. It waits on the
//! recorded `dispatcher_started` event of each start; the time cap is only a hang watchdog. The
//! test makes no executable.

mod common;

use common::makibad;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// The environment both commands share: the test's own folders, no door, the stand-in base.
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

fn ledger(root: &Path) -> Connection {
    Connection::open_with_flags(
        state(root).join("state.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
}

fn count(root: &Path, kind: &str) -> i64 {
    ledger(root)
        .query_row("SELECT count(*) FROM events WHERE kind = ?1", [kind], |r| {
            r.get(0)
        })
        .unwrap()
}

/// The payloads of the `approval_key_made` events, oldest first.
fn made(root: &Path) -> Vec<Value> {
    let c = ledger(root);
    let mut s = c
        .prepare("SELECT payload_json FROM events WHERE kind = 'approval_key_made' ORDER BY id")
        .unwrap();
    s.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|p| serde_json::from_str(&p.unwrap()).unwrap())
        .collect()
}

/// A `makibad` killed when the test ends, so a failed test leaves nothing running.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Start `makibad`, wait for the `dispatcher_started` event of this start, read the
/// `approval_key_made` payloads while it runs, stop it with SIGTERM; the payloads read.
fn start_and_stop(root: &Path) -> Vec<Value> {
    let before = count(root, "dispatcher_started");
    let child = makibad::daemon(root)
        .with(|c| env(c, root))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut d = Daemon(child);
    // A hang watchdog only; the condition is the recorded event.
    let watchdog = Instant::now() + Duration::from_secs(60);
    while count(root, "dispatcher_started") == before {
        if let Some(s) = d.0.try_wait().unwrap() {
            panic!("makibad exited before it started: {s}");
        }
        assert!(Instant::now() < watchdog, "makibad did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    // Read at the start, before any stop: an import at the stop would not do.
    let running = made(root);
    let ok = Command::new("kill")
        .args(["-TERM", &d.0.id().to_string()])
        .status()
        .unwrap()
        .success();
    assert!(ok, "kill -TERM failed");
    let status = d.0.wait().unwrap();
    assert!(status.success(), "makibad stopped with {status}");
    running
}

#[test]
fn a_line_kept_beside_the_ledger_is_taken_in_once_at_the_next_start() {
    let root = fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    let dir = state(&root);
    fs::create_dir_all(&dir).unwrap();
    let pid = i64::from(std::process::id());
    {
        let w = makiba::db::writer::StateWriter::open(&dir.join("state.db")).unwrap();
        w.conn()
            .execute(
                "INSERT INTO dispatcher (id, pid, started_at, heartbeat_at)
                 VALUES (1, ?1, strftime('%Y-%m-%dT%H:%M:%fZ','now','-2 hours'),
                         strftime('%Y-%m-%dT%H:%M:%fZ','now','-1 hour'))
                 ON CONFLICT(id) DO UPDATE SET pid = excluded.pid,
                   started_at = excluded.started_at, heartbeat_at = excluded.heartbeat_at",
                [pid],
            )
            .unwrap();
    }
    // This test holds makibad's lock with its own pid: a makibad whose tick stopped, so the
    // ledger cannot be written and the act goes to approval-key.log.
    let mut lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(dir.join("makibad.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    write!(lock, "{pid}").unwrap();
    lock.flush().unwrap();
    let mut c = Command::new(MAKIBA);
    c.args(["approval-key", "--make"]);
    env(&mut c, &root);
    let out = c.output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(
        made(&root).is_empty(),
        "recorded in the ledger: {}",
        text(&out)
    );
    let log = dir.join("approval-key.log");
    let written = fs::read(&log).unwrap();
    let lines: Vec<String> = String::from_utf8(written.clone())
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line: Value = serde_json::from_str(&lines[0]).unwrap();
    drop(lock);

    // The next start takes the line in, once, and leaves the file as it was.
    let events = start_and_stop(&root);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(made(&root), events);
    let e = &events[0];
    for f in ["path", "scan", "public", "at", "ledger_error"] {
        assert_eq!(e[f], line[f], "{f}: {e}");
    }
    assert!(e["at"].as_str().is_some_and(|s| !s.is_empty()), "{e}");
    assert_eq!(
        e["from_log"],
        json!({"file": log.to_string_lossy(), "line": lines[0]}),
        "{e}"
    );
    let actor: Option<String> = ledger(&root)
        .query_row(
            "SELECT actor FROM events WHERE kind = 'approval_key_made'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(actor.as_deref(), Some("person"));
    assert_eq!(fs::read(&log).unwrap(), written, "the file was changed");

    // Another start takes nothing again.
    assert_eq!(start_and_stop(&root), events);
    assert_eq!(made(&root).len(), 1, "{:?}", made(&root));
    assert_eq!(fs::read(&log).unwrap(), written, "the file was changed");
}
