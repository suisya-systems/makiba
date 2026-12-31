//! Issue 2975: what makibad's loop reads on every tick does not grow with the records of what is
//! over: a pass finds the events of a run, a pull request, a range or a launch, the merge commands
//! of a pull request and its watches by an index. The work is counted, not timed: SQLite's progress
//! handler counts the steps of its virtual machine.
//!
//! - Each pass takes the same steps on a ledger and on one with twice the closed records of one
//!   kind, with nothing changed or after another connection's commit, whichever `CLAIMS` names. What
//!   still grows (the kinds not named) is Issue 2796's.
//! - What the passes decide on an open scene is written out beside that.
//! - An empty ledger, one at v18, a half-migrated one and one of the M1 shape come to v19 with every
//!   row kept, also with a row that is no JSON; the way back to v18 is the one the script gives.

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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

/// The folders and the program of every ledger here. `gh` always fails, so no pass learns anything
/// from outside the ledger; the waits that would start a call again do not end.
static PLACES: LazyLock<tempfile::TempDir> = LazyLock::new(|| {
    let dir = common::exe::private_folder("tick-reads-2975-");
    for d in ["knowledge", "repos", "workers", "goals", "docs"] {
        std::fs::create_dir(dir.path().join(d)).unwrap();
    }
    common::exe::write(&dir.path().join("gh"), "#!/bin/sh\nexit 1\n");
    // SAFETY: every test of this file that runs a pass comes here first and waits until this is
    // done; the others read none of these variables.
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

/// How many runs are over, and how many old records of each kind there are.
const CLOSED: i64 = 30;

/// The kinds of old record every ledger holds. `sec:` is of an old secretary's terminal.
const KINDS: [&str; 24] = [
    "range_proposed",
    "range_approved",
    "range_read",
    "range_hours_past",
    "belt_dispatched",
    "worker_spawned",
    "run_taken",
    "terminal_status",
    "terminal_gone",
    "ci_completed",
    "ci_watch_failed",
    "ci_watch_retried",
    "acceptance_gate",
    "queue_readiness",
    "merge_held",
    "merge_attempted",
    "merge_auto_requested",
    "pr_closed",
    "run_unparked",
    "branch_pushed",
    "commands",
    "pr_watches",
    "sec:terminal_status",
    "sec:terminal_gone",
];

#[derive(Clone, Copy, PartialEq)]
enum When {
    /// With nothing changed since the pass before.
    Quiet,
    /// After another connection's commit.
    Commit,
    Both,
}

/// The pass, the kind of record there is twice as much of, how many watches of merged pull requests
/// ended without a result, and when the pass must not cost more.
const CLAIMS: [(&str, &str, i64, When); 14] = [
    ("belt", "range_read", 0, When::Both),
    ("belt", "range_hours_past", 0, When::Both),
    ("auto_merge", "acceptance_gate", 0, When::Both),
    ("auto_merge", "merge_held", 0, When::Both),
    ("auto_merge", "commands", 0, When::Both),
    ("auto_merge", "queue_readiness", 0, When::Quiet),
    ("auto_merge", "merge_attempted", 0, When::Quiet),
    ("prwatch", "queue_readiness", 0, When::Quiet),
    ("prwatch", "ci_completed", 0, When::Commit),
    ("prwatch", "ci_watch_failed", 5, When::Commit),
    ("crosscheck", "queue_readiness", 0, When::Quiet),
    ("anomalies", "terminal_gone", 0, When::Both),
    ("anomalies", "sec:terminal_status", 0, When::Commit),
    ("anomalies", "sec:terminal_gone", 0, When::Both),
];

/// What a ledger holds beside the closed records.
#[derive(Clone, Copy, Default)]
struct Scene {
    /// The kind of old record there is twice as much of.
    doubled: Option<&'static str>,
    /// Watches of merged pull requests that ended without a result, older than the old watches.
    lost: i64,
    /// The task of the spent lane waits for an Issue the lane leaves out for its budget.
    waits: bool,
    /// One event and one merge command that are no JSON.
    bad: bool,
}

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

fn run(w: &StateWriter, n: i64, status: &str, range: Option<i64>) {
    w.conn()
        .execute(
            "INSERT INTO runs (id, task_id, project_id, pattern, title, status, range_id, issue_refs,
                               dispatched_at, completed_at)
             VALUES (?1, 't' || ?1, 1, 'B', 't', ?2, ?3, json_array('p#' || (100 + ?1)),
                     '2026-01-04T00:00:00.000Z',
                     CASE WHEN ?2 = 'completed' THEN '2026-01-05T00:00:00.000Z' END)",
            params![n, status, range],
        )
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, conversation_id)
             VALUES (?1, 's' || ?1, 'fake', 'b', '/nowhere', 'verified', 'c')",
            [n],
        )
        .unwrap();
    let spawn = format!("s{n}");
    event(w, Some(n), "run_taken", json!({"spawn_id": spawn}));
    event(
        w,
        Some(n),
        "worker_spawned",
        json!({"spawn_id": spawn, "role": "worker"}),
    );
    event(
        w,
        Some(n),
        "pr_opened",
        json!({"repo": "o/p", "pr": n, "head_oid": format!("h{n}")}),
    );
}

