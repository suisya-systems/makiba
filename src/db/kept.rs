//! Results of reads of the ledger, kept until the ledger changes (Issue 2562).
//!
//! makibad's loop asks the same questions of the history on every tick, about ten times a second,
//! while hardly anything is written. `StateWriter::kept` answers from memory while the ledger's
//! mark is the one the result was read at, so a kept result is what the query would answer now, not
//! what it answered a while ago. The mark is two numbers of SQLite's own:
//!
//! - `PRAGMA data_version` moves when another connection, of this process or another, committed;
//! - `total_changes` moves with every row this connection inserts, changes or deletes, by a trigger
//!   or a foreign key action too. It does not move back on a rollback.
//!
//! The mark is read before the query: a commit between the two only makes the result look older than
//! it is. Nothing is kept while this connection's transaction is a write, since a rollback would
//! leave the mark standing for rows that are gone. An error is not kept.
//!
//! What is read must be the ledger alone: a read that also depends on the clock, a file or a value
//! read earlier must not be given here, since none of them moves the mark. Results live in the
//! handle and end with it; nothing about them is written.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use rusqlite::{Connection, DEFAULT_NAME, TransactionState};

/// (`data_version`, `total_changes` less those of `unmarked`). It never comes back to an earlier
/// value.
type Mark = (i64, u64);

/// The kept results of one connection, all read at one mark.
#[derive(Default)]
pub(super) struct Kept {
    at: Cell<Option<Mark>>,
    results: RefCell<HashMap<String, Box<dyn Any + Send>>>,
    /// The rows changed by `unmarked`.
    unmarked: Cell<u64>,
}

impl Kept {
    /// The result kept under `key` while the ledger is as it was, else `read`'s.
    pub(super) fn get<T, E>(
        &self,
        c: &Connection,
        key: String,
        read: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E>
    where
        T: Clone + Send + 'static,
        E: From<rusqlite::Error>,
    {
        let mark = self.mark(c)?;
        if self.at.get() != Some(mark) {
            // No result of an earlier mark is ever good again.
            self.results.borrow_mut().clear();
            self.at.set(Some(mark));
        }
        let hit = self
            .results
            .borrow()
            .get(&key)
            .and_then(|v| v.downcast_ref::<T>().cloned());
        if let Some(v) = hit {
            return Ok(v);
        }
        let v = read()?;
        // `read` may itself have asked for a kept result, at a newer mark.
        if self.at.get() == Some(mark)
            && c.transaction_state(DEFAULT_NAME)? != TransactionState::Write
        {
            self.results.borrow_mut().insert(key, Box::new(v.clone()));
        }
        Ok(v)
    }

    /// Run the write `f` without moving the mark.
    pub(super) fn unmarked<T>(&self, c: &Connection, f: impl FnOnce() -> T) -> T {
        let before = c.total_changes();
        let out = f();
        let changed = c.total_changes() - before;
        self.unmarked.set(self.unmarked.get() + changed);
        out
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.results.borrow().len()
    }

    fn mark(&self, c: &Connection) -> rusqlite::Result<Mark> {
        let version = c
            .prepare_cached("PRAGMA data_version")?
            .query_row([], |r| r.get(0))?;
        Ok((version, c.total_changes() - self.unmarked.get()))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use crate::db::writer::StateWriter;
    use crate::db::{Error, Result};
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    use std::cell::Cell;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// For the module tests of a pass that `tests/idle_cost_2562.rs` cannot reach: `pass` is run
    /// twice on a ledger with 50 verified launches and twice on one with 100, each on a handle that
    /// has kept nothing. Cold, the longer one costs more steps of SQLite's virtual machine; warm,
    /// the same; and `dispatcher`, which the heartbeat writes, is not read.
    pub(crate) fn reads_launches_once(mut pass: impl FnMut(&StateWriter)) {
        let mut steps = |launches: i64| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("state.db");
            let mut w = StateWriter::open(&path).unwrap();
            w.conn()
                .execute(
                    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
                     INSERT INTO run_launch (role, spawn_id, agent, brief, worktree, stage)
                     SELECT 'secretary', 's' || i, 'fake', 'b', '/w', 'verified' FROM n",
                    [launches],
                )
                .unwrap();
            let (count, beats) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
            let (of, on) = (count.clone(), beats.clone());
            w.conn_mut()
                .progress_handler(
                    1,
                    Some(move || {
                        of.fetch_add(1, Ordering::Relaxed);
                        false
                    }),
                )
                .unwrap();
            w.conn_mut()
                .authorizer(Some(move |c: AuthContext<'_>| {
                    if let AuthAction::Read { table_name, .. } = c.action
                        && table_name == "dispatcher"
                    {
                        on.fetch_add(1, Ordering::Relaxed);
                    }
                    Authorization::Allow
                }))
                .unwrap();
            pass(&w);
            let cold = count.swap(0, Ordering::Relaxed);
            pass(&w);
            assert_eq!(beats.load(Ordering::Relaxed), 0, "dispatcher is read");
            (cold, count.load(Ordering::Relaxed))
        };
        let ((cold, warm), (cold_long, warm_long)) = (steps(50), steps(100));
        assert!(cold_long > cold, "cold: {cold} and {cold_long} steps");
        assert_eq!(warm, warm_long, "warm");
    }

