//! Issue 2782: three passes makibad makes on every tick read what is open out of a history that
//! only grows. Their work is counted, not timed: SQLite's progress handler, called at every step
//! of its virtual machine, counts the steps of one pass.
//!
//! - Events of kinds a pass does not read cost it nothing, whichever run they are of.
//! - Twice the finished runs cost it at most in step (the kinds it reads are each read once), and
//!   not each finished run times all the others.
//!
//! One pull request is open throughout. The programs the passes would call are not there, and no
//! wait ends, so a pass starts no merge.

use makiba::base::stub::Stub;
use makiba::daemon::auto_merge::AutoMerge;
use makiba::daemon::door::Door;
use makiba::daemon::merge::Merge;
use makiba::daemon::prwatch::PrWatch;
use makiba::db::writer::StateWriter;
use rusqlite::params;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Once};
use std::time::Duration;

/// The finished runs of the short history.
const RUNS: i64 = 200;

/// A kind none of the three passes reads.
const UNREAD: &str = "worker_spawn_failed";

struct Ledger {
    w: StateWriter,
    path: PathBuf,
    _dir: tempfile::TempDir,
}

impl Ledger {
    /// A ledger with one open run, its pull request registered, and `finished` finished runs.
    fn new(finished: i64) -> Self {
        static ENV: Once = Once::new();
        ENV.call_once(|| {
            // SAFETY: every test of this file waits here before it starts a thread or reads the
            // environment.
            unsafe {
                std::env::set_var("MAKIBA_GH", "/usr/bin/false");
                std::env::set_var("MAKIBA_REPOS_DIR", "/nowhere");
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let w = StateWriter::open(&path).unwrap();
        w.conn()
            .execute(
                "INSERT INTO projects (id, slug, display_name) VALUES (1, 'p', 'p')",
                [],
            )
            .unwrap();
        let l = Ledger { w, path, _dir: dir };
        l.w.conn().execute_batch("BEGIN").unwrap();
        for n in 1..=finished {
            l.finished(n);
        }
        l.run(finished + 1, "in_use", None);
        l.event(finished + 1, "pr_opened", json!({"head_oid": "h"}));
        // One event of the kind of `unread` in every ledger: a read of the kind before it in the
        // index ends at it, a step later than at the index's end.
        l.event(finished + 1, UNREAD, json!({}));
        l.w.conn().execute_batch("COMMIT").unwrap();
        l
    }

    fn run(&self, n: i64, status: &str, done: Option<&str>) {
        self.w
            .conn()
            .execute(
                "INSERT INTO runs (id, task_id, project_id, pattern, title, status, completed_at)
                 VALUES (?1, 't' || ?1, 1, 'B', 't', ?2, ?3)",
                params![n, status, done],
            )
            .unwrap();
    }

    /// An event of run `n` that names its pull request, `o/p#n`, besides the fields of `more`.
    fn event(&self, n: i64, kind: &str, more: Value) -> i64 {
        let mut payload = json!({"repo": "o/p", "pr": n, "task_id": format!("t{n}")});
        for (k, v) in more.as_object().unwrap() {
            payload[k] = v.clone();
        }
        self.w
            .conn()
            .execute(
                "INSERT INTO events (kind, actor, run_id, payload_json) VALUES (?1, 'makibad', ?2, ?3)",
                params![kind, n, payload.to_string()],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    /// Run `n`, finished long ago. Of each four, three landed: makibad asked for the merge itself
    /// and recorded it, attempted it with an outcome, and took the pull request out of the queue
    /// once. The pull request of the fourth was closed, and nothing was attempted for it.
    fn finished(&self, n: i64) {
        self.run(n, "completed", Some("2026-01-05T00:00:00Z"));
        self.event(n, "pr_opened", json!({"head_oid": "h"}));
        if n % 4 == 0 {
            self.event(n, "pr_closed", json!({}));
            return;
        }
        self.w
            .conn()
            .execute(
                "INSERT INTO commands (actor, verb, idem, status, args_json)
                 VALUES ('makibad', 'merge', 'auto-merge:' || ?1, 'done', '{}')",
                [n],
            )
            .unwrap();
        let command = self.w.conn().last_insert_rowid();
        self.event(n, "merge_auto_requested", json!({"command": command}));
        let attempt = self.event(n, "merge_attempted", json!({"head": "h"}));
        self.event(n, "merge_enqueued", json!({"attempt": attempt}));
        let request = self.event(n, "queue_dequeue_requested", json!({"attempt": attempt}));
        self.event(n, "queue_dequeue_ended", json!({"request": request}));
        self.event(
            n,
            "merge_dequeued",
            json!({"why": "unmergeable", "attempt": attempt}),
        );
        self.event(n, "pr_merged", json!({"merge_commit": "c"}));
    }

    /// Ten more events of every finished run that no pass reads.
    fn unread(self) -> Self {
        self.w.conn().execute_batch("BEGIN").unwrap();
        for n in 1..=RUNS {
            for _ in 0..10 {
                self.event(n, UNREAD, json!({}));
            }
        }
        self.w.conn().execute_batch("COMMIT").unwrap();
        self
    }

    /// The steps of SQLite's virtual machine in `f`.
    fn steps(mut self, f: impl FnOnce(&StateWriter, PathBuf)) -> u64 {
        let count = Arc::new(AtomicU64::new(0));
        let of = count.clone();
        self.w
            .conn_mut()
            .progress_handler(
                1,
                Some(move || {
                    of.fetch_add(1, Ordering::Relaxed);
                    false
                }),
            )
            .unwrap();
        f(&self.w, self.path.clone());
        count.load(Ordering::Relaxed)
    }
}

/// `pass` on the short history, on it with events the pass does not read, and on one twice as
/// long.
fn holds(pass: fn(&StateWriter, PathBuf)) {
    let short = Ledger::new(RUNS).steps(pass);
    let unread = Ledger::new(RUNS).unread().steps(pass);
    let long = Ledger::new(2 * RUNS).steps(pass);
    println!("steps: {short}, with events it does not read {unread}, twice the runs {long}");
    assert_eq!(
        short, unread,
        "events of finished runs the pass does not read cost it steps"
    );
    assert!(
        2 * long <= 5 * short,
        "twice the finished runs cost {long} steps, more than 2.5 times the {short}"
    );
}

#[test]
fn the_pr_watch_does_not_search_the_history_of_each_finished_run() {
    holds(|w, _| PrWatch::from_env().pass(w).unwrap());
}

#[test]
fn the_merge_pass_does_not_search_all_outcomes_for_each_attempt() {
    holds(|w, _| Merge::new().pass(w).unwrap());
}

#[test]
fn the_auto_merge_pass_does_not_search_all_records_for_each_request() {
    holds(|w, path| {
        let own = StateWriter::open(&path).unwrap();
        let door = Door::new(own, Arc::new(Stub::new()), "claude_code".into());
        // A wait that does not end: no request starts.
        AutoMerge::new(Arc::new(door), Duration::from_secs(1 << 40))
            .pass(w)
            .unwrap();
    });
}
