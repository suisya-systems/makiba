//! Issue 1068: the tick's reopen pass for prompt entries (Issue 629, src/daemon/door.rs,
//! `Reopens::pass`) that meets the held write lock fails, keeps the entry queued (in memory and in
//! `prompt-reopens.json` beside state.db, Issue 1067), and the next pass, once the lock is
//! released, puts the entry back.
//!
//! No timing: the base is written in this file and counts every key; it takes the write lock with
//! another connection inside the key press, and the door's writer and the tick's writer each get a
//! busy handler that refuses every wait, so each try to write while the lock is held fails at once.

use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, BlockKind, Detail, EventStream, LaunchSpec, State,
    Status, Terminal, TerminalRef,
};
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const ORG: &str = "/org";
const SCREEN: [&str; 5] = [
    "Bash command",
    "  rm build.log",
    "Do you want to proceed?",
    "> 1. Yes",
    "  2. No",
];

/// The connection that takes the write lock inside the key press and holds it through the
/// answer's tries and the first pass.
static HOLDER: Mutex<Option<Connection>> = Mutex::new(None);
/// How many waits on the lock the door's writer met.
static WAITS: AtomicUsize = AtomicUsize::new(0);
/// How many waits on the lock the tick's writer met.
static TICK_WAITS: AtomicUsize = AtomicUsize::new(0);

/// Every wait of the door's writer on the lock fails at once.
extern "C" fn refuse_wait(_: *mut std::ffi::c_void, _tries: std::ffi::c_int) -> std::ffi::c_int {
    WAITS.fetch_add(1, Ordering::SeqCst);
    0
}

/// Every wait of the tick's writer on the lock fails at once.
extern "C" fn refuse_tick_wait(
    _: *mut std::ffi::c_void,
    _tries: std::ffi::c_int,
) -> std::ffi::c_int {
    TICK_WAITS.fetch_add(1, Ordering::SeqCst);
    0
}

/// A base with one worker terminal of task `t` (spawn `s1`) blocked on a permission prompt,
/// which refuses every key after taking the write lock with another connection.
struct Refusing {
    stub: Stub,
    db: PathBuf,
    pressed: AtomicUsize,
}

fn terminal() -> Terminal {
    Terminal {
        id: TerminalRef("term-1".into()),
        name: "w-t".into(),
        tags: BTreeMap::from([
            ("makiba.spawn".to_string(), "s1".to_string()),
            ("makiba.org".to_string(), ORG.to_string()),
            ("makiba.task_id".to_string(), "t".to_string()),
            ("makiba.role".to_string(), "worker".to_string()),
        ]),
        status: Some(Status {
            state: State::Blocked,
            kind: Some(BlockKind::Permission),
            msg: None,
        }),
        turn: Some(1),
        alive: true,
        replaced: false,
        exit_code: None,
    }
}

impl Base for Refusing {
    fn name(&self) -> &'static str {
        "stub"
    }
    fn hello(&self) -> Result<BaseInfo, BaseError> {
        self.stub.hello()
    }
    fn launch(&self, spec: &LaunchSpec) -> Result<TerminalRef, BaseError> {
        self.stub.launch(spec)
    }
    fn list(&self) -> Result<Vec<Terminal>, BaseError> {
        Ok(vec![terminal()])
    }
    fn get(&self, _t: &TerminalRef) -> Result<Terminal, BaseError> {
        Ok(terminal())
    }
    fn read(&self, _t: &TerminalRef, _lines: usize) -> Result<Vec<String>, BaseError> {
        Ok(SCREEN.iter().map(|l| l.to_string()).collect())
    }
    fn keys(&self, _t: &TerminalRef, _keys: &[&str]) -> Result<(), BaseError> {
        self.pressed.fetch_add(1, Ordering::SeqCst);
        let c = Connection::open(&self.db).unwrap();
        c.execute_batch("BEGIN IMMEDIATE").unwrap();
        *HOLDER.lock().unwrap() = Some(c);
        Err(BaseError::Finished(Detail {
            kind: "finished".into(),
            message: "the base says finished".into(),
            hint: None,
        }))
    }
    fn send(&self, t: &TerminalRef, text: &str, only_if_idle: bool) -> Result<(), BaseError> {
        self.stub.send(t, text, only_if_idle)
    }
    fn end(&self, t: &TerminalRef) -> Result<(), BaseError> {
        self.stub.end(t)
    }
    fn events(&self) -> Result<EventStream, BaseError> {
        self.stub.events()
    }
    fn start(&self) -> Result<(), BaseError> {
        self.stub.start()
    }
    fn worker_denies(&self) -> BaseDenies {
        self.stub.worker_denies()
    }
}

