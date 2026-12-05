//! Issue 904: the writes makibad makes on `w.conn()` outside a transaction are timed as the
//! writer helpers are (Issue 625), and a ROLLBACK that fails ends no hold.
//!
//! - `door::issue_key` (a launch's key, written in autocommit by `Launch::pass`) and the stage
//!   write of `Prepare::pass` that take 1 s or more, their wait for the write lock included, are
//!   logged as `state.db: a write took <secs> s at <file>:<line>`, the site in their own source
//!   file; a fast one logs nothing.
//! - A ROLLBACK that fails leaves the transaction open (SQLite has not rolled it back), so its
//!   hold goes on: nothing is logged then, and the hold is logged once when it really ends, by a
//!   later rollback or by the handle dropped (its connection closed) with the ROLLBACK still
//!   refused.
//!
//! As in tests/write_lock_wait_log.rs, a second connection holds the write lock; the handle's own
//! busy handler marks when it has retried for `LONG`, and the holder lets go only on that mark.

use makiba::daemon::prepare::{Places, Prepare};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use rusqlite::Connection;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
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

/// Install on `w` a busy handler that sets the returned mark once it has retried for `LONG`, and
/// keeps retrying (a hang watchdog gives up after `WATCHDOG`).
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

/// Run `f` on `w` in another thread while a second connection holds the write lock, letting go
/// only once the handle has waited `LONG`; returns what `f` returned and the handle.
fn under_a_held_lock<T: Send + 'static>(
    path: &Path,
    mut w: StateWriter,
    f: impl FnOnce(&StateWriter) -> T + Send + 'static,
) -> (T, StateWriter) {
    let mark = mark_long_wait(&mut w);
    let other = Connection::open(path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let handle = std::thread::spawn(move || {
        let out = f(&w);
        (out, w)
    });
    wait_for(&mark);
    other.execute_batch("ROLLBACK").unwrap();
    handle.join().unwrap()
}

/// The one "a write took" line in `lines`, its seconds 1 or more; returns its site.
fn one_took_line(lines: &Lines) -> String {
    let lines = lines.lock().unwrap().clone();
    assert_eq!(lines.len(), 1, "lines: {lines:?}");
    let rest = lines[0]
        .strip_prefix("state.db: a write took ")
        .unwrap_or_else(|| panic!("not a write line: {lines:?}"));
    let (secs, site) = rest
        .split_once(" s at ")
        .unwrap_or_else(|| panic!("no site: {lines:?}"));
    let secs: f64 = secs.parse().unwrap();
    assert!(secs >= 1.0, "{lines:?}");
    site.to_string()
}

/// `site` is `<file>:<line>` in `file`.
fn assert_site_in(site: &str, file: &str) {
    let (f, line) = site
        .rsplit_once(':')
        .unwrap_or_else(|| panic!("no line in {site:?}"));
    assert_eq!(f, file, "site {site:?}");
    line.parse::<u32>()
        .unwrap_or_else(|_| panic!("line of {site:?}"));
}

fn key(w: &StateWriter, agent: &str) -> Result<String, String> {
    makiba::daemon::door::issue_key(w, Role::Worker, agent, None, None)
}

#[test]
fn a_slow_key_write_is_logged_with_its_site() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("state.db");
    let (w, lines) = writer(&path);

    // Uncontended, it logs nothing.
    key(&w, "fast").unwrap();
    assert_eq!(lines.lock().unwrap().clone(), Vec::<String>::new());

    let (wrote, _w) = under_a_held_lock(&path, w, |w| key(w, "slow"));
    wrote.unwrap();
    assert_site_in(&one_took_line(&lines), "src/daemon/door.rs");
}

