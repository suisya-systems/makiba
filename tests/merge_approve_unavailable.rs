//! Issue 658: `makiba merge approve`'s preview reads the person's `state.db`. A `state.db` it
//! cannot open or read answers `unavailable` (exit 6) with SQLite's message and the path, as
//! `range approve` does since Issue 638; a refusal of the entry itself keeps `conflict` (exit 5).
//!
//! The real `makiba` binary runs as the person with the door off (no `MAKIBA_DOOR`, an empty
//! `XDG_RUNTIME_DIR`), so nothing reaches a `makibad`: every case ends in the preview.
//!
//! 1. `MAKIBA_STATE_DIR` an empty folder: exit 6, "cannot open" and the `state.db` path on stderr,
//!    and no `state.db` made.
//! 2. A `state.db` that opens but is not a database: exit 6, "cannot read" and the path.
//! 3. A ledger that reads, with no pending entry 1: exit 5, "no pending entry 1".

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use makiba::db::writer::StateWriter;

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

/// A temporary root with its `state` folder, which `MAKIBA_STATE_DIR` names.
struct Root {
    tmp: tempfile::TempDir,
}

impl Root {
    fn new() -> Root {
        let tmp = tempfile::tempdir().unwrap();
        for d in ["home", "state", "config", "data", "run", "xdg-state"] {
            std::fs::create_dir_all(tmp.path().join(d)).unwrap();
        }
        Root { tmp }
    }

    fn path(&self) -> &Path {
        self.tmp.path()
    }

    fn state(&self) -> PathBuf {
        self.path().join("state")
    }

    fn db(&self) -> PathBuf {
        self.state().join("state.db")
    }

    /// `makiba merge approve 1 --yes` as the person, the door off.
    fn approve(&self) -> Output {
        let root = self.path();
        Command::new(MAKIBA)
            .env("HOME", root.join("home"))
            .env("MAKIBA_STATE_DIR", self.state())
            .env("XDG_STATE_HOME", root.join("xdg-state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env_remove("MAKIBA_DOOR")
            .env_remove("MAKIBA_PERSON_KEY")
            .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
            .args(["merge", "approve", "1", "--yes"])
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }
}

fn text(o: &Output) -> String {
    format!(
        "exit {:?}\nstdout: {}\nstderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// 1. No `state.db` in `MAKIBA_STATE_DIR`: unavailable, with the path, and none is made.
#[test]
fn merge_approve_with_no_state_db_is_unavailable() {
    let r = Root::new();
    let o = r.approve();
    assert_eq!(o.status.code(), Some(6), "{}", text(&o));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("cannot open"), "{}", text(&o));
    assert!(err.contains(&r.db().display().to_string()), "{}", text(&o));
    assert!(!r.db().exists(), "the preview made a state.db");
}

/// 2. A `state.db` that opens and cannot be read (not a database): unavailable, with the path.
#[test]
fn merge_approve_on_a_state_db_it_cannot_read_is_unavailable() {
    let r = Root::new();
    std::fs::write(r.db(), vec![b'x'; 4096]).unwrap();
    let o = r.approve();
    assert_eq!(o.status.code(), Some(6), "{}", text(&o));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("cannot read"), "{}", text(&o));
    assert!(err.contains(&r.db().display().to_string()), "{}", text(&o));
}

/// 3. A ledger that reads, with no pending entry 1: the refusal keeps `conflict`.
#[test]
fn merge_approve_of_no_such_entry_stays_conflict() {
    let r = Root::new();
    drop(StateWriter::open(&r.db()).unwrap());
    let o = r.approve();
    assert_eq!(o.status.code(), Some(5), "{}", text(&o));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("no pending entry 1"),
        "{}",
        text(&o)
    );
}
