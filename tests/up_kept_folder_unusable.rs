//! Issue 836: a `makiba up` that stops on a failure records it in the ledger even when the folder
//! of records kept beside the ledger (`up-needs-person`) cannot be used, as a link, as a folder
//! that cannot be read, or when taking one of its records in fails halfway. The records that were
//! not taken in stay for the next `up`, which takes them in. This test holds `makibad.lock`, so
//! `up` writes the ledger itself and starts no makibad.

mod common;

use common::makibad;
use makiba::db::writer::StateWriter;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const NOT_TAKEN: &str = "makiba up: the failures kept beside the ledger were not taken in: ";
const NOT_RECORDED: &str = "this failure was not recorded for the secretary";

fn text(o: &Output) -> String {
    format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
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

    fn folder(&self) -> PathBuf {
        self.state().join("up-needs-person")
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

    /// A failing `up`: `claude` below the lowest version.
    fn failing_up(&self) -> Output {
        self.claude("0.0.1 (Claude Code)");
        let out = self.up();
        assert!(!out.status.success(), "{}", text(&out));
        out
    }

    /// Take `makibad.lock` as a running `makibad` would.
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

    /// The one escalated "makiba up" entry of subject `up`, holding this `up`'s failure line,
    /// and the one notice naming it: the entry's id and context.
    fn assert_own_failure_recorded(&self, out: &Output) -> (i64, Value) {
        let entries = self.entries();
        assert_eq!(entries.len(), 1, "{entries:?}\n{}", text(out));
        let (id, status, ctx) = entries[0].clone();
        assert_eq!(status, "escalated", "{ctx}");
        assert_eq!(ctx["by"], "makiba up", "{ctx}");
        assert_eq!(ctx["subject"], "up", "{ctx}");
        let lines: Vec<String> = ctx["lines"]
            .as_array()
            .unwrap_or_else(|| panic!("no lines: {ctx}"))
            .iter()
            .map(|l| l.as_str().unwrap().to_string())
            .collect();
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("makiba: unavailable: ") && l.contains("0.0.1")),
            "{lines:?}\n{}",
            text(out)
        );
        let notices = self.notices();
        assert_eq!(notices.len(), 1, "{notices:?}\n{}", text(out));
        assert!(
            notices[0].contains(&format!("pending entry {id} ")),
            "{}",
            notices[0]
        );
        let err = stderr(out);
        assert!(err.contains(NOT_TAKEN), "{}", text(out));
        assert!(!err.contains(NOT_RECORDED), "{}", text(out));
        (id, ctx)
    }
}

/// A kept record as a failing `up` writes it, in `folder`, under its own name: the file.
fn kept_record(folder: &Path, stem: &str, lines: &[&str]) -> PathBuf {
    fs::create_dir_all(folder).unwrap();
    let path = folder.join(format!("{stem}.json"));
    let record = serde_json::json!({"subject": "up", "lines": lines,
                                    "at": "2000-01-01T00:00:00.000Z", "ledger_error": "busy"});
    fs::write(&path, format!("{record}\n")).unwrap();
    path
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
fn a_link_at_the_kept_folder_does_not_stop_up_recording_its_own_failure() {
    let s = Up::new();
    let _lock = s.hold_lock();
    let elsewhere = s.path("elsewhere");
    let real = kept_record(&elsewhere, "2000-01-01T00:00:00.000Z.1", &["elsewhere"]);
    std::os::unix::fs::symlink(&elsewhere, s.folder()).unwrap();

    let out = s.failing_up();
    let (_, ctx) = s.assert_own_failure_recorded(&out);
    assert!(!ctx.to_string().contains("elsewhere"), "{ctx}");
    assert!(
        fs::symlink_metadata(s.folder())
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(real.exists());
}

#[test]
fn an_unreadable_kept_folder_does_not_stop_up_recording_its_own_failure() {
    let s = Up::new();
    let _lock = s.hold_lock();
    let kept = kept_record(&s.folder(), "2000-01-01T00:00:00.000Z.1", &["kept"]);
    fs::set_permissions(s.folder(), fs::Permissions::from_mode(0o000)).unwrap();
    // Run as root, the mode does not stop the read: nothing to show then.
    if fs::read_dir(s.folder()).is_ok() {
        // not an executable: the kept folder's mode, restored
        fs::set_permissions(s.folder(), fs::Permissions::from_mode(0o700)).unwrap();
        return;
    }

    let out = s.failing_up();
    // not an executable: the kept folder's mode, restored
    fs::set_permissions(s.folder(), fs::Permissions::from_mode(0o700)).unwrap();
    let (_, ctx) = s.assert_own_failure_recorded(&out);
    assert!(ctx.get("kept").is_none(), "{ctx}");
    assert!(kept.exists());
}

#[test]
fn a_kept_record_whose_take_in_fails_halfway_is_taken_in_by_the_next_up() {
    let s = Up::new();
    let _lock = s.hold_lock();
    let kept = kept_record(&s.folder(), "2000-01-01T00:00:00.000Z.1", &["kept"]);
    let id = "2000-01-01T00:00:00.000Z.1";
    // The ledger made, and a trigger that refuses the kept record's notice: its take-in fails
    // after the entry took its mark.
    let w = StateWriter::open(&s.state().join("state.db")).unwrap();
    w.conn()
        .execute_batch(
            "CREATE TRIGGER refuse_kept_notice BEFORE INSERT ON messages
             WHEN NEW.body LIKE '%kept beside the ledger since%'
             BEGIN SELECT RAISE(ABORT, 'test: notice refused'); END;",
        )
        .unwrap();
    drop(w);

    // 1. The failing up records its own failure; the kept record is not taken in and stays.
    let out = s.failing_up();
    let (entry, ctx) = s.assert_own_failure_recorded(&out);
    assert!(ctx.get("kept").is_none(), "{ctx}");
    assert!(kept.exists());

    // 2. The trigger gone and claude good again: the clean up takes the kept record in and,
    // having run to its end, withdraws the entry (Issue 815).
    let w = StateWriter::open(&s.state().join("state.db")).unwrap();
    w.conn()
        .execute_batch("DROP TRIGGER refuse_kept_notice;")
        .unwrap();
    drop(w);
    s.claude(&in_range());
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    let notices = s.notices();
    assert_eq!(notices.len(), 3, "{notices:?}\n{}", text(&out));
    assert!(
        notices[1].contains(&format!("pending entry {entry} "))
            && notices[1].contains("kept beside the ledger since"),
        "{}",
        notices[1]
    );
    assert!(
        notices[2].contains(&format!("pending entry {entry} was withdrawn by makibad")),
        "{}",
        notices[2]
    );
    let entries = s.entries();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].2["kept"], serde_json::json!([id]), "{entries:?}");
    assert!(!kept.exists(), "{}", text(&out));
}
