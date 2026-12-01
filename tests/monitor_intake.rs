//! Issue 1197: every terminal event the subscription has handed over before a tick's monitor pass
//! is written by that pass, however many there are; the loop does not take one event per tick.
//!
//! What is real: the daemon's loop, its subscription thread, the monitor and the database, in this
//! process (`run_until`) on the stand-in base. The first tick is made slow by a debug build's hold
//! point (`pass:person_call` in `<state>/makibad.hold-at`), a pass that runs on every tick before
//! the subscription is recorded and before the monitor's pass. The tick's own receive may have
//! taken the subscription's success or nothing: the subscription completes before or during the
//! hold, and either way it is recorded, and its records written, on this tick. While the tick is
//! held the stand-in reports `CHANGES` status changes of one terminal of this organization, and the
//! test waits until the subscription thread has handed every one of them over (it asks the stream
//! for the next item after the last). The hold is kept until both the test's monotonic clock and
//! the database's clock have passed the slow-tick threshold, so the tick ends with a `tick_slow`
//! event, a record the loop writes after the tick's monitor pass. The assertion compares ids with
//! that record: the start's status and every change are written before it. A loop that takes one
//! message per tick writes them on the ticks after it.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseEvent, BaseInfo, EventStream, LaunchSpec, State, Terminal,
    TerminalRef,
};
use makiba::db::writer::{RunUpsert, StateWriter};
use rusqlite::{Connection, OpenFlags};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// How many status changes the stand-in reports while the tick is held.
const CHANGES: usize = 20;
/// makibad's slow-tick threshold (`SLOW_TICK`), in seconds, and how long past it the hold is kept.
const SLOW_TICK_S: f64 = 5.0;
const MARGIN_S: f64 = 0.5;

/// The stand-in, with a count of the items the daemon has asked its event stream for.
struct Counted {
    stub: Arc<Stub>,
    asked: Arc<AtomicUsize>,
}

impl Base for Counted {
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
        self.stub.list()
    }
    fn get(&self, t: &TerminalRef) -> Result<Terminal, BaseError> {
        self.stub.get(t)
    }
    fn read(&self, t: &TerminalRef, lines: usize) -> Result<Vec<String>, BaseError> {
        self.stub.read(t, lines)
    }
    fn keys(&self, t: &TerminalRef, keys: &[&str]) -> Result<(), BaseError> {
        self.stub.keys(t, keys)
    }
    fn send(&self, t: &TerminalRef, text: &str, only_if_idle: bool) -> Result<(), BaseError> {
        self.stub.send(t, text, only_if_idle)
    }
    fn end(&self, t: &TerminalRef) -> Result<(), BaseError> {
        self.stub.end(t)
    }
    /// Each request for an item is counted when it is made, before it blocks: a count of `n`
    /// means the thread that reads the stream has handed over the first `n - 1` items.
    fn events(&self) -> Result<EventStream, BaseError> {
        let mut inner = self.stub.events()?;
        let asked = Arc::clone(&self.asked);
        Ok(Box::new(std::iter::from_fn(
            move || -> Option<BaseEvent> {
                asked.fetch_add(1, Ordering::SeqCst);
                inner.next()
            },
        )))
    }
    fn start(&self) -> Result<(), BaseError> {
        self.stub.start()
    }
    fn worker_denies(&self) -> BaseDenies {
        self.stub.worker_denies()
    }
}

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

/// The id of the first `tick_slow` event, once there is one.
fn tick_slow(db: &Path) -> Option<i64> {
    reader(db)?
        .query_row(
            "SELECT min(id) FROM events WHERE kind = 'tick_slow'",
            [],
            |r| r.get::<_, Option<i64>>(0),
        )
        .ok()
        .flatten()
}

