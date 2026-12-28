//! Issue 2562: what makibad does again on every tick while nothing changes does not grow with the
//! ledger's history. The work is counted, not timed: SQLite's progress handler, called at every
//! step of its virtual machine, counts the steps of one pass.
//!
//! Each pass runs alone, twice, on a settled ledger where it has nothing to do: first cold, on a
//! handle that has read nothing yet, then warm, with nothing written in between.
//!
//! - Cold, twice the history costs it more: the pass reaches its reads of the history. Where those
//!   reads use an index (Issue 2963) it costs the same, and that they are made is asked directly.
//! - Warm, twice the history costs it the same.
//! - What another connection or makibad itself commits is acted on by the very next pass.
//! - It reads no row of `dispatcher`, the one table whose write (the heartbeat's) is no change.
//!
//! `dialogs` and `verify` are private to the crate: their module tests hold the same.

mod common;

use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::daemon::anomalies::Anomalies;
use makiba::daemon::deps_fetch::DepsFetch;
use makiba::daemon::form_landed;
use makiba::daemon::landing::Landing;
use makiba::daemon::launch::Launch;
use makiba::daemon::merge::Merge;
use makiba::daemon::prepare::{Places, Prepare};
use makiba::daemon::tracked_files::TrackedFiles;
use makiba::db::writer::StateWriter;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};

/// The size of the short history.
const H: i64 = 60;

/// The folder of this process's stand-in programs, with the log of their calls, and the knowledge
/// folder. The environment names them before any thread of a test reads it.
static PLACES: LazyLock<tempfile::TempDir> = LazyLock::new(|| {
    let dir = common::exe::private_folder("idle-cost-2562-");
    std::fs::create_dir(dir.path().join("knowledge")).unwrap();
    let log = dir.path().join("calls.log");
    for name in ["gh", "git"] {
        let log = log.display();
        let script = format!("#!/bin/sh\necho \"{name} $*\" >> '{log}'\nexit 1\n");
        common::exe::write(&dir.path().join(name), script);
    }
    let mut path = dir.path().as_os_str().to_owned();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    // SAFETY: every test of this file comes here first and waits until this is done.
    unsafe {
        std::env::set_var("PATH", path);
        std::env::set_var("MAKIBA_GH", dir.path().join("gh"));
        std::env::set_var("MAKIBA_KNOWLEDGE_DIR", dir.path().join("knowledge"));
        std::env::set_var("MAKIBA_REPOS_DIR", dir.path().join("repos"));
    }
    dir
});

/// The programs started so far, one line each.
fn started() -> String {
    std::fs::read_to_string(PLACES.path().join("calls.log")).unwrap_or_default()
}

/// How long the parts of a history are.
#[derive(Clone, Copy)]
struct Size {
    /// The finished runs, each with one of every record the passes read.
    runs: i64,
    /// More messages of the finished runs.
    messages: i64,
    /// The statuses of the secretary's present terminal.
    statuses: i64,
}

const SHORT: Size = Size {
    runs: H,
    messages: H,
    statuses: H,
};

struct Ledger {
    w: StateWriter,
    dir: tempfile::TempDir,
}

fn event(w: &StateWriter, run: Option<i64>, kind: &str, payload: Value) -> i64 {
    w.conn()
        .execute(
            "INSERT INTO events (kind, actor, run_id, payload_json) VALUES (?1, 'makibad', ?2, ?3)",
            params![kind, run, payload.to_string()],
        )
        .unwrap();
    w.conn().last_insert_rowid()
}

fn message(w: &StateWriter, run: i64, kind: &str) {
    let e = event(w, Some(run), "message_sent", json!({}));
    w.conn()
        .execute(
            "INSERT INTO messages (event_id, sender, recipient, kind, run_id, body)
             VALUES (?1, 'w', 'secretary', ?2, ?3, 'b')",
            params![e, kind, run],
        )
        .unwrap();
}

/// Run `n`, its launch verified; its terminal is `s<n>`.
fn run(w: &StateWriter, n: i64, status: &str) {
    w.conn()
        .execute(
            "INSERT INTO runs (id, task_id, project_id, pattern, title, status)
             VALUES (?1, 't' || ?1, 1, 'B', 't', ?2)",
            params![n, status],
        )
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage)
             VALUES (?1, 's' || ?1, 'fake', 'b', '/nowhere', 'verified')",
            [n],
        )
        .unwrap();
}

