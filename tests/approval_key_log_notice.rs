//! Issue 1051 (follow-up of 702): when `makibad` takes the records of `approval-key.log` into the
//! ledger at its start (Issue 701), it tells the secretary of each record taken in, with the
//! notice `makiba approval-key --make` sends when it records the key in the ledger itself
//! (Issue 702): the key's path, the `approval_key_made` event, and its line for
//! `.github/acceptance-approvers` or why that line could not be read. A record already taken in
//! is not taken again, and no second notice is sent for it.
//!
//! The test writes the log's lines itself, as `approval-key --make` writes them when the ledger
//! cannot be written, and starts `makibad` through tests/common/makibad.rs with a cleared
//! environment and the stand-in base (`MAKIBA_BASE=stub`). It waits on the recorded
//! `dispatcher_started` event of each start; the time cap is only a hang watchdog. The test makes
//! no executable.

mod common;

use common::makibad;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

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

/// The `approval_key_made` events: (id, payload), oldest first.
fn made(root: &Path) -> Vec<(i64, Value)> {
    let c = ledger(root);
    let mut s = c
        .prepare("SELECT id, payload_json FROM events WHERE kind = 'approval_key_made' ORDER BY id")
        .unwrap();
    s.query_map([], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))
        .unwrap()
        .map(|r| {
            let (id, p) = r.unwrap();
            (id, serde_json::from_str(&p).unwrap())
        })
        .collect()
}

/// A notice row to the secretary: (sender, kind, run_id, body, its delivery's recipient).
type Notice = (String, String, Option<i64>, String, String);

/// The notices to the secretary that speak of `approval-key --make`, with their delivery rows.
fn key_notices(root: &Path) -> Vec<Notice> {
    let c = ledger(root);
    let mut s = c
        .prepare(
            "SELECT m.sender, m.kind, m.run_id, m.body, d.recipient
             FROM messages m JOIN event_deliveries d ON d.source_event_id = m.event_id
             WHERE m.recipient = 'secretary' AND m.body LIKE '%approval-key --make%'
             ORDER BY m.id",
        )
        .unwrap();
    s.query_map([], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })
    .unwrap()
    .map(Result::unwrap)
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

/// Start `makibad`, wait for the `dispatcher_started` event of this start, stop it with SIGTERM.
fn start_and_stop(root: &Path) {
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
    let ok = Command::new("kill")
        .args(["-TERM", &d.0.id().to_string()])
        .status()
        .unwrap()
        .success();
    assert!(ok, "kill -TERM failed");
    let status = d.0.wait().unwrap();
    assert!(status.success(), "makibad stopped with {status}");
}

#[test]
fn each_record_taken_in_at_the_start_is_told_to_the_secretary_once() {
    let root = fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    let dir = state(&root);
    fs::create_dir_all(&dir).unwrap();
    // Create the ledger first, so the reads below find it before any start.
    drop(makiba::db::writer::StateWriter::open(&dir.join("state.db")).unwrap());
    let first = root.join("config/makiba/approval.key");
    let second = root.join("other/approval.key");
    let signer = "makiba-owner namespaces=\"makiba-acceptance-approval\" ssh-ed25519 AAAAexample";
    // Two records as `approval-key --make` writes them when the ledger cannot be written: one
    // whose line for .github/acceptance-approvers was read, one whose line was not.
    let lines = [
        json!({"kind": "approval_key_made", "at": "2026-12-15T00:00:00.000Z",
               "ledger_error": "the ledger is locked", "path": first.to_string_lossy(),
               "scan": null, "public": signer}),
        json!({"kind": "approval_key_made", "at": "2026-12-15T00:00:01.000Z",
               "ledger_error": "the ledger is locked", "path": second.to_string_lossy(),
               "scan": null, "public": null, "public_error": "cannot read the key"}),
    ];
    let mut text = String::new();
    for l in &lines {
        text.push_str(&serde_json::to_string(l).unwrap());
        text.push('\n');
    }
    fs::write(dir.join("approval-key.log"), &text).unwrap();
    assert!(key_notices(&root).is_empty());

    start_and_stop(&root);
    let events = made(&root);
    assert_eq!(events.len(), 2, "{events:?}");
    let notices = key_notices(&root);
    assert_eq!(notices.len(), 2, "{notices:?}");
    for (sender, kind, run, _, recipient) in &notices {
        assert_eq!(sender, "makibad");
        assert_eq!(kind, "notice");
        assert_eq!(*run, None);
        assert_eq!(recipient, "secretary");
    }
    // The same words `approval-key --make` sends when it records the key in the ledger itself.
    assert_eq!(
        notices[0].3,
        format!(
            "The person made the approval key at {} with makiba approval-key --make (event {}, \
             approval_key_made). Its line for .github/acceptance-approvers: {signer}",
            first.display(),
            events[0].0
        )
    );
    assert_eq!(
        notices[1].3,
        format!(
            "The person made the approval key at {} with makiba approval-key --make (event {}, \
             approval_key_made). Its line for .github/acceptance-approvers could not be read: \
             cannot read the key",
            second.display(),
            events[1].0
        )
    );

    // Another start takes nothing again and tells nothing again.
    start_and_stop(&root);
    assert_eq!(made(&root).len(), 2);
    assert_eq!(key_notices(&root), notices);
}
