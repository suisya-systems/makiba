//! Issue 2975, beside tests/tick_reads_2975.rs: a ledger at v18 that holds one event, or one merge
//! command, that is no JSON comes to v19 with its rows and all indexes, and the passes then decide
//! on that ledger as on one without the bad row. Two processes may bring a ledger there at once,
//! and a migration that fails leaves the connection as it found it.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::anomalies::Anomalies;
use makiba::daemon::auto_merge::AutoMerge;
use makiba::daemon::belt::{Belt, LANDING_RETRY_ENV};
use makiba::daemon::crosscheck::Crosscheck;
use makiba::daemon::door::Door;
use makiba::daemon::prepare::Places;
use makiba::daemon::prwatch::PrWatch;
use makiba::db::writer::StateWriter;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier, LazyLock};
use std::time::{Duration, Instant};

/// The folders and the `gh` every pass of this file sees.
static PLACES: LazyLock<tempfile::TempDir> = LazyLock::new(|| {
    let dir = common::exe::private_folder("migrated-ledger-2975-");
    for d in ["knowledge", "repos", "workers", "goals", "docs"] {
        std::fs::create_dir(dir.path().join(d)).unwrap();
    }
    common::exe::write(&dir.path().join("gh"), "#!/bin/sh\nexit 1\n");
    // SAFETY: only the test that runs the passes comes here, before it starts any thread.
    unsafe {
        std::env::set_var("MAKIBA_GH", dir.path().join("gh"));
        std::env::set_var("MAKIBA_KNOWLEDGE_DIR", dir.path().join("knowledge"));
        std::env::set_var("MAKIBA_REPOS_DIR", dir.path().join("repos"));
        std::env::set_var("MAKIBA_WORKERS_DIR", dir.path().join("workers"));
        std::env::set_var("MAKIBA_GOALS_DIR", dir.path().join("goals"));
        std::env::set_var("MAKIBA_DOCS_DIR", dir.path().join("docs"));
        std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "40");
        std::env::set_var("MAKIBA_RANGE_READ_INTERVAL_MS", "100000000");
        std::env::set_var("MAKIBA_PRWATCH_RETRY_DELAY_MS", "100000000");
        std::env::set_var(LANDING_RETRY_ENV, "100000000");
    }
    dir
});

/// The indexes v19 makes.
const INDEXES: [&str; 6] = [
    "idx_commands_merge_pr",
    "idx_events_pr",
    "idx_events_range_id",
    "idx_events_run_kind",
    "idx_events_spawn_id",
    "idx_pr_watches_pr",
];

fn event(w: &StateWriter, run: Option<i64>, kind: &str, payload: Value) -> i64 {
    w.conn()
        .execute(
            "INSERT INTO events (kind, actor, run_id, payload_json, occurred_at)
             VALUES (?1, 'makibad', ?2, ?3, strftime('%Y-%m-%dT%H:%M:%fZ','now','-1 hour'))",
            params![kind, run, payload.to_string()],
        )
        .unwrap();
    w.conn().last_insert_rowid()
}

