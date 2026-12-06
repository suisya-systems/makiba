//! Issue 1451: the triage scan also runs by itself at an interval, not only after a close.
//!
//! With no close pending, a scan is due when the newest scan of any status is at least the longer
//! of `MAKIBA_TRIAGE_EVERY_MS` (default 30 minutes) and `MAKIBA_TRIAGE_INTERVAL_MS` old, counted
//! from the newest `dispatcher_started` when there was no scan. A pending close alone decides, and
//! an interval scan does not delay it.
//!
//! `makibad` runs in this process on the stand-in base, as in `tests/triage_built_by_search.rs`,
//! and the GitHub CLI is a stand-in script. Ages are set by events written with a past time, so no
//! wall-clock threshold is asserted. That no scan is due is shown by waiting until the loop has
//! written its heartbeat and then making a close due: a scan runs on a thread of its own, one at a
//! time, so one started wrongly would be recorded before the close's.

mod common;

use common::makibad;
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

/// Every repository has the one open Issue 7; every other read is empty.
const STAND_IN: &str = r##"#!/bin/sh
case "$1 $2" in
  "issue list") ;;
  "pr list") echo '[]'; exit 0 ;;
  *) echo "unexpected call: $1 $2" >&2; exit 2 ;;
esac
case "$*" in
  *"--state open"*) cat "$FAKE_GH_ISSUES" ;;
  *) echo '[]' ;;
esac
"##;

const LEDGER: &str =
    "# Goals\n\n## G1 It runs its own development\n- unmet if: nothing is proposed\n";

const MIN: i64 = 60_000;

/// Held by a test while its daemons run: they read the environment it sets.
static ENV: Mutex<()> = Mutex::new(());
static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();

fn lock() -> MutexGuard<'static, ()> {
    ENV.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The two settings in milliseconds, unset for `None`. Only under the lock, with no daemon running.
fn settings(_held: &MutexGuard<'static, ()>, every: Option<i64>, interval: i64) {
    let home = HOME.get_or_init(|| {
        let home = tempfile::tempdir().unwrap();
        common::exe::write(&home.path().join("gh"), STAND_IN);
        for d in ["goals/o", "repos"] {
            std::fs::create_dir_all(home.path().join(d)).unwrap();
        }
        let issue = json!([{"number": 7, "title": "Work", "labels": [], "comments": [],
            "body": "Do it.\n\n## Goal clause\n\n- G1 It runs its own development\n",
            "updatedAt": "2999-01-02T10:00:00Z", "createdAt": "2026-11-01T10:00:00Z",
            "milestone": null}]);
        std::fs::write(home.path().join("issues.json"), issue.to_string()).unwrap();
        home
    });
    // SAFETY: the lock is held and no daemon of this file runs, so no other thread reads these.
    unsafe {
        std::env::set_var("MAKIBA_GH", home.path().join("gh"));
        std::env::set_var("FAKE_GH_ISSUES", home.path().join("issues.json"));
        std::env::set_var("MAKIBA_GOALS_DIR", home.path().join("goals"));
        std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
        std::env::set_var("MAKIBA_DOOR", "none");
        std::env::set_var("MAKIBA_TRIAGE_INTERVAL_MS", interval.to_string());
        match every {
            Some(ms) => std::env::set_var("MAKIBA_TRIAGE_EVERY_MS", ms.to_string()),
            None => std::env::remove_var("MAKIBA_TRIAGE_EVERY_MS"),
        }
    }
}

/// `makibad` in this process, stopped when dropped.
struct Daemon {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<(), String>>>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The time cap is a hang watchdog only.
fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(60);
    while Instant::now() < until {
        if ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for {what}");
}

/// One organization with one project `<name>` (repository `o/<name>`) and a run `t1`.
struct Org {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    w: StateWriter,
    db: Connection,
}

impl Org {
    fn new(name: &str) -> Org {
        let goals = HOME.get().expect("settings first").path().join("goals/o");
        std::fs::write(goals.join(format!("{name}.md")), LEDGER).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        w.ensure_project(name, None, Some(&format!("https://github.com/o/{name}")))
            .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: name,
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let db = Connection::open(dir.join("state.db")).unwrap();
        Org {
            _tmp: tmp,
            dir,
            w,
            db,
        }
    }

