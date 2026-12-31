//! Issue 2963: the reads of a run's messages, of the launches under way and of a run's entries use
//! an index. The work is counted, not timed: SQLite's progress handler counts the steps of its
//! virtual machine.
//!
//! - After a change to the ledger (here: on a handle that has read nothing yet) each pass takes the
//!   same steps on twice the messages, launches or entries of other runs. `dialogs` and `verify`
//!   are private to the crate: their module tests hold the same.
//! - An empty ledger, one at v17 and a half-migrated one come to v18 with every row kept.

use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::daemon::anomalies::Anomalies;
use makiba::daemon::belt::FIX_DUE;
use makiba::daemon::launch::Launch;
use makiba::daemon::prepare::{Places, Prepare};
use makiba::daemon::secretary::Secretary;
use makiba::db::writer::StateWriter;
use rusqlite::{Connection, params};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const INDEXES: [&str; 3] = [
    "idx_messages_run",
    "idx_run_launch_stage",
    "idx_pending_run",
];

/// The open runs: in use; in review with no done report; in use, dispatched design-first, its
/// design not answered.
const OPEN: [(i64, &str); 3] = [(1, "in_use"), (2, "review"), (3, "in_use")];

fn event(c: &Connection, run: Option<i64>, kind: &str, payload: &str) -> i64 {
    c.execute(
        "INSERT INTO events (kind, actor, run_id, payload_json) VALUES (?1, 'x', ?2, ?3)",
        params![kind, run, payload],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn message(c: &Connection, run: i64, kind: &str) {
    let e = event(c, None, "x_message", "{}");
    c.execute(
        "INSERT INTO messages (event_id, sender, recipient, kind, run_id, body)
         VALUES (?1, 'w-t' || ?2, 'secretary', ?3, ?2, 'b')",
        params![e, run, kind],
    )
    .unwrap();
}

fn launch(c: &Connection, run: Option<i64>, role: &str) {
    c.execute(
        "INSERT INTO run_launch (run_id, role, spawn_id, agent, brief, worktree, stage)
         VALUES (?1, ?2, 's' || (SELECT count(*) FROM run_launch), 'fake', 'b', '/nowhere',
                 'verified')",
        params![run, role],
    )
    .unwrap();
}

fn entry(c: &Connection, run: i64, status: &str) {
    let answered = status == "answered";
    c.execute(
        "INSERT INTO pending (run_id, kind, question, context_json, status, answer, answered_by)
         VALUES (?1, 'question', 'q', '{\"kind\": \"design\"}', ?2, ?3, ?4)",
        params![
            run,
            status,
            answered.then_some("yes"),
            answered.then_some("person")
        ],
    )
    .unwrap();
}

fn run(c: &Connection, n: i64, status: &str) {
    c.execute(
        "INSERT INTO runs (id, task_id, project_id, pattern, title, status)
         VALUES (?1, 't' || ?1, 1, 'B', 't', ?2)",
        params![n, status],
    )
    .unwrap();
}

/// A ledger with the open runs and one finished run that holds `n` messages, launches (its own and
/// the secretary's) and entries. What the passes read of the open runs is the newest of its table.
fn ledger(path: &Path, n: i64) {
    let w = StateWriter::open(path).unwrap();
    let c = w.conn();
    w.begin().unwrap();
    c.execute_batch(
        "INSERT INTO projects (id, slug, display_name) VALUES (1, 'p', 'p');
         INSERT INTO agents (agent_id, role, key_sha256, spawn_id)
         VALUES ('secretary', 'secretary', 'k', 'sec');",
    )
    .unwrap();
    run(c, 9, "completed");
    for _ in 0..n {
        for kind in ["report_start", "message", "report_done"] {
            message(c, 9, kind);
        }
        launch(c, Some(9), "worker");
        launch(c, None, "secretary");
        entry(c, 9, "answered");
    }
    for (id, status) in OPEN {
        run(c, id, status);
        launch(c, Some(id), "worker");
        message(c, id, "report_start");
        let first = format!("{{\"design_first\": {}}}", id == 3);
        event(c, Some(id), "delegate_sent", &first);
    }
    entry(c, 3, "escalated");
    launch(c, None, "secretary");
    w.commit().unwrap();
}

/// The steps of `pass` on a new handle: its first call, then a second with nothing written.
fn steps(path: &Path, mut pass: impl FnMut(&StateWriter)) -> (u64, u64) {
    let count = Arc::new(AtomicU64::new(0));
    let of = count.clone();
    let mut w = StateWriter::open(path).unwrap();
    w.conn_mut()
        .progress_handler(
            1,
            Some(move || {
                of.fetch_add(1, Ordering::Relaxed);
                false
            }),
        )
        .unwrap();
    let mut one = || {
        count.store(0, Ordering::Relaxed);
        pass(&w);
        count.load(Ordering::Relaxed)
    };
    (one(), one())
}

/// `pass` takes the same steps on a ledger and on one with twice the history, after a change and
/// with none.
fn holds(name: &str, pass: impl Fn(&Path) -> Box<dyn FnMut(&StateWriter)>) {
    let of = |n: i64| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        ledger(&path, n);
        // Once before it is counted: what it writes at its first call is written.
        pass(&path)(&StateWriter::open(&path).unwrap());
        steps(&path, pass(&path))
    };
    let (short, long) = (of(40), of(80));
    println!("{name}: {short:?} and {long:?} steps");
    assert!(short.0 > 0, "{name} read nothing");
    assert_eq!(short, long, "{name}: its steps grow with the history");
}

fn prepare(path: &Path) -> Prepare {
    let state = path.parent().unwrap();
    let places = Places {
        workers: state.join("workers"),
        docs: state.join("docs"),
        repos: state.join("repos"),
        settings: state.join("settings"),
        state_db: path.to_path_buf(),
    };
    Prepare::new(places, Stub::new().worker_denies())
}

#[test]
fn the_anomalies_of_the_open_runs_do_not_read_other_runs_messages() {
    holds("anomalies", |path| {
        let mut p = Anomalies::new();
        let now: String = Connection::open(path)
            .unwrap()
            .query_row("SELECT max(occurred_at) FROM events", [], |r| r.get(0))
            .unwrap();
        Box::new(move |w| p.pass_at(w, &now).unwrap())
    });
}

#[test]
fn the_fix_due_of_a_run_in_review_does_not_read_other_runs_messages() {
    holds("fix due", |_| {
        Box::new(|w| {
            let due = format!("SELECT count(*) FROM runs r WHERE {FIX_DUE}");
            let n: i64 = w.conn().query_row(&due, [], |r| r.get(0)).unwrap();
            assert_eq!(n, 0);
        })
    });
}

#[test]
fn launch_does_not_read_the_launches_that_are_over() {
    holds("launch", |path| {
        let (p, base) = (
            Launch::new(path.parent().unwrap(), "none".into()),
            Stub::new(),
        );
        Box::new(move |w| assert!(p.pass(w, &base).unwrap().is_empty()))
    });
}

#[test]
fn prepare_does_not_read_the_launches_that_are_over() {
    holds("prepare", |path| {
        let p = prepare(path);
        Box::new(move |w| assert!(p.pass(w).unwrap().is_empty()))
    });
}

/// This holds the read of the launches under way (`in_flight`). The secretary's launch is the newest
/// in both ledgers: the walk back to it over later launches is not covered.
#[test]
fn the_secretarys_launches_under_way_are_found_without_those_that_are_over() {
    holds("secretary", |path| {
        let (mut p, base) = (Secretary::from_env(path.parent().unwrap()), Stub::new());
        Box::new(move |w| p.pass(w, &base).unwrap())
    });
}

/// An open design-first run whose design waits for its yes is looked at on every tick.
#[test]
fn the_marker_of_an_open_design_does_not_read_other_runs_entries() {
    holds("design markers", |path| {
        let p = prepare(path);
        Box::new(move |w| p.design_markers(w).unwrap())
    });
}

/// A secretary launch at each stage under way holds the relaunch back, as before.
#[test]
fn a_secretary_launch_under_way_is_seen_at_every_stage() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    ledger(&path, 1);
    let w = StateWriter::open(&path).unwrap();
    let c = w.conn();
    let renewals = || -> i64 {
        c.query_row(
            "SELECT count(*) FROM commands WHERE verb = 'renew'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    let mut p = Secretary::from_env(dir.path());
    let stage = "UPDATE run_launch SET stage = ?1 WHERE id = (SELECT max(id) - ?2 FROM run_launch
                 WHERE role = 'secretary')";
    // The newest launch failed: the secretary is down. An older one under way holds it all the same.
    c.execute(stage, params!["failed", 0]).unwrap();
    c.execute_batch(
        "UPDATE run_launch SET id = 1000 WHERE id = (SELECT max(id) FROM run_launch
         WHERE role = 'secretary' AND stage = 'verified')",
    )
    .unwrap();
    c.execute(
        "UPDATE run_launch SET id = 1001 WHERE role = 'secretary' AND stage = 'failed'",
        [],
    )
    .unwrap();
    for s in [
        "planned",
        "worktree_ready",
        "settings_ready",
        "launched",
        "dialog_passed",
    ] {
        c.execute("UPDATE run_launch SET stage = ?1 WHERE id = 1000", [s])
            .unwrap();
        p.pass(&w, &Stub::new()).unwrap();
        assert_eq!(renewals(), 0, "a launch at {s} was not seen");
    }
    c.execute_batch("UPDATE run_launch SET stage = 'verified' WHERE id = 1000")
        .unwrap();
    p.pass(&w, &Stub::new()).unwrap();
    assert_eq!(renewals(), 1, "nothing under way: it is relaunched");
}

