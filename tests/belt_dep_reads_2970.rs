//! Issue 2970: with a range active, the belt reads the landings of its candidates' dependencies
//! again only when the ledger changed. The work is counted, not timed: SQLite's progress handler,
//! called at every step of its virtual machine, counts the steps of one pass of the belt.
//!
//! - With nothing changed, a pass costs the same on twice the merges, also with twice the
//!   candidates, in a full range and in one with a free place and every candidate held; and it
//!   takes no write lock.
//! - A first pass costs more on the longer history: its reads are run, not only compiled.
//! - A belt that keeps what it read and one that reads everything again each pass do the same
//!   after every change, and what they do is what is written here.

mod common;

use makiba::daemon::belt::{Belt, LANDING_RETRY_ENV};
use makiba::db::writer::StateWriter;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(120);

/// The folder of this file: the stand-in `gh`, the knowledge folder and the clones.
static PLACES: LazyLock<tempfile::TempDir> = LazyLock::new(|| {
    let dir = common::exe::private_folder("belt-dep-reads-2970-");
    for d in ["knowledge", "repos", "workers", "goals", "docs"] {
        std::fs::create_dir(dir.path().join(d)).unwrap();
    }
    common::exe::write(&dir.path().join("gh"), "#!/bin/sh\nexit 1\n");
    // SAFETY: every test of this file comes here first and waits until this is done.
    unsafe {
        std::env::set_var("MAKIBA_GH", dir.path().join("gh"));
        std::env::set_var("MAKIBA_KNOWLEDGE_DIR", dir.path().join("knowledge"));
        std::env::set_var("MAKIBA_REPOS_DIR", dir.path().join("repos"));
        std::env::set_var("MAKIBA_WORKERS_DIR", dir.path().join("workers"));
        std::env::set_var("MAKIBA_GOALS_DIR", dir.path().join("goals"));
        std::env::set_var("MAKIBA_DOCS_DIR", dir.path().join("docs"));
        std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "8");
        // No range is read again, and the clone check is tried at every pass.
        std::env::set_var("MAKIBA_RANGE_READ_INTERVAL_MS", "100000000");
        std::env::set_var(LANDING_RETRY_ENV, "1");
    }
    dir
});

/// What a ledger holds.
#[derive(Clone, Copy)]
struct Size {
    /// The finished runs, each with a merged pull request.
    runs: i64,
    /// The merges recorded of each finished run's earlier pull requests, besides its own.
    merges: i64,
    /// The ready candidates, each depending on one landed Issue and one open one.
    candidates: i64,
}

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

/// Run `id` of project `p` naming Issue `issue`, with pull request `id`.
fn run_with_pr(c: &Connection, id: i64, task: &str, status: &str, issue: i64) {
    c.execute(
        "INSERT INTO runs (id, task_id, project_id, pattern, title, status, issue_refs,
                           completed_at)
         VALUES (?1, ?2, 1, 'B', 't', ?3, ?4,
                 CASE WHEN ?3 = 'completed' THEN '2026-01-01T00:00:00.000Z' END)",
        params![id, task, status, json!([format!("p#{issue}")]).to_string()],
    )
    .unwrap();
    event(
        c,
        Some(id),
        "pr_opened",
        json!({"repo": "o/p", "pr": id, "head_oid": format!("h{id}")}),
    );
}

fn merged(c: &Connection, id: i64, commit: &str) {
    event(
        c,
        Some(id),
        "pr_merged",
        json!({"repo": "o/p", "pr": id, "merge_commit": commit}),
    );
}

fn landed(c: &Connection, id: i64, commit: &str) {
    event(
        c,
        Some(id),
        "landed_in_clone",
        json!({"merge_commit": commit}),
    );
}

/// The Issue of the finished run `n`, of the open run of candidate `n`, and of candidate `n`.
fn done(n: i64) -> i64 {
    100 + n
}
fn open(n: i64) -> i64 {
    500_000 + n
}
fn cand(n: i64) -> i64 {
    900_000 + n
}
/// The open run that names `open(n)`.
fn open_run(n: i64) -> i64 {
    10_000 + n
}

fn candidate(c: &Connection, range: i64, position: i64, issue: i64, body: &str) {
    c.execute(
        "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body, admitted)
         VALUES (?1, (SELECT max(id) FROM events WHERE kind = 'range_read'), ?2, ?3, 't', ?4, 1)",
        params![range, position, issue, body],
    )
    .unwrap();
}

