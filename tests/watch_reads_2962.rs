//! Issue 2962: the pull request watch and parking read the history again only when the ledger
//! changed or a time ended. The work is counted, not timed: SQLite's progress handler, called at
//! every step of its virtual machine, counts the steps of one pass.
//!
//! Each pass has first run until it writes nothing more, its programs' threads started. Then it
//! runs on a handle that has read nothing yet (cold), and once more (warm).
//!
//! - Cold, twice the history costs it more: the pass reaches its reads of the history. Parking finds
//!   them by an index (Issue 2975): it costs the same, and that it reads them is asked of SQLite.
//! - Warm, twice the history costs it the same.
//! - What another connection or makibad itself commits is acted on by the very next pass.
//! - A wait that time alone ends is ended with nothing written meanwhile, and not before.
//!
//! The history has none of the records the passes search once for each open head
//! (`queue_readiness`, `merge_attempted`, `acceptance_gate`): those reads are not kept (Issue 2786).

mod common;

use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec, State};
use makiba::daemon::auto_merge::AutoMerge;
use makiba::daemon::crosscheck::Crosscheck;
use makiba::daemon::door::Door;
use makiba::daemon::park::Park;
use makiba::daemon::prepare::Places;
use makiba::daemon::prwatch::PrWatch;
use makiba::daemon::required_checks::RequiredChecks;
use makiba::db::writer::StateWriter;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

/// The finished runs of the short history, and the records of the open run's terminal.
const H: i64 = 60;
/// A hang watchdog, no part of what is held.
const WATCHDOG: Duration = Duration::from_secs(60);
/// The delay before a head whose watch ended without a result is watched again.
const RETRY: Duration = Duration::from_millis(1500);

/// The folder of the stand-in for `gh`, which logs its calls and fails. The environment names it
/// before any thread of a test reads it.
static PLACES: LazyLock<tempfile::TempDir> = LazyLock::new(|| {
    let dir = common::exe::private_folder("watch-reads-2962-");
    let log = dir.path().join("calls.log");
    let script = format!("#!/bin/sh\necho \"gh $*\" >> '{}'\nexit 1\n", log.display());
    common::exe::write(&dir.path().join("gh"), script);
    // SAFETY: every test of this file comes here first and waits until this is done.
    unsafe {
        std::env::set_var("MAKIBA_GH", dir.path().join("gh"));
        std::env::set_var("MAKIBA_REPOS_DIR", dir.path().join("repos"));
        std::env::set_var(
            "MAKIBA_PRWATCH_RETRY_DELAY_MS",
            RETRY.as_millis().to_string(),
        );
    }
    dir
});

/// Whether `gh pr view` was called for the pull request `pr`.
fn viewed(pr: i64) -> bool {
    let of = format!("gh pr view {pr} ");
    std::fs::read_to_string(PLACES.path().join("calls.log"))
        .unwrap_or_default()
        .lines()
        .any(|l| l.starts_with(&of))
}

fn until(what: &str, mut holds: impl FnMut() -> bool) {
    let from = Instant::now();
    while !holds() {
        assert!(from.elapsed() < WATCHDOG, "never: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn event(w: &StateWriter, n: i64, kind: &str, more: Value) -> i64 {
    let mut payload = json!({"repo": "o/p", "pr": n, "task_id": format!("t{n}")});
    for (k, v) in more.as_object().unwrap() {
        payload[k] = v.clone();
    }
    w.conn()
        .execute(
            "INSERT INTO events (kind, actor, run_id, payload_json) VALUES (?1, 'makibad', ?2, ?3)",
            params![kind, n, payload.to_string()],
        )
        .unwrap();
    w.conn().last_insert_rowid()
}

/// Run `n`, its launch verified; its terminal is `s<n>`.
fn run(w: &StateWriter, n: i64, status: &str) {
    w.conn()
        .execute(
            "INSERT INTO runs (id, task_id, project_id, pattern, title, status, completed_at)
             VALUES (?1, 't' || ?1, 1, 'B', 't', ?2,
                     CASE WHEN ?2 = 'completed' THEN '2026-01-05T00:00:00.000Z' END)",
            params![n, status],
        )
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, conversation_id)
             VALUES (?1, 's' || ?1, 'fake', 'b', '/nowhere', 'verified', 'c')",
            [n],
        )
        .unwrap();
}

