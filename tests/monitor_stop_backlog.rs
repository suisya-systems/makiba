//! Issue 1204: a stop of makibad does not drop the monitor's queued terminal events silently. An
//! event still queued at the stop is written, or each record it would have written is recorded as
//! `observation_lost`.
//!
//! The daemon runs in this process on `Local` with the test agent. The test takes the write lock
//! (`BEGIN IMMEDIATE` on its own connection) before it makes the agent report `working`, so the
//! monitor's write meets the held lock and the event stays queued: the monitor says so through
//! the seam `MAKIBA_WRITE_KEPT_MARK`. The retry window is long (`MAKIBA_WRITE_RETRY_MS`), so the
//! live drop path cannot drop the event before the stop. The test then stops the daemon with the
//! lock still held and waits until the monitor says it dropped the event (the seam
//! `MAKIBA_WRITE_LOST_MARK`, one line per record before that record is written) or the daemon's
//! thread has ended; only then is the lock released, so the loss can be written. The time caps are
//! hang watchdogs, not the conditions waited for.

mod common;

use common::local::Local;
use common::makibad;
use makiba::base::{Base, LaunchSpec};
use makiba::db::writer::StateWriter;
use rusqlite::{Connection, OpenFlags};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const AGENT: &str = env!("CARGO_BIN_EXE_makiba-fake-agent");
const WAIT: Duration = Duration::from_secs(60);
const SPAWN: &str = "t1-s1";
/// How long a mark or the daemon's end is waited for at most while the lock is held: a watchdog
/// for a hang, not an expected time (a locked tick takes about 20 s).
const LOCKED_WAIT: Duration = Duration::from_secs(120);
/// The live drop path's retry window, far longer than the test: only the stop can drop the event.
const RETRY_MS: &str = "600000";

/// The environment is the process's: one test at a time holds it.
static ENV: Mutex<()> = Mutex::new(());

type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

struct Org {
    dir: PathBuf,
    mark: PathBuf,
    kept: PathBuf,
    base: Local,
    daemon: Option<Daemon>,
    _tmp: tempfile::TempDir,
    _knowledge: makibad::Knowledge,
    _env: MutexGuard<'static, ()>,
}

impl Drop for Org {
    fn drop(&mut self) {
        if let Some((stop, daemon)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = daemon.join();
        }
        for t in self.base.list().unwrap_or_default() {
            let _ = self.base.end(&t.id);
        }
    }
}

/// A started daemon whose first `Resync` is recorded.
fn org() -> Org {
    let env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let (dir, knowledge) = (root.join("state"), root.join("knowledge"));
    let mark = root.join("lost.mark");
    let kept = root.join("kept.mark");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&knowledge).unwrap();
    drop(StateWriter::open(&dir.join("state.db")).unwrap());
    let held_knowledge = makibad::use_knowledge(&knowledge);
    // SAFETY: the lock above is held for the whole test; no daemon of an earlier test is running.
    unsafe {
        std::env::set_var("MAKIBA_WRITE_RETRY_MS", RETRY_MS);
        std::env::set_var("MAKIBA_WRITE_LOST_MARK", &mark);
        std::env::set_var("MAKIBA_WRITE_KEPT_MARK", &kept);
    }
    let mut org = Org {
        dir,
        mark,
        kept,
        base: Local::new(),
        daemon: None,
        _tmp: tmp,
        _knowledge: held_knowledge,
        _env: env,
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (d, base, flag) = (org.dir.clone(), org.base.clone(), Arc::clone(&stop));
    let daemon =
        std::thread::spawn(move || makibad::run_until(&d, &|| Box::new(base.clone()), flag));
    org.daemon = Some((stop, daemon));
    org.until("the first resync", |o| {
        o.count("SELECT count(*) FROM events WHERE kind = 'base_resynced'") >= 1
    });
    org
}

