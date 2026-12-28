//! Issue 2970, beside `belt_dep_reads_2970.rs`:
//!
//! - After each change, the very next pass of a belt that keeps what it read does what the very
//!   next pass of one that reads everything again does.
//! - Design-only dispatches, more of them with more candidates, do not read the merges again.
//! - A run whose `issue_refs` also holds something else than a string is found like any other.

mod common;

use makiba::daemon::belt::{Belt, LANDING_RETRY_ENV};
use makiba::db::writer::StateWriter;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};

/// The folder of this file: the stand-in `gh`, the knowledge folder and the clones (none).
static PLACES: LazyLock<tempfile::TempDir> = LazyLock::new(|| {
    let dir = common::exe::private_folder("belt-dep-passes-2970-");
    for d in ["knowledge", "repos", "workers", "goals", "docs"] {
        std::fs::create_dir(dir.path().join(d)).unwrap();
    }
    common::exe::write(&dir.path().join("gh"), "#!/bin/sh\nexit 1\n".to_string());
    // SAFETY: every test of this file comes here first and waits until this is done.
    unsafe {
        std::env::set_var("MAKIBA_GH", dir.path().join("gh"));
        std::env::set_var("MAKIBA_KNOWLEDGE_DIR", dir.path().join("knowledge"));
        std::env::set_var("MAKIBA_REPOS_DIR", dir.path().join("repos"));
        std::env::set_var("MAKIBA_WORKERS_DIR", dir.path().join("workers"));
        std::env::set_var("MAKIBA_GOALS_DIR", dir.path().join("goals"));
        std::env::set_var("MAKIBA_DOCS_DIR", dir.path().join("docs"));
        std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "40");
        std::env::set_var("MAKIBA_RANGE_READ_INTERVAL_MS", "100000000");
        std::env::set_var(LANDING_RETRY_ENV, "100000000");
    }
    dir
});

struct Ledger {
    w: StateWriter,
    db: PathBuf,
    belt: Belt,
    _dir: tempfile::TempDir,
}

fn event(c: &Connection, run: Option<i64>, kind: &str, payload: Value) -> i64 {
    c.execute(
        "INSERT INTO events (kind, actor, run_id, payload_json) VALUES (?1, 'makibad', ?2, ?3)",
        params![kind, run, payload.to_string()],
    )
    .unwrap();
    c.last_insert_rowid()
}

/// Run `id` of project `p` with `issue_refs` `refs` and pull request `id`.
fn run_with_pr(c: &Connection, id: i64, task: &str, status: &str, refs: Value) {
    c.execute(
        "INSERT INTO runs (id, task_id, project_id, pattern, title, status, issue_refs,
                           completed_at)
         VALUES (?1, ?2, 1, 'B', 't', ?3, ?4,
                 CASE WHEN ?3 = 'completed' THEN '2026-01-01T00:00:00.000Z' END)",
        params![id, task, status, refs.to_string()],
    )
    .unwrap();
    event(
        c,
        Some(id),
        "pr_opened",
        json!({"repo": "o/p", "pr": id, "head_oid": format!("h{id}")}),
    );
}

fn naming(issue: i64) -> Value {
    json!([format!("p#{issue}")])
}

fn merged_of(c: &Connection, id: i64, pr: i64, commit: &str) {
    event(
        c,
        Some(id),
        "pr_merged",
        json!({"repo": "o/p", "pr": pr, "merge_commit": commit}),
    );
}

/// Run `id`'s pull request is merged and the clone holds the merge.
fn land(c: &Connection, id: i64) {
    merged_of(c, id, id, &format!("c{id}"));
    event(
        c,
        Some(id),
        "landed_in_clone",
        json!({"merge_commit": format!("c{id}")}),
    );
}

fn candidate(c: &Connection, range: i64, position: i64, issue: i64, body: &str) {
    c.execute(
        "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body, admitted)
         VALUES (?1, (SELECT max(id) FROM events WHERE kind = 'range_read'
                        AND json_extract(payload_json, '$.range_id') = ?1), ?2, ?3, 't', ?4, 1)",
        params![range, position, issue, body],
    )
    .unwrap();
}