/// Task `t` at work, its verified launch `s1` blocked on a permission prompt since 5 seconds ago,
/// and an open entry of that prompt. Returns the folder, the database, the entry and the
/// secretary's key.
fn org() -> (tempfile::TempDir, PathBuf, i64, String) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t",
        project_slug: "p",
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    let text = SCREEN[2..].join("\n");
    w.conn()
        .execute_batch(
            "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, conversation_id)
             VALUES (1, 's1', 'fake', 'b', '/w', 'verified', 'c1');
             INSERT INTO events (kind, run_id, occurred_at, payload_json)
             VALUES ('terminal_status', 1, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-5 seconds'),
                     json_object('spawn_id', 's1', 'state', 'blocked', 'kind', 'permission'));",
        )
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, prompt_text, prompt_sum)
             VALUES (1, 'prompt', 'w-t asks for permission', ?1, ?2)",
            rusqlite::params![text, sha256_hex(&text)],
        )
        .unwrap();
    let id = w.conn().last_insert_rowid();
    issue_key(&w, Role::Worker, "w-t", Some(1), Some("s1")).unwrap();
    let key = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    (dir, db, id, key)
}

/// One value read on a connection of its own (reads are not blocked by the held write lock).
fn one<T: rusqlite::types::FromSql>(db: &Path, sql: &str) -> T {
    Connection::open(db)
        .unwrap()
        .query_row(sql, [], |r| r.get(0))
        .unwrap()
}

fn entry(db: &Path, id: i64) -> String {
    one(db, &format!("SELECT status FROM pending WHERE id = {id}"))
}

fn answered_events(db: &Path) -> i64 {
    one(
        db,
        "SELECT count(*) FROM events WHERE kind = 'prompt_answered'",
    )
}

fn command(db: &Path) -> String {
    one(db, "SELECT status FROM commands WHERE verb = 'answer'")
}

/// The pending ids `prompt-reopens.json` keeps, or `None` when there is no file.
fn kept(file: &Path) -> Option<Vec<i64>> {
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => panic!("cannot read {}: {e}", file.display()),
    };
    let v: Value = serde_json::from_str(&text).unwrap();
    Some(
        v.as_array()
            .expect("a list")
            .iter()
            .map(|r| r["pending"].as_i64().expect("a pending id"))
            .collect(),
    )
}

#[test]
fn a_pass_that_meets_the_held_lock_keeps_the_entry_for_the_next_pass() {
    let (dir, db, id, key) = org();
    let file = dir.path().join("prompt-reopens.json");
    let base = Arc::new(Refusing {
        stub: Stub::new(),
        db: db.clone(),
        pressed: AtomicUsize::new(0),
    });
    let as_base: Arc<dyn Base> = base.clone();
    let w = StateWriter::open(&db).unwrap();
    // SAFETY: the handle is the writer's open connection; `refuse_wait` touches no SQLite state.
    let set = unsafe {
        rusqlite::ffi::sqlite3_busy_handler(
            w.conn().handle(),
            Some(refuse_wait),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(set, rusqlite::ffi::SQLITE_OK);
    let door = Door::new(w, as_base, "claude_code".into());
    let e = door
        .handle(
            Some(&key),
            "answer",
            json!({"id": id, "answer": "yes"}),
            Some("a1"),
            true,
        )
        .expect_err("the base refused the key and the entry could not be reopened");
    assert_eq!(e.kind, ErrorKind::Internal, "{e:?}");
    assert!(e.message.contains("no key was pressed"), "{e:?}");
    assert!(
        WAITS.load(Ordering::SeqCst) >= 3,
        "every try to reopen met the lock"
    );
    assert!(HOLDER.lock().unwrap().is_some(), "the lock is still held");
    assert_eq!(entry(&db, id), "answered");
    assert_eq!(kept(&file), Some(vec![id]), "the answer kept the entry");
    let reopens = door.reopens();
    drop(door);

    // The tick's pass, with the lock still held. The file the answer wrote is removed first, so
    // that only this pass's own rewrite can bring it back.
    let tick = StateWriter::open(&db).unwrap();
    // SAFETY: as above; `refuse_tick_wait` touches no SQLite state.
    let set = unsafe {
        rusqlite::ffi::sqlite3_busy_handler(
            tick.conn().handle(),
            Some(refuse_tick_wait),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(set, rusqlite::ffi::SQLITE_OK);
    std::fs::remove_file(&file).unwrap();
    let failed = reopens.pass(&tick);
    assert!(failed.is_err(), "the pass met the held lock: {failed:?}");
    assert!(
        TICK_WAITS.load(Ordering::SeqCst) >= 1,
        "the pass's error came from the held lock"
    );
    assert_eq!(entry(&db, id), "answered", "nothing was written");
    assert_eq!(answered_events(&db), 1);
    assert_eq!(command(&db), "accepted");
    assert_eq!(
        kept(&file),
        Some(vec![id]),
        "the failed pass kept the entry in prompt-reopens.json"
    );

    // The lock released, the next pass puts the entry back.
    HOLDER.lock().unwrap().take();
    assert_eq!(reopens.pass(&tick).unwrap(), 1);
    assert_eq!(entry(&db, id), "open");
    assert_eq!(answered_events(&db), 0);
    assert_eq!(command(&db), "failed");
    assert_eq!(kept(&file), None, "nothing is left to keep");
    assert_eq!(
        base.pressed.load(Ordering::SeqCst),
        1,
        "only the refused press, and no other"
    );
    // A further pass finds nothing left.
    assert_eq!(reopens.pass(&tick).unwrap(), 0);
}
