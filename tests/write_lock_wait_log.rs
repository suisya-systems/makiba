//! Issue 625: the lock timing also covers the wait for the write lock and the autocommit writes.
//!
//! - `BEGIN IMMEDIATE`'s own wait of 1 s or more is logged as
//!   `state.db: waited <secs> s for the write lock at <file>:<line>`, the caller's site, whether
//!   the lock was had or not.
//! - A writer helper outside a transaction (here `append_event`) that takes 1 s or more, its wait
//!   for the lock included, is logged as `state.db: a write took <secs> s at <file>:<line>`; a fast
//!   one logs nothing.
//! - A COMMIT that fails, SQLite rolling the transaction back, ends and logs its hold at once, and
//!   the next begin does not log it again.
//!
//! The lines are read through `with_hold_log`. A second connection holds the write lock. The
//! handle's own busy handler marks when it has been retrying for `LONG`; the holder lets go only
//! once that mark is seen, never after a sleep. The handler gives up after `WATCHDOG` (a hang
//! watchdog), or, in the cases that must fail, as soon as it has marked.

use makiba::db::writer::{NewEvent, StateWriter};
use rusqlite::Connection;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long the handle retries before the holder may let go: past the 1 s threshold.
const LONG: Duration = Duration::from_millis(1100);
const WATCHDOG: Duration = Duration::from_secs(20);

type Lines = Arc<Mutex<Vec<String>>>;

fn writer(path: &Path) -> (StateWriter, Lines) {
    let lines: Lines = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&lines);
    let w = StateWriter::open(path)
        .unwrap()
        .with_hold_log(move |line| sink.lock().unwrap().push(line.to_string()));
    (w, lines)
}