/// Range `id` of project `p`, active and read.
fn range(c: &Connection, id: i64) {
    c.execute(
        "INSERT INTO ranges (id, project_id, at_once, budget_tasks, brief_head, proposed_by,
                             approved_at, status)
         VALUES (?1, 1, 30, 100, 'h', 'secretary', strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                 'active')",
        [id],
    )
    .unwrap();
    event(c, None, "range_proposed", json!({"range_id": id}));
    let approved = event(c, None, "range_approved", json!({"range_id": id}));
    event(
        c,
        None,
        "range_read",
        json!({"range_id": id, "complete": 1, "repo": "o/p", "through": 100_000_000,
               "activation": approved}),
    );
}

/// An empty ledger with project `p`, filled by `build`.
fn ledger(build: impl FnOnce(&Connection)) -> Ledger {
    LazyLock::force(&PLACES);
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    w.begin().unwrap();
    build(w.conn());
    w.commit().unwrap();
    Ledger {
        belt: Belt::from_env(PLACES.path().join("repos")),
        w,
        db,
        _dir: dir,
    }
}

impl Ledger {
    fn dispatched(&self) -> Vec<String> {
        self.w
            .conn()
            .prepare(
                "SELECT r.task_id FROM events e JOIN runs r ON r.id = e.run_id
                 WHERE e.kind = 'belt_dispatched' ORDER BY e.id",
            )
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn steps(&mut self) -> u64 {
        let n = Arc::new(AtomicU64::new(0));
        let count = Arc::clone(&n);
        self.w
            .conn_mut()
            .progress_handler(
                1,
                Some(move || {
                    count.fetch_add(1, Ordering::Relaxed);
                    false
                }),
            )
            .unwrap();
        self.belt.pass(&self.w).unwrap();
        self.w
            .conn_mut()
            .progress_handler(1, None::<fn() -> bool>)
            .unwrap();
        n.load(Ordering::Relaxed)
    }
}

/// Range 1 with six candidates, candidate `n` of Issue `900 + n` waiting for Issue `500 + n`,
/// which the open run `n` names.
fn six_held(c: &Connection) {
    range(c, 1);
    for n in 1..=6 {
        run_with_pr(c, n, &format!("o{n}"), "review", naming(500 + n));
        let body = format!("Depends on #{}", 500 + n);
        candidate(c, 1, n, 900 + n, &body);
    }
    // The range's own run at work, which keeps it from ending.
    c.execute(
        "INSERT INTO runs (id, task_id, project_id, pattern, title, status, range_id)
         VALUES (20000, 'own', 1, 'B', 't', 'in_use', 1)",
        [],
    )
    .unwrap();
}

/// Two ledgers built alike. The first's belt keeps what it read; the second is written by a
/// third connection before every pass, so that its belt reads everything again.
struct Pair {
    kept: Ledger,
    fresh: Ledger,
    own: bool,
}

impl Pair {
    fn new(own: bool, build: impl Fn(&Connection)) -> Pair {
        let kept = ledger(&build);
        let fresh = ledger(&build);
        fresh
            .w
            .conn()
            .execute_batch("CREATE TABLE poke (n INTEGER); INSERT INTO poke VALUES (0);")
            .unwrap();
        Pair { kept, fresh, own }
    }