/// The ids and states of the `terminal_status` records of spawn `s1`, oldest first.
fn statuses(db: &Path) -> Vec<(i64, String)> {
    let conn = reader(db).unwrap();
    let mut q = conn
        .prepare(
            "SELECT id, json_extract(payload_json, '$.state') FROM events
             WHERE kind = 'terminal_status' AND json_extract(payload_json, '$.spawn_id') = 's1'
             ORDER BY id",
        )
        .unwrap();
    q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn db_now(db: &Path) -> f64 {
    reader(db)
        .unwrap()
        .query_row("SELECT julianday('now')", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn every_event_handed_over_before_a_ticks_monitor_pass_is_written_in_that_tick() {
    let tmp = tempfile::tempdir().unwrap();
    let dir: PathBuf = std::fs::canonicalize(tmp.path()).unwrap().join("state");
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("state.db");
    let org = dir.to_string_lossy().into_owned();
    {
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t",
            project_slug: "p",
            // Not `in_use`: a run in use with no launch of its own would be looked at as lost.
            status: Some("queued"),
            ..Default::default()
        })
        .unwrap();
    }
    std::fs::write(dir.join("makibad.hold-at"), "pass:person_call").unwrap();

    let stub = Arc::new(Stub::new());
    let t = stub
        .launch(&LaunchSpec {
            argv: vec![],
            cwd: "/".into(),
            name: "w-t".into(),
            tags: BTreeMap::from([
                ("makiba.spawn".to_string(), "s1".to_string()),
                ("makiba.org".to_string(), org.clone()),
                ("makiba.task_id".to_string(), "t".to_string()),
                ("makiba.role".to_string(), "worker".to_string()),
            ]),
            env: BTreeMap::new(),
            unset: vec![],
        })
        .unwrap();
    stub.set_state(&t, State::Idle);

    let asked = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let daemon = {
        let (dir, stop, stub, asked) = (dir.clone(), stop.clone(), stub.clone(), asked.clone());
        std::thread::spawn(move || {
            makibad::run_until(
                &dir,
                &|| {
                    Box::new(Counted {
                        stub: Arc::clone(&stub),
                        asked: Arc::clone(&asked),
                    })
                },
                stop,
            )
        })
    };

    let held = dir.join("makibad.held");
    wait("the first tick to be held", || held.exists().then_some(()));
    let since = Instant::now();
    let db_since = db_now(&db);

    // While the tick is held: the changes, alternating so that each one is a new status.
    for i in 0..CHANGES {
        stub.set_state(
            &t,
            if i % 2 == 0 {
                State::Working
            } else {
                State::Idle
            },
        );
    }
    // The Resync, then every change, then the request that waits for the next one. The
    // subscription's success is sent before the Resync.
    wait("the subscription thread to hand over every change", || {
        (asked.load(Ordering::SeqCst) > CHANGES + 1).then_some(())
    });
    wait("the slow-tick threshold to pass by both clocks", || {
        let db = (db_now(&db) - db_since) * 86400.0;
        let mono = since.elapsed().as_secs_f64();
        (db >= SLOW_TICK_S + MARGIN_S && mono >= SLOW_TICK_S + MARGIN_S).then_some(())
    });
    std::fs::remove_file(&held).unwrap();

    let slow = wait("the held tick's tick_slow event", || tick_slow(&db));
    stop.store(true, Ordering::SeqCst);
    daemon.join().unwrap().unwrap();

    let all = statuses(&db);
    let in_the_tick: Vec<&(i64, String)> = all.iter().filter(|(id, _)| *id < slow).collect();
    let changes: Vec<&(i64, String)> = all.iter().filter(|(id, _)| *id > slow).collect();
    assert!(
        changes.is_empty(),
        "every change handed over before the held tick's monitor pass is written in that tick \
         (before its tick_slow, id {slow}); written after it: {changes:?}"
    );
    // The start's own status (idle) and each change.
    assert_eq!(
        in_the_tick.len(),
        CHANGES + 1,
        "the start's status and the {CHANGES} changes: {all:?}"
    );
    assert_eq!(in_the_tick.last().unwrap().1, "idle", "{all:?}");
}
