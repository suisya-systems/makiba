//! Issue 910: a writer helper that calls another timed helper logs one write-timing line.
//!
//! `upsert_run` times its autocommit write and calls `ensure_project`, which would time its own;
//! the handle's `timing` mark keeps the inner one from being timed again. Under a hold of the
//! write lock, `upsert_run` logs exactly one `state.db: a write took <secs> s at <file>:<line>`,
//! its caller's site, and none at the site inside the writer where it calls `ensure_project`.
//!
//! The lines are read through `with_hold_log`. A second connection holds the write lock. The
//! handle's own busy handler marks when it has been retrying for `LONG`; the holder lets go only
//! once that mark is seen, never after a sleep. The handler gives up after `WATCHDOG` (a hang
//! watchdog).

use makiba::db::writer::{RunUpsert, StateWriter};
use rusqlite::Connection;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long the handle retries before the holder may let go: past the 1 s threshold.
const LONG: Duration = Duration::from_millis(1100);
const WATCHDOG: Duration = Duration::from_secs(20);

const TOOK: &str = "state.db: a write took ";
const TOOK_MIDDLE: &str = " s at ";

type Lines = Arc<Mutex<Vec<String>>>;

fn writer(path: &Path) -> (StateWriter, Lines) {
    let lines: Lines = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&lines);
    let w = StateWriter::open(path)
        .unwrap()
        .with_hold_log(move |line| sink.lock().unwrap().push(line.to_string()));
    (w, lines)
}

/// Install on `w` a busy handler that sets the returned mark once it has retried for `LONG`, and
/// keeps retrying until `WATCHDOG`.
fn mark_long_wait(w: &mut StateWriter) -> Arc<AtomicBool> {
    let mark = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&mark);
    let mut first: Option<Instant> = None;
    w.conn_mut()
        .busy_handler(Some(move |_count: i32| {
            let since = *first.get_or_insert_with(Instant::now);
            if since.elapsed() >= LONG {
                seen.store(true, Ordering::SeqCst);
            }
            if since.elapsed() >= WATCHDOG {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
            true
        }))
        .unwrap();
    mark
}

/// Wait for the handle's mark (a hang watchdog panics after 30 s).
fn wait_for(mark: &AtomicBool) {
    let until = Instant::now() + Duration::from_secs(30);
    while !mark.load(Ordering::SeqCst) {
        assert!(Instant::now() < until, "the handle was never seen waiting");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A run upserted outside a transaction, its project new; its site is the caller's.
#[track_caller]
fn run(w: &StateWriter) -> makiba::db::Result<i64> {
    w.upsert_run(&RunUpsert {
        task_id: "t910",
        project_slug: "p910",
        ..Default::default()
    })
}

#[test]
fn a_nested_helper_under_a_hold_logs_one_write_line_at_its_callers_site() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("state.db");
    let (mut w, lines) = writer(&path);
    let mark = mark_long_wait(&mut w);

    let other = Connection::open(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let handle = std::thread::spawn(move || {
        let (at, wrote) = (line!(), run(&w));
        wrote.unwrap();
        at
    });
    wait_for(&mark);
    other.execute_batch("ROLLBACK").unwrap();
    let at = handle.join().unwrap();

    let runs: i64 = other
        .query_row(
            "SELECT COUNT(*) FROM runs WHERE task_id = 't910'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(runs, 1, "the run was not written");

    let lines = lines.lock().unwrap().clone();
    assert_eq!(lines.len(), 1, "lines: {lines:?}");
    let rest = lines[0]
        .strip_prefix(TOOK)
        .unwrap_or_else(|| panic!("not a write line: {lines:?}"));
    let (secs, site) = rest
        .split_once(TOOK_MIDDLE)
        .unwrap_or_else(|| panic!("no site: {lines:?}"));
    let secs: f64 = secs
        .parse()
        .unwrap_or_else(|_| panic!("seconds {secs:?}: {lines:?}"));
    assert!(secs >= 1.0, "{lines:?}");
    assert_eq!(
        site,
        format!("tests/nested_write_timing_910.rs:{at}"),
        "{lines:?}"
    );
}
