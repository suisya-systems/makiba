//! Issue 1020: after `makiba merge approve`'s preview reads `state.db` (Issue 658), its read of
//! the pending entry itself is also a read of `state.db`: a SQLite failure there answers
//! `unavailable` (exit 6), and a refusal of the entry keeps `conflict` (exit 5).
//!
//! The real `makiba` binary runs as the person with the door off (no `MAKIBA_DOOR`, an empty
//! `XDG_RUNTIME_DIR`), so nothing reaches a `makibad`: every case ends before the door.
//!
//! 1. An open merge entry whose `context_json` is not valid UTF-8: the status read tolerates it
//!    (`status_local::rows` reads text lossily), the entry's own query fails in SQLite's
//!    conversion: exit 6, "cannot read pending entry 1" on stderr.
//! 2. An open merge entry whose `context_json` is valid UTF-8 and not JSON: the entry is refused,
//!    exit 5, "holds no readable context".
//! 3. The preview reads a good entry and asks; while it waits for the answer, the entry's
//!    `context_json` becomes text that is not UTF-8; the answer `y` lets the signature's own read
//!    of the entry run, and its SQLite failure is also exit 6, "cannot read pending entry 1".

use std::io::{Read, Write};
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

    /// A ledger with one open merge entry, id 1, whose `context_json` is the SQL expression
    /// `context`.
    fn with_merge_entry(&self, context: &str) {
        let w = StateWriter::open(&self.db()).unwrap();
        w.conn()
            .execute(
                &format!(
                    "INSERT INTO pending (id, kind, question, context_json, status)
                     VALUES (1, 'merge', 'merge it?', {context}, 'open')"
                ),
                [],
            )
            .unwrap();
    }

    /// `makiba merge approve 1` and `args` as the person, the door off.
    fn command(&self, args: &[&str]) -> Command {
        let root = self.path();
        let mut c = Command::new(MAKIBA);
        c.env("HOME", root.join("home"))
            .env("MAKIBA_STATE_DIR", self.state())
            .env("XDG_STATE_HOME", root.join("xdg-state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env_remove("MAKIBA_DOOR")
            .env_remove("MAKIBA_PERSON_KEY")
            .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
            .args(["merge", "approve", "1"])
            .args(args);
        c
    }

    /// `makiba merge approve 1 --yes` as the person, the door off.
    fn approve(&self) -> Output {
        self.command(&["--yes"])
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

/// 1. The entry's own query fails in SQLite (text that is not UTF-8): unavailable.
#[test]
fn merge_approve_whose_entry_query_fails_is_unavailable() {
    let r = Root::new();
    r.with_merge_entry("CAST(X'7bff7d' AS TEXT)");
    let o = r.approve();
    assert_eq!(o.status.code(), Some(6), "{}", text(&o));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("cannot read pending entry 1"),
        "{}",
        text(&o)
    );
}

/// 2. The entry reads and holds no JSON: the refusal keeps `conflict`.
#[test]
fn merge_approve_of_an_entry_with_no_readable_context_stays_conflict() {
    let r = Root::new();
    r.with_merge_entry("'not json'");
    let o = r.approve();
    assert_eq!(o.status.code(), Some(5), "{}", text(&o));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("holds no readable context"),
        "{}",
        text(&o)
    );
}

/// Case 3: the signature's read of the entry, after the preview read it and asked, fails in
/// SQLite: unavailable too. The test waits on the question printed, not on a clock.
#[test]
fn merge_approve_whose_signature_read_fails_is_unavailable() {
    let r = Root::new();
    r.with_merge_entry(r#"'{"text":"merge pr 1\n"}'"#);
    let mut child = r
        .command(&[])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut seen = Vec::new();
    let mut buf = [0u8; 256];
    while !String::from_utf8_lossy(&seen).contains("[y/N] ") {
        let n = stdout.read(&mut buf).unwrap();
        assert!(
            n > 0,
            "makiba ended before it asked: {}",
            String::from_utf8_lossy(&seen)
        );
        seen.extend_from_slice(&buf[..n]);
    }
    rusqlite::Connection::open(r.db())
        .unwrap()
        .execute(
            "UPDATE pending SET context_json = CAST(X'7bff7d' AS TEXT) WHERE id = 1",
            [],
        )
        .unwrap();
    child.stdin.take().unwrap().write_all(b"y\n").unwrap();
    stdout.read_to_end(&mut seen).unwrap();
    let o = child.wait_with_output().unwrap();
    let o = Output { stdout: seen, ..o };
    assert_eq!(o.status.code(), Some(6), "{}", text(&o));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("cannot read pending entry 1"),
        "{}",
        text(&o)
    );
}