fn watch(w: &StateWriter, n: i64, head: &str, status: &str, conclusion: Option<&str>) {
    w.conn()
        .execute(
            "INSERT INTO pr_watches (repo, pr, head_oid, run_id, status, conclusion, finished_at)
             VALUES ('o/p', ?1, ?2, ?1, ?3, ?4, '2026-01-05T00:00:00.000Z')",
            params![n, head, status, conclusion],
        )
        .unwrap();
}

fn merge_command(w: &StateWriter, key: &str, args: &str) {
    w.conn()
        .execute(
            "INSERT INTO commands (actor, verb, idem, status, args_json)
             VALUES ('person', 'merge', ?1, 'done', ?2)",
            params![key, args],
        )
        .unwrap();
}

fn merge_of(pr: i64) -> String {
    json!({"repo": "o/p", "pr": pr, "head": format!("h{pr}")}).to_string()
}

/// A range of project p, read once in full; `lane` is the setting's event of a lane it started.
fn range(w: &StateWriter, id: i64, status: &str, replaces: Option<i64>, lane: Option<i64>) {
    w.conn()
        .execute(
            "INSERT INTO ranges (id, project_id, at_once, budget_tasks, brief_head, proposed_by,
                                 approved_at, status, ended_reason, replaces)
             VALUES (?1, 1, 3, ?2, 'h', 'secretary', strftime('%Y-%m-%dT%H:%M:%fZ','now'), ?3,
                     CASE WHEN ?3 = 'ended' THEN 'budget_tasks' END, ?4)",
            params![id, if lane.is_some() { 1 } else { 50 }, status, replaces],
        )
        .unwrap();
    let mut proposed = json!({"range_id": id});
    if let Some(setting) = lane {
        proposed["lane"] = json!("triage");
        proposed["setting"] = json!(setting);
    }
    event(w, None, "range_proposed", proposed);
    let approved = event(w, None, "range_approved", json!({"range_id": id}));
    event(
        w,
        None,
        "range_read",
        json!({"range_id": id, "complete": 1, "repo": "o/p", "through": 100_000_000,
               "authors": 1, "activation": approved}),
    );
}

fn candidate(w: &StateWriter, range: i64, position: i64, issue: i64, body: &str) {
    w.conn()
        .execute(
            "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body, admitted)
             VALUES (?1, (SELECT max(id) FROM events WHERE kind = 'range_read'
                            AND json_extract(payload_json, '$.range_id') = ?1), ?2, ?3, 't', ?4, 1)",
            params![range, position, issue, body],
        )
        .unwrap();
}

