//! M2-1: `makibad` runs once per state folder, says it listens only after it does, beats every
//! 10 s, stops cleanly on SIGTERM, and `makiba status` shows a dead one. The tests run the real
//! binary: `makiba daemon` on the stand-in base (`MAKIBA_BASE=stub`, whose first `Resync` comes
//! after `MAKIBA_STUB_SUBSCRIBE_DELAY_MS`), and `makiba status`.
//!
//! Guards incidents I-3 and I-4.

mod common;

use common::makibad;
use rusqlite::{Connection, OpenFlags};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

/// A `makibad` that is killed when the test ends, so a failed test leaves nothing running.
struct Daemon(Child);

impl Daemon {
    fn pid(&self) -> u32 {
        self.0.id()
    }

    fn sigterm(&self) {
        let ok = Command::new("kill")
            .args(["-TERM", &self.pid().to_string()])
            .status()
            .unwrap()
            .success();
        assert!(ok, "kill -TERM failed");
    }

    fn wait_exit(&mut self, within: Duration) -> std::process::ExitStatus {
        let until = Instant::now() + within;
        while Instant::now() < until {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("makibad did not exit within {within:?}");
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn command(dir: &Path, args: &[&str], delay_ms: u64) -> Command {
    let mut c = Command::new(MAKIBA);
    c.args(args);
    env(&mut c, dir, delay_ms);
    c
}

/// `makibad` itself, with the knowledge folder of the helper.
fn daemon(dir: &Path, delay_ms: u64) -> makibad::Makibad {
    let mut c = makibad::daemon(dir);
    c.with(|c| env(c, dir, delay_ms));
    c
}

fn env(c: &mut Command, dir: &Path, delay_ms: u64) {
    c.env("MAKIBA_STATE_DIR", dir)
        // The door (M3-3) in the scratch folder too, on a port of the system's choosing.
        .env("MAKIBA_DOOR", "none")
        .env("MAKIBA_PORT", "0")
        .env("MAKIBA_PERSON_KEY", dir.join("key/person.key"))
        .env("MAKIBA_BASE", "stub")
        .env("MAKIBA_STUB_SUBSCRIBE_DELAY_MS", delay_ms.to_string())
        .stdin(Stdio::null());
}

fn start(dir: &Path, delay_ms: u64) -> Daemon {
    let child = daemon(dir, delay_ms)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    Daemon(child)
}

fn status(dir: &Path) -> Output {
    command(dir, &["status"], 0).output().unwrap()
}

struct Row {
    pid: i64,
    subscribed: i64,
    heartbeat_at: Option<String>,
}

/// The dispatcher row, read as a person's reader would: read-only. `None` while there is no
/// database, no table or no row yet.
fn row(dir: &Path) -> Option<Row> {
    let conn =
        Connection::open_with_flags(dir.join("state.db"), OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    conn.query_row(
        "SELECT pid, subscribed, heartbeat_at FROM dispatcher WHERE id = 1",
        [],
        |r| {
            Ok(Row {
                pid: r.get::<_, Option<i64>>(0)?.unwrap_or(0),
                subscribed: r.get(1)?,
                heartbeat_at: r.get(2)?,
            })
        },
    )
    .ok()
}

/// The payloads of the events of `kind`, oldest first.
fn events(dir: &Path, kind: &str) -> Vec<String> {
    let Ok(conn) =
        Connection::open_with_flags(dir.join("state.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)
    else {
        return Vec::new();
    };
    let Ok(mut q) = conn.prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
    else {
        return Vec::new();
    };
    q.query_map([kind], |r| r.get::<_, String>(0))
        .map(|rows| rows.map(Result::unwrap).collect())
        .unwrap_or_default()
}

fn wait<T>(what: &str, within: Duration, mut f: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + within;
    while Instant::now() < until {
        if let Some(v) = f() {
            return v;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for {what} after {within:?}");
}

/// How long after makibad wrote its row (`started_at`) it recorded the subscription
/// (`dispatcher_started`), by the times the database gave the two writes.
fn row_to_subscription(dir: &Path) -> Duration {
    let conn = Connection::open_with_flags(dir.join("state.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap();
    let ms: i64 = conn
        .query_row(
            "SELECT CAST(round((julianday(e.occurred_at) - julianday(d.started_at)) * 86400000.0)
                    AS INTEGER)
               FROM dispatcher d, events e WHERE d.id = 1 AND e.kind = 'dispatcher_started'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    Duration::from_millis(u64::try_from(ms).unwrap_or(0))
}

/// When the subscription was recorded (`dispatcher_started`), by the time the database gave it.
fn subscription_recorded_at(dir: &Path) -> SystemTime {
    let conn = Connection::open_with_flags(dir.join("state.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap();
    let ms: i64 = conn
        .query_row(
            "SELECT CAST(round((julianday(occurred_at) - 2440587.5) * 86400000.0) AS INTEGER)
               FROM events WHERE kind = 'dispatcher_started'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0))
}

#[test]
fn a_second_makibad_names_the_first_ones_pid() {
    let dir = tempfile::tempdir().unwrap();
    let first = start(dir.path(), 0);
    wait(
        "the first makibad to be subscribed",
        Duration::from_secs(10),
        || row(dir.path()).filter(|r| r.subscribed == 1),
    );

    let second = daemon(dir.path(), 0).output().unwrap();
    assert!(
        !second.status.success(),
        "a second makibad must exit non-zero"
    );
    let said = String::from_utf8_lossy(&second.stderr).to_string();
    assert!(
        said.contains(&first.pid().to_string()),
        "the message must name pid {}: {said:?}",
        first.pid()
    );
    // It did not disturb the first one.
    assert_eq!(row(dir.path()).unwrap().pid, i64::from(first.pid()));
}

#[test]
fn subscribed_is_zero_until_the_subscription_exists() {
    let dir = tempfile::tempdir().unwrap();
    let delay = Duration::from_millis(4000);
    let began = Instant::now();
    let daemon = start(dir.path(), delay.as_millis() as u64);

    // The row exists before the subscription does, and says it is not subscribed. How long the
    // start takes is not asked: the waits only end a hang.
    // The last moment the test found no row: the row was committed after it.
    let mut absent = SystemTime::now();
    let early = wait("the dispatcher row", Duration::from_secs(60), || {
        let at = SystemTime::now();
        let found = row(dir.path());
        if found.is_none() {
            absent = at;
        }
        found
    });
    let seen = began.elapsed();
    assert_eq!(early.pid, i64::from(daemon.pid()));
    assert_eq!(
        early.subscribed, 0,
        "subscribed when the row was first seen, {seen:?} after the start"
    );
    assert!(
        events(dir.path(), "dispatcher_started").is_empty(),
        "dispatcher_started written before the subscription"
    );
    let shown = String::from_utf8_lossy(&status(dir.path()).stdout).to_lowercase();
    assert!(
        shown.contains("subscribed"),
        "status says nothing of it: {shown:?}"
    );

    wait("subscribed = 1", Duration::from_secs(60), || {
        row(dir.path()).filter(|r| r.subscribed == 1)
    });
    let subscribed = began.elapsed();
    assert!(
        subscribed >= delay,
        "subscribed = 1 after {subscribed:?}, before the stand-in's first Resync"
    );
    // The stand-in answers `delay` after it is asked, so a row written before that is at least
    // `delay` older than the record of the subscription, however slow the start was. A row first
    // written with or after the subscription is not. 100 ms allows for the wall clock's slew.
    let apart = row_to_subscription(dir.path());
    assert!(
        apart >= delay - Duration::from_millis(100),
        "the row must be written before the subscription is established: the subscription was \
         recorded {apart:?} after the row, and the stand-in answers only after {delay:?} (the row \
         was seen {seen:?} and subscribed = 1 {subscribed:?} after the start)"
    );
    // `started_at` is stamped before the row is committed, so ask of the commit too: the row was
    // still absent at least `delay` before the subscription was recorded.
    let since_absent = subscription_recorded_at(dir.path())
        .duration_since(absent)
        .unwrap_or_default();
    assert!(
        since_absent >= delay - Duration::from_millis(100),
        "the row must be committed before the subscription is established: the subscription was \
         recorded {since_absent:?} after the row was last absent, and the stand-in answers only \
         after {delay:?} (the row was seen {seen:?} and subscribed = 1 {subscribed:?} after the \
         start)"
    );
    let started = events(dir.path(), "dispatcher_started");
    assert_eq!(started.len(), 1, "dispatcher_started: {started:?}");
    let payload: serde_json::Value = serde_json::from_str(&started[0]).unwrap();
    assert_eq!(payload["pid"], i64::from(daemon.pid()));
    assert_eq!(payload["base"], "stub");
    assert!(row(dir.path()).unwrap().heartbeat_at.is_some());
    assert!(
        status(dir.path()).status.success(),
        "a live, subscribed makibad"
    );
}

#[test]
fn sigterm_stops_cleanly_and_releases_the_lock() {
    let dir = tempfile::tempdir().unwrap();
    let mut daemon = start(dir.path(), 0);
    let first = wait("subscribed", Duration::from_secs(10), || {
        row(dir.path()).filter(|r| r.subscribed == 1)
    });

    // It beats again, ten seconds apart.
    let beat = first.heartbeat_at.clone().unwrap();
    wait("a later heartbeat", Duration::from_secs(20), || {
        row(dir.path())
            .and_then(|r| r.heartbeat_at)
            .filter(|h| *h != beat)
    });

    daemon.sigterm();
    assert!(daemon.wait_exit(Duration::from_secs(10)).success());
    let stopped = events(dir.path(), "dispatcher_stopped");
    assert_eq!(stopped.len(), 1, "dispatcher_stopped: {stopped:?}");
    assert_eq!(row(dir.path()).unwrap().subscribed, 0);

    // The lock is free: a new makibad starts on the same folder.
    let again = start(dir.path(), 0);
    let r = wait("the new makibad", Duration::from_secs(10), || {
        row(dir.path()).filter(|r| r.subscribed == 1 && r.pid == i64::from(again.pid()))
    });
    assert_eq!(r.pid, i64::from(again.pid()));
}

#[test]
fn status_fails_within_30_s_of_a_sigkill() {
    let dir = tempfile::tempdir().unwrap();
    let mut daemon = start(dir.path(), 0);
    wait("subscribed", Duration::from_secs(10), || {
        row(dir.path()).filter(|r| r.subscribed == 1)
    });
    assert!(
        status(dir.path()).status.success(),
        "status fails on a live makibad"
    );

    daemon.0.kill().unwrap(); // SIGKILL: nothing is written on the way out
    daemon.0.wait().unwrap();
    let killed = Instant::now();
    wait("status to exit non-zero", Duration::from_secs(35), || {
        (!status(dir.path()).status.success()).then_some(())
    });
    assert!(
        killed.elapsed() <= Duration::from_secs(35),
        "status took {:?} to notice",
        killed.elapsed()
    );
    // It says why, in words.
    let out = status(dir.path());
    let shown = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
    .to_lowercase();
    assert!(
        shown.contains("heartbeat"),
        "status does not mention the heartbeat: {shown:?}"
    );
}
