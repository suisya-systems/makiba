//! Issue 1052 (follow-up of 702): when `makiba approval-key --make` cannot write the ledger and
//! records the key in `approval-key.log` beside it, it sends the secretary no notice: the notice
//! of Issue 702 is written only in the ledger transaction that records `approval_key_made`.
//!
//! The record falls back to the log when the ledger cannot be written, not when `makibad` is
//! down: with no `makibad` the verb writes the ledger and the notice
//! (tests/approval_key_notice.rs). The case here is a stalled `makibad` (it holds its lock and
//! its heartbeat is old), set up as in tests/approval_key_make.rs. A second make with the lock
//! released records in the ledger and does send one notice, so the query for notices is seen to
//! find one when there is one.
//!
//! The test runs the `makiba` binary with a cleared environment and the stand-in base
//! (`MAKIBA_BASE=stub`); `ssh-keygen` is the system's. The test makes no executable.

use makiba::db::writer::StateWriter;
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

struct Org {
    root: PathBuf,
}

impl Org {
    fn new() -> Org {
        Org {
            root: fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap(),
        }
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.join(p)
    }

    fn state(&self) -> PathBuf {
        self.path("state/makiba")
    }

    fn key(&self) -> PathBuf {
        self.path("config/makiba/approval.key")
    }

    fn log(&self) -> PathBuf {
        self.state().join("approval-key.log")
    }

    /// `makiba approval-key --make` with a cleared environment.
    fn make(&self) -> Output {
        Command::new(MAKIBA)
            .args(["approval-key", "--make"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn conn(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.state().join("state.db")).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// Messages to the secretary, whether or not a delivery row goes with them.
    fn secretary_messages(&self) -> i64 {
        self.count("SELECT COUNT(*) FROM messages WHERE recipient = 'secretary'")
    }

    /// Delivery rows to the secretary, whether or not a message row goes with them.
    fn secretary_deliveries(&self) -> i64 {
        self.count("SELECT COUNT(*) FROM event_deliveries WHERE recipient = 'secretary'")
    }

    /// The bodies of the notices to the secretary that have a delivery row.
    fn secretary_notices(&self) -> Vec<String> {
        let c = self.conn();
        let mut s = c
            .prepare(
                "SELECT m.body FROM messages m
                 JOIN event_deliveries d ON d.source_event_id = m.event_id
                 WHERE m.recipient = 'secretary' AND d.recipient = 'secretary'
                   AND m.kind = 'notice'
                 ORDER BY m.id",
            )
            .unwrap();
        s.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn made_events(&self) -> i64 {
        self.count("SELECT COUNT(*) FROM events WHERE kind = 'approval_key_made'")
    }

    fn log_records(&self) -> Vec<Value> {
        fs::read_to_string(self.log())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}

#[test]
fn a_stalled_makibad_logs_and_sends_no_notice() {
    let org = Org::new();
    let pid = i64::from(std::process::id());
    fs::create_dir_all(org.state()).unwrap();
    {
        let w = StateWriter::open(&org.state().join("state.db")).unwrap();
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
    // This test holds makibad's lock, with its own pid in the file: a makibad whose tick stopped.
    let mut lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(org.state().join("makibad.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    write!(lock, "{pid}").unwrap();
    lock.flush().unwrap();
    assert_eq!(org.secretary_messages(), 0);
    assert_eq!(org.secretary_deliveries(), 0);

    let out = org.make();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(org.key().exists(), "{}", text(&out));
    let log = org.log();
    let records = org.log_records();
    assert_eq!(records.len(), 1, "{records:?}\n{}", text(&out));
    assert_eq!(records[0]["kind"], json!("approval_key_made"));
    assert_eq!(records[0]["path"], json!(org.key().to_string_lossy()));
    let tail = format!("; recorded in {}", log.display());
    assert!(
        String::from_utf8_lossy(&out.stdout).lines().any(|l| {
            l.starts_with("approval key: not recorded in the ledger: ") && l.ends_with(&tail)
        }),
        "{}",
        text(&out)
    );
    assert_eq!(org.made_events(), 0, "recorded in the ledger");
    // No notice: no message to the secretary, and no delivery to it.
    assert_eq!(org.secretary_messages(), 0, "{}", text(&out));
    assert_eq!(org.secretary_deliveries(), 0, "{}", text(&out));

    // With the lock released the record goes to the ledger, and one notice is sent.
    drop(lock);
    fs::remove_file(org.key()).unwrap();
    let out = org.make();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(org.made_events(), 1, "{}", text(&out));
    let notices = org.secretary_notices();
    assert_eq!(notices.len(), 1, "{notices:?}\n{}", text(&out));
    let path = org.key().display().to_string();
    assert!(notices[0].contains(&path), "{}", notices[0]);
    assert_eq!(org.secretary_messages(), 1);
    assert_eq!(org.log_records().len(), 1);
}
