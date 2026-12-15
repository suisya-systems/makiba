//! Issue 1223: verification does not fail a launch whose working record arrived within its window
//! but is still waiting to be written.
//!
//! A terminal record is dated by its arrival on the subscription thread, and written by the next
//! intake of the loop. A record that arrives after a tick's intake has begun waits in the channel
//! until the next tick; if the launch's deadline falls between that arrival and the same tick's
//! verification pass, an unfixed makibad fails the launch on that pass, before the record that
//! verifies it is written.
//!
//! What is real: the daemon's loop, its subscription thread, the monitor, verification and the
//! database, in this process (`run_until`) on the stand-in base. The verification pass of the
//! first tick that reaches it is held (`pass:verify` in `makibad.hold-at`; `makibad.held` is the
//! mark makibad writes). While it is held, after that tick's intake, the test writes a launch at
//! `dialog_passed` whose `worker_spawned` is dated now, launches its terminal into the stand-in and
//! sets it `working`, waits until the database's clock is past the launch's deadline, and lets
//! the pass go on.
//!
//! The test waits on a record (the launch's stage), never on time; the cap is a hang watchdog.
//! The hold lasts about `TIMEOUT_MS + PAST_MS`, well under makibad's stall (3 s), which would
//! restart the clock; the event reaches the subscription thread far within `TIMEOUT_MS`.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, EventStream, LaunchSpec, State, Terminal, TerminalRef,
};
use makiba::db::writer::{NewEvent, StateWriter};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The verification timeout of this test (`MAKIBA_VERIFY_TIMEOUT_MS`), in milliseconds.
///
/// The working record must reach the subscription thread before the launch's deadline, counted
/// from the `worker_spawned` stamp the test takes before it launches the stand-in terminal; that
/// leaves `TIMEOUT_MS` for two statements, a stub launch and a thread hand-over. A starved CI runner
/// took 780 ms for them (Issue 2189); 1.5 s leaves twice that, and `TIMEOUT_MS + PAST_MS` stays
/// well under the stall (3 s).
const TIMEOUT_MS: u64 = 1500;
/// How far past the launch's deadline the held pass is let go, in milliseconds.
const PAST_MS: u64 = 200;
const SPAWN: &str = "sec1";

/// The stand-in, shared between the test and the daemon.
struct Shared(Arc<Stub>);

impl Base for Shared {
    fn name(&self) -> &'static str {
        "stub"
    }
    fn hello(&self) -> Result<BaseInfo, BaseError> {
        self.0.hello()
    }
    fn launch(&self, spec: &LaunchSpec) -> Result<TerminalRef, BaseError> {
        self.0.launch(spec)
    }
    fn list(&self) -> Result<Vec<Terminal>, BaseError> {
        self.0.list()
    }
    fn get(&self, t: &TerminalRef) -> Result<Terminal, BaseError> {
        self.0.get(t)
    }
    fn read(&self, t: &TerminalRef, lines: usize) -> Result<Vec<String>, BaseError> {
        self.0.read(t, lines)
    }
    fn keys(&self, t: &TerminalRef, keys: &[&str]) -> Result<(), BaseError> {
        self.0.keys(t, keys)
    }
    fn send(&self, t: &TerminalRef, text: &str, only_if_idle: bool) -> Result<(), BaseError> {
        self.0.send(t, text, only_if_idle)
    }
    fn end(&self, t: &TerminalRef) -> Result<(), BaseError> {
        self.0.end(t)
    }
    fn events(&self) -> Result<EventStream, BaseError> {
        self.0.events()
    }
    fn start(&self) -> Result<(), BaseError> {
        self.0.start()
    }
    fn worker_denies(&self) -> BaseDenies {
        self.0.worker_denies()
    }
}

fn wait<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + Duration::from_secs(60);
    while Instant::now() < until {
        if let Some(v) = f() {
            return v;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for {what}");
}

fn one<T: rusqlite::types::FromSql>(db: &Path, sql: &str) -> Option<T> {
    Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .ok()?
        .query_row(sql, [], |r| r.get::<_, Option<T>>(0))
        .ok()
        .flatten()
}

/// Stops makibad when the test ends, passed or not.
struct Running {
    stop: Arc<AtomicBool>,
    daemon: Option<std::thread::JoinHandle<Result<(), String>>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(d) = self.daemon.take() {
            let _ = d.join();
        }
    }
}

