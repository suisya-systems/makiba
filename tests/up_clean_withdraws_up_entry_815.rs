//! Issue 815: a `makiba up` that runs to its end withdraws the open or escalated "makiba up"
//! entry of subject `up` (withdrawn by makibad), as a clean key step does for `approval_key`
//! (Issue 696), and tells the secretary in one notice; an `up` that fails after its key step
//! leaves the entry open. The entry's notice says a clean `makiba up` withdraws it by itself.
//! This test holds `makibad.lock`, so `up` writes the ledger itself and starts no makibad.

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

/// An organization's folders for `makiba up`: a stand-in base `hc`, a stand-in `claude` and an
/// approval key already made, so that the key step is clean.
struct Up {
    root: PathBuf,
}

impl Up {
    fn new() -> Up {
        let root = fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let s = Up { root };
        fs::create_dir_all(s.path("bin")).unwrap();
        s.claude(&in_range());
        s.hc(0);
        fs::create_dir_all(s.state()).unwrap();
        make_key(&s.path("config/makiba/approval.key"));
        s
    }

    /// The stand-in `claude` answers `version` to `claude --version`.
    fn claude(&self, version: &str) {
        common::exe::write(
            &self.path("bin/claude"),
            format!("#!/bin/sh\necho '{version}'\n"),
        );
    }

    /// The stand-in `hc` exits `code`: non-zero, the base will not start.
    fn hc(&self, code: i32) {
        common::exe::write(&self.path("bin/hc"), format!("#!/bin/sh\nexit {code}\n"));
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.join(p)
    }

    fn state(&self) -> PathBuf {
        self.path("state/makiba")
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
            .truncate(true)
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
fn a_clean_up_withdraws_the_open_up_entry_with_one_notice() {
    let s = Up::new();
    let _lock = s.hold_lock();

    // 1. A claude below the lowest version: up stops, non-zero, and leaves the escalated entry
    // of subject `up` with one notice, which says a clean makiba up withdraws it.
    s.claude("0.0.1 (Claude Code)");
    let out = s.up();
    assert!(!out.status.success(), "{}", text(&out));
    let entries = s.entries();
    assert_eq!(entries.len(), 1, "{entries:?}\n{}", text(&out));
    let (id, status, ctx) = entries[0].clone();
    assert_eq!(status, "escalated", "{ctx}");
    assert_eq!(ctx["by"], "makiba up", "{ctx}");
    assert_eq!(ctx["subject"], "up", "{ctx}");
    let notices = s.notices();
    assert_eq!(notices.len(), 1, "{notices:?}\n{}", text(&out));
    assert!(
        notices[0].contains(&format!("pending entry {id} ")),
        "{}",
        notices[0]
    );
    assert!(
        notices[0]
            .contains("If they act without answering, a clean makiba up withdraws it by itself."),
        "{}",
        notices[0]
    );
    assert!(!notices[0].contains("pending withdraw"), "{}", notices[0]);

    // 2. A good claude, but the base will not start: the key step is clean, yet up stops after
    // it, non-zero. The entry stays escalated and takes the new lines; nothing is withdrawn.
    s.claude(&in_range());
    s.hc(1);
    let out = s.up();
    assert!(!out.status.success(), "{}", text(&out));
    let entries = s.entries();
    assert_eq!(entries.len(), 1, "{entries:?}\n{}", text(&out));
    assert_eq!(entries[0].0, id, "{entries:?}");
    assert_eq!(entries[0].1, "escalated", "{entries:?}\n{}", text(&out));
    assert!(entries[0].2.get("withdrawn_by").is_none(), "{entries:?}");
    let notices = s.notices();
    assert_eq!(notices.len(), 2, "{notices:?}\n{}", text(&out));
    assert!(
        notices[1].contains(&format!("pending entry {id} is still escalated")),
        "{}",
        notices[1]
    );
    assert!(
        notices.iter().all(|n| !n.contains("withdrawn")),
        "{notices:?}"
    );

    // 3. The base starts: up runs to its end and withdraws the entry, with one notice.
    s.hc(0);
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    let entries = s.entries();
    assert_eq!(entries.len(), 1, "{entries:?}\n{}", text(&out));
    let (got, status, ctx) = entries[0].clone();
    assert_eq!(got, id, "{entries:?}");
    assert_eq!(status, "withdrawn", "{ctx}\n{}", text(&out));
    assert_eq!(ctx["withdrawn_by"], "makibad", "{ctx}");
    let notices = s.notices();
    assert_eq!(notices.len(), 3, "{notices:?}\n{}", text(&out));
    assert!(
        notices[2].contains(&format!("pending entry {id} was withdrawn by makibad"))
            && notices[2].contains("makiba up ran to its end"),
        "{}",
        notices[2]
    );

    // 4. Another clean up: with no entry open it writes nothing more.
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(s.entries().len(), 1, "{:?}\n{}", s.entries(), text(&out));
    assert_eq!(s.notices().len(), 3, "{:?}\n{}", s.notices(), text(&out));
}