/// A run approved as a skill candidate, whose landing record is due once its pull request merges.
/// Only a finished one was dispatched design-first: `design_markers` keeps the list of such tasks,
/// but reads the approval of each open one on every tick, with the project's hold list on disk.
fn candidate(w: &StateWriter, n: i64, design_first: bool) {
    event(
        w,
        Some(n),
        "delegate_sent",
        json!({"pattern": "a-b", "form": "rule", "design_first": design_first}),
    );
}

fn merged(w: &StateWriter, n: i64) -> i64 {
    event(
        w,
        Some(n),
        "pr_merged",
        json!({"repo": "o/p", "pr": n, "merge_commit": format!("c{n}")}),
    )
}

/// Run `n`, finished: landed, its landing scanned and recorded, every request about it ended.
fn finished(w: &StateWriter, n: i64) {
    run(w, n, "completed");
    let of = |more: Value| {
        let mut p = json!({"repo": "o/p", "pr": n, "task_id": format!("t{n}"), "head": "h"});
        p.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        p
    };
    candidate(w, n, true);
    event(w, Some(n), "change_kept", json!({"held": ["a"]}));
    message(w, n, "report_done");
    let attempt = event(w, Some(n), "merge_attempted", of(json!({})));
    event(
        w,
        Some(n),
        "merge_enqueued",
        of(json!({"attempt": attempt})),
    );
    let request = event(
        w,
        Some(n),
        "queue_dequeue_requested",
        of(json!({"attempt": attempt})),
    );
    event(
        w,
        Some(n),
        "queue_dequeue_ended",
        of(json!({"request": request})),
    );
    let landed = merged(w, n);
    let tip = format!("c{n}");
    event(
        w,
        Some(n),
        "landing_scanned",
        json!({"landed_event": landed, "base_head": tip, "from": tip}),
    );
    event(
        w,
        Some(n),
        "raw_note_saved",
        json!({"file": "raw/2026-01-05-form-landed.md"}),
    );
    w.conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, context_json, status, answer, answered_by)
             VALUES (?1, 'question', 'q', '{\"background\": \"b\"}', 'answered', 'yes', 'person')",
            [n],
        )
        .unwrap();
}

/// The two open runs of every ledger, before the finished ones: in use, and in review.
const OPEN: [i64; 2] = [1, 2];

impl Ledger {
    fn new(size: Size) -> Ledger {
        LazyLock::force(&PLACES);
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.begin().unwrap();
        w.conn()
            .execute(
                "INSERT INTO projects (id, slug, display_name) VALUES (1, 'p', 'p')",
                [],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO agents (agent_id, role, key_sha256, spawn_id)
                 VALUES ('secretary', 'secretary', 'k', 'sec')",
                [],
            )
            .unwrap();
        for (n, status) in OPEN.into_iter().zip(["in_use", "review"]) {
            run(&w, n, status);
            candidate(&w, n, false);
            let spawn = format!("s{n}");
            event(
                &w,
                Some(n),
                "terminal_status",
                json!({"role": "worker", "spawn_id": spawn, "state": "working"}),
            );
        }
        for n in 1..=size.runs {
            finished(&w, OPEN.len() as i64 + n);
        }
        for i in 0..size.messages {
            message(&w, OPEN.len() as i64 + 1 + i % size.runs, "message");
        }
        for _ in 0..size.statuses {
            event(
                &w,
                None,
                "terminal_status",
                json!({"role": "secretary", "spawn_id": "sec", "state": "working"}),
            );
        }
        w.commit().unwrap();
        let l = Ledger { w, dir };
        // Each pass until it writes nothing more: the first writes what a long-used ledger has.
        for name in PASSES {
            let mut pass = l.pass(name);
            let settled = (0..5).any(|_| {
                let before = events(&l.w);
                pass(&l.w);
                events(&l.w) == before
            });
            assert!(settled, "{name} never comes to rest");
        }
        l
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("state.db")
    }