    /// Change both, pass each once, and both dispatched `expected`.
    fn after(&mut self, change: impl Fn(&Connection), expected: &[&str], what: &str) {
        for l in [&self.kept, &self.fresh] {
            if self.own {
                change(l.w.conn());
            } else {
                change(&Connection::open(&l.db).unwrap());
            }
        }
        Connection::open(&self.fresh.db)
            .unwrap()
            .execute("UPDATE poke SET n = n + 1", [])
            .unwrap();
        self.fresh.belt.pass(&self.fresh.w).unwrap();
        self.kept.belt.pass(&self.kept.w).unwrap();
        assert_eq!(self.fresh.dispatched(), expected, "fresh, after {what}");
        assert_eq!(self.kept.dispatched(), expected, "kept, after {what}");
    }
}

#[test]
fn a_design_only_dispatch_holds_in_the_same_pass_as_with_nothing_kept() {
    for refs in [json!([7, "p#701"]), json!("p#701")] {
        let mut p = Pair::new(false, |c| {
            designs(c, 0, 1);
            run_with_pr(c, 40_000, "one-off", "completed", refs.clone());
            candidate(c, 2, 9, 999, "Depends on #701");
            land(c, 30_001);
        });
        // The design, and the candidate of range 2 whose open dependency holds it, as the others.
        p.after(|_| {}, &["r1-701", "r1-801"], "the first pass");
    }
}

#[test]
fn the_very_next_pass_acts_on_each_change() {
    for own in [false, true] {
        let mut p = Pair::new(own, six_held);
        p.after(|_| {}, &[], "the start");
        p.after(
            |c| merged_of(c, 1, 1, "c1"),
            &[],
            "a merge not in the clone",
        );
        p.after(
            |c| {
                event(c, Some(1), "landed_in_clone", json!({"merge_commit": "c1"}));
            },
            &["r1-901"],
            "a landing",
        );
        p.after(
            |c| {
                event(c, Some(2), "pr_closed", json!({"repo": "o/p", "pr": 2}));
            },
            &["r1-901", "r1-902"],
            "a close without a merge",
        );
        p.after(
            |c| {
                c.execute("UPDATE runs SET status = 'abandoned' WHERE id = 3", [])
                    .unwrap();
            },
            &["r1-901", "r1-902", "r1-903"],
            "an abandoned run",
        );
        let three = ["r1-901", "r1-902", "r1-903"];
        p.after(
            |c| run_with_pr(c, 30_004, "second", "review", naming(504)),
            &three,
            "a second run that names the dependency",
        );
        p.after(|c| land(c, 4), &three, "the first one's landing");
        let four = ["r1-901", "r1-902", "r1-903", "r1-904"];
        p.after(|c| land(c, 30_004), &four, "the second one's landing");
        p.after(
            |c| {
                for kind in ["pr_closed", "pr_reopened"] {
                    event(c, Some(5), kind, json!({"repo": "o/p", "pr": 5}));
                }
            },
            &four,
            "a reopened pull request",
        );
        p.after(
            |c| {
                event(
                    c,
                    None,
                    "belt_skipped",
                    json!({"range_id": 1, "issue": 906}),
                );
                land(c, 6);
            },
            &four,
            "a skipped candidate",
        );
        p.after(
            |c| candidate(c, 1, 7, 907, "Depends on #501"),
            &["r1-901", "r1-902", "r1-903", "r1-904", "r1-907"],
            "an admitted candidate",
        );
    }
}

/// `candidates` of range 1 to be dispatched for their design only, each waiting for an Issue the
/// range's task for it has at work, and as many of range 2 that depend on a landed Issue and on
/// one an open run names.
fn designs(c: &Connection, merges: i64, candidates: i64) {
    range(c, 1);
    for n in 1..=20 {
        run_with_pr(c, n, &format!("t{n}"), "completed", naming(100 + n));
        for k in 1..=merges {
            merged_of(c, n, 1_000_000 + k, "old");
        }
        land(c, n);
    }
    for n in 1..=candidates {
        let issue = 700 + n;
        let task = format!("r1-{issue}");
        run_with_pr(c, 30_000 + n, &task, "review", naming(issue));
        c.execute("UPDATE runs SET range_id = 1 WHERE id = ?1", [30_000 + n])
            .unwrap();
        event(
            c,
            Some(30_000 + n),
            "belt_dispatched",
            json!({"range_id": 1, "issue": issue, "task_id": task}),
        );
        candidate(c, 1, n, 800 + n, &format!("Depends on #{issue}"));
        c.execute(
            "UPDATE range_candidates SET waits_json = ?1 WHERE issue = ?2",
            params![json!([issue]).to_string(), 800 + n],
        )
        .unwrap();
    }
    // A held ready candidate of range 1: what is followed is read before its first design.
    run_with_pr(c, 50_000, "other", "review", naming(600));
    candidate(c, 1, 0, 850, "Depends on #600");
    range(c, 2);
    for n in 1..=candidates {
        run_with_pr(c, 10_000 + n, &format!("o{n}"), "review", naming(500 + n));
        let body = format!("Depends on #{} #{}", 100 + n, 500 + n);
        candidate(c, 2, n, 900 + n, &body);
    }
}

#[test]
fn design_only_dispatches_do_not_read_the_merges_again() {
    let cost = |merges, candidates: i64| {
        let mut l = ledger(|c| designs(c, merges, candidates));
        let steps = l.steps();
        // The tasks of range 1 were recorded as dispatched; each candidate adds one.
        assert_eq!(l.dispatched().len() as i64, 2 * candidates);
        steps as i64
    };
    let more = |merges| cost(merges, 8) - cost(merges, 4);
    let (short, long) = (more(5), more(10));
    assert!(
        long - short < short / 4 + 200,
        "four more design-only dispatches cost {short} steps, on twice the merges {long}"
    );
}
