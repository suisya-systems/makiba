//! Issue 1747: `makiba doctor` changes nothing also after a `makibad` that crashed, whose last
//! writes are still in `state.db-wal`: it reads them, and leaves both files as they were.

use makiba::db::writer::{NewEvent, StateWriter};
use serde_json::json;
use std::fs;
use std::process::Command;

#[test]
fn the_wal_of_a_crashed_makibad_is_read_and_left() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let (live, dead) = (root.path().join("live"), state.join("makiba"));
    for d in [&live, &dead] {
        fs::create_dir_all(d).unwrap();
    }
    let w = StateWriter::open(&live.join("state.db")).unwrap();
    w.append_event(&NewEvent {
        kind: "config_set",
        actor: Some("person"),
        payload: Some(&json!({"project": "", "key": "conversation_language", "value": "ja"})),
        ..Default::default()
    })
    .unwrap();
    // As a crash leaves them: the writer never closed. The third is SQLite's index of the second,
    // which a crash leaves too and the next reader builds again in place.
    fs::copy(live.join("state.db-shm"), dead.join("state.db-shm")).unwrap(); // not an executable: the ledger
    let files = ["state.db", "state.db-wal"].map(|f| {
        fs::copy(live.join(f), dead.join(f)).unwrap(); // not an executable: the ledger
        let bytes = fs::read(dead.join(f)).unwrap();
        assert!(!bytes.is_empty(), "{f}");
        (f, bytes)
    });
    let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .arg("doctor")
        .env_clear()
        .env("PATH", root.path())
        .env("HOME", root.path())
        .env("LANG", "C")
        .env("XDG_STATE_HOME", &state)
        .env("XDG_RUNTIME_DIR", root.path().join("run"))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    let ja = include_str!("../roles/locale/doctor/ja.tsv");
    let login = ja.lines().find_map(|l| l.strip_prefix("login\t")).unwrap();
    assert!(said.contains(login), "{said}");
    let mut left: Vec<_> = fs::read_dir(&dead)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(left, ["state.db", "state.db-shm", "state.db-wal"]);
    for (f, bytes) in files {
        assert!(fs::read(dead.join(f)).ok() == Some(bytes), "{f} changed");
    }
}