impl Org {
    fn db(&self) -> Connection {
        Connection::open_with_flags(self.dir.join("state.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.db().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn until(&self, what: &str, f: impl Fn(&Org) -> bool) {
        self.until_within(what, WAIT, f)
    }

    fn until_within(&self, what: &str, wait: Duration, f: impl Fn(&Org) -> bool) {
        let until = Instant::now() + wait;
        while Instant::now() < until {
            if f(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("timed out waiting for: {what}");
    }

    /// The lines of a mark file that name `spawn`.
    fn lines(mark: &Path, spawn: &str) -> usize {
        let text = std::fs::read_to_string(mark).unwrap_or_default();
        text.lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|v| v["spawn_id"] == spawn)
            .count()
    }

    fn ended(&self) -> bool {
        self.daemon.as_ref().is_none_or(|(_, d)| d.is_finished())
    }

    /// A worker terminal of this organization, `spawn` of task `task`, whose agent runs `steps`.
    fn launch(&self, spawn: &str, task: &str, steps: &[&str]) -> makiba::base::TerminalRef {
        let record = self.dir.join(format!("{spawn}.record"));
        let mut argv = vec![
            AGENT.to_string(),
            "--record".into(),
            record.to_string_lossy().into_owned(),
        ];
        argv.extend(steps.iter().map(|s| s.to_string()));
        let id = self
            .base
            .launch(&LaunchSpec {
                argv,
                cwd: self.dir.clone(),
                name: spawn.into(),
                tags: BTreeMap::from([
                    ("makiba.role".to_string(), "worker".to_string()),
                    ("makiba.task_id".to_string(), task.to_string()),
                    ("makiba.spawn".to_string(), spawn.to_string()),
                    (
                        "makiba.org".to_string(),
                        self.dir.to_string_lossy().into_owned(),
                    ),
                ]),
                env: BTreeMap::new(),
                unset: vec![],
            })
            .unwrap();
        // The agent is waiting for its line once it has started.
        std::thread::sleep(Duration::from_millis(200));
        id
    }
}

const WORKING: &str = "SELECT count(*) FROM events WHERE kind = 'terminal_status'
     AND json_extract(payload_json, '$.spawn_id') = 't1-s1'
     AND json_extract(payload_json, '$.state') = 'working'";
const LOST: &str = "SELECT count(*) FROM events WHERE kind = 'observation_lost'
     AND json_extract(payload_json, '$.spawn_id') = 't1-s1'
     AND json_extract(payload_json, '$.kind') = 'terminal_status'
     AND json_extract(payload_json, '$.observed_at') IS NOT NULL";
const STOPPED_BEFORE_LOSS: &str = "SELECT count(*) FROM events s, events l
     WHERE s.kind = 'dispatcher_stopped' AND l.kind = 'observation_lost'
     AND json_extract(l.payload_json, '$.spawn_id') = 't1-s1'
     AND s.occurred_at < l.occurred_at";

/// An event refused by a held lock and still queued when makibad stops is recorded as lost (one
/// `observation_lost` per record it would have written), not dropped with the queue.
#[test]
fn a_stop_records_the_queued_event_it_could_not_write_as_lost() {
    let mut org = org();
    let t = org.launch(SPAWN, "t1", &["wait-line", "working", "hang"]);
    let lock = makiba::db::open(&org.dir.join("state.db")).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    org.base.send(&t, "go on", false).unwrap();
    org.until_within("the monitor kept the refused event", LOCKED_WAIT, |o| {
        Org::lines(&o.kept, SPAWN) >= 1
    });
    // The stop, while the event waits in the monitor's queue and the lock is still held.
    org.daemon.as_ref().unwrap().0.store(true, Ordering::SeqCst);
    org.until_within(
        "the stop marked the event lost, or makibad ended",
        LOCKED_WAIT,
        |o| Org::lines(&o.mark, SPAWN) >= 1 || o.ended(),
    );
    let marked = Org::lines(&org.mark, SPAWN);
    lock.execute_batch("COMMIT").unwrap();
    let (_, daemon) = org.daemon.take().unwrap();
    let _ = daemon.join();
    assert_eq!(
        marked, 1,
        "the stop dropped the queued event without marking it lost"
    );
    assert_eq!(
        org.count(LOST),
        1,
        "the stop did not record the queued event's record as lost"
    );
    assert_eq!(org.count(WORKING), 0, "a lost event was written after all");
    assert_eq!(
        org.count(STOPPED_BEFORE_LOSS),
        0,
        "dispatcher_stopped was recorded before the loss it closes"
    );
}