/// A ledger with range 1 of project `p`, active, read and holding its candidates, `at_once`
/// places and one run of its own at work.
fn ledger(size: Size, at_once: i64) -> Ledger {
    LazyLock::force(&PLACES);
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    let c = w.conn();
    w.begin().unwrap();
    c.execute(
        "INSERT INTO ranges (id, project_id, at_once, budget_tasks, brief_head, proposed_by,
                             approved_at, status)
         VALUES (1, 1, ?1, 100, 'h', 'secretary', strftime('%Y-%m-%dT%H:%M:%fZ','now'), 'active')",
        [at_once],
    )
    .unwrap();
    for n in 1..=size.runs {
        run_with_pr(c, n, &format!("t{n}"), "completed", done(n));
        // Merges of pull requests the run had before: history, and no landing of its current one.
        for k in 1..=size.merges {
            event(
                c,
                Some(n),
                "pr_merged",
                json!({"repo": "o/p", "pr": 1_000_000 + k, "merge_commit": "old"}),
            );
        }
        merged(c, n, &format!("c{n}"));
        landed(c, n, &format!("c{n}"));
    }
    for n in 1..=size.candidates {
        run_with_pr(c, open_run(n), &format!("o{n}"), "review", open(n));
    }
    // The range's own run at work, which keeps it from ending.
    c.execute(
        "INSERT INTO runs (id, task_id, project_id, pattern, title, status, range_id)
         VALUES (20000, 'own', 1, 'B', 't', 'in_use', 1)",
        [],
    )
    .unwrap();
    event(c, None, "range_proposed", json!({"range_id": 1}));
    let approved = event(c, None, "range_approved", json!({"range_id": 1}));
    event(
        c,
        None,
        "range_read",
        json!({"range_id": 1, "complete": 1, "repo": "o/p", "through": 100_000_000,
               "activation": approved}),
    );
    for n in 1..=size.candidates {
        let body = format!("Depends on #{} #{}", done(n), open(n));
        candidate(c, 1, n, cand(n), &body);
    }
    w.commit().unwrap();
    Ledger {
        belt: Belt::from_env(PLACES.path().join("repos")),
        w,
        db,
        _dir: dir,
    }
}

impl Ledger {
    fn pass(&mut self) {
        self.belt.pass(&self.w).unwrap();
    }

    /// The steps of one pass.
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
        self.pass();
        self.w
            .conn_mut()
            .progress_handler(1, None::<fn() -> bool>)
            .unwrap();
        n.load(Ordering::Relaxed)
    }

    /// The tasks the belt dispatched, in order.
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

    /// Another connection on the ledger.
    fn other(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }
}

#[test]
fn a_pass_with_nothing_changed_costs_the_same_on_twice_the_merges_and_takes_no_write_lock() {
    for candidates in [4, 8] {
        for (at_once, scene) in [
            (1, "a full range"),
            (3, "a free place, every candidate held"),
        ] {
            let cost = |merges| {
                let size = Size {
                    runs: 40,
                    merges,
                    candidates,
                };
                let mut l = ledger(size, at_once);
                let cold = l.steps();
                l.pass();
                let warm = l.steps();
                assert_eq!(l.dispatched(), Vec::<String>::new(), "{scene}");
                (cold, warm, l)
            };
            let (cold, warm, mut short) = cost(5);
            let (cold_long, warm_long, _long) = cost(10);
            assert!(
                cold_long > cold,
                "{scene}: the first pass reads the merges: {cold} then {cold_long}"
            );
            assert_eq!(
                warm, warm_long,
                "{scene}, {candidates} candidates: twice the merges with nothing changed"
            );
            let mut holder = short.other();
            let held = holder
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .unwrap();
            short
                .belt
                .pass(&short.w)
                .unwrap_or_else(|e| panic!("{scene}: a pass wants the write lock: {e}"));
            drop(held);
        }
    }
}

/// After one commit the dependency reads read the merges once for all candidates: what twice the
/// candidates cost more does not grow with the merges.
#[test]
fn after_a_change_twice_the_candidates_do_not_read_the_merges_twice() {
    for (at_once, scene) in [
        (1, "a full range"),
        (3, "a free place, every candidate held"),
    ] {
        let cost = |merges, candidates| {
            let size = Size {
                runs: 40,
                merges,
                candidates,
            };
            let mut l = ledger(size, at_once);
            l.pass();
            l.pass();
            event(&l.other(), None, "message_sent", json!({}));
            l.steps()
        };
        let more = |merges| cost(merges, 8) as i64 - cost(merges, 4) as i64;
        let (short, long) = (more(5), more(10));
        // What a candidate costs by itself is small beside one read of the merges.
        assert!(
            long - short < short / 4 + 200,
            "{scene}: four more candidates cost {short} steps, on twice the merges {long}"
        );
    }
}

