//! Issue 629: a prompt entry reserved as answered, whose key the base refused (no key pressed),
//! and whose reopening failed in all of the answer's tries because the write lock was held each
//! time, is put back to its earlier status by makibad's next pass that gets the lock
//! (src/daemon/door.rs, `Reopens::pass`, which the tick runs).
//!
//! No timing: the base is written in this file and counts every key; it takes the write lock with
//! another connection inside the key press, and the door's writer gets a busy handler that
//! refuses every wait, so each try to reopen fails at once. The lock is then released and the
//! pass runs.

use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, BlockKind, Detail, EventStream, LaunchSpec, State,
    Status, Terminal, TerminalRef,
};
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::Connection;
use serde_json::json;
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
/// answer's tries to reopen the entry.
static HOLDER: Mutex<Option<Connection>> = Mutex::new(None);
/// How many waits on the lock the door's writer met.
static WAITS: AtomicUsize = AtomicUsize::new(0);

/// Every wait on the lock fails at once.
extern "C" fn refuse_wait(_: *mut std::ffi::c_void, _tries: std::ffi::c_int) -> std::ffi::c_int {
    WAITS.fetch_add(1, Ordering::SeqCst);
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

#[test]
fn an_entry_left_answered_after_a_refused_key_is_reopened_by_the_next_pass() {
    let (_dir, db, id, key) = org();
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
    // The lock is still held: the entry stays answered for now.
    assert!(HOLDER.lock().unwrap().is_some(), "the lock is still held");
    let reopens = door.reopens();
    drop(door);
    HOLDER.lock().unwrap().take();
    assert_eq!(entry(&db, id), "answered");

    // The lock released, the next pass reopens the entry.
    let tick = StateWriter::open(&db).unwrap();
    assert_eq!(reopens.pass(&tick).unwrap(), 1);
    assert_eq!(entry(&db, id), "open");
    assert_eq!(answered_events(&db), 0);
    assert_eq!(command(&db), "failed");
    assert_eq!(
        base.pressed.load(Ordering::SeqCst),
        1,
        "only the refused press, and no other"
    );
    // A second pass finds nothing left.
    assert_eq!(reopens.pass(&tick).unwrap(), 0);
}
