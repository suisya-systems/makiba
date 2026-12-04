//! Issue 695: a `makiba up` that exits non-zero on a failure that needs the person leaves a
//! record that reaches the next secretary: a notice and an escalated pending entry (by
//! `makiba up`, subject `up`) in the ledger when it can be written, and otherwise a record beside
//! the ledger that the next `up` turns into them; a clean `up` that runs to its end then
//! withdraws that entry (Issue 815). This test holds `makibad.lock`, so `up` writes
//! the ledger itself and starts no makibad.

mod common;

use common::makibad;
use makiba::db::writer::StateWriter;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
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
        common::exe::write(&s.path("bin/hc"), "#!/bin/sh\nexit 0\n");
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

    /// Take `makibad.lock` as a running `makibad` would, with `pid` written when given.
    fn hold_lock(&self, pid: Option<i64>) -> File {
        let mut lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(self.state().join("makibad.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        if let Some(pid) = pid {
            write!(lock, "{pid}").unwrap();
            lock.flush().unwrap();
        }
        lock
    }

    /// The dispatcher row names `pid`, with a heartbeat `age` old (an SQLite modifier).
    fn heartbeat(&self, pid: i64, age: &str) {
        let w = StateWriter::open(&self.state().join("state.db")).unwrap();
        w.conn()
            .execute(
                "INSERT INTO dispatcher (id, pid, started_at, heartbeat_at)
                 VALUES (1, ?1, strftime('%Y-%m-%dT%H:%M:%fZ','now','-2 hours'),
                         strftime('%Y-%m-%dT%H:%M:%fZ','now',?2))
                 ON CONFLICT(id) DO UPDATE SET pid = excluded.pid,
                   started_at = excluded.started_at, heartbeat_at = excluded.heartbeat_at",
                rusqlite::params![pid, age],
            )
            .unwrap();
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

    /// The records kept beside the ledger: every file in `up-needs-person`, by name.
    fn kept(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = match fs::read_dir(self.state().join("up-needs-person")) {
            Ok(d) => d.map(|e| e.unwrap().path()).collect(),
            Err(_) => Vec::new(),
        };
        files.sort();
        files
    }

    /// The one "makiba up" entry of subject `up`, withdrawn by makibad as the clean `up` that
    /// told it ran to its end (Issue 815), and the two notices naming it, the failure's and the
    /// withdrawal's: the entry's lines.
    fn assert_one_entry_and_notice(&self, out: &Output) -> Vec<String> {
        let entries = self.entries();
        assert_eq!(entries.len(), 1, "{entries:?}\n{}", text(out));
        let (id, status, ctx) = &entries[0];
        assert_eq!(status, "withdrawn", "{ctx}");
        assert_eq!(ctx["withdrawn_by"], "makibad", "{ctx}");
        assert_eq!(ctx["by"], "makiba up", "{ctx}");
        assert_eq!(ctx["subject"], "up", "{ctx}");
        assert_eq!(ctx["to"], "person", "{ctx}");
        for f in ["if_yes", "if_no", "recommend", "why", "background"] {
            assert!(
                ctx[f].as_str().is_some_and(|s| !s.is_empty()),
                "{f} is not a non-empty string: {ctx}"
            );
        }
        let notices = self.notices();
        assert_eq!(notices.len(), 2, "{notices:?}\n{}", text(out));
        assert!(
            notices[0].contains(&format!("pending entry {id} ")),
            "{}",
            notices[0]
        );
        assert!(
            notices[1].contains(&format!("pending entry {id} was withdrawn by makibad")),
            "{}",
            notices[1]
        );
        ctx["lines"]
            .as_array()
            .unwrap_or_else(|| panic!("no lines: {ctx}"))
            .iter()
            .map(|l| l.as_str().unwrap().to_string())
            .collect()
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
fn a_claude_too_old_reaches_the_next_secretary_through_the_ledger() {
    let s = Up::new();
    let _lock = s.hold_lock(None);

    // 1. A claude below the lowest version: up stops, non-zero.
    s.claude("0.0.1 (Claude Code)");
    let failed = s.up();
    assert!(!failed.status.success(), "{}", text(&failed));

    // 2. The person installs a good claude; the clean up goes on and, having run to its end,
    // withdraws the entry the failure left.
    s.claude(&in_range());
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    let lines = s.assert_one_entry_and_notice(&out);
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("makiba: unavailable: ") && l.contains("0.0.1")),
        "{lines:?}\n{}",
        text(&failed)
    );
    assert!(s.kept().is_empty(), "{:?}", s.kept());

    // 3. Another clean up writes nothing more.
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(s.entries().len(), 1, "{}", text(&out));
    assert_eq!(s.notices().len(), 2, "{}", text(&out));
}

#[test]
fn a_stalled_makibad_is_kept_beside_the_ledger_and_reaches_the_next_secretary() {
    let s = Up::new();
    let pid = i64::from(std::process::id());
    s.heartbeat(pid, "-1 hour");
    // This test holds makibad's lock, with its own pid in the file: a makibad whose tick stopped.
    let _lock = s.hold_lock(Some(pid));

    // 1. up stops, non-zero; the ledger may be held by the stalled makibad, so nothing is written
    // there and the record is kept beside it.
    let failed = s.up();
    assert!(!failed.status.success(), "{}", text(&failed));
    assert!(s.entries().is_empty(), "{:?}", s.entries());
    assert!(s.notices().is_empty(), "{:?}", s.notices());
    let kept = s.kept();
    assert_eq!(kept.len(), 1, "{kept:?}\n{}", text(&failed));
    assert_eq!(
        fs::metadata(&kept[0]).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let record: Value = serde_json::from_str(&fs::read_to_string(&kept[0]).unwrap()).unwrap();
    assert_eq!(record["subject"], "up", "{record}");
    let stall = format!("makibad: pid {pid} holds its lock but its heartbeat is");
    let has_stall = |lines: &[String]| lines.iter().any(|l| l.starts_with(&stall));
    let recorded: Vec<String> = record["lines"]
        .as_array()
        .unwrap_or_else(|| panic!("no lines: {record}"))
        .iter()
        .map(|l| l.as_str().unwrap().to_string())
        .collect();
    assert!(has_stall(&recorded), "{record}");

    // 2. makibad's tick runs again: the clean up turns the record into the entry and the notice,
    // and nothing is left beside the ledger; having run to its end, it withdraws the entry.
    s.heartbeat(pid, "+0 seconds");
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    let lines = s.assert_one_entry_and_notice(&out);
    assert!(has_stall(&lines), "{lines:?}");
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("makiba: unavailable: makibad is stalled")),
        "{lines:?}"
    );
    assert!(s.kept().is_empty(), "{:?}\n{}", s.kept(), text(&out));

    // 3. Another clean up writes nothing more.
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(s.entries().len(), 1, "{}", text(&out));
    assert_eq!(s.notices().len(), 2, "{}", text(&out));
}
