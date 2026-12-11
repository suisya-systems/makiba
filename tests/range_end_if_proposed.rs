//! Issue 1933: `range end` takes a condition under which it ends only a range that is still
//! proposed. Without it, a caller that read a proposal and meant to turn it down ended a range
//! approved in between.
//!
//! The command is `makiba range end <id> --if-proposed`; on the wire it is the action
//! `end_proposed`, which a makibad that does not know the condition refuses instead of ending the
//! range.
//!
//! 1. With the condition, an active and a paused range are refused and stay as they were.
//! 2. With the condition, a proposed range is ended, by the person and by the operator.
//! 3. Without it, `range end` ends an active range as before.
//! 4. The person's command sends the condition.
//!
//! 1 to 3 drive the door in this process on the stand-in base; 4 runs the real binary.

mod common;

use common::{makibad, stand_in};
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::StateWriter;
use makiba::spec::{ErrorKind, Role};
use makiba::transport;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A range of project `p` with this status; approved by the person unless proposed.
fn range(w: &StateWriter, status: &str) -> i64 {
    let by = (status != "proposed").then_some("person");
    w.conn()
        .execute(
            "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                 proposed_by, status, approval_mode, approved_by, approved_at)
             VALUES ((SELECT id FROM projects WHERE slug = 'p'), '[5]', 1, 2, 'Do it.',
                     'secretary', ?1, 'human', ?2,
                     CASE WHEN ?2 IS NULL THEN NULL
                          ELSE strftime('%Y-%m-%dT%H:%M:%fZ', 'now') END)",
            rusqlite::params![status, by],
        )
        .unwrap();
    w.conn().last_insert_rowid()
}

fn project(db: &Path) -> StateWriter {
    let w = StateWriter::open(db).unwrap();
    w.ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    w
}

