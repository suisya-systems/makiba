//! Issue 675: the emptier of the holding folders (Issue 644, `run_repo::empty_holding`) says, once
//! per folder and error, a holding folder it cannot read or list, and tries it again.
//!
//! What is real: the binary as `makiba daemon` on the stand-in base (`MAKIBA_BASE=stub`), its
//! standard error in `<state>/makibad.log`, as tests/tick_slow.rs runs it. Two holding folders
//! fail for lasting reasons made with modes, not with seams:
//!
//! - the workers folder is mode 0o000, so its holding folder's metadata cannot be read;
//! - the documents folder's holding folder is mode 0o000, so it cannot be listed.
//!
//! A holding folder that is absent (`<state>/git/.makiba-removing`, never made here) stays silent,
//! as before. Once the modes are given back, what both folders hold is removed, so each
//! failure was tried again, and neither is said again. The heartbeat goes on throughout (G7).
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
const WAIT: Duration = Duration::from_secs(30);
/// The emptier's rounds are a second apart; this covers several of them.
const ROUNDS: Duration = Duration::from_secs(4);

struct Org {
    root: tempfile::TempDir,
    child: Option<Child>,
}

/// Gives the modes back, so the temporary root can be removed, and ends `makibad`.
impl Drop for Org {
    fn drop(&mut self) {
        for p in ["workers", "docs", "docs/.makiba-removing"] {
            // not an executable: a folder's mode given back
            let _ = fs::set_permissions(self.path(p), fs::Permissions::from_mode(0o700));
        }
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

    /// The lines of `makibad.log` that say `hold` as a holding folder.
    fn lines_naming(&self, hold: &Path) -> Vec<String> {
        let name = format!("the holding folder {}: ", hold.display());
        self.log()
            .lines()
            .filter(|l| l.contains(&name))
            .map(str::to_string)
            .collect()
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
                .stdin(Stdio::null());
        });
        self.child = Some(c.stdout(Stdio::null()).stderr(log).spawn().unwrap());
    }

    /// The loop's heartbeat (`dispatcher.heartbeat_at`), if written.
    fn heartbeat(&self) -> Option<String> {
        Connection::open_with_flags(
            self.state().join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .ok()?
        .query_row(
            "SELECT heartbeat_at FROM dispatcher WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .ok()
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
fn a_holding_folder_that_cannot_be_read_or_listed_is_said_once_and_tried_again() {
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
    let unread = org.path("workers").join(HOLDING);
    let unlisted = org.path("docs").join(HOLDING);
    let absent = org.state().join("git").join(HOLDING);
    for hold in [&unread, &unlisted] {
        fs::create_dir_all(hold.join("left")).unwrap();
        fs::write(hold.join("left/f"), "").unwrap();
    }
    fs::set_permissions(&unlisted, fs::Permissions::from_mode(0o000)).unwrap();
    fs::set_permissions(org.path("workers"), fs::Permissions::from_mode(0o000)).unwrap();

    org.start();
    let read_line = format!(
        "makibad: cannot read the holding folder {}: ",
        unread.display()
    );
    let list_line = format!(
        "makibad: cannot list the holding folder {}: ",
        unlisted.display()
    );
    wait_for(&mut org, "both failures said", |o| {
        let log = o.log();
        log.contains(&read_line) && log.contains(&list_line)
    });
    wait_for(&mut org, "a heartbeat", |o| o.heartbeat().is_some());
    let beat = org.heartbeat();
    std::thread::sleep(ROUNDS);
    assert!(org.running(), "makibad ended: {}", org.log());

    for (hold, line) in [(&unread, &read_line), (&unlisted, &list_line)] {
        let said = org.lines_naming(hold);
        assert_eq!(
            said.len(),
            1,
            "{} is said once over several rounds: {said:?}",
            hold.display()
        );
        assert!(
            said[0].starts_with(line.as_str()) && said[0].ends_with("; tried again"),
            "the line names the folder, the error and that it is tried again: {}",
            said[0]
        );
        assert!(
            said[0].len() > line.len() + "; tried again".len(),
            "the line carries the error: {}",
            said[0]
        );
    }
    assert!(
        org.lines_naming(&absent).is_empty(),
        "an absent holding folder is not said: {:?}",
        org.lines_naming(&absent)
    );

    // not an executable: a folder's mode given back
    fs::set_permissions(org.path("workers"), fs::Permissions::from_mode(0o700)).unwrap();
    // not an executable: a folder's mode given back
    fs::set_permissions(&unlisted, fs::Permissions::from_mode(0o700)).unwrap();
    for hold in [&unread, &unlisted] {
        let left = hold.join("left");
        wait_for(
            &mut org,
            &format!("{} removed once its folder can be read", left.display()),
            |_| left.symlink_metadata().is_err(),
        );
    }
    wait_for(&mut org, "a heartbeat after the first", |o| {
        o.heartbeat().is_some() && o.heartbeat() != beat
    });
    for hold in [&unread, &unlisted] {
        assert_eq!(
            org.lines_naming(hold).len(),
            1,
            "the failure is not said again once the folder is read: {:?}",
            org.lines_naming(hold)
        );
    }
}