/// The names of the indexes of v19 that `c` has.
fn indexes(c: &Connection) -> Vec<String> {
    c.prepare("SELECT name FROM sqlite_master WHERE type = 'index' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<Vec<String>, _>>()
        .unwrap()
        .into_iter()
        .filter(|n| INDEXES.contains(&n.as_str()))
        .collect()
}

fn number(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// Take v19 from `c`: the ledger a build at v18 leaves.
fn back_to_v18(c: &Connection) {
    for name in INDEXES {
        c.execute_batch(&format!("DROP INDEX {name}")).unwrap();
    }
    c.execute_batch("DELETE FROM schema_migrations WHERE version > 18")
        .unwrap();
}

/// Both tables a bad row can stand in, whole.
fn texts(c: &Connection) -> String {
    c.query_row(
        "SELECT (SELECT group_concat(id || kind || payload_json) FROM events)
                || (SELECT group_concat(id || status || args_json) FROM commands)",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

/// A ledger at v18 in `dir`, with the free Issue 903 of the range 63; the run 2, told ready; the run
/// 3, its merge asked for; and the run 4, whose watch ended without a result.
fn ledger(dir: &Path) -> PathBuf {
    let path = dir.join("state.db");
    let w = StateWriter::open(&path).unwrap();
    w.ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    w.conn()
        .execute_batch(
            "INSERT INTO ranges (id, project_id, at_once, budget_tasks, brief_head, proposed_by,
                                 approved_at, status)
             VALUES (63, 1, 3, 50, 'h', 'secretary', strftime('%Y-%m-%dT%H:%M:%fZ','now'), 'active');",
        )
        .unwrap();
    event(&w, None, "range_proposed", json!({"range_id": 63}));
    let approved = event(&w, None, "range_approved", json!({"range_id": 63}));
    let read = event(
        &w,
        None,
        "range_read",
        json!({"range_id": 63, "complete": 1, "repo": "o/p", "through": 100_000_000,
               "authors": 1, "activation": approved}),
    );
    w.conn()
        .execute(
            "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body, admitted)
             VALUES (63, ?1, 1, 903, 't', 'free', 1)",
            [read],
        )
        .unwrap();
    for n in [2, 3, 4] {
        w.conn()
            .execute(
                "INSERT INTO runs (id, task_id, project_id, pattern, title, status, dispatched_at)
                 VALUES (?1, 't' || ?1, 1, 'B', 't', 'review', '2026-01-04T00:00:00.000Z')",
                [n],
            )
            .unwrap();
        let of = json!({"repo": "o/p", "pr": n, "head_oid": format!("h{n}"),
                        "status": "passed", "verdict": "ready", "base": "main"});
        event(&w, Some(n), "pr_opened", of.clone());
        let (status, conclusion) = if n == 4 {
            ("failed", None)
        } else {
            ("completed", Some("passed"))
        };
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id, status, conclusion, finished_at)
                 VALUES ('o/p', ?1, 'h' || ?1, ?1, ?2, ?3, '2026-01-05T00:00:00.000Z')",
                params![n, status, conclusion],
            )
            .unwrap();
        if n == 4 {
            event(&w, Some(n), "ci_watch_failed", of);
        } else {
            event(&w, Some(n), "ci_completed", of.clone());
            event(&w, Some(n), "queue_readiness", of);
        }
    }
    command(&w, r#"{"repo": "o/p", "pr": 3, "head": "h3"}"#);
    back_to_v18(w.conn());
    path
}

fn command(w: &StateWriter, args: &str) {
    w.conn()
        .execute(
            "INSERT INTO commands (actor, verb, idem, status, args_json)
             VALUES ('person', 'merge', ?1, 'done', ?1)",
            [args],
        )
        .unwrap();
}

/// The five passes, each called until it has written what `expected` names of it, then five times
/// more; what they wrote, sorted.
fn decided(w: &StateWriter, dir: &Path, expected: &[&str]) -> Vec<String> {
    let from = number(w.conn(), "SELECT max(id) FROM events");
    let path = dir.join("state.db");
    let door = Door::new(
        StateWriter::open(&path).unwrap(),
        Arc::new(Stub::new()),
        "claude_code".into(),
    );
    let mut belt = Belt::from_env(PLACES.path().join("repos"));
    // A wait that does not end: no request starts.
    let mut merges = AutoMerge::new(Arc::new(door), Duration::from_secs(1 << 40));
    let mut watch = PrWatch::from_env();
    let mut check = Crosscheck::new(Places {
        workers: dir.join("workers"),
        docs: dir.join("docs"),
        repos: dir.join("repos"),
        settings: dir.join("settings"),
        state_db: path,
    })
    .every(Duration::ZERO);
    let mut anomalies = Anomalies::new();
    let wrote = || -> Vec<String> {
        w.conn()
            .prepare(
                "SELECT e.kind || coalesce(' ' || r.task_id, '') FROM events e
                 LEFT JOIN runs r ON r.id = e.run_id WHERE e.id > ?1 ORDER BY 1",
            )
            .unwrap()
            .query_map([from], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let watchdog = Instant::now();
    let mut more = 5;
    while more > 0 && watchdog.elapsed() < Duration::from_secs(60) {
        belt.pass(w).unwrap();
        merges.pass(w).unwrap();
        watch.pass(w).unwrap();
        check.pass(w).unwrap();
        let now: String = w
            .conn()
            .query_row("SELECT max(occurred_at) FROM events", [], |r| r.get(0))
            .unwrap();
        anomalies.pass_at(w, &now).unwrap();
        if wrote().len() >= expected.len() {
            more -= 1;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    wrote()
}

#[test]
fn a_ledger_with_one_row_that_is_no_json_is_migrated_and_judged_as_without_it() {
    LazyLock::force(&PLACES);
    let expected = [
        "belt_dispatched r63-903",
        "ci_watch_retried t4",
        "ci_watch_started t4",
        "crosscheck_ended t2",
        "crosscheck_ended t3",
        "delegate_sent r63-903",
        "message_sent t2",
        "message_sent t3",
    ];
    for bad in ["none", "event", "command"] {
        let dir = tempfile::tempdir().unwrap();
        let path = ledger(dir.path());
        let old = Connection::open(&path).unwrap();
        // As an M1 ledger may hold it: its `events` has no CHECK. `commands` never had one.
        old.execute_batch(match bad {
            "event" => {
                "PRAGMA ignore_check_constraints = ON;
                 INSERT INTO events (kind, actor, payload_json) VALUES ('queue_readiness', 'x', '{no');"
            }
            "command" => {
                "INSERT INTO commands (actor, verb, idem, status, args_json)
                 VALUES ('person', 'merge', 'bad', 'done', '{no');"
            }
            _ => "",
        })
        .unwrap();
        let before = texts(&old);
        assert!(indexes(&old).is_empty());
        let w = StateWriter::open(&path).unwrap();
        let version = "SELECT max(version) FROM schema_migrations";
        assert_eq!(number(w.conn(), version), 19, "{bad}");
        assert_eq!(indexes(w.conn()), INDEXES, "{bad}");
        assert_eq!(texts(w.conn()), before, "{bad}");
        assert_eq!(decided(&w, dir.path(), &expected), expected, "{bad}");
    }
}

#[test]
fn two_migrators_at_once_both_end_at_v19() {
    for _ in 0..5 {
        let dir = tempfile::tempdir().unwrap();
        let path = ledger(dir.path());
        let start = Barrier::new(2);
        let one = || {
            start.wait();
            StateWriter::open(&path).map(|w| indexes(w.conn()))
        };
        let (a, b) = std::thread::scope(|s| {
            let (a, b) = (s.spawn(one), s.spawn(one));
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_eq!(a.unwrap(), INDEXES);
        assert_eq!(b.unwrap(), INDEXES);
        let c = Connection::open(&path).unwrap();
        let versions = "SELECT count(*) FROM schema_migrations";
        assert_eq!(number(&c, versions), 19);
    }
}

/// A table that has the name of the second index stops the build after the first.
#[test]
fn a_migration_that_fails_leaves_the_usual_timeout_and_is_taken_up_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = ledger(dir.path());
    let mut c = makiba::db::open(&path).unwrap();
    c.execute_batch("CREATE TABLE idx_events_pr (n)").unwrap();
    makiba::db::migrate(&mut c).unwrap_err();
    assert_eq!(number(&c, "PRAGMA busy_timeout"), 5000);
    assert_eq!(number(&c, "PRAGMA foreign_keys"), 1);
    let version = "SELECT max(version) FROM schema_migrations";
    assert_eq!(number(&c, version), 18);
    assert_eq!(indexes(&c), ["idx_events_run_kind"]);
    c.execute_batch("DROP TABLE idx_events_pr").unwrap();
    makiba::db::migrate(&mut c).unwrap();
    assert_eq!(number(&c, version), 19);
    assert_eq!(indexes(&c), INDEXES);
    assert_eq!(number(&c, "PRAGMA busy_timeout"), 5000);
}