    struct Scene {
        w: StateWriter,
        other: StateWriter,
        reads: Cell<u32>,
        _dir: tempfile::TempDir,
    }

    fn insert(w: &StateWriter) {
        w.conn()
            .execute(
                "INSERT INTO events (kind, actor, payload_json) VALUES ('worker_escalated', 'x', '{}')",
                [],
            )
            .unwrap();
    }

    impl Scene {
        fn new() -> Scene {
            let dir = tempfile::tempdir().unwrap();
            let path: PathBuf = dir.path().join("state.db");
            Scene {
                w: StateWriter::open(&path).unwrap(),
                other: StateWriter::open(&path).unwrap(),
                reads: Cell::new(0),
                _dir: dir,
            }
        }

        fn count(&self) -> i64 {
            self.reads.set(self.reads.get() + 1);
            self.w
                .conn()
                .query_row("SELECT count(*) FROM events", [], |r| r.get(0))
                .unwrap()
        }

        /// (the answer, how often the query ran for it)
        fn ask(&self) -> (i64, u32) {
            let before = self.reads.get();
            let n = self.w.kept("n", || Result::Ok(self.count())).unwrap();
            (n, self.reads.get() - before)
        }
    }

    #[test]
    fn a_result_is_kept_until_either_connection_writes() {
        let s = Scene::new();
        assert_eq!(s.ask(), (0, 1));
        assert_eq!(s.ask(), (0, 0));
        insert(&s.other);
        assert_eq!(s.ask(), (1, 1), "another connection's commit");
        assert_eq!(s.ask(), (1, 0));
        insert(&s.w);
        assert_eq!(s.ask(), (2, 1), "an own write");
        assert_eq!(s.ask(), (2, 0));
    }

    #[test]
    fn a_write_not_committed_or_rolled_back_elsewhere_changes_nothing() {
        let s = Scene::new();
        assert_eq!(s.ask(), (0, 1));
        s.other.begin().unwrap();
        insert(&s.other);
        assert_eq!(s.ask(), (0, 0));
        s.other.rollback().unwrap();
        assert_eq!(s.ask(), (0, 0));
    }

    #[test]
    fn a_commit_between_the_mark_and_the_query_is_read_again() {
        let s = Scene::new();
        let first = s.w.kept("n", || {
            insert(&s.other);
            Result::Ok(s.count())
        });
        assert_eq!(first.unwrap(), 1);
        assert_eq!(s.ask(), (1, 1));
        assert_eq!(s.ask(), (1, 0));
    }

    #[test]
    fn nothing_read_inside_a_write_transaction_outlives_its_rollback() {
        let s = Scene::new();
        assert_eq!(s.ask(), (0, 1));
        s.w.begin().unwrap();
        assert_eq!(s.ask(), (0, 0), "before a write a kept result is used");
        insert(&s.w);
        assert_eq!(s.ask(), (1, 1));
        assert_eq!(s.ask(), (1, 1), "and none is kept");
        s.w.rollback().unwrap();
        assert_eq!(s.ask(), (0, 1));
    }

    #[test]
    fn an_error_is_not_kept() {
        let s = Scene::new();
        let e: Result<i64> = s.w.kept("n", || Err(Error::InTransaction("a test")));
        assert!(e.is_err());
        assert_eq!(s.ask(), (0, 1));
    }

    #[test]
    fn a_result_goes_when_the_ledger_changes_whether_it_is_asked_for_or_not() {
        let s = Scene::new();
        for key in ["a", "b", "c"] {
            s.w.kept(key, || Result::Ok(0)).unwrap();
        }
        assert_eq!(s.w.kept_results(), 3);
        insert(&s.other);
        s.ask();
        assert_eq!(s.w.kept_results(), 1);
    }

    #[test]
    fn the_heartbeat_ends_no_result_and_hides_no_other_write() {
        let s = Scene::new();
        let beat = || {
            s.w.conn()
                .execute(
                    "INSERT INTO dispatcher (id, heartbeat_at) VALUES (1, 'x')
                     ON CONFLICT (id) DO UPDATE SET heartbeat_at = 'y'",
                    [],
                )
                .unwrap()
        };
        assert_eq!(s.ask(), (0, 1));
        assert_eq!(s.w.unmarked(beat), 1);
        assert_eq!(s.ask(), (0, 0));
        insert(&s.w);
        s.w.unmarked(beat);
        assert_eq!(s.ask(), (1, 1), "a write before the heartbeat");
        s.w.unmarked(beat);
        insert(&s.other);
        assert_eq!(s.ask(), (2, 1), "another connection's write after it");
    }
}
