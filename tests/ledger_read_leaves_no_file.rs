//! Issue 830: the person's `makiba events` reads `state.db` and leaves no new file beside it.
//!
//! `state.db` is in WAL mode. With no writer open, its folder holds `state.db` alone: the last
//! writer's close removed `state.db-wal` and `state.db-shm`. A reader must not leave those two
//! files behind. While a writer is open (makibad), the reader must still see what the writer put
//! in its WAL, and must leave the writer's files alone.
//!
//! No `makibad` runs here: the state is written with `StateWriter`, which also stands in for a
//! live makibad in the second case.

use makiba::db::writer::{NewEvent, StateWriter};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for d in ["state", "config"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("config/person.key"), "person-key-830\n").unwrap();
        std::fs::write(root.join("config/gate.key"), "gate-key-830\n").unwrap();
        Org { _tmp: tmp, root }
    }

    fn state(&self) -> PathBuf {
        self.root.join("state")
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.state().join("state.db")).unwrap()
    }

    /// The ids `makiba events --after 0 --json` prints, after checking that it exited 0.
    fn read_ids(&self) -> Vec<i64> {
        let out = Command::new(MAKIBA)
            .args(["events", "--after", "0", "--json"])
            .env("MAKIBA_STATE_DIR", self.state())
            .env("MAKIBA_PERSON_KEY", self.root.join("config/person.key"))
            .env("MAKIBA_GATE_KEY", self.root.join("config/gate.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "makiba events failed: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "makiba events printed no JSON ({e}): {}",
                String::from_utf8_lossy(&out.stdout)
            )
        });
        v["events"]
            .as_array()
            .unwrap_or_else(|| panic!("no events array: {v}"))
            .iter()
            .map(|e| e["id"].as_i64().unwrap())
            .collect()
    }
}

fn append(w: &StateWriter, pid: i64) -> i64 {
    w.append_event(&NewEvent {
        kind: "dispatcher_started",
        actor: Some("makibad"),
        payload: Some(&json!({"pid": pid})),
        ..Default::default()
    })
    .unwrap()
}

/// The names in `dir`, sorted.
fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn a_read_with_no_writer_leaves_no_file() {
    let org = Org::new();
    let w = org.writer();
    let id = append(&w, 1);
    drop(w);
    let before = listing(&org.state());
    assert_eq!(
        before,
        vec!["state.db".to_string()],
        "the closed writer left only state.db"
    );

    assert_eq!(org.read_ids(), vec![id], "the read saw the written event");

    assert_eq!(
        listing(&org.state()),
        before,
        "makiba events left a new file beside state.db"
    );
}

#[test]
fn a_read_beside_a_live_writer_sees_its_wal_and_leaves_its_files() {
    let org = Org::new();
    let w = org.writer();
    let first = append(&w, 1);
    let wal = org.state().join("state.db-wal");
    assert!(wal.exists(), "the open writer holds state.db-wal");

    assert_eq!(
        org.read_ids(),
        vec![first],
        "the read saw the event the live writer has in its WAL"
    );
    assert!(wal.exists(), "the read left the live writer's state.db-wal");
    assert!(
        org.state().join("state.db-shm").exists(),
        "the read left the live writer's state.db-shm"
    );

    let second = append(&w, 2);
    assert_eq!(
        org.read_ids(),
        vec![first, second],
        "the live writer still writes after the read, and a second read sees it"
    );
    drop(w);
}