/// A PR watch of run `n`'s pull request at head `h<n>`; one that ended did so long ago.
fn watch(w: &StateWriter, n: i64, status: &str, conclusion: Option<&str>) {
    w.conn()
        .execute(
            "INSERT INTO pr_watches (repo, pr, head_oid, run_id, status, conclusion, finished_at)
             VALUES ('o/p', ?1, 'h' || ?1, ?1, ?2, ?3,
                     CASE WHEN ?2 != 'watching' THEN '2026-01-05T00:00:00.000Z' END)",
            params![n, status, conclusion],
        )
        .unwrap();
}

/// Run `n`, finished long ago. The watch of its first head ended without a result, before a new
/// head replaced it. For the new one makibad asked for the merge and recorded it. An even one then
/// landed, which ended its watch; an odd one did not, and its CI passed.
fn finished(w: &StateWriter, n: i64) {
    run(w, n, "completed");
    event(w, n, "pr_opened", json!({"head_oid": "first"}));
    w.conn()
        .execute(
            "INSERT INTO pr_watches (repo, pr, head_oid, run_id, status, finished_at)
             VALUES ('o/p', ?1, 'first', ?1, 'failed', '2026-01-04T00:00:00.000Z')",
            [n],
        )
        .unwrap();
    event(
        w,
        n,
        "ci_watch_failed",
        json!({"head_oid": "first", "reason": "poller_crashed"}),
    );
    let head = json!({"head_oid": format!("h{n}")});
    event(w, n, "fix_pushed", head.clone());
    w.conn()
        .execute(
            "INSERT INTO commands (actor, verb, idem, status, args_json)
             VALUES ('makibad', 'merge', 'auto-merge:' || ?1, 'done', '{}')",
            [n],
        )
        .unwrap();
    let command = w.conn().last_insert_rowid();
    event(w, n, "merge_auto_requested", json!({"command": command}));
    if n % 2 == 1 {
        watch(w, n, "completed", Some("passed"));
        let mut done = head;
        done["status"] = json!("passed");
        event(w, n, "ci_completed", done);
        return;
    }
    watch(w, n, "failed", None);
    event(w, n, "pr_merged", json!({"merge_commit": "c"}));
    let mut ended = head;
    ended["reason"] = json!("merged");
    event(w, n, "ci_watch_failed", ended);
}

fn terminal(w: &StateWriter, n: i64, state: &str) -> i64 {
    event(
        w,
        n,
        "terminal_status",
        json!({"role": "worker", "spawn_id": format!("s{n}"), "state": state}),
    )
}

/// The open runs of every ledger, after `runs` finished ones, each with a pull request: one whose
/// CI is watched, and one whose CI failed, which a scout reads again; the second waits for the
/// person at a terminal at work, with `statuses` records of it.
struct Ledger {
    w: StateWriter,
    dir: tempfile::TempDir,
}

impl Ledger {
    fn new(runs: i64, statuses: i64) -> Ledger {
        LazyLock::force(&PLACES);
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.begin().unwrap();
        w.conn()
            .execute(
                "INSERT INTO projects (id, slug, display_name, origin_url)
                 VALUES (1, 'p', 'p', 'https://github.com/o/p.git')",
                [],
            )
            .unwrap();
        for n in 1..=runs {
            finished(&w, n);
        }
        let (watched, failed) = (runs + 1, runs + 2);
        for n in [watched, failed] {
            run(&w, n, if n == watched { "review" } else { "in_use" });
            let head = json!({"head_oid": format!("h{n}")});
            event(&w, n, "pr_opened", head.clone());
            if n == watched {
                watch(&w, n, "watching", None);
            } else {
                watch(&w, n, "completed", Some("failed"));
                let mut done = head;
                done["status"] = json!("failed");
                event(&w, n, "ci_completed", done);
            }
        }
        for _ in 0..statuses {
            terminal(&w, failed, "working");
        }
        question(&w, failed);
        w.commit().unwrap();
        Ledger { w, dir }
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("state.db")
    }

    fn other(&self) -> StateWriter {
        StateWriter::open(&self.path()).unwrap()
    }