/// The `i`th old record of `kind`: of a range, launch, pull request or run that is over.
fn old(w: &StateWriter, kind: &str, i: i64) {
    // Not of the first ten, some of which have a lost watch.
    let n = 110 + i % (CLOSED - 10);
    match kind {
        "commands" => merge_command(w, &format!("old-{i}"), &merge_of(n)),
        "pr_watches" => watch(w, n, &format!("old-{i}"), "completed", Some("passed")),
        "sec:terminal_status" | "sec:terminal_gone" => {
            event(
                w,
                None,
                &kind[4..],
                json!({"spawn_id": format!("old-sec-{i}"), "role": "secretary", "state": "idle"}),
            );
        }
        _ => {
            event(
                w,
                Some(n),
                kind,
                json!({"repo": "o/p", "pr": n, "head": format!("h{n}"),
                       "head_oid": format!("h{n}"), "range_id": 50 + i % 10,
                       "spawn_id": format!("s{n}"), "task_id": format!("t{n}"), "role": "worker",
                       "state": "idle", "status": "passed", "verdict": "ready", "landed_event": 1,
                       "through": 1, "complete": 1, "reason": "x", "base": "main"}),
            );
        }
    }
}

struct Ledger {
    w: StateWriter,
    dir: tempfile::TempDir,
}

