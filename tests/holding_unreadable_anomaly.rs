//! Issue 726: a holding folder the emptier (Issue 644, `run_repo::empty_holding`) cannot list for
//! longer than the set wait reaches the secretary as the anomaly `holding_unreadable`, and the
//! anomaly clears once the folder lists again.
//!
//! What is real: the binary as `makiba daemon` on the stand-in base (`MAKIBA_BASE=stub`), as
//! tests/holding_unreadable_said.rs runs it, with the wait set to 3 s
//! (`MAKIBA_HOLDING_UNREADABLE_MS`) so the test does not wait the 10 minutes. The failure is made
//! with a mode, not a seam: the documents folder's holding folder at mode 0o000 cannot be listed.
//!
//! - A short failure (seen by the emptier, as its log line shows, then given back) raises nothing,
//!   even once the wait has passed since it began.
//! - A lasting failure raises once, not before the wait has passed since the test took the mode
//!   away (so the short failure's time was not kept), with a notice to the secretary naming the
//!   folder.
//! - Giving the mode back clears it.
//!
//! Modes do not bind root: the test refuses to run as root rather than pass without its point.

mod common;

use common::makibad;
use rusqlite::{Connection, OpenFlags};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const HOLDING: &str = ".makiba-removing";
const RULE: &str = "holding_unreadable";
/// The wait the test sets, in milliseconds.
const AFTER_MS: i64 = 3_000;
const WAIT: Duration = Duration::from_secs(30);

struct Org {
    root: tempfile::TempDir,
    child: Option<Child>,
}