    /// The pass `name` of a makibad just started.
    fn pass(&self, name: &str) -> Box<dyn FnMut(&StateWriter)> {
        let state: &Path = self.dir.path();
        match name {
            "prwatch" => {
                let mut p = PrWatch::from_env();
                Box::new(move |w| p.pass(w).unwrap())
            }
            "auto_merge" => {
                let door = Door::new(self.other(), Arc::new(Stub::new()), "claude_code".into());
                // A wait that does not end: no request starts.
                let mut p = AutoMerge::new(Arc::new(door), Duration::from_secs(1 << 40));
                Box::new(move |w| p.pass(w).unwrap())
            }
            "required_checks" => {
                let mut p = RequiredChecks::from_env();
                Box::new(move |w| p.pass(w).unwrap())
            }
            "crosscheck" => {
                let mut p = Crosscheck::new(Places {
                    workers: state.join("workers"),
                    docs: state.join("docs"),
                    repos: state.join("repos"),
                    settings: state.join("settings"),
                    state_db: self.path(),
                })
                .every(Duration::ZERO);
                Box::new(move |w| p.pass(w).unwrap())
            }
            "park" => {
                let base = Stub::new();
                // A new one each time: one looks at most each half second.
                Box::new(move |w| {
                    let mut p = Park::new("/org", Duration::ZERO);
                    assert!(p.pass(w, &base).unwrap().is_empty());
                })
            }
            _ => unreachable!("{name}"),
        }
    }

    /// The steps of the pass `name`, come to rest: cold, then warm. It writes nothing.
    fn steps(&self, name: &str) -> (u64, u64) {
        let mut pass = self.pass(name);
        let count = Arc::new(AtomicU64::new(0));
        let counted = || {
            let (mut w, of) = (self.other(), count.clone());
            w.conn_mut()
                .progress_handler(
                    1,
                    Some(move || {
                        of.fetch_add(1, Ordering::Relaxed);
                        false
                    }),
                )
                .unwrap();
            w
        };
        let mut one = |w: &StateWriter| {
            count.store(0, Ordering::Relaxed);
            pass(w);
            count.load(Ordering::Relaxed)
        };
        // At rest once ten passes in a row did the same work and wrote nothing. A pass that waits
        // for its program's answer does none.
        let w = counted();
        let (mut quiet, mut before) = (0, (0, 0));
        until("the pass comes to rest", || {
            let now = (one(&w), events(&self.w));
            quiet = if now == before && now.0 > 0 {
                quiet + 1
            } else {
                0
            };
            before = now;
            quiet == 10
        });
        let w = counted();
        let steps = (one(&w), one(&w));
        assert_eq!(events(&self.w), before.1, "{name} wrote an event");
        assert!(steps.1 > 0, "the second pass of {name} did not run");
        steps
    }
}

/// An escalated question of run `n`.
fn question(w: &StateWriter, n: i64) {
    w.conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, status) VALUES (?1, 'question', 'q', 'escalated')",
            [n],
        )
        .unwrap();
}

fn events(w: &StateWriter) -> i64 {
    w.conn()
        .query_row("SELECT count(*) FROM events", [], |r| r.get(0))
        .unwrap()
}

/// The pass `name` on the short history and on `long`: cold it costs more there, warm the same.
fn holds(name: &str, long: Ledger) {
    let (cold, warm) = Ledger::new(H, H).steps(name);
    let (cold_long, warm_long) = long.steps(name);
    println!("{name}: cold {cold} and {cold_long} steps, warm {warm} and {warm_long}");
    assert!(
        cold_long > cold,
        "{name} did not read what is twice as long: {cold} and {cold_long} steps"
    );
    assert_eq!(
        warm, warm_long,
        "{name} reads the history again although nothing changed"
    );
}

#[test]
fn the_pr_watch_does_not_read_an_unchanged_history_again() {
    holds("prwatch", Ledger::new(2 * H, H));
}

#[test]
fn auto_merge_does_not_read_an_unchanged_history_again() {
    holds("auto_merge", Ledger::new(2 * H, H));
}

#[test]
fn required_checks_does_not_read_an_unchanged_history_again() {
    holds("required_checks", Ledger::new(2 * H, H));
}

#[test]
fn crosscheck_does_not_read_an_unchanged_history_again() {
    holds("crosscheck", Ledger::new(2 * H, H));
}

#[test]
fn parking_does_not_read_an_unchanged_terminal_again() {
    // Cold, it finds the terminal's records by an index (Issue 2975), so twice as many cost it the
    // same: that it reads `events` then, and not when warm, is asked of SQLite. A new authorizer
    // makes SQLite compile every statement again before it first runs, so each read is seen.
    let long = Ledger::new(H, 2 * H);
    let (cold, warm) = Ledger::new(H, H).steps("park");
    let (cold_long, warm_long) = long.steps("park");
    println!("park: cold {cold} and {cold_long} steps, warm {warm} and {warm_long}");
    assert_eq!(cold, cold_long, "park reads all of the terminal's records");
    assert_eq!(
        warm, warm_long,
        "park reads the history again although nothing changed"
    );
    let mut w = long.other();
    let mut pass = long.pass("park");
    let mut reads = || {
        let count = Arc::new(AtomicU64::new(0));
        let of = count.clone();
        w.conn_mut()
            .authorizer(Some(move |c: AuthContext<'_>| {
                if let AuthAction::Read { table_name, .. } = c.action
                    && table_name == "events"
                {
                    of.fetch_add(1, Ordering::Relaxed);
                }
                Authorization::Allow
            }))
            .unwrap();
        pass(&w);
        count.load(Ordering::Relaxed)
    };
    let (first, second) = (reads(), reads());
    assert!(first > 0, "park does not read events");
    assert_eq!(second, 0, "park reads events again");
}

