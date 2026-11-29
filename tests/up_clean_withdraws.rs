//! Issue 696: a clean `makiba up` withdraws its subject's open or escalated "makiba up" entry
//! (withdrawn by makibad) and tells the secretary in one notice; a clean `up` with no such entry
//! adds no pending entry and no notice. This test holds `makibad.lock`, so `up` writes the ledger
//! itself and starts no makibad.

mod common;

use common::makibad;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn text(o: &Output) -> String {
    format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn in_range() -> String {
    let (a, b, c) = makiba::agents::version::LOWEST;
    format!("{a}.{b}.{c} (Claude Code)")
}

/// An organization's folders for `makiba up`: a stand-in base `hc` and a stand-in `claude`.
struct Up {
    root: PathBuf,
}

impl Up {
    fn new() -> Up {
        let root = fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        common::exe::write(
            &bin.join("claude"),
            format!("#!/bin/sh\necho '{}'\n", in_range()),
        );
        common::exe::write(&bin.join("hc"), "#!/bin/sh\nexit 0\n");
        fs::create_dir_all(root.join("state/makiba")).unwrap();
        Up { root }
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

    fn up(&self) -> Output {
        let mut c = makibad::up(&self.root);
        c.arg("--no-secretary");
        c.env_clear()
            .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(&self.root))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("HC_BIN", self.path("bin/hc"))
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0");
        c.output().unwrap()
    }

    /// Take `makibad.lock` as a running `makibad` would, with no pid written.
    fn hold_lock(&self) -> File {
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.state().join("makibad.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        lock
    }

    fn read(&self) -> Connection {
        Connection::open_with_flags(
            self.state().join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    /// The notices of `makiba up` to the secretary, oldest first.
    fn notices(&self) -> Vec<String> {
        let c = self.read();
        let mut q = c
            .prepare(
                "SELECT body FROM messages
                 WHERE recipient = 'secretary' AND kind = 'notice' AND run_id IS NULL
                   AND body LIKE 'makiba up:%' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// Every pending entry: (id, status, context), oldest first.
    fn entries(&self) -> Vec<(i64, String, Value)> {
        let c = self.read();
        let mut q = c
            .prepare("SELECT id, status, context_json FROM pending ORDER BY id")
            .unwrap();
        q.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                serde_json::from_str(&r.get::<_, String>(2)?).unwrap(),
            ))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }
}

/// An ed25519 key made by the system's `ssh-keygen` at `path`, with no `.pub` left beside it.
fn make_key(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let out = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "test", "-f"])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "ssh-keygen: {}", text(&out));
    let _ = fs::remove_file(format!("{}.pub", path.display()));
}

#[test]
fn a_clean_up_withdraws_the_open_entry_with_one_notice() {
    let s = Up::new();
    let _lock = s.hold_lock();

    // 1. No key, a makibad running: not made. One escalated entry, one notice (Issue 664).
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    let entries = s.entries();
    assert_eq!(entries.len(), 1, "{entries:?}\n{}", text(&out));
    let (id, status, ctx) = &entries[0];
    assert_eq!(status, "escalated", "{ctx}");
    assert_eq!(ctx["by"], "makiba up", "{ctx}");
    assert_eq!(ctx["subject"], "approval_key", "{ctx}");
    assert_eq!(s.notices().len(), 1);

    // 2. The person fixes the cause without answering: a key now exists. The clean up withdraws
    // the entry as makibad's own and tells the secretary in one notice.
    make_key(&s.key());
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    let entries = s.entries();
    assert_eq!(
        entries.len(),
        1,
        "no new entry: {entries:?}\n{}",
        text(&out)
    );
    let (same, status, ctx) = &entries[0];
    assert_eq!(same, id);
    assert_eq!(status, "withdrawn", "{ctx}\n{}", text(&out));
    assert_eq!(ctx["withdrawn_by"], "makibad", "{ctx}");
    let notices = s.notices();
    assert_eq!(notices.len(), 2, "{notices:?}\n{}", text(&out));
    assert!(
        notices[1].contains(&format!("pending entry {id} ")) && notices[1].contains("withdrawn"),
        "{}",
        notices[1]
    );

    // 3. Another clean up: nothing is open, so nothing more is written.
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(s.entries().len(), 1, "{}", text(&out));
    assert_eq!(s.entries()[0].1, "withdrawn");
    assert_eq!(s.notices().len(), 2, "{}", text(&out));
}

#[test]
fn a_clean_up_with_no_entry_writes_no_entry_and_no_notice() {
    let s = Up::new();
    let _lock = s.hold_lock();
    make_key(&s.key());
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    assert!(s.entries().is_empty(), "{:?}\n{}", s.entries(), text(&out));
    assert!(s.notices().is_empty(), "{:?}\n{}", s.notices(), text(&out));
}