impl Ledger {
    /// Closed: ranges 50 to 59 and `CLOSED` merged pull requests, with the old records of `KINDS`.
    /// Open: a chain of three lanes of the setting whose last, 62, is spent, with task 1 at work;
    /// the ordinary range 63 with Issue 902, which depends on #102, not landed, and the free 903; task 2,
    /// its head told ready; task 3, its merge asked for already; task 4, whose design waits for the
    /// person and whose watch ended without a result; the secretary, idle.
    fn new(scene: Scene) -> Ledger {
        LazyLock::force(&PLACES);
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        w.begin().unwrap();
        for id in 50..60 {
            range(&w, id, "ended", None, None);
        }
        let setting = event(
            &w,
            None,
            "config_set",
            json!({"project": "p", "key": "triage_lane", "value": "on"}),
        );
        for n in 100..100 + CLOSED {
            run(&w, n, "completed", None);
            watch(&w, n, &format!("h{n}"), "completed", Some("passed"));
            let commit = format!("c{n}");
            event(
                &w,
                Some(n),
                "pr_merged",
                json!({"repo": "o/p", "pr": n, "merge_commit": commit}),
            );
            event(
                &w,
                Some(n),
                "landed_in_clone",
                json!({"merge_commit": commit}),
            );
        }
        // Before every other watch of its kind: the search for a pull request's newest watch walks
        // from the newest back, so what comes after a lost one is what it can cost.
        for i in 0..scene.lost {
            watch(&w, 100 + i, &format!("lost-{i}"), "failed", None);
        }
        range(&w, 60, "ended", None, Some(setting));
        range(&w, 61, "ended", Some(60), Some(setting));
        range(&w, 62, "active", Some(61), Some(setting));
        range(&w, 63, "active", None, None);
        run(&w, 1, "in_use", Some(62));
        event(
            &w,
            Some(1),
            "belt_dispatched",
            json!({"range_id": 62, "issue": 101, "task_id": "t1"}),
        );
        candidate(&w, 62, 1, 101, "Depends on #901");
        candidate(&w, 62, 2, 901, "b");
        candidate(&w, 63, 1, 902, "Depends on #102");
        candidate(&w, 63, 2, 903, "free");
        if scene.waits {
            let until = json!({"after": "issue", "project": "p", "repo": "o/p", "number": 901});
            event(
                &w,
                Some(1),
                "merge_held",
                json!({"repo": "o/p", "pr": 1, "keep": 1, "reason": "x", "until": until.to_string()}),
            );
        }
        w.conn()
            .execute_batch(
                "INSERT INTO agents (agent_id, role, key_sha256, spawn_id)
                 VALUES ('secretary', 'secretary', 'k', 'sec');
                 INSERT INTO run_launch (role, spawn_id, agent, brief, worktree, stage)
                 VALUES ('secretary', 'sec', 'fake', 'b', '/nowhere', 'verified');",
            )
            .unwrap();
        let secretary = json!({"spawn_id": "sec", "role": "secretary", "state": "idle"});
        event(&w, None, "worker_spawned", secretary.clone());
        event(&w, None, "terminal_status", secretary);
        run(&w, 2, "review", Some(63));
        run(&w, 3, "review", None);
        run(&w, 4, "in_use", None);
        for n in 1..=4 {
            let of = json!({"repo": "o/p", "pr": n, "head_oid": format!("h{n}"),
                            "status": "passed", "verdict": "ready", "base": "main"});
            if n == 4 {
                watch(&w, n, "h4", "failed", None);
                event(&w, Some(n), "ci_watch_failed", of);
                continue;
            }
            watch(&w, n, &format!("h{n}"), "completed", Some("passed"));
            event(&w, Some(n), "ci_completed", of.clone());
            if n != 1 {
                event(&w, Some(n), "queue_readiness", of);
            }
        }
        merge_command(&w, "asked-3", &merge_of(3));
        event(&w, Some(4), "design_reported", json!({"task_id": "t4"}));
        w.conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json, status)
                 VALUES (4, 'question', 'design of t4', '{}', 'escalated')",
                [],
            )
            .unwrap();
        for kind in KINDS {
            let n = if scene.doubled == Some(kind) { 2 } else { 1 };
            for i in 0..n * CLOSED {
                old(&w, kind, i);
            }
        }
        w.commit().unwrap();
        if scene.bad {
            // As an M1 ledger may hold it: its `events` has no CHECK. `commands` never had one.
            w.conn()
                .execute_batch(
                    "PRAGMA ignore_check_constraints = ON;
                     INSERT INTO events (kind, actor, payload_json) VALUES ('queue_readiness', 'x', '{no');
                     PRAGMA ignore_check_constraints = OFF;",
                )
                .unwrap();
            merge_command(&w, "bad", "{no");
        }
        Ledger { w, dir }
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("state.db")
    }

    /// The pass `name` of a makibad just started.
    fn pass(&self, name: &str) -> Box<dyn FnMut(&StateWriter)> {
        let state = self.dir.path();
        match name {
            "belt" => {
                let mut p = Belt::from_env(PLACES.path().join("repos"));
                Box::new(move |w| p.pass(w).unwrap())
            }
            "auto_merge" => {
                let door = Door::new(
                    StateWriter::open(&self.path()).unwrap(),
                    Arc::new(Stub::new()),
                    "claude_code".into(),
                );
                // A wait that does not end: no request starts.
                let mut p = AutoMerge::new(Arc::new(door), Duration::from_secs(1 << 40));
                Box::new(move |w| p.pass(w).unwrap())
            }
            "prwatch" => {
                let mut p = PrWatch::from_env();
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
            "anomalies" => {
                let mut p = Anomalies::new();
                let now: String = self
                    .w
                    .conn()
                    .query_row("SELECT max(occurred_at) FROM events", [], |r| r.get(0))
                    .unwrap();
                Box::new(move |w| p.pass_at(w, &now).unwrap())
            }
            _ => unreachable!("{name}"),
        }
    }

    /// The events written after `from`, with their task and the Issue or pull request they name, and
    /// every open entry with its range.
    fn wrote(&self, from: i64) -> Vec<String> {
        self.w
            .conn()
            .prepare(
                "SELECT e.kind || coalesce(' ' || r.task_id, '')
                               || coalesce(' #' || json_extract(e.payload_json, '$.issue'), '')
                               || coalesce(' pr ' || json_extract(e.payload_json, '$.pr'), '')
                 FROM events e LEFT JOIN runs r ON r.id = e.run_id WHERE e.id > ?1
                 UNION ALL
                 SELECT 'entry ' || p.status || coalesce(' ' || r.task_id, '')
                               || coalesce(' range ' || json_extract(p.context_json, '$.range_id'), '')
                 FROM pending p LEFT JOIN runs r ON r.id = p.run_id
                 ORDER BY 1",
            )
            .unwrap()
            .query_map([from], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// The steps of `name` once it has settled, with nothing changed and after another connection's
    /// commit, and what it wrote until then.
    fn steps(&self, name: &str) -> (i64, i64, Vec<String>) {
        let from: i64 = self
            .w
            .conn()
            .query_row("SELECT max(id) FROM events", [], |r| r.get(0))
            .unwrap();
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
        let mut one = || {
            count.store(0, Ordering::Relaxed);
            pass(&w);
            count.load(Ordering::Relaxed) as i64
        };
        // Settled: ten calls in a row cost the same. The calls that fail outside the ledger end on
        // threads of their own.
        let watchdog = Instant::now();
        let (mut quiet, mut same) = (one(), 0);
        while same < 10 {
            assert!(
                watchdog.elapsed() < Duration::from_secs(120),
                "{name} does not settle"
            );
            std::thread::sleep(Duration::from_millis(15));
            let now = one();
            same = if now == quiet { same + 1 } else { 0 };
            quiet = now;
        }
        self.w
            .conn()
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS poke (n INTEGER); INSERT INTO poke VALUES (0);",
            )
            .unwrap();
        let commit = one();
        (quiet, commit, self.wrote(from))
    }
}

/// What the pass `name` writes on the open scene, and that every claim of it holds.
fn holds(name: &str, decides: &[&str]) {
    let waits = Scene {
        waits: true,
        ..Scene::default()
    };
    let (_, _, wrote) = Ledger::new(waits).steps(name);
    assert_eq!(wrote, decides, "{name}: what it decides");
    let mut grown = Vec::new();
    for (_, kind, lost, when) in CLAIMS.iter().filter(|c| c.0 == name) {
        let of = |doubled| {
            Ledger::new(Scene {
                doubled,
                lost: *lost,
                ..Scene::default()
            })
            .steps(name)
        };
        let (one, two) = (of(None), of(Some(*kind)));
        assert!(one.0 > 0 && one.1 > 0, "{name} read nothing");
        let more = (two.0 - one.0, two.1 - one.1);
        println!(
            "{name}, twice {kind}: {more:?} steps more (of {} and {})",
            one.0, one.1
        );
        if *when != When::Commit && more.0 != 0 {
            grown.push(format!(
                "with nothing changed, twice {kind}: {} steps more",
                more.0
            ));
        }
        if *when != When::Quiet && more.1 != 0 {
            grown.push(format!(
                "after a commit, twice {kind}: {} steps more",
                more.1
            ));
        }
    }
    assert!(grown.is_empty(), "{name} grows with the history: {grown:?}");
}

/// The free Issue 903 starts, and the person is asked once about the spent budget of lane 62, which
/// left out what task 1 waits for.
#[test]
fn the_belt_does_not_read_the_ranges_that_are_over() {
    holds(
        "belt",
        &[
            "belt_dispatched r63-903 #903",
            "belt_stopped",
            "delegate_sent r63-903",
            "entry escalated range 62",
            "entry escalated t4",
            "message_sent",
        ],
    );
}

/// Nothing: task 2 waits for the time between two requests, which does not end here.
#[test]
fn auto_merge_does_not_read_the_pull_requests_that_are_over() {
    holds("auto_merge", &["entry escalated t4"]);
}

/// The head of task 4, whose watch ended without a result, is watched again.
#[test]
fn the_pr_watch_does_not_read_the_pull_requests_that_are_over() {
    holds(
        "prwatch",
        &[
            "ci_watch_retried t4 pr 4",
            "ci_watch_started t4 pr 4",
            "entry escalated t4",
        ],
    );
}

/// Both heads told ready are crosschecked; `git` has no clone to read, so each ends and is told.
#[test]
fn the_crosscheck_does_not_read_the_pull_requests_that_are_over() {
    holds(
        "crosscheck",
        &[
            "crosscheck_ended t2 pr 2",
            "crosscheck_ended t3 pr 3",
            "entry escalated t4",
            "message_sent t2",
            "message_sent t3",
        ],
    );
}

/// Nothing: no open run is stalled or gone.
#[test]
fn the_anomalies_do_not_read_the_terminals_that_are_over() {
    holds("anomalies", &["entry escalated t4"]);
}

/// A watch of a merged pull request that ended without a result looks for a newer one of its pull
/// request after each commit: what five of them cost does not depend on the watches of others. The
/// pass reads the table's open watches too, which no lost one adds to.
#[test]
fn a_lost_watch_does_not_read_the_watches_of_other_pull_requests() {
    let five = |doubled| {
        let of = |lost| {
            Ledger::new(Scene {
                doubled,
                lost,
                ..Scene::default()
            })
            .steps("prwatch")
            .1
        };
        of(5) - of(0)
    };
    let (one, two) = (five(None), five(Some("pr_watches")));
    println!("prwatch, 5 lost, twice pr_watches: {one} and {two} steps more after a commit");
    assert!(one > 0, "a lost watch is not read");
    assert_eq!(one, two, "each lost watch reads the watches of others");
}

/// A `pr` of the other JSON type names no pull request, though its digits are the pull request's:
/// an end recorded so is not read as this watch's. makibad writes the number. A watch that ended
/// for a merge is not watched again, so task 4's is, unless that end is read as its own.
#[test]
fn a_pull_request_is_named_by_a_number_not_by_a_text_of_the_same_digits() {
    for (pr, status) in [(json!("4"), "watching"), (json!(4), "failed")] {
        let l = Ledger::new(Scene::default());
        let end = json!({"repo": "o/p", "pr": pr, "head_oid": "h4", "reason": "merged"});
        event(&l.w, Some(4), "ci_watch_failed", end);
        l.pass("prwatch")(&l.w);
        let now: String =
            l.w.conn()
                .query_row("SELECT status FROM pr_watches WHERE pr = 4", [], |r| {
                    r.get(0)
                })
                .unwrap();
        assert_eq!(now, status, "an end recorded with the pr {pr}");
    }
}

// ---- schema v19 ------------------------------------------------------------------------------

fn number(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// The names of the indexes on `events`, `commands` and `pr_watches`.
fn indexes(c: &Connection) -> Vec<String> {
    c.prepare(
        "SELECT name FROM sqlite_master WHERE type = 'index' AND name LIKE 'idx_%'
           AND tbl_name IN ('events', 'commands', 'pr_watches') ORDER BY name",
    )
    .unwrap()
    .query_map([], |r| r.get(0))
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

/// Every table but the versions, each with its rows.
fn rows(c: &Connection) -> Vec<(String, Vec<String>)> {
    let tables: Vec<String> = c
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
               AND name != 'schema_migrations' ORDER BY name",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    tables
        .into_iter()
        .map(|t| {
            let mut st = c
                .prepare(&format!("SELECT * FROM {t} ORDER BY rowid"))
                .unwrap();
            let n = st.column_count();
            let of = st
                .query_map([], |r| {
                    (0..n)
                        .map(|i| r.get_ref(i).map(|v| format!("{v:?}")))
                        .collect::<Result<Vec<_>, _>>()
                        .map(|v| v.join("|"))
                })
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            (t, of)
        })
        .collect()
}

/// The statements the script gives for going back to v18.
fn way_back() -> String {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/db/schema_v19.sql");
    std::fs::read_to_string(&script)
        .unwrap_or_else(|e| panic!("{}: {e}", script.display()))
        .lines()
        .filter_map(|l| l.strip_prefix("-- back: "))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Take from `c` the version 19 and all of the indexes only it makes but the first `keep`: the
/// ledger a build at v18 leaves, or one whose migration stopped half way.
fn before_v19(c: &Connection, keep: usize) {
    let new = [
        "idx_events_run_kind",
        "idx_events_pr",
        "idx_events_range_id",
        "idx_events_spawn_id",
        "idx_commands_merge_pr",
        "idx_pr_watches_pr",
    ];
    for name in &new[keep..] {
        c.execute_batch(&format!("DROP INDEX IF EXISTS {name}"))
            .unwrap();
    }
    c.execute_batch("DELETE FROM schema_migrations WHERE version > 18")
        .unwrap();
}

/// The five passes decide on the ledger of `scene` as on the one without its bad rows.
fn decides_the_same(scene: Scene) {
    let without = Scene {
        bad: false,
        ..scene
    };
    for name in ["belt", "auto_merge", "prwatch", "crosscheck", "anomalies"] {
        assert_eq!(
            Ledger::new(scene).steps(name).2,
            Ledger::new(without).steps(name).2,
            "{name}"
        );
    }
}

#[test]
fn an_empty_an_old_and_a_half_migrated_ledger_come_to_v19() {
    let dir = tempfile::tempdir().unwrap();
    let empty = StateWriter::open(&dir.path().join("empty.db")).unwrap();
    let version = "SELECT max(version) FROM schema_migrations";
    assert_eq!(number(empty.conn(), version), 19);
    let all = indexes(empty.conn());
    for keep in [0, 2, 6] {
        for bad in [false, true] {
            let l = Ledger::new(Scene {
                waits: true,
                bad,
                ..Scene::default()
            });
            before_v19(l.w.conn(), keep);
            let before = rows(l.w.conn());
            for _ in 0..2 {
                let w = StateWriter::open(&l.path()).unwrap();
                assert_eq!(
                    number(w.conn(), version),
                    19,
                    "{keep} there, bad rows {bad}"
                );
                assert_eq!(indexes(w.conn()), all, "{keep} there, bad rows {bad}");
                assert_eq!(rows(w.conn()), before);
                assert_eq!(number(w.conn(), "PRAGMA foreign_keys"), 1);
                assert_eq!(number(w.conn(), "PRAGMA busy_timeout"), 5000);
            }
            // Brought through, it is opened without the write lock.
            l.w.conn().execute_batch("BEGIN IMMEDIATE").unwrap();
            drop(StateWriter::open(&l.path()).unwrap());
        }
    }
}

/// A database made before org_sessions, as tests/db_writer.rs has it: its `events` has no CHECK, so
/// one of its rows may be no JSON.
#[test]
fn an_m1_ledger_with_an_event_that_is_no_json_comes_to_v19() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let old = Connection::open(&path).unwrap();
    old.execute_batch(
        "CREATE TABLE projects (id INTEGER PRIMARY KEY, slug TEXT NOT NULL UNIQUE, display_name TEXT NOT NULL);
         CREATE TABLE workstreams (id INTEGER PRIMARY KEY, project_id INTEGER, slug TEXT, display_name TEXT,
                                   UNIQUE (id, project_id));
         CREATE TABLE worker_dirs (id INTEGER PRIMARY KEY, abs_path TEXT UNIQUE, layout TEXT, lifecycle TEXT,
                                   last_seen_at TEXT);
         CREATE TABLE runs (id INTEGER PRIMARY KEY, task_id TEXT UNIQUE, project_id INTEGER, pattern TEXT,
                            title TEXT, status TEXT, dispatched_at TEXT, worker_dir_id INTEGER);
         CREATE TABLE events (id INTEGER PRIMARY KEY AUTOINCREMENT, occurred_at TEXT, actor TEXT, kind TEXT,
                              run_id INTEGER, project_id INTEGER, workstream_id INTEGER,
                              payload_json TEXT NOT NULL DEFAULT '{}');
         CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at TEXT, description TEXT);
         INSERT INTO schema_migrations (version, applied_at, description)
           VALUES (1, '2026-01-01T00:00:00.000Z', 'M0 initial');
         INSERT INTO events (kind, payload_json)
           VALUES ('pr_merged', '{\"pr\": 7}'), ('pr_merged', '{no'), ('pr_merged', '{\"pr\": 8}');",
    )
    .unwrap();
    let events = "SELECT group_concat(id || kind || payload_json) FROM events";
    let text = |c: &Connection| -> String { c.query_row(events, [], |r| r.get(0)).unwrap() };
    let before = text(&old);
    let w = StateWriter::open(&path).unwrap();
    let c = w.conn();
    assert_eq!(number(c, "SELECT max(version) FROM schema_migrations"), 19);
    let empty = StateWriter::open(&dir.path().join("empty.db")).unwrap();
    let new = |c: &Connection| {
        let mut names = indexes(c);
        names.retain(|n| {
            [
                "idx_events_run_kind",
                "idx_events_pr",
                "idx_events_range_id",
                "idx_events_spawn_id",
                "idx_commands_merge_pr",
                "idx_pr_watches_pr",
            ]
            .contains(&n.as_str())
        });
        names
    };
    assert_eq!(new(c).len(), 6);
    assert_eq!(new(c), new(empty.conn()));
    assert_eq!(text(c), before);
    let of = "SELECT group_concat(id) FROM events INDEXED BY idx_events_pr
              WHERE kind = 'pr_merged' AND json_valid(payload_json)
                AND json_extract(payload_json, '$.pr') IS NOT NULL";
    let found: String = c.query_row(of, [], |r| r.get(0)).unwrap();
    assert_eq!(found, "1,3");
}

/// An event and a merge command that are no JSON are passed over: the passes judge the others as
/// without them.
#[test]
fn a_row_that_is_no_json_does_not_stop_a_pass() {
    decides_the_same(Scene {
        waits: true,
        bad: true,
        ..Scene::default()
    });
}

/// A build of the indexes holds the write lock for longer than the 5 s a writer waits, so an open
/// that has to migrate waits longer.
#[test]
fn an_open_that_migrates_outwaits_a_long_hold_of_the_lock() {
    let l = Ledger::new(Scene::default());
    before_v19(l.w.conn(), 0);
    let path = l.path();
    l.w.conn().execute_batch("BEGIN IMMEDIATE").unwrap();
    let open = std::thread::spawn(move || {
        let w = StateWriter::open(&path);
        w.map(|w| number(w.conn(), "SELECT max(version) FROM schema_migrations"))
    });
    std::thread::sleep(Duration::from_secs(6));
    l.w.conn().execute_batch("COMMIT").unwrap();
    assert_eq!(open.join().unwrap().unwrap(), 19);
}

/// The statements for going back leave a ledger that is v18 in every way a build of v18 asks; the
/// next open of this one brings it to v19 again.
#[test]
fn the_way_back_the_script_gives_leaves_v18() {
    let l = Ledger::new(Scene::default());
    let c = l.w.conn();
    let version = "SELECT max(version) FROM schema_migrations";
    let (there, before) = (indexes(c), rows(c));
    c.execute_batch(&way_back()).unwrap();
    assert_eq!(number(c, version), 18);
    assert_eq!(number(c, "SELECT count(*) FROM schema_migrations"), 18);
    let back = indexes(c);
    before_v19(c, 0);
    assert_eq!(back, indexes(c), "an index of v19 is left");
    assert!(back.len() < there.len());
    assert_eq!(rows(c), before);
    let w = StateWriter::open(&l.path()).unwrap();
    assert_eq!(number(w.conn(), version), 19);
    assert_eq!(indexes(w.conn()), there);
}