/// Gives the mode back, so the temporary root can be removed, and ends `makibad`.
impl Drop for Org {
    fn drop(&mut self) {
        let hold = self.path("docs").join(HOLDING);
        // not an executable: a folder's mode given back
        let _ = fs::set_permissions(hold, fs::Permissions::from_mode(0o700));
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Org {
    fn path(&self, p: &str) -> PathBuf {
        self.root.path().join(p)
    }

    fn state(&self) -> PathBuf {
        self.path("state/makiba")
    }

    fn log(&self) -> String {
        fs::read_to_string(self.state().join("makibad.log")).unwrap_or_default()
    }

    fn start(&mut self) {
        let log = fs::File::create(self.state().join("makibad.log")).unwrap();
        let mut c = makibad::daemon(self.root.path());
        c.with(|c| {
            c.env_clear()
                .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(self.root.path()))
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", self.path("home"))
                .env("XDG_CONFIG_HOME", self.path("config"))
                .env("XDG_STATE_HOME", self.path("state"))
                .env("MAKIBA_STATE_DIR", self.state())
                .env("MAKIBA_PERSON_KEY", self.path("config/makiba/person.key"))
                .env("MAKIBA_WORKERS_DIR", self.path("workers"))
                .env("MAKIBA_DOCS_DIR", self.path("docs"))
                .env("MAKIBA_REPOS_DIR", self.path("repos"))
                .env("MAKIBA_BASE", "stub")
                .env("MAKIBA_STUB_SUBSCRIBE_DELAY_MS", "0")
                .env("MAKIBA_DOOR", "none")
                .env("MAKIBA_PORT", "0")
                .env("MAKIBA_HOLDING_UNREADABLE_MS", AFTER_MS.to_string())
                .stdin(Stdio::null());
        });
        self.child = Some(c.stdout(Stdio::null()).stderr(log).spawn().unwrap());
    }

    fn db(&self) -> Option<Connection> {
        Connection::open_with_flags(
            self.state().join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .ok()
    }

    /// The loop's heartbeat (`dispatcher.heartbeat_at`), if written.
    fn heartbeat(&self) -> Option<String> {
        self.db()?
            .query_row(
                "SELECT heartbeat_at FROM dispatcher WHERE id = 1",
                [],
                |r| r.get(0),
            )
            .ok()
    }

    /// The times (milliseconds since the epoch) of the events of `kind` with the rule
    /// `holding_unreadable` about `folder`, oldest first.
    fn events(&self, kind: &str, folder: &Path) -> Vec<i64> {
        let Some(db) = self.db() else {
            return Vec::new();
        };
        let Ok(mut q) = db.prepare(
            "SELECT CAST(ROUND((julianday(occurred_at) - 2440587.5) * 86400000.0) AS INTEGER)
             FROM events
             WHERE kind = ?1 AND json_valid(payload_json)
               AND json_extract(payload_json, '$.rule') = ?2
               AND json_extract(payload_json, '$.folder') = ?3
               AND json_extract(payload_json, '$.task_id') IS NULL
             ORDER BY id",
        ) else {
            return Vec::new();
        };
        q.query_map(
            rusqlite::params![kind, RULE, folder.to_string_lossy()],
            |r| r.get(0),
        )
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
    }

    /// The bodies of the notices from makibad to the secretary with no run, with their delivery.
    fn notices(&self) -> Vec<String> {
        let Some(db) = self.db() else {
            return Vec::new();
        };
        let mut q = db
            .prepare(
                "SELECT m.body FROM messages m
                 JOIN event_deliveries d ON d.source_event_id = m.event_id
                 WHERE m.sender = 'makibad' AND m.recipient = 'secretary'
                   AND m.kind = 'notice' AND m.run_id IS NULL AND d.recipient = 'secretary'
                 ORDER BY m.id",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .filter_map(|r| r.ok())
            .collect()
    }

    fn running(&mut self) -> bool {
        self.child
            .as_mut()
            .is_some_and(|c| c.try_wait().unwrap().is_none())
    }
}

/// Wait until `done` holds, or fail with `what` and the log.
fn wait_for(org: &mut Org, what: &str, mut done: impl FnMut(&mut Org) -> bool) {
    let until = Instant::now() + WAIT;
    while !done(org) {
        assert!(org.running(), "makibad ended: {}", org.log());
        assert!(
            Instant::now() < until,
            "{what} within {WAIT:?}; makibad.log:\n{}",
            org.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

#[test]
fn a_holding_folder_unlisted_past_the_wait_raises_an_anomaly_and_clears_once_it_lists() {
    // SAFETY: geteuid has no preconditions.
    assert_ne!(
        unsafe { libc::geteuid() },
        0,
        "modes do not bind root: run this test as another user"
    );
    let mut org = Org {
        root: tempfile::tempdir().unwrap(),
        child: None,
    };
    for p in ["state/makiba", "home", "config", "repos", "workers"] {
        fs::create_dir_all(org.path(p)).unwrap();
    }
    let hold = org.path("docs").join(HOLDING);
    fs::create_dir_all(&hold).unwrap();
    org.start();
    wait_for(&mut org, "a heartbeat", |o| o.heartbeat().is_some());

    // A short failure: seen by the emptier, then given back at once.
    let short_at = now_ms();
    // not an executable: a folder's mode taken away
    fs::set_permissions(&hold, fs::Permissions::from_mode(0o000)).unwrap();
    let list_line = format!(
        "makibad: cannot list the holding folder {}: ",
        hold.display()
    );
    wait_for(&mut org, "the short failure seen", |o| {
        o.log().contains(&list_line)
    });
    // not an executable: a folder's mode given back
    fs::set_permissions(&hold, fs::Permissions::from_mode(0o700)).unwrap();
    // Past the wait since the short failure began, and a few emptier rounds more.
    let quiet = Duration::from_millis(AFTER_MS as u64 + 2_000);
    std::thread::sleep(quiet);
    assert!(org.running(), "makibad ended: {}", org.log());
    assert!(
        org.events("anomaly_raised", &hold).is_empty(),
        "a failure shorter than the wait raises nothing ({} ms after it began); makibad.log:\n{}",
        now_ms() - short_at,
        org.log()
    );

    // A lasting failure.
    let lasting_at = now_ms();
    // not an executable: a folder's mode taken away
    fs::set_permissions(&hold, fs::Permissions::from_mode(0o000)).unwrap();
    wait_for(&mut org, "holding_unreadable raised", |o| {
        !o.events("anomaly_raised", &hold).is_empty()
    });
    let raised = org.events("anomaly_raised", &hold);
    assert_eq!(raised.len(), 1, "raised once: {raised:?}");
    assert!(
        raised[0] >= lasting_at + AFTER_MS,
        "raised {} ms after the lasting failure began, not before the wait of {AFTER_MS} ms",
        raised[0] - lasting_at
    );
    let notices = org.notices();
    let named: Vec<_> = notices
        .iter()
        .filter(|b| b.contains(RULE) && b.contains(&hold.display().to_string()))
        .collect();
    assert_eq!(
        named.len(),
        1,
        "one notice to the secretary names the rule and the folder: {notices:?}"
    );

    // Given back: the anomaly clears.
    // not an executable: a folder's mode given back
    fs::set_permissions(&hold, fs::Permissions::from_mode(0o700)).unwrap();
    wait_for(&mut org, "holding_unreadable cleared", |o| {
        !o.events("anomaly_cleared", &hold).is_empty()
    });
    let cleared = org.events("anomaly_cleared", &hold);
    assert_eq!(cleared.len(), 1, "cleared once: {cleared:?}");
    assert!(cleared[0] >= raised[0], "cleared after it was raised");
    assert_eq!(
        org.events("anomaly_raised", &hold).len(),
        1,
        "not raised again once it lists"
    );
}
