//! Issue 1059: the emptier checks its holding folders on a thread apart from removal, so a removal
//! that lasts does not keep a folder that recovered in the failing list (Issue 726).
//!
//! What is real: the binary as `makiba daemon` on the stand-in base, as
//! tests/holding_unreadable_anomaly.rs runs it, with the wait set to 3 s
//! (`MAKIBA_HOLDING_UNREADABLE_MS`). The removal is held by a debug build's hold point (`removal`
//! in `<state>/makibad.hold-at`, Issue 644), not by the size of a tree. The failure is made with a
//! mode: the documents folder's holding folder at mode 0o000 cannot be listed.
//!
//! While the removal of an entry of the workers' holding folder is held:
//! - the documents' holding folder, unlisted past the wait, raises `holding_unreadable`;
//! - once it recovers (a plain file in its place, which the check says is not a folder and counts
//!   as listed through), the anomaly clears, still while the removal is held. With the check on the
//!   removal's thread, the folder kept its old failure for as long as the removal lasted, and the
//!   anomaly stayed raised for a folder that lists;
//! - past the wait once more, nothing is raised again;
//! - let go, the held entry is removed.
//!
//! Modes do not bind root: the test refuses to run as root rather than pass without its point.

mod common;

use common::makibad;
use rusqlite::{Connection, OpenFlags};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

const HOLDING: &str = ".makiba-removing";
const RULE: &str = "holding_unreadable";
/// The wait the test sets, in milliseconds.
const AFTER_MS: i64 = 3_000;
/// A hang watchdog, never the condition waited on.
const WAIT: Duration = Duration::from_secs(60);

struct Org {
    root: tempfile::TempDir,
    child: Option<Child>,
}

/// Gives the mode back, so the temporary root can be removed, lets a held removal go and ends
/// `makibad`.
impl Drop for Org {
    fn drop(&mut self) {
        let hold = self.path("docs").join(HOLDING);
        // not an executable: a folder's mode given back
        let _ = fs::set_permissions(hold, fs::Permissions::from_mode(0o700));
        let _ = fs::remove_file(self.state().join("makibad.held"));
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

#[test]
fn a_held_removal_does_not_keep_a_recovered_holding_folder_failing() {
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
    for p in ["state/makiba", "home", "config", "repos"] {
        fs::create_dir_all(org.path(p)).unwrap();
    }
    // An entry to remove, whose removal is held.
    let busy = org.path("workers").join(HOLDING);
    fs::create_dir_all(&busy).unwrap();
    let entry = busy.join("entry");
    fs::write(&entry, "x").unwrap();
    fs::write(org.state().join("makibad.hold-at"), "removal").unwrap();
    let held = org.state().join("makibad.held");
    // A holding folder that cannot be listed.
    let hold = org.path("docs").join(HOLDING);
    fs::create_dir_all(&hold).unwrap();
    // not an executable: a folder's mode taken away
    fs::set_permissions(&hold, fs::Permissions::from_mode(0o000)).unwrap();
    org.start();

    wait_for(&mut org, "the removal held", |_| held.exists());
    wait_for(&mut org, "holding_unreadable raised", |o| {
        !o.events("anomaly_raised", &hold).is_empty()
    });
    assert!(held.exists(), "the removal is still held when it is raised");

    // The folder recovers: a plain file in its place, which the check counts as listed through.
    // not an executable: a folder's mode given back
    fs::set_permissions(&hold, fs::Permissions::from_mode(0o700)).unwrap();
    fs::remove_dir(&hold).unwrap();
    fs::write(&hold, "not a folder").unwrap();
    let mark = format!(
        "makibad: {} is not a folder: it is not emptied",
        hold.display()
    );
    wait_for(
        &mut org,
        "the recovered folder checked and holding_unreadable cleared while the removal is held \
         (a check that waits on the removal keeps the folder failing)",
        |o| o.log().contains(&mark) && !o.events("anomaly_cleared", &hold).is_empty(),
    );
    assert!(held.exists(), "the removal is still held when it clears");

    // Past the wait once more, still held: nothing is raised again.
    let quiet = Duration::from_millis(AFTER_MS as u64 + 2_000);
    std::thread::sleep(quiet);
    assert!(org.running(), "makibad ended: {}", org.log());
    assert!(held.exists(), "the removal is still held past the wait");
    assert_eq!(
        org.events("anomaly_raised", &hold).len(),
        1,
        "not raised again for a folder that lists; makibad.log:\n{}",
        org.log()
    );
    assert_eq!(
        org.events("anomaly_cleared", &hold).len(),
        1,
        "cleared once"
    );

    // Let go: the held entry is removed.
    fs::remove_file(&held).unwrap();
    let removed = format!("makibad: removed {} off the tick in ", entry.display());
    wait_for(&mut org, "the held entry removed", |o| {
        o.log().contains(&removed)
    });
    assert!(!entry.exists(), "the held entry is gone");
}