    /// The pass `name` of a makibad just started.
    fn pass(&self, name: &str) -> Box<dyn FnMut(&StateWriter)> {
        let state: &Path = self.dir.path();
        let prepare = || {
            let places = Places {
                workers: state.join("workers"),
                docs: state.join("docs"),
                repos: state.join("repos"),
                settings: state.join("settings"),
                state_db: state.join("state.db"),
            };
            Prepare::new(places, Stub::new().worker_denies())
        };
        match name {
            "form_landed" => Box::new(|w| form_landed::pass(w).unwrap()),
            "landing" => {
                let mut p = Landing::from_env(state.join("repos"));
                Box::new(move |w| p.pass(w).unwrap())
            }
            "deps_fetch" => {
                let mut p = DepsFetch::new(state.join("repos"), state.join("deps"));
                Box::new(move |w| p.pass(w).unwrap())
            }
            "merge" => {
                let mut p = Merge::new();
                Box::new(move |w| p.pass(w).unwrap())
            }
            "tracked_files" => {
                let p = TrackedFiles::new(state);
                Box::new(move |w| p.pass(w).unwrap())
            }
            "prepare" => {
                let p = prepare();
                Box::new(move |w| assert!(p.pass(w).unwrap().is_empty()))
            }
            "design_markers" => {
                let p = prepare();
                Box::new(move |w| p.design_markers(w).unwrap())
            }
            "launch" => {
                let (p, base) = (Launch::new(state, "none".into()), Stub::new());
                Box::new(move |w| assert!(p.pass(w, &base).unwrap().is_empty()))
            }
            "anomalies" => {
                let mut p = Anomalies::new();
                let now: String = self
                    .w
                    .conn()
                    .query_row("SELECT max(occurred_at) FROM events", [], |r| r.get(0))
                    .unwrap();
                // Not `pass`, which looks at most once a second.
                Box::new(move |w| p.pass_at(w, &now).unwrap())
            }
            _ => unreachable!("{name}"),
        }
    }

    /// The steps of the pass `name`: cold, then warm. It writes nothing and starts no program.
    fn steps(&self, name: &str) -> (u64, u64) {
        let count = Arc::new(AtomicU64::new(0));
        let of = count.clone();
        let mut w = StateWriter::open(&self.path()).unwrap();
        w.conn_mut()
            .progress_handler(
                1,
                Some(move || {
                    of.fetch_add(1, Ordering::Relaxed);
                    false
                }),
            )
            .unwrap();
        let mut pass = self.pass(name);
        let (wrote, called) = (events(&self.w), started());
        let mut one = || {
            count.store(0, Ordering::Relaxed);
            pass(&w);
            count.load(Ordering::Relaxed)
        };
        let steps = (one(), one());
        assert_eq!(events(&self.w), wrote, "{name} wrote an event");
        assert_eq!(started(), called, "{name} started a program");
        steps
    }
}

fn events(w: &StateWriter) -> i64 {
    w.conn()
        .query_row("SELECT count(*) FROM events", [], |r| r.get(0))
        .unwrap()
}

const PASSES: [&str; 9] = [
    "form_landed",
    "landing",
    "deps_fetch",
    "merge",
    "tracked_files",
    "prepare",
    "design_markers",
    "launch",
    "anomalies",
];