#[test]
fn a_slow_stage_write_of_the_preparation_is_logged_with_its_site() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let path = root.join("state.db");
    let (w, lines) = writer(&path);
    // A launch without a run: its preparation only makes its folder before its stage write.
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, role, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (NULL, 'secretary', 'spawn-904', 'code', 'fake', 'the brief', ?1, 'planned')",
            [root.join("workplace").to_string_lossy()],
        )
        .unwrap();
    let places = Places {
        workers: root.join("workers"),
        docs: root.join("docs"),
        repos: root.join("repos"),
        settings: root.join("settings"),
        state_db: path.clone(),
    };
    let prepare = Prepare::new(places, Default::default());

    let (_passed, w) = under_a_held_lock(&path, w, move |w| {
        prepare.pass(w).map_err(|e| e.to_string())
    });
    let stage: String = w
        .conn()
        .query_row("SELECT stage FROM run_launch", [], |r| r.get(0))
        .unwrap();
    assert_ne!(stage, "planned", "the stage write did not happen");
    // Only the first stage write waited; a later one is uncontended and logs nothing.
    assert_site_in(&one_took_line(&lines), "src/daemon/prepare.rs");
}

#[test]
fn a_failed_rollback_keeps_its_hold_and_it_is_logged_once_when_it_ends() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("state.db");
    let (mut w, lines) = writer(&path);

    w.begin().unwrap();
    key(&w, "in-a-transaction").unwrap();
    // The hold being measured: it must reach the 1 s threshold.
    std::thread::sleep(LONG);
    w.conn_mut()
        .authorizer(Some(|c: AuthContext<'_>| match c.action {
            AuthAction::Transaction { .. } => Authorization::Deny,
            _ => Authorization::Allow,
        }))
        .unwrap();
    let e = w
        .rollback()
        .expect_err("the authorizer let the ROLLBACK through");
    assert!(e.to_string().contains("not authorized"), "{e}");
    assert!(!w.conn().is_autocommit(), "SQLite ended the transaction");
    assert_eq!(
        lines.lock().unwrap().clone(),
        Vec::<String>::new(),
        "a hold still held was logged"
    );

    w.conn_mut()
        .authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
        .unwrap();
    w.rollback().unwrap();
    let after = lines.lock().unwrap().clone();
    assert_eq!(after.len(), 1, "lines: {after:?}");
    assert!(
        after[0].starts_with("state.db: the write lock was held "),
        "{after:?}"
    );
    w.begin().unwrap();
    w.commit().unwrap();
    assert_eq!(
        lines.lock().unwrap().clone(),
        after,
        "the hold was logged again"
    );
}

#[test]
fn a_handle_dropped_after_a_refused_rollback_logs_its_hold_once() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("state.db");
    let (mut w, lines) = writer(&path);

    let (at, begun) = (line!(), w.begin());
    begun.unwrap();
    key(&w, "in-a-transaction").unwrap();
    // The hold being measured: it must reach the 1 s threshold.
    std::thread::sleep(LONG);
    w.conn_mut()
        .authorizer(Some(|c: AuthContext<'_>| match c.action {
            AuthAction::Transaction { .. } => Authorization::Deny,
            _ => Authorization::Allow,
        }))
        .unwrap();
    w.rollback()
        .expect_err("the authorizer let the ROLLBACK through");
    assert!(!w.conn().is_autocommit(), "SQLite ended the transaction");
    // The drop's own ROLLBACK is refused too; closing the connection ends the transaction.
    drop(w);

    let got = lines.lock().unwrap().clone();
    assert_eq!(got.len(), 1, "lines: {got:?}");
    let site = got[0]
        .strip_prefix("state.db: the write lock was held ")
        .and_then(|rest| rest.split_once(" s by "))
        .map(|(_, site)| site)
        .unwrap_or_else(|| panic!("not a hold line: {got:?}"));
    assert_eq!(site, format!("tests/bare_write_timing.rs:{at}"), "{got:?}");
    // The transaction is gone: another connection takes the write lock at once.
    let other = Connection::open(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE; ROLLBACK").unwrap();
}