/// Install on `w` a busy handler that sets the returned mark once it has retried for `LONG`; it
/// then keeps retrying when `give_up` is false and stops at once when it is true.
fn mark_long_wait(w: &mut StateWriter, give_up: bool) -> Arc<AtomicBool> {
    let mark = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&mark);
    let mut first: Option<Instant> = None;
    w.conn_mut()
        .busy_handler(Some(move |_count: i32| {
            let since = *first.get_or_insert_with(Instant::now);
            if since.elapsed() >= LONG {
                seen.store(true, Ordering::SeqCst);
                if give_up {
                    return false;
                }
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

/// The seconds and site of `line` read as `<prefix><secs><middle><site>`; the seconds are 1 or
/// more and the site is this file with a line number.
fn secs_and_site<'a>(line: &'a str, prefix: &str, middle: &str) -> (f64, &'a str) {
    let rest = line
        .strip_prefix(prefix)
        .unwrap_or_else(|| panic!("no prefix {prefix:?}: {line:?}"));
    let (secs, site) = rest
        .split_once(middle)
        .unwrap_or_else(|| panic!("no {middle:?}: {line:?}"));
    let secs: f64 = secs
        .parse()
        .unwrap_or_else(|_| panic!("seconds {secs:?}: {line:?}"));
    assert!(secs >= 1.0, "{line:?}");
    (secs, site)
}

fn here(line: u32) -> String {
    format!("tests/write_lock_wait_log.rs:{line}")
}

const WAITED: &str = "state.db: waited ";
const WAITED_MIDDLE: &str = " s for the write lock at ";
const TOOK: &str = "state.db: a write took ";
const TOOK_MIDDLE: &str = " s at ";

/// An event appended outside a transaction; its site is the caller's.
#[track_caller]
fn event(w: &StateWriter) -> makiba::db::Result<i64> {
    w.append_event(&NewEvent {
        kind: "issue_625",
        ..Default::default()
    })
}

#[test]
fn the_wait_for_the_write_lock_is_logged_with_the_begin_site() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("state.db");
    let (mut w, lines) = writer(&path);
    let mark = mark_long_wait(&mut w, false);

    let other = Connection::open(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let handle = std::thread::spawn(move || {
        let (at, begun) = (line!(), w.begin());
        begun.unwrap();
        w.commit().unwrap();
        at
    });
    wait_for(&mark);
    other.execute_batch("ROLLBACK").unwrap();
    let at = handle.join().unwrap();

    let lines = lines.lock().unwrap().clone();
    assert_eq!(lines.len(), 1, "lines: {lines:?}");
    let (_, site) = secs_and_site(&lines[0], WAITED, WAITED_MIDDLE);
    assert_eq!(site, here(at), "{lines:?}");
}

#[test]
fn a_begin_that_never_gets_the_lock_logs_its_wait() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("state.db");
    let (mut w, lines) = writer(&path);
    let mark = mark_long_wait(&mut w, true);

    let other = Connection::open(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (at, begun) = (line!(), w.begin());
    assert!(mark.load(Ordering::SeqCst), "the busy handler did not run");
    let e = begun.expect_err("the begin got a lock another connection holds");
    assert!(e.to_string().contains("database is locked"), "{e}");
    // The line is there before the lock is let go.
    let got = lines.lock().unwrap().clone();
    other.execute_batch("ROLLBACK").unwrap();

    assert_eq!(got.len(), 1, "lines: {got:?}");
    let (_, site) = secs_and_site(&got[0], WAITED, WAITED_MIDDLE);
    assert_eq!(site, here(at), "{got:?}");
}

#[test]
fn an_autocommit_write_under_a_hold_logs_how_long_it_took() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("state.db");
    let (mut w, lines) = writer(&path);

    // Uncontended, a write logs nothing.
    event(&w).unwrap();
    assert_eq!(lines.lock().unwrap().clone(), Vec::<String>::new());

    let mark = mark_long_wait(&mut w, false);
    let other = Connection::open(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let handle = std::thread::spawn(move || {
        let (at, wrote) = (line!(), event(&w));
        wrote.unwrap();
        at
    });
    wait_for(&mark);
    other.execute_batch("ROLLBACK").unwrap();
    let at = handle.join().unwrap();

    let lines = lines.lock().unwrap().clone();
    assert_eq!(lines.len(), 1, "lines: {lines:?}");
    let (_, site) = secs_and_site(&lines[0], TOOK, TOOK_MIDDLE);
    assert_eq!(site, here(at), "{lines:?}");
}

#[test]
fn an_autocommit_write_that_never_gets_the_lock_logs_how_long_it_took() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("state.db");
    let (mut w, lines) = writer(&path);
    let mark = mark_long_wait(&mut w, true);

    let other = Connection::open(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (at, wrote) = (line!(), w.update_run_status("t", "done", None, None));
    assert!(mark.load(Ordering::SeqCst), "the busy handler did not run");
    let e = wrote.expect_err("the write got a lock another connection holds");
    assert!(e.to_string().contains("database is locked"), "{e}");
    let got = lines.lock().unwrap().clone();
    other.execute_batch("ROLLBACK").unwrap();

    assert_eq!(got.len(), 1, "lines: {got:?}");
    let (_, site) = secs_and_site(&got[0], TOOK, TOOK_MIDDLE);
    assert_eq!(site, here(at), "{got:?}");
}

#[test]
fn a_failing_commit_ends_and_logs_its_hold_once() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("state.db");
    let (mut w, lines) = writer(&path);
    // The hook turns every COMMIT into a rollback, and the COMMIT answers an error.
    w.conn_mut().commit_hook(Some(|| true)).unwrap();

    let (at, begun) = (line!(), w.begin());
    begun.unwrap();
    event(&w).unwrap();
    // The hold being measured: it must reach the 1 s threshold.
    std::thread::sleep(LONG);
    let e = w
        .commit()
        .expect_err("the commit hook let the COMMIT through");
    assert!(w.conn().is_autocommit(), "SQLite did not roll back: {e}");

    let after_commit = lines.lock().unwrap().clone();
    assert_eq!(
        after_commit.len(),
        1,
        "lines after the commit: {after_commit:?}"
    );
    let line = &after_commit[0];
    let site = line
        .strip_prefix("state.db: the write lock was held ")
        .and_then(|rest| rest.split_once(" s by "))
        .map(|(_, site)| site)
        .unwrap_or_else(|| panic!("not a hold line: {line:?}"));
    assert_eq!(site, here(at), "{line:?}");

    w.conn_mut().commit_hook(None::<fn() -> bool>).unwrap();
    w.begin().unwrap();
    w.commit().unwrap();
    let after_begin = lines.lock().unwrap().clone();
    assert_eq!(after_begin, after_commit, "the hold was logged again");
}
