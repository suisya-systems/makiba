//! Issue 1202: the time makibad was not subscribed to the base is not charged to a launch.
//!
//! On 2026-12-01 a renewal's new secretary worked ten turns while makibad's records of it stayed
//! unwritten; makibad was restarted, and the new process saw the terminal only through its start
//! Resync, whose records are dated at the start, past the launch's 180 s. The first verification
//! pass failed the launch and the renewal, and the relaunch ended the working secretary.
//!
//! What is real: the daemon's loop, its subscription thread, the monitor, verification, the
//! secretary's renewal pass and the database, in this process (`run_until`) on the stand-in base.
//! The state is what a restart during a renewal leaves: a secretary launch at `dialog_passed`
//! whose `worker_spawned` is older than the timeout, and the renewal (an accepted `renew` row of
//! the secretary) whose progress names that launch as `new`. Its terminal lives in the base.
//!
//! - A terminal that reports `working` when makibad starts: the launch is verified on the start
//!   Resync's record and the renewal completes.
//! - A terminal that reports `idle`: the launch is still failed, but one timeout after this
//!   process's subscription (its `dispatcher_started`), not on the first pass.
//!
//! Each test waits on a record (the launch's stage), never on time; the cap is a hang watchdog.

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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The verification timeout of these tests (`MAKIBA_VERIFY_TIMEOUT_MS`), in milliseconds.
const TIMEOUT_MS: u64 = 5_000;
/// How long before makibad's start the launch's `worker_spawned` is dated: past the timeout.
const SPAWNED_AGO_S: f64 = 10.0;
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

/// The tests share the process's environment (the timeout seam): one at a time.
static ENV: Mutex<()> = Mutex::new(());

fn wait<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + Duration::from_secs(60);
    while Instant::now() < until {
        if let Some(v) = f() {
            return v;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

fn reader(db: &Path) -> Option<Connection> {
    Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()
}

fn one<T: rusqlite::types::FromSql>(db: &Path, sql: &str) -> Option<T> {
    reader(db)?
        .query_row(sql, [], |r| r.get::<_, Option<T>>(0))
        .ok()
        .flatten()
}

/// The launch's stage once it is `verified` or `failed`.
fn settled(db: &Path) -> Option<String> {
    one::<String>(
        db,
        "SELECT stage FROM run_launch WHERE spawn_id = 'sec1'
           AND stage IN ('verified', 'failed')",
    )
}

/// A running makibad on the stand-in, over the state a restart during a renewal leaves; the
/// secretary's terminal reports `state`.
struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    stop: Arc<AtomicBool>,
    daemon: Option<std::thread::JoinHandle<Result<(), String>>>,
}

impl Drop for Org {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(d) = self.daemon.take() {
            let _ = d.join();
        }
    }
}

fn org(state: State) -> Org {
    let tmp = tempfile::tempdir().unwrap();
    let dir: PathBuf = std::fs::canonicalize(tmp.path()).unwrap().join("state");
    std::fs::create_dir_all(dir.join("secretary")).unwrap();
    let db = dir.join("state.db");
    let org = dir.to_string_lossy().into_owned();
    {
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
            .query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1)",
                [format!("-{SPAWNED_AGO_S} seconds")],
                |r| r.get(0),
            )
            .unwrap();
        w.append_event(&NewEvent {
            kind: "worker_spawned",
            actor: Some("makibad"),
            payload: Some(&json!({"task_id": null, "spawn_id": SPAWN, "prompt": "resume"})),
            occurred_at: Some(&at),
            ..Default::default()
        })
        .unwrap();
        // The renewal under way: the old secretary ended, the new launch named.
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json, status, result_json)
                 VALUES ('secretary', 'renew', ?1, 'accepted', ?2)",
                params![
                    json!({"handover": "h"}).to_string(),
                    json!({"ok": true, "result": {"renewal": "accepted", "old": "sec0", "new": SPAWN}})
                        .to_string()
                ],
            )
            .unwrap();
    }

    let stub = Arc::new(Stub::new());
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
    stub.set_state(&t, state);

    let stop = Arc::new(AtomicBool::new(false));
    let daemon = {
        let (dir, stop, stub) = (dir.clone(), stop.clone(), stub.clone());
        std::thread::spawn(move || {
            makibad::run_until(&dir, &|| Box::new(Shared(Arc::clone(&stub))), stop)
        })
    };
    Org {
        _tmp: tmp,
        db,
        stop,
        daemon: Some(daemon),
    }
}

fn set_timeout() {
    // SAFETY: the tests of this binary hold `ENV` while makibad reads its environment.
    unsafe { std::env::set_var("MAKIBA_VERIFY_TIMEOUT_MS", TIMEOUT_MS.to_string()) };
}

/// A working terminal seen by the start Resync verifies its launch, and the renewal completes.
#[test]
fn a_launch_working_at_the_restart_is_verified_and_its_renewal_completes() {
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    set_timeout();
    let o = org(State::Working);
    let stage = wait("the launch to be verified or failed", || settled(&o.db));
    let failure = one::<String>(
        &o.db,
        "SELECT json_extract(payload_json, '$.reason') FROM events
         WHERE kind = 'worker_spawn_failed'",
    );
    assert_eq!(
        stage, "verified",
        "a secretary working when makibad subscribes is verified; failed: {failure:?}"
    );
    wait("the renewal to be finished", || {
        one::<String>(
            &o.db,
            "SELECT status FROM commands WHERE verb = 'renew' AND status != 'accepted'",
        )
    });
    assert_eq!(
        one::<String>(&o.db, "SELECT status FROM commands WHERE verb = 'renew'").as_deref(),
        Some("done")
    );
    assert_eq!(
        one::<i64>(
            &o.db,
            "SELECT count(*) FROM events WHERE kind = 'secretary_renewed'
               AND json_extract(payload_json, '$.new') = 'sec1'"
        ),
        Some(1)
    );
}

/// With no working status or turn, the launch still fails, one timeout after the subscription.
#[test]
fn a_launch_idle_at_the_restart_fails_one_timeout_after_the_subscription() {
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    set_timeout();
    let o = org(State::Idle);
    let stage = wait("the launch to be verified or failed", || settled(&o.db));
    assert_eq!(stage, "failed");
    let after_ms = one::<f64>(
        &o.db,
        "SELECT (julianday(f.occurred_at) - julianday(s.occurred_at)) * 86400000.0
         FROM events f, events s
         WHERE f.kind = 'worker_spawn_failed' AND s.kind = 'dispatcher_started'",
    )
    .unwrap();
    assert!(
        after_ms >= TIMEOUT_MS as f64,
        "failed {after_ms:.0} ms after the subscription, within the {TIMEOUT_MS} ms timeout"
    );
}
