//! Issue 1074: the notice `makiba up` leaves the secretary for the entry of subject `up` says
//! that a clean `makiba up` withdraws the entry by itself (Issue 815), not that the secretary
//! withdraws it, both when the entry is written and when a later failing `up` takes newer lines
//! into it. The stand-in `claude` is below the lowest version, so each `up` stops at its claude
//! check, before the approval key's step. This test holds `makibad.lock`, so `up` writes the
//! ledger itself and starts no makibad.

mod common;

use common::makibad;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::path::PathBuf;
use std::process::Output;

const TAIL: &str = "Put it to the person with its id; their answer closes it and comes back to \
                    you. If they act without answering, a clean makiba up withdraws it by itself.";

fn text(o: &Output) -> String {
    format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// An organization's folders for `makiba up`: a stand-in base `hc` and a stand-in `claude` below
/// the lowest version, so that every `up` fails.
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
            "#!/bin/sh\necho '0.0.1 (Claude Code)'\n",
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

#[test]
fn the_up_entry_notice_says_a_clean_up_withdraws_it() {
    let s = Up::new();
    let _lock = s.hold_lock();

    // 1. The first failing up writes the escalated entry of subject `up`, with one notice.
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
        notices[0].starts_with(&format!(
            "makiba up: the up needs the person; pending entry {id} is escalated for them. \
             makiba up printed: "
        )),
        "{}",
        notices[0]
    );

    // 2. The next failing up takes its lines into the same entry, with one more notice.
    let out = s.up();
    assert!(!out.status.success(), "{}", text(&out));
    let entries = s.entries();
    assert_eq!(entries.len(), 1, "{entries:?}\n{}", text(&out));
    assert_eq!(entries[0].0, id, "{entries:?}");
    assert_eq!(entries[0].1, "escalated", "{entries:?}");
    let notices = s.notices();
    assert_eq!(notices.len(), 2, "{notices:?}\n{}", text(&out));
    assert!(
        notices[1].starts_with(&format!(
            "makiba up: the up needs the person again; pending entry {id} is still escalated. \
             makiba up printed: "
        )),
        "{}",
        notices[1]
    );

    // Both notices end with the tail that says a clean up withdraws the entry by itself.
    for n in &notices {
        assert!(n.ends_with(TAIL), "{n}");
        assert!(!n.contains("pending withdraw"), "{n}");
    }
}
