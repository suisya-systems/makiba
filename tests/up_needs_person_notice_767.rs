//! Issue 767: the notice `makiba up` leaves the secretary for the approval key's entry says that a
//! clean `makiba up` withdraws the entry by itself (Issue 696), not that the secretary withdraws
//! it, both when the entry is written and when a later `up` takes newer lines into it. This test
//! holds `makibad.lock`, so `up` writes the ledger itself and starts no makibad.

mod common;

use common::makibad;
use rusqlite::{Connection, OpenFlags};
use std::fs::{self, File, OpenOptions};
use std::path::PathBuf;
use std::process::Output;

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

    /// The notices of `makiba up` to the secretary, oldest first.
    fn notices(&self) -> Vec<String> {
        let c = Connection::open_with_flags(
            self.state().join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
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
}

#[test]
fn the_key_entry_notice_says_a_clean_up_withdraws_it() {
    let s = Up::new();
    let _lock = s.hold_lock();

    // 1. No key, a makibad running: not made. The entry is written, escalated, with one notice.
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    // 2. Still no key: the next up takes its lines into the same entry, with one more notice.
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));

    let notices = s.notices();
    assert_eq!(notices.len(), 2, "{notices:?}\n{}", text(&out));
    assert!(
        notices[0].contains("needs the person; pending entry")
            && notices[0].contains("is escalated for them"),
        "{}",
        notices[0]
    );
    assert!(
        notices[1].contains("needs the person again; pending entry")
            && notices[1].contains("is still escalated"),
        "{}",
        notices[1]
    );
    for n in &notices {
        assert!(
            n.contains("If they act without answering, a clean makiba up withdraws it by itself."),
            "{n}"
        );
        assert!(!n.contains("pending withdraw"), "{n}");
    }
}