/// The pass `name` on the short history and on `long`: cold it costs more there, warm the same.
fn holds(name: &str, long: Size) {
    let (cold, warm) = Ledger::new(SHORT).steps(name);
    let (cold_long, warm_long) = Ledger::new(long).steps(name);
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

/// As `holds`, for a pass whose read of `table` uses an index (Issue 2963): cold it costs the same
/// on both lengths, and it reads `table` in its cold call and not in the warm one. A new authorizer
/// makes SQLite compile every statement again before it first runs, a cached one too, so a call that
/// reads `table` is seen.
fn holds_by_index(name: &str, long: Size, table: &'static str) {
    let l = Ledger::new(long);
    let (cold, warm) = Ledger::new(SHORT).steps(name);
    let (cold_long, warm_long) = l.steps(name);
    println!("{name}: cold {cold} and {cold_long} steps, warm {warm} and {warm_long}");
    assert_eq!(cold, cold_long, "{name} reads all of what is twice as long");
    assert_eq!(
        warm, warm_long,
        "{name} reads the history again although nothing changed"
    );
    let mut w = StateWriter::open(&l.path()).unwrap();
    let mut pass = l.pass(name);
    let mut reads = || {
        let count = Arc::new(AtomicU64::new(0));
        let of = count.clone();
        w.conn_mut()
            .authorizer(Some(move |c: AuthContext<'_>| {
                if let AuthAction::Read { table_name, .. } = c.action
                    && table_name == table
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
    assert!(first > 0, "{name} does not read {table}");
    assert_eq!(second, 0, "{name} reads {table} again");
}

const TWICE_THE_RUNS: Size = Size {
    runs: 2 * H,
    ..SHORT
};

#[test]
fn form_landed_does_not_read_an_unchanged_history_again() {
    holds("form_landed", TWICE_THE_RUNS);
}

#[test]
fn landing_does_not_read_an_unchanged_history_again() {
    holds("landing", TWICE_THE_RUNS);
}

#[test]
fn deps_fetch_does_not_read_an_unchanged_history_again() {
    holds("deps_fetch", TWICE_THE_RUNS);
}

#[test]
fn merge_does_not_read_an_unchanged_history_again() {
    holds("merge", TWICE_THE_RUNS);
}

#[test]
fn tracked_files_does_not_read_an_unchanged_history_again() {
    holds("tracked_files", TWICE_THE_RUNS);
}

#[test]
fn prepare_does_not_read_an_unchanged_history_again() {
    holds_by_index("prepare", TWICE_THE_RUNS, "run_launch");
}

#[test]
fn design_markers_does_not_read_an_unchanged_history_again() {
    holds("design_markers", TWICE_THE_RUNS);
}

#[test]
fn launch_does_not_read_an_unchanged_history_again() {
    holds_by_index("launch", TWICE_THE_RUNS, "run_launch");
}

/// The pass lists every run, so the runs stay as they are and one kind of record grows at a time.
#[test]
fn anomalies_does_not_read_unchanged_messages_again() {
    holds_by_index(
        "anomalies",
        Size {
            messages: 2 * H,
            ..SHORT
        },
        "messages",
    );
}

#[test]
fn anomalies_does_not_read_unchanged_statuses_of_the_secretary_again() {
    holds(
        "anomalies",
        Size {
            statuses: 2 * H,
            ..SHORT
        },
    );
}

/// The landing records in the knowledge folder that name the task `t<n>`.
fn records(n: i64) -> usize {
    let task = format!("Task: t{n}\n");
    std::fs::read_dir(PLACES.path().join("knowledge/raw"))
        .into_iter()
        .flatten()
        .filter(|f| {
            std::fs::read_to_string(f.as_ref().unwrap().path())
                .unwrap()
                .contains(&task)
        })
        .count()
}

#[test]
fn a_landing_is_recorded_by_the_next_pass_whoever_wrote_it() {
    let l = Ledger::new(SHORT);
    let (w, other) = (
        StateWriter::open(&l.path()).unwrap(),
        StateWriter::open(&l.path()).unwrap(),
    );
    let mut pass = l.pass("form_landed");
    let saved = |n: i64| -> i64 {
        l.w.conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'raw_note_saved' AND run_id = ?1",
                [n],
                |r| r.get(0),
            )
            .unwrap()
    };
    pass(&w);
    pass(&w);
    for (n, by) in OPEN.into_iter().zip([&other, &w]) {
        assert_eq!((saved(n), records(n)), (0, 0));
        merged(by, n);
        pass(&w);
        assert_eq!((saved(n), records(n)), (1, 1), "t{n}");
    }
}

#[test]
fn a_gone_terminal_is_raised_by_the_next_pass_whoever_wrote_it() {
    let l = Ledger::new(SHORT);
    let (w, other) = (
        StateWriter::open(&l.path()).unwrap(),
        StateWriter::open(&l.path()).unwrap(),
    );
    let mut pass = l.pass("anomalies");
    let raised = |n: i64| -> i64 {
        l.w.conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'anomaly_raised'
                   AND json_extract(payload_json, '$.task_id') = 't' || ?1
                   AND json_extract(payload_json, '$.rule') = 'gone'",
                [n],
                |r| r.get(0),
            )
            .unwrap()
    };
    pass(&w);
    pass(&w);
    for (n, by) in OPEN.into_iter().zip([&other, &w]) {
        assert_eq!(raised(n), 0);
        event(
            by,
            Some(n),
            "terminal_gone",
            json!({"role": "worker", "spawn_id": format!("s{n}")}),
        );
        pass(&w);
        assert_eq!(raised(n), 1, "t{n}");
    }
}

/// The heartbeat is no change to what these passes read, so none may read what it writes.
#[test]
fn no_pass_reads_the_table_of_the_heartbeat() {
    let l = Ledger::new(SHORT);
    for name in PASSES {
        let (reads, beats) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let (all, of) = (reads.clone(), beats.clone());
        let mut w = StateWriter::open(&l.path()).unwrap();
        w.conn_mut()
            .authorizer(Some(move |c: AuthContext<'_>| {
                if let AuthAction::Read { table_name, .. } = c.action {
                    all.fetch_add(1, Ordering::Relaxed);
                    if table_name == "dispatcher" {
                        of.fetch_add(1, Ordering::Relaxed);
                    }
                }
                Authorization::Allow
            }))
            .unwrap();
        let mut pass = l.pass(name);
        pass(&w);
        pass(&w);
        assert!(reads.load(Ordering::Relaxed) > 0, "{name} read nothing");
        assert_eq!(beats.load(Ordering::Relaxed), 0, "{name} reads dispatcher");
    }
}