/// The state read of a pull request starts on the pass after its registration.
#[test]
fn a_registered_pull_request_is_read_from_the_next_pass_whoever_wrote_it() {
    let l = Ledger::new(H, H);
    let (w, other) = (l.other(), l.other());
    let mut pass = l.pass("prwatch");
    pass(&w);
    pass(&w);
    for (n, by) in [(9001, &other), (9002, &w)] {
        run(by, n, "in_use");
        event(by, n, "pr_opened", json!({"head_oid": format!("h{n}")}));
        assert!(!viewed(n));
        pass(&w);
        until("its state is read", || viewed(n));
    }
}

/// An idle terminal's wait ends on the clock: the ledger says nothing between the passes.
#[test]
fn a_run_is_parked_once_its_wait_is_over_with_nothing_written_meanwhile() {
    let l = Ledger::new(1, 1);
    let n = 9003;
    run(&l.w, n, "in_use");
    question(&l.w, n);
    let idle = terminal(&l.w, n, "idle");
    let base = Stub::new();
    let t = base
        .launch(&LaunchSpec {
            argv: vec![],
            cwd: "/".into(),
            name: format!("w-t{n}"),
            tags: BTreeMap::from([
                (makiba::spec::TAG_SPAWN.to_string(), format!("s{n}")),
                (makiba::spec::TAG_ORG.to_string(), "/org".to_string()),
                (makiba::spec::TAG_TASK_ID.to_string(), format!("t{n}")),
            ]),
            env: BTreeMap::new(),
            unset: vec![],
        })
        .unwrap();
    base.set_state(&t, State::Idle);
    let after = Duration::from_millis(1500);
    let before = events(&l.w);
    let w = l.other();
    until("the run is parked", || {
        assert_eq!(events(&l.w), before);
        let parked = Park::new("/org", after).pass(&w, &base).unwrap();
        parked == [format!("t{n}")]
    });
    let waited: f64 =
        l.w.conn()
            .query_row(
                "SELECT (julianday(p.occurred_at) - julianday(i.occurred_at)) * 86400000.0
                 FROM events p, events i WHERE p.kind = 'run_parked' AND i.id = ?1",
                [idle],
                |r| r.get(0),
            )
            .unwrap();
    let least = after.as_millis() as f64 - 1.0;
    assert!(waited >= least, "after {waited} ms");
}

/// So does the delay before a head whose watch ended without a result is watched again.
#[test]
fn a_head_is_watched_again_once_its_delay_is_over_with_nothing_written_meanwhile() {
    let l = Ledger::new(1, 1);
    let n = 9004;
    run(&l.w, n, "review");
    let head = json!({"head_oid": format!("h{n}")});
    event(&l.w, n, "pr_opened", head.clone());
    let mut ended = head;
    ended["reason"] = json!("poller_crashed");
    event(&l.w, n, "ci_watch_failed", ended);
    let w = l.other();
    let mut pass = l.pass("prwatch");
    pass(&w);
    watch(&l.w, n, "failed", None);
    l.w.conn()
        .execute(
            "UPDATE pr_watches SET finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE pr = ?1",
            [n],
        )
        .unwrap();
    let finished: String =
        l.w.conn()
            .query_row(
                "SELECT finished_at FROM pr_watches WHERE pr = ?1",
                [n],
                |r| r.get(0),
            )
            .unwrap();
    let retried = || -> Option<f64> {
        l.w.conn()
            .query_row(
                "SELECT (julianday(max(occurred_at)) - julianday(?1)) * 86400000.0 FROM events
                 WHERE kind = 'ci_watch_retried'",
                [&finished],
                |r| r.get(0),
            )
            .unwrap()
    };
    until("the head is watched again", || {
        pass(&w);
        retried().is_some()
    });
    let waited = retried().unwrap();
    let least = RETRY.as_millis() as f64 - 1.0;
    assert!(waited >= least, "after {waited} ms");
}