/// Make `git` run in `dir`.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// The pair of ledgers that are changed alike: the first keeps what its belt read, the second is
/// written by a third connection before every pass, which makes its belt read everything again.
struct Pair {
    kept: Ledger,
    fresh: Ledger,
}

impl Pair {
    fn new(size: Size, at_once: i64) -> Pair {
        let pair = Pair {
            kept: ledger(size, at_once),
            fresh: ledger(size, at_once),
        };
        pair.fresh
            .w
            .conn()
            .execute_batch("CREATE TABLE poke (n INTEGER); INSERT INTO poke VALUES (0);")
            .unwrap();
        pair
    }

    fn pass(&mut self) {
        self.fresh
            .other()
            .execute("UPDATE poke SET n = n + 1", [])
            .unwrap();
        self.fresh.pass();
        self.kept.pass();
    }

    /// Change both, by another connection or by the belt's own.
    fn change(&self, own: bool, f: impl Fn(&Connection)) {
        for l in [&self.kept, &self.fresh] {
            if own {
                f(l.w.conn());
            } else {
                f(&l.other());
            }
        }
    }

    /// Pass both until they dispatched `expected`, then once more: nothing else follows.
    fn expect(&mut self, expected: &[&str], after: &str) {
        let start = Instant::now();
        loop {
            self.pass();
            let (kept, fresh) = (self.kept.dispatched(), self.fresh.dispatched());
            if kept.len() >= expected.len() && fresh.len() >= expected.len() {
                break;
            }
            assert!(
                start.elapsed() < WAIT,
                "after {after}: kept {kept:?}, fresh {fresh:?}, expected {expected:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        self.pass();
        assert_eq!(self.fresh.dispatched(), expected, "fresh, after {after}");
        assert_eq!(self.kept.dispatched(), expected, "kept, after {after}");
    }
}

#[test]
fn what_is_kept_is_noticed_no_later_than_what_is_read_again() {
    let size = Size {
        runs: 8,
        merges: 1,
        candidates: 6,
    };
    for own in [false, true] {
        // Places for every candidate: each dispatches as soon as it is not held.
        let mut p = Pair::new(size, 20);
        p.expect(&[], "the start");

        // The open dependency of candidate 1 merges, and the clone is seen to hold it.
        p.change(own, |c| merged(c, open_run(1), "m1"));
        p.expect(&[], "a merge not seen in the clone");
        p.change(own, |c| landed(c, open_run(1), "m1"));
        p.expect(&["r1-900001"], "a landing");

        // A dependency of candidate 2 closes without a merge: nothing holds it.
        p.change(own, |c| {
            event(
                c,
                Some(open_run(2)),
                "pr_closed",
                json!({"repo": "o/p", "pr": open_run(2)}),
            );
        });
        p.expect(&["r1-900001", "r1-900002"], "a close without a merge");

        // Candidate 3's is closed and reopened before the belt looks, then given up.
        p.change(own, |c| {
            for kind in ["pr_closed", "pr_reopened"] {
                event(
                    c,
                    Some(open_run(3)),
                    kind,
                    json!({"repo": "o/p", "pr": open_run(3)}),
                );
            }
        });
        p.expect(&["r1-900001", "r1-900002"], "a reopened pull request");
        p.change(own, |c| {
            c.execute(
                "UPDATE runs SET status = 'abandoned' WHERE id = ?1",
                [open_run(3)],
            )
            .unwrap();
        });
        p.expect(&["r1-900001", "r1-900002", "r1-900003"], "an abandoned run");

        // Candidate 4's dependency is named by a second run with its own open pull request: the
        // first one's landing no longer suffices.
        p.change(own, |c| run_with_pr(c, 30_004, "second", "review", open(4)));
        p.change(own, |c| {
            merged(c, open_run(4), "m4");
            landed(c, open_run(4), "m4");
        });
        p.expect(
            &["r1-900001", "r1-900002", "r1-900003"],
            "a second run that names the dependency",
        );
        p.change(own, |c| {
            merged(c, 30_004, "m44");
            landed(c, 30_004, "m44");
        });
        p.expect(
            &["r1-900001", "r1-900002", "r1-900003", "r1-900004"],
            "its landing",
        );

        // A candidate admitted in between, and one skipped before its dependency lands.
        p.change(own, |c| {
            candidate(c, 1, 7, cand(7), &format!("Depends on #{}", done(1)));
        });
        let all = [
            "r1-900001",
            "r1-900002",
            "r1-900003",
            "r1-900004",
            "r1-900007",
        ];
        p.expect(&all, "an admitted candidate");
        p.change(own, |c| {
            event(
                c,
                None,
                "belt_skipped",
                json!({"range_id": 1, "issue": cand(5)}),
            );
            merged(c, open_run(5), "m5");
            landed(c, open_run(5), "m5");
        });
        p.expect(&all, "a skipped candidate");
    }
}

/// A dispatch for a design only makes the PR watch follow the runs that may land what it waits
/// for. A later range of the same fill that depends on the same Issue is held for one of them.
#[test]
fn a_run_followed_since_a_design_only_dispatch_holds_in_the_same_fill() {
    let size = Size {
        runs: 2,
        merges: 0,
        candidates: 1,
    };
    let mut p = Pair::new(size, 9);
    let waited = 700_000;
    p.change(false, |c| {
        // The range's task for the Issue, landed and in the clone.
        run_with_pr(c, 40_000, "r1-700000", "review", waited);
        c.execute("UPDATE runs SET range_id = 1 WHERE id = 40000", [])
            .unwrap();
        event(
            c,
            Some(40_000),
            "belt_dispatched",
            json!({"range_id": 1, "issue": waited, "task_id": "r1-700000"}),
        );
        merged(c, 40_000, "t");
        landed(c, 40_000, "t");
        // A one-off for the same Issue, finished long ago with its pull request open: followed
        // only once a design-only run waits for the Issue.
        run_with_pr(c, 40_001, "one-off", "completed", waited);
        let body = format!("Depends on #{waited}");
        candidate(c, 1, 2, waited + 1, &body);
        c.execute(
            "UPDATE range_candidates SET waits_json = ?1 WHERE issue = ?2",
            params![json!([waited]).to_string(), waited + 1],
        )
        .unwrap();
        c.execute(
            "INSERT INTO ranges (id, project_id, at_once, budget_tasks, brief_head, proposed_by,
                                 approved_at, status)
             VALUES (2, 1, 9, 100, 'h', 'secretary', strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                     'active')",
            [],
        )
        .unwrap();
        event(c, None, "range_proposed", json!({"range_id": 2}));
        let approved = event(c, None, "range_approved", json!({"range_id": 2}));
        event(
            c,
            None,
            "range_read",
            json!({"range_id": 2, "complete": 1, "repo": "o/p", "through": 100_000_000,
                   "activation": approved}),
        );
        candidate(c, 2, 1, waited + 2, &body);
    });
    p.expect(&["r1-700000", "r1-700001"], "a design-only dispatch");
}

/// The clone check of a merge the clone does not hold yet, and the clone catching up.
#[test]
fn a_clone_that_catches_up_is_noticed() {
    LazyLock::force(&PLACES);
    // A repository is made in the system's temporary folder, not under the build's.
    let repos = tempfile::tempdir().unwrap();
    let upstream = repos.path().join("upstream");
    std::fs::create_dir(&upstream).unwrap();
    git(&upstream, &["init", "-q", "-b", "main"]);
    git(&upstream, &["commit", "-q", "--allow-empty", "-m", "base"]);
    git(
        repos.path(),
        &["clone", "-q", upstream.to_str().unwrap(), "p"],
    );
    // The merge commit exists, and the base branch does not hold it yet.
    git(&upstream, &["checkout", "-q", "-b", "side"]);
    git(&upstream, &["commit", "-q", "--allow-empty", "-m", "merge"]);
    let commit = git(&upstream, &["rev-parse", "HEAD"]);
    git(&upstream, &["checkout", "-q", "main"]);

    let size = Size {
        runs: 2,
        merges: 0,
        candidates: 1,
    };
    let mut p = Pair::new(size, 5);
    for l in [&mut p.kept, &mut p.fresh] {
        l.belt = Belt::from_env(repos.path().to_path_buf());
    }
    p.expect(&[], "the start");
    p.change(false, |c| merged(c, open_run(1), &commit));
    for _ in 0..3 {
        p.expect(&[], "a merge the clone does not hold");
    }
    git(&upstream, &["merge", "-q", "--ff-only", "side"]);
    p.expect(&["r1-900001"], "a clone that holds the merge");
}