/// A working record that arrived before the deadline, but after the tick's intake began, verifies
/// the launch: the failing pass waits until it is written.
#[test]
fn a_working_record_that_arrived_in_time_verifies_although_written_a_tick_late() {
    // SAFETY: the only test of this binary; set before makibad reads its environment.
    unsafe { std::env::set_var("MAKIBA_VERIFY_TIMEOUT_MS", TIMEOUT_MS.to_string()) };
    let tmp = tempfile::tempdir().unwrap();
    let dir: PathBuf = std::fs::canonicalize(tmp.path()).unwrap().join("state");
    std::fs::create_dir_all(dir.join("secretary")).unwrap();
    let db = dir.join("state.db");
    let org = dir.to_string_lossy().into_owned();
    drop(StateWriter::open(&db).unwrap());
    std::fs::write(dir.join("makibad.hold-at"), "pass:verify").unwrap();
    let held = dir.join("makibad.held");

    let stub = Arc::new(Stub::new());
    let stop = Arc::new(AtomicBool::new(false));
    let _running = Running {
        stop: stop.clone(),
        daemon: Some({
            let (dir, stub) = (dir.clone(), stub.clone());
            std::thread::spawn(move || {
                makibad::run_until(&dir, &|| Box::new(Shared(Arc::clone(&stub))), stop)
            })
        }),
    };

    // The loop is held before its first verification pass, after that tick's intake.
    wait("makibad to hold its verification pass", || {
        held.exists().then_some(())
    });
    let deadline: String = {
        let w = StateWriter::open(&db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (role, spawn_id, agent, brief, worktree, stage)
                 VALUES ('secretary', ?1, 'fake', 'b', ?2, 'dialog_passed')",
                params![SPAWN, dir.join("secretary").to_string_lossy()],
            )
            .unwrap();
        let at: String = w
            .conn()
            .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |r| {
                r.get(0)
            })
            .unwrap();
        w.append_event(&NewEvent {
            kind: "worker_spawned",
            actor: Some("makibad"),
            payload: Some(&json!({"task_id": null, "spawn_id": SPAWN, "prompt": "p"})),
            occurred_at: Some(&at),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1, ?2)",
                params![at, format!("+{} seconds", TIMEOUT_MS as f64 / 1000.0)],
                |r| r.get(0),
            )
            .unwrap()
    };
    // Its terminal reports working now, while the loop is held: the event waits in the channel.
    let t = stub
        .launch(&LaunchSpec {
            argv: vec![],
            cwd: dir.join("secretary"),
            name: "secretary".into(),
            tags: BTreeMap::from([
                ("makiba.spawn".to_string(), SPAWN.to_string()),
                ("makiba.org".to_string(), org.clone()),
                ("makiba.role".to_string(), "secretary".to_string()),
            ]),
            env: BTreeMap::new(),
            unset: vec![],
        })
        .unwrap();
    stub.set_state(&t, State::Working);
    // The pass goes on once the deadline is past by the database's clock.
    wait("the database's clock to pass the deadline", || {
        one::<i64>(
            &db,
            &format!(
                "SELECT (julianday('now') - julianday('{deadline}')) * 86400000.0 >= {PAST_MS}"
            ),
        )
        .filter(|&past| past == 1)
    });
    std::fs::remove_file(&held).unwrap();

    let stage = wait("the launch to be verified or failed", || {
        one::<String>(
            &db,
            "SELECT stage FROM run_launch WHERE spawn_id = 'sec1'
               AND stage IN ('verified', 'failed')",
        )
    });
    // The record that would verify it arrived in time (a precondition of the case).
    let arrived = wait("the working record to be written", || {
        one::<String>(
            &db,
            "SELECT min(occurred_at) FROM events WHERE kind = 'terminal_status'
               AND json_extract(payload_json, '$.spawn_id') = 'sec1'
               AND json_extract(payload_json, '$.state') = 'working'",
        )
    });
    assert!(
        arrived <= deadline,
        "the working record arrived at {arrived}, after the deadline {deadline}"
    );
    let failure = one::<String>(
        &db,
        "SELECT json_extract(payload_json, '$.seen') FROM events
         WHERE kind = 'worker_spawn_failed'",
    );
    assert_eq!(
        stage, "verified",
        "a launch whose working record arrived at {arrived}, before its deadline {deadline}, \
         is verified; failed, seen: {failure:?}"
    );
}