fn read(db: &Path) -> Connection {
    Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

/// The range's `status` and `ended_reason`.
fn state(db: &Path, id: i64) -> (String, Option<String>) {
    read(db)
        .query_row(
            "SELECT status, ended_reason FROM ranges WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

fn ended_events(db: &Path, id: i64) -> i64 {
    read(db)
        .query_row(
            "SELECT count(*) FROM events
             WHERE kind = 'range_ended' AND json_extract(payload_json, '$.range_id') = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap()
}

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    w: StateWriter,
    door: Door,
    person: String,
    operator: String,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = project(&db);
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        // The operator's row as `makiba approval-key --operator` writes it (Issue 1201).
        let operator = issue_key(&w, Role::Person, "operator", None, None).unwrap();
        issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let w = StateWriter::open(&db).unwrap();
        Org {
            _tmp: tmp,
            db,
            w,
            door,
            person,
            operator,
        }
    }

    fn act(&self, key: &str, action: &str, id: i64) -> Response {
        self.door.handle(
            Some(key),
            "range",
            json!({"action": action, "id": id}),
            None,
            false,
        )
    }
}

#[test]
fn with_the_condition_an_approved_range_is_refused_and_stays_as_it_was() {
    let org = Org::new();
    for status in ["active", "paused"] {
        let id = range(&org.w, status);
        for key in [&org.person, &org.operator] {
            let e = org
                .act(key, "end_proposed", id)
                .expect_err("an approved range is not ended with the condition");
            assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
            assert_eq!(
                e.message,
                format!("range {id} is {status}, not proposed; it was not ended")
            );
        }
        assert_eq!(state(&org.db, id), (status.to_string(), None));
        assert_eq!(ended_events(&org.db, id), 0);
    }
}

#[test]
fn with_the_condition_a_proposed_range_is_ended() {
    let org = Org::new();
    for (key, reason) in [(&org.person, "person"), (&org.operator, "operator")] {
        let id = range(&org.w, "proposed");
        let answer: Value = org.act(key, "end_proposed", id).unwrap();
        assert_eq!(answer["ended_reason"], json!(reason), "{answer}");
        assert_eq!(
            state(&org.db, id),
            ("ended".to_string(), Some(reason.to_string()))
        );
        assert_eq!(ended_events(&org.db, id), 1);
    }
}

#[test]
fn without_the_condition_an_active_range_is_ended_as_before() {
    let org = Org::new();
    let id = range(&org.w, "active");
    org.act(&org.person, "end", id).unwrap();
    assert_eq!(
        state(&org.db, id),
        ("ended".to_string(), Some("person".to_string()))
    );
}

// ---- the real binary ---------------------------------------------------------------------------

/// One organization run by `makiba daemon` on the stand-in base, stopped when dropped.
struct Daemon {
    tmp: tempfile::TempDir,
    child: Child,
}

impl Daemon {
    fn env(root: &Path, c: &mut Command) {
        c.env("HOME", root.join("home"))
            .env("MAKIBA_STATE_DIR", root.join("state"))
            .env("XDG_STATE_HOME", root.join("xdg-state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("MAKIBA_DOCS_DIR", root.join("docs"))
            .env("MAKIBA_WORKERS_DIR", root.join("workers"))
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_STUB_SUBSCRIBE_DELAY_MS", "0")
            .env("MAKIBA_MAX_CONCURRENT_WORKERS", "0")
            .env(stand_in::ENV.0, stand_in::ENV.1);
        for v in [
            "MAKIBA_ACTOR",
            "MAKIBA_DOOR",
            "MAKIBA_PERSON_KEY",
            "MAKIBA_SHARE_DIR",
            "MAKIBA_LAUNCH_AGENT",
            "MAKIBA_FAKE_AGENT",
        ] {
            c.env_remove(v);
        }
    }

    /// Start makibad on `tmp`'s state and wait for the person's socket; the cap only stops a hang.
    fn start(tmp: tempfile::TempDir) -> Daemon {
        let log = tmp.path().join("makibad.stderr");
        let mut c = makibad::daemon(tmp.path());
        c.with(|c| Daemon::env(tmp.path(), c));
        let child = c
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let mut d = Daemon { tmp, child };
        let socket = d.tmp.path().join("run/makiba/door.sock");
        let until = Instant::now() + Duration::from_secs(60);
        while transport::connect(&socket).is_err() {
            let said = std::fs::read_to_string(&log).unwrap_or_default();
            if let Some(st) = d.child.try_wait().unwrap() {
                panic!("makibad ended ({st}): {said}");
            }
            assert!(Instant::now() < until, "watchdog: no socket: {said}");
            std::thread::sleep(Duration::from_millis(50));
        }
        d
    }

    /// The person's `makiba`.
    fn cli(&self, args: &[&str]) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
        Daemon::env(self.tmp.path(), &mut c);
        c.args(args).stdin(Stdio::null()).output().unwrap()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn the_persons_command_sends_the_condition() {
    transport::allow_test_endpoints();
    let tmp = tempfile::tempdir().unwrap();
    for d in ["home", "state", "config", "data", "run", "xdg-state"] {
        std::fs::create_dir_all(tmp.path().join(d)).unwrap();
    }
    let owner_only = std::fs::Permissions::from_mode(0o700); // not an executable: a folder
    std::fs::set_permissions(tmp.path().join("run"), owner_only).unwrap();
    let db = tmp.path().join("state/state.db");
    let w = project(&db);
    let active = range(&w, "active");
    let proposed = range(&w, "proposed");
    drop(w);
    let d = Daemon::start(tmp);

    let out = d.cli(&["range", "end", &active.to_string(), "--if-proposed"]);
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(ErrorKind::Conflict.exit_code()),
        "{said}"
    );
    assert!(
        said.contains(&format!(
            "range {active} is active, not proposed; it was not ended"
        )),
        "{said}"
    );
    assert_eq!(state(&db, active), ("active".to_string(), None));
    let sent: String = read(&db)
        .query_row(
            "SELECT json_extract(args_json, '$.action') FROM commands
             WHERE verb = 'range' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(sent, "end_proposed");

    let out = d.cli(&["range", "end", &proposed.to_string(), "--if-proposed"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(state(&db, proposed).0, "ended");
}