fn number(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// Current, with the indexes of v18.
fn is_v18(c: &Connection) {
    assert_eq!(number(c, "SELECT max(version) FROM schema_migrations"), 19);
    for name in INDEXES {
        let there = format!("SELECT count(*) FROM sqlite_master WHERE name = '{name}'");
        assert_eq!(number(c, &there), 1, "{name}");
    }
}

/// Every row of the three tables.
fn rows(c: &Connection) -> String {
    let table = |t: &str, columns: &str| -> String {
        c.query_row(
            &format!(
                "SELECT group_concat(json_array({columns}), char(10)) FROM (SELECT * FROM {t} ORDER BY id)"
            ),
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    [
        table(
            "messages",
            "id, event_id, sender, recipient, kind, run_id, body",
        ),
        table(
            "run_launch",
            "id, run_id, role, spawn_id, stage, brief, created_at",
        ),
        table(
            "pending",
            "id, run_id, kind, status, answer, answered_by, context_json",
        ),
    ]
    .join("\n\n")
}

#[test]
fn an_empty_an_old_and_a_half_migrated_ledger_come_to_v18() {
    let dir = tempfile::tempdir().unwrap();
    let empty = StateWriter::open(&dir.path().join("empty.db")).unwrap();
    is_v18(empty.conn());
    // How many of the indexes are there already, with version 18 not recorded.
    for there in 0..=INDEXES.len() {
        let path = dir.path().join(format!("{there}.db"));
        ledger(&path, 5);
        let old = Connection::open(&path).unwrap();
        for name in &INDEXES[there..] {
            old.execute_batch(&format!("DROP INDEX IF EXISTS {name}"))
                .unwrap();
        }
        // v19 (Issue 2975) came after it, so a ledger before v18 has none of it.
        old.execute_batch(
            "DROP INDEX IF EXISTS idx_events_run_kind; DROP INDEX IF EXISTS idx_events_pr;
             DROP INDEX IF EXISTS idx_events_range_id; DROP INDEX IF EXISTS idx_events_spawn_id;
             DROP INDEX IF EXISTS idx_commands_merge_pr; DROP INDEX IF EXISTS idx_pr_watches_pr;
             DELETE FROM schema_migrations WHERE version >= 18",
        )
        .unwrap();
        let before = rows(&old);
        for _ in 0..2 {
            let w = StateWriter::open(&path).unwrap();
            is_v18(w.conn());
            assert_eq!(rows(w.conn()), before);
            assert_eq!(number(w.conn(), "PRAGMA foreign_keys"), 1);
        }
        // Brought through, it is opened without the write lock.
        old.execute_batch("BEGIN IMMEDIATE").unwrap();
        drop(StateWriter::open(&path).unwrap());
    }
}

/// v14 makes `pending` again, which drops its index, also on a ledger that records v18: in one
/// open, and where the process stopped between the two steps and left every version recorded.
#[test]
fn a_table_made_again_by_an_earlier_step_gets_its_index_back() {
    for stopped in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        ledger(&path, 5);
        let old = Connection::open(&path).unwrap();
        let before = rows(&old);
        old.execute_batch("DELETE FROM schema_migrations WHERE version = 14")
            .unwrap();
        if stopped {
            old.execute_batch(makiba::db::SCHEMA_V14).unwrap();
        }
        let w = StateWriter::open(&path).unwrap();
        is_v18(w.conn());
        assert_eq!(rows(w.conn()), before);
    }
}
