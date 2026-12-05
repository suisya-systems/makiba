//! Issue 848: the curator marks each pass it ran, so a test can wait for a pass after a point
//! instead of sleeping.
//!
//! With `MAKIBA_CURATOR_PASS_MARK` naming a file, read by makibad at start, every curator pass that
//! ran past its once-a-second throttle and the base list, without a database error, appends one
//! JSON line `{"seen": <id>}`: the newest `run_closed` event id it answered. A close is answered
//! with nothing below the threshold, which nothing in the ledger shows; the mark does.
//!
//! The harness is tests/curator_new_notes.rs's: the daemon in this process on `Local` with the
//! test agent, a temporary knowledge folder (no raw notes here, so no curator is launched).

mod common;

use common::local::Local;
use common::makibad;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const AGENT: &str = env!("CARGO_BIN_EXE_makiba-fake-agent");
const WAIT: Duration = Duration::from_secs(40);
/// A hang watchdog, not a deadline: every wait is for a line of the mark, and makibad's tick may
/// take as long as the load makes it; within the runner's 300 s cap (.config/nextest.toml).
const WATCHDOG: Duration = Duration::from_secs(240);
const MARK_ENV: &str = "MAKIBA_CURATOR_PASS_MARK";

/// The environment is the process's: one test at a time holds it.
static ENV: Mutex<()> = Mutex::new(());

type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

struct Org {
    dir: PathBuf,
    mark: PathBuf,
    base: Local,
    daemon: Option<Daemon>,
    _tmp: tempfile::TempDir,
    _knowledge: makibad::Knowledge,
    _env: MutexGuard<'static, ()>,
}

impl Drop for Org {
    fn drop(&mut self) {
        self.stop();
    }
}

fn org() -> Org {
    let env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let (dir, knowledge) = (root.join("state"), root.join("knowledge"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(knowledge.join("raw")).unwrap();
    drop(StateWriter::open(&dir.join("state.db")).unwrap());
    let mark = root.join("curator-pass.mark");
    let agent = json!([AGENT, "record", "hang"]).to_string();
    let held_knowledge = makibad::use_knowledge(&knowledge);
    // SAFETY: the lock above is held for the whole test; no daemon of an earlier test is running.
    unsafe {
        std::env::set_var("MAKIBA_FAKE_AGENT", agent);
        std::env::set_var("MAKIBA_LAUNCH_AGENT", "fake");
        std::env::set_var("MAKIBA_CURATOR_TIMEOUT_MS", "120000");
        std::env::set_var(MARK_ENV, &mark);
    }
    Org {
        dir,
        mark,
        base: Local::new(),
        daemon: None,
        _tmp: tmp,
        _knowledge: held_knowledge,
        _env: env,
    }
}

impl Org {
    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, base, flag) = (self.dir.clone(), self.base.clone(), Arc::clone(&stop));
        let daemon =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(base.clone()), flag));
        self.daemon = Some((stop, daemon));
    }

    fn stop(&mut self) {
        if let Some((stop, daemon)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = daemon.join();
        }
    }

    /// A close, as the door writes it; its event id.
    fn close(&self) -> i64 {
        let until = Instant::now() + WAIT;
        loop {
            let once = || -> Result<i64, makiba::db::Error> {
                let w = StateWriter::open(&self.dir.join("state.db"))?;
                w.transaction(|w| {
                    w.upsert_run(&RunUpsert {
                        task_id: "t1",
                        project_slug: "p",
                        status: Some("completed"),
                        ..Default::default()
                    })?;
                    w.append_event(&NewEvent {
                        kind: "run_closed",
                        actor: Some("person"),
                        payload: Some(&json!({"task_id": "t1"})),
                        run_task_id: Some("t1"),
                        ..Default::default()
                    })
                })
            };
            match once() {
                Ok(id) => return id,
                Err(e) => assert!(Instant::now() < until, "cannot record a close: {e}"),
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The complete lines of the mark file (a line still being written, without its newline, is
    /// left out), each parsed; none while the file is absent.
    fn marks(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(&self.mark).unwrap_or_default();
        let complete = match text.rfind('\n') {
            Some(end) => &text[..end],
            None => "",
        };
        complete
            .lines()
            .map(|l| {
                serde_json::from_str(l).unwrap_or_else(|e| panic!("a mark line not JSON: {l}: {e}"))
            })
            .collect()
    }

    fn seen(&self) -> Vec<i64> {
        self.marks()
            .iter()
            .map(|m| {
                m["seen"]
                    .as_i64()
                    .unwrap_or_else(|| panic!("a mark line without an integer seen: {m}"))
            })
            .collect()
    }

    fn launches(&self) -> i64 {
        Connection::open_with_flags(self.dir.join("state.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap()
            .query_row(
                "SELECT count(*) FROM run_launch WHERE role = 'curator'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn until(&self, what: &str, f: impl Fn(&Org) -> bool) {
        let until = Instant::now() + WATCHDOG;
        while Instant::now() < until {
            if f(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!(
            "timed out waiting for: {what}; mark lines: {:?}",
            std::fs::read_to_string(&self.mark).ok()
        );
    }
}

#[test]
fn every_curator_pass_marks_the_newest_close_it_answered() {
    let mut org = org();
    org.start();

    // The count after the start: a pass ran and marked it. No close yet, so nothing is answered.
    org.until("a curator pass after the start", |o| !o.marks().is_empty());
    assert!(org.seen().iter().all(|&s| s <= 0), "{:?}", org.seen());

    // A close below the threshold is answered with nothing: a pass marks the close's id.
    let close = org.close();
    assert!(close > 0);
    org.until("a curator pass that answered the close", |o| {
        o.seen().iter().any(|&s| s >= close)
    });
    assert_eq!(org.launches(), 0);
    // Lines are in pass order: no pass answers less than an earlier one.
    let seen = org.seen();
    assert!(seen.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");

    // A restarted makibad counts once at its start, and marks that pass too.
    org.stop();
    let before = org.marks().len();
    org.start();
    org.until("a curator pass after the restart", |o| {
        o.marks().len() > before
    });
    assert_eq!(org.seen()[before], close);
    assert_eq!(org.launches(), 0);
}