    fn event(&self, kind: &str, minutes_ago: i64, run: Option<&str>, payload: Value) -> i64 {
        let at: String = self
            .db
            .query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1)",
                [format!("-{minutes_ago} minutes")],
                |r| r.get(0),
            )
            .unwrap();
        self.w
            .append_event(&NewEvent {
                kind,
                actor: Some("fixture"),
                payload: Some(&payload),
                run_task_id: run,
                occurred_at: Some(&at),
                ..Default::default()
            })
            .unwrap()
    }

    /// A close, as the door writes it. Returns its event's id.
    fn close(&self) -> i64 {
        self.event("run_closed", 0, Some("t1"), json!({"task_id": "t1"}))
    }

    /// A scan recorded `minutes_ago`.
    fn scan(&self, minutes_ago: i64, trigger: &str, status: &str, through: Option<i64>) {
        self.event(
            "work_discovery_scanned",
            minutes_ago,
            None,
            json!({"trigger": trigger, "status": status, "through_close_id": through,
                   "candidate_refs": "", "diagnostics": "", "candidate_count": 0,
                   "truncated_count": 0, "notified": false}),
        );
    }

    fn start(&self) -> Daemon {
        let before = self.count("dispatcher_started");
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (dir, stop) = (self.dir.clone(), Arc::clone(&stop));
            std::thread::spawn(move || {
                makibad::run_until(&dir, &|| Box::new(Stub::new()) as Box<dyn Base>, stop)
            })
        };
        let d = Daemon {
            stop,
            thread: Some(thread),
        };
        wait("makibad to start", || {
            self.count("dispatcher_started") > before
        });
        d
    }

    fn count(&self, kind: &str) -> i64 {
        self.db
            .query_row("SELECT COUNT(*) FROM events WHERE kind = ?1", [kind], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// The payloads of the scans `makibad` made.
    fn made(&self) -> Vec<Value> {
        let mut st = self
            .db
            .prepare(
                "SELECT payload_json FROM events
                 WHERE kind = 'work_discovery_scanned' AND actor = 'makibad' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    }

    fn first_made(&self) -> Value {
        wait("a scan", || !self.made().is_empty());
        self.made().remove(0)
    }

    /// The bodies of the triage's notices to the secretary.
    fn notices(&self) -> Vec<String> {
        let mut st = self
            .db
            .prepare(
                "SELECT body FROM messages WHERE kind = 'notice' AND sender = 'makibad'
                   AND recipient = 'secretary' AND body LIKE 'Triage %' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn beat(&self) -> String {
        self.db
            .query_row(
                "SELECT heartbeat_at FROM dispatcher WHERE id = 1",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// Until the loop has written a heartbeat after this call: it has made its passes.
    fn a_heartbeat(&self) {
        let was = self.beat();
        wait("a heartbeat", || self.beat() != was);
    }

    /// No scan is due, though the loop passes: after a heartbeat there is none, and the first one
    /// after a close was made due is the close's.
    fn no_scan_until_a_close(&self, what: &str) {
        self.a_heartbeat();
        assert_eq!(self.made(), Vec::<Value>::new(), "{what}: a scan ran");
        let close = self.close();
        self.scan(1000, "close", "no_candidates", None);
        let first = self.first_made();
        assert_eq!(first["trigger"], json!("close"), "{what}: {first}");
        assert_eq!(first["through_close_id"], json!(close), "{what}: {first}");
    }

    fn status(&self, args: &[&str]) -> String {
        status(&self.dir, args)
    }
}

/// What `makiba status` prints over the state folder `dir`.
fn status(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(MAKIBA)
        .arg("status")
        .args(args)
        .env("MAKIBA_STATE_DIR", dir)
        .env("MAKIBA_PERSON_KEY", dir.join("no-person.key"))
        .env("MAKIBA_GATE_KEY", dir.join("no-gate.key"))
        .env("MAKIBA_DOOR", "none")
        .env("MAKIBA_PORT", "0")
        .env("MAKIBA_BASE", "stub")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A scan older than the interval and no close: one scan, marked as the interval's in its event,
/// in the notice and on the read surface.
#[test]
fn a_scan_runs_at_its_interval_with_no_close() {
    let held = lock();
    settings(&held, Some(120 * MIN), 60 * MIN);
    let never = Org::new("never");
    never.scan(180, "close", "no_candidates", None);
    let covered = Org::new("covered");
    let close = covered.close();
    covered.scan(180, "close", "no_candidates", Some(close));
    {
        let _a = never.start();
        let _b = covered.start();
        let first = never.first_made();
        assert_eq!(first["trigger"], json!("interval"), "{first}");
        assert_eq!(first["status"], json!("candidates_found"), "{first}");
        assert!(first["through_close_id"].is_null(), "{first}");
        let first = covered.first_made();
        assert_eq!(first["trigger"], json!("interval"), "{first}");
        assert_eq!(first["through_close_id"], json!(close), "{first}");
        never.a_heartbeat();
        assert_eq!(never.made().len(), 1, "a second scan ran");
    }
    let notices = never.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].starts_with("Triage at its interval: 1 candidate (free workers: "),
        "{notices:?}"
    );
    let v: Value = serde_json::from_str(&never.status(&["--json"])).unwrap();
    assert_eq!(v["next_work"]["trigger"], json!("interval"), "{v}");
}

/// With both due, the scan is the close's, and its notice reads as it did.
#[test]
fn a_close_wins_when_both_are_due() {
    let held = lock();
    settings(&held, Some(120 * MIN), 60 * MIN);
    let org = Org::new("both");
    org.scan(180, "close", "no_candidates", None);
    let close = org.close();
    let _d = org.start();
    let first = org.first_made();
    assert_eq!(first["trigger"], json!("close"), "{first}");
    assert_eq!(first["through_close_id"], json!(close), "{first}");
    let notices = org.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].starts_with("Triage after a close: 1 candidate (free workers: "),
        "{notices:?}"
    );
}

/// An interval scan a moment ago does not make a close wait, with or without an older scan for a
/// close.
#[test]
fn an_interval_scan_does_not_delay_a_close() {
    let held = lock();
    settings(&held, Some(120 * MIN), 60 * MIN);
    for (name, older) in [("after", true), ("alone", false)] {
        let org = Org::new(name);
        if older {
            org.scan(180, "close", "no_candidates", None);
        }
        org.scan(5, "interval", "no_candidates", None);
        let close = org.close();
        let _d = org.start();
        let first = org.first_made();
        assert_eq!(first["trigger"], json!("close"), "{name}: {first}");
        assert_eq!(first["through_close_id"], json!(close), "{name}: {first}");
    }
}

/// No scan before the interval: after a good scan, after a failed one (any status counts), and
/// with `MAKIBA_TRIAGE_EVERY_MS` below `MAKIBA_TRIAGE_INTERVAL_MS` (the longer one counts).
#[test]
fn no_scan_runs_before_the_interval() {
    let held = lock();
    settings(&held, Some(120 * MIN), 60 * MIN);
    {
        let (good, failed) = (Org::new("good"), Org::new("failed"));
        good.scan(90, "close", "no_candidates", None);
        failed.scan(300, "close", "no_candidates", None);
        failed.scan(90, "interval", "error", None);
        let _a = good.start();
        let _b = failed.start();
        good.no_scan_until_a_close("90 of 120 minutes");
        failed.no_scan_until_a_close("90 of 120 minutes after a failed scan");
    }
    settings(&held, Some(60 * MIN), 120 * MIN);
    let longer = Org::new("longer");
    longer.scan(90, "close", "no_candidates", None);
    let _d = longer.start();
    longer.no_scan_until_a_close("every 60 minutes under an interval of 120");
}

/// Unset, the interval is 30 minutes: none at 20 minutes, one at 40.
#[test]
fn the_interval_is_30_minutes_unless_set() {
    let held = lock();
    settings(&held, None, MIN);
    let (early, late) = (Org::new("early"), Org::new("late"));
    early.scan(20, "close", "no_candidates", None);
    late.scan(40, "close", "no_candidates", None);
    let _a = early.start();
    let _b = late.start();
    let first = late.first_made();
    assert_eq!(first["trigger"], json!("interval"), "{first}");
    early.no_scan_until_a_close("20 minutes");
}

/// With no scan yet the time counts from the newest start of `makibad`, not from an older one.
#[test]
fn with_no_scan_yet_the_interval_counts_from_the_newest_start() {
    let held = lock();
    settings(&held, Some(120 * MIN), 60 * MIN);
    let (fresh, long) = (Org::new("fresh"), Org::new("long"));
    fresh.event("dispatcher_started", 180, None, json!({}));
    let _a = fresh.start();
    let _b = long.start();
    long.event("dispatcher_started", 180, None, json!({}));
    let first = long.first_made();
    assert_eq!(first["trigger"], json!("interval"), "{first}");
    fresh.no_scan_until_a_close("started now");
}

/// `makiba status` before the first scan names the interval too.
#[test]
fn status_before_the_first_scan_names_the_interval() {
    let held = lock();
    settings(&held, None, MIN);
    let org = Org::new("status");
    let text = org.status(&[]);
    assert!(
        text.contains(
            "next work: no scan yet (makibad scans after a run is closed, and at its interval)\n"
        ),
        "{text}"
    );
}
