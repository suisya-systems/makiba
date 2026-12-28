//! Results of reads of the ledger, kept until the ledger changes (Issue 2562).
//!
//! makibad's loop asks the same questions of the history on every tick, about ten times a second,
//! while hardly anything is written. `StateWriter::kept` answers from memory while the ledger's
//! mark is the one the result was read at, so a kept result is what the query would answer now, not
//! what it answered a while ago. The mark is three numbers of SQLite's own:
//!
//! - `PRAGMA schema_version` moves with a table, index or trigger made, renamed or dropped, which
//!   this connection's other two do not see;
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
//!
//! A read may depend on the time in one form (`StateWriter::kept_until`, Issue 2962): the time is
//! read once, before it, and given to all its queries, none of which reads the clock (`'now'`) for
//! itself, and it says until when time alone changes nothing in it. Its result is good from the
//! first time up to the second, so the clock going back before the first ends it too, and whatever
//! the clock does while it is read changes nothing.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, DEFAULT_NAME, TransactionState};

/// (`schema_version`, `data_version`, `total_changes` less those of `unmarked`). It comes back to an
/// earlier value only by the rollback of a schema change, inside which nothing is kept.
type Mark = (i64, i64, u64);

/// The wall clock in milliseconds since 1970, as SQLite's `'now'` reads it.
pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// A result, and the times it is good at while the mark stands.
struct Entry {
    value: Box<dyn Any + Send>,
    good: Range<i64>,
}

/// The kept results of one connection, all read at one mark.
#[derive(Default)]
pub(super) struct Kept {
    at: Cell<Option<Mark>>,
    results: RefCell<HashMap<String, Entry>>,
    /// The rows changed by `unmarked`.
    unmarked: Cell<u64>,
    /// The time a test sets in place of the wall clock's.
    #[cfg(test)]
    pub(super) clock: Cell<Option<i64>>,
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
        self.get_good(c, 0, key, || Ok((read()?, i64::MIN..i64::MAX)))
    }

    /// As `get`, for a read of the ledger at the time `now`: it says, with its result, before
    /// which time that stays the same (`i64::MAX`: for good).
    pub(super) fn get_until<T, E>(
        &self,
        c: &Connection,
        now: i64,
        key: String,
        read: impl FnOnce() -> Result<(T, i64), E>,
    ) -> Result<T, E>
    where
        T: Clone + Send + 'static,
        E: From<rusqlite::Error>,
    {
        self.get_good(c, now, key, || {
            let (v, until) = read()?;
            Ok((v, now..until))
        })
    }

    fn get_good<T, E>(
        &self,
        c: &Connection,
        now: i64,
        key: String,
        read: impl FnOnce() -> Result<(T, Range<i64>), E>,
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
            .filter(|r| r.good.contains(&now))
            .and_then(|r| r.value.downcast_ref::<T>().cloned());
        if let Some(v) = hit {
            return Ok(v);
        }
        let (v, good) = read()?;
        // `read` may itself have asked for a kept result, at a newer mark.
        if self.at.get() == Some(mark)
            && c.transaction_state(DEFAULT_NAME)? != TransactionState::Write
        {
            let value = Box::new(v.clone());
            self.results.borrow_mut().insert(key, Entry { value, good });
        }
        Ok(v)
    }

    pub(super) fn now(&self) -> i64 {
        #[cfg(test)]
        if let Some(at) = self.clock.get() {
            return at;
        }
        now_ms()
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
        let version = |pragma| c.prepare_cached(pragma)?.query_row([], |r| r.get(0));
        Ok((
            version("PRAGMA schema_version")?,
            version("PRAGMA data_version")?,
            c.total_changes() - self.unmarked.get(),
        ))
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
    /// has kept nothing. Cold and warm, the longer one costs the same steps of SQLite's virtual
    /// machine; the launches are read cold and not warm; and `dispatcher`, which the heartbeat
    /// writes, is not read.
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
            let count = Arc::new(AtomicU64::new(0));
            let of = count.clone();
            w.conn_mut()
                .progress_handler(
                    1,
                    Some(move || {
                        of.fetch_add(1, Ordering::Relaxed);
                        false
                    }),
                )
                .unwrap();
            // The steps of one call, and whether it reads the launches. A new authorizer makes
            // SQLite compile every statement again before it first runs, a cached one too, so a
            // call that reads a table is seen.
            let mut call = || {
                let (beats, launches) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
                let (on, seen) = (beats.clone(), launches.clone());
                w.conn_mut()
                    .authorizer(Some(move |c: AuthContext<'_>| {
                        if let AuthAction::Read { table_name, .. } = c.action {
                            match table_name {
                                "dispatcher" => on.fetch_add(1, Ordering::Relaxed),
                                "run_launch" => seen.fetch_add(1, Ordering::Relaxed),
                                _ => 0,
                            };
                        }
                        Authorization::Allow
                    }))
                    .unwrap();
                count.store(0, Ordering::Relaxed);
                pass(&w);
                assert_eq!(beats.load(Ordering::Relaxed), 0, "dispatcher is read");
                (
                    count.load(Ordering::Relaxed),
                    launches.load(Ordering::Relaxed) > 0,
                )
            };
            let ((cold, first), (warm, second)) = (call(), call());
            assert!(first, "the launches are not read");
            assert!(!second, "the launches are read again");
            (cold, warm)
        };
        let ((cold, warm), (cold_long, warm_long)) = (steps(50), steps(100));
        assert_eq!(cold, cold_long, "cold");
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
    fn a_table_renamed_and_made_again_is_read_again() {
        let s = Scene::new();
        s.w.conn()
            .execute_batch("CREATE TABLE t (a); INSERT INTO t VALUES (1)")
            .unwrap();
        let count = || -> Result<i64> {
            s.w.kept("t", || {
                Ok(s.w
                    .conn()
                    .query_row("SELECT count(*) FROM t", [], |r| r.get(0))?)
            })
        };
        assert_eq!(count().unwrap(), 1);
        s.w.conn()
            .execute_batch("ALTER TABLE t RENAME TO old; CREATE TABLE t (a)")
            .unwrap();
        assert_eq!(count().unwrap(), 0);
    }

    #[test]
    fn a_read_transaction_keeps_to_its_snapshot_and_its_end_shows_the_commit() {
        let s = Scene::new();
        s.w.conn().execute_batch("BEGIN DEFERRED").unwrap();
        assert_eq!(s.ask(), (0, 1));
        insert(&s.other);
        assert_eq!(s.ask(), (0, 0), "what the query would answer here too");
        assert_eq!(s.count(), 0);
        s.w.conn().execute_batch("COMMIT").unwrap();
        assert_eq!(s.ask(), (1, 1));
    }

    #[test]
    fn a_read_around_a_newer_one_is_not_kept_at_the_newer_ones_mark() {
        let s = Scene::new();
        let outer =
            s.w.kept("outer", || {
                let old = s.count();
                insert(&s.other);
                assert_eq!(s.ask(), (1, 1));
                Result::Ok(old)
            })
            .unwrap();
        assert_eq!(outer, 0);
        assert_eq!(s.ask(), (1, 0), "the inner one is kept");
        let again = s.w.kept("outer", || Result::Ok(s.count())).unwrap();
        assert_eq!(again, 1, "the outer one is read again");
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

    /// How often a read good until 200 ran when asked at `at`.
    fn ask_at(s: &Scene, at: i64) -> u32 {
        let before = s.reads.get();
        s.w.kept_until(at, "until", || Result::Ok((s.count(), 200)))
            .unwrap();
        s.reads.get() - before
    }

    #[test]
    fn a_result_of_the_clock_is_good_from_its_read_until_the_time_it_names() {
        let s = Scene::new();
        for (at, reads) in [(100, 1), (100, 0), (199, 0), (200, 1), (200, 1), (150, 1)] {
            assert_eq!(ask_at(&s, at), reads, "at {at}");
        }
        assert_eq!(ask_at(&s, 149), 1, "a clock set back before the read");
        assert_eq!(ask_at(&s, 150), 0);
        insert(&s.other);
        assert_eq!(ask_at(&s, 150), 1, "a commit");
    }

    #[test]
    fn a_time_that_comes_ends_no_other_result() {
        let s = Scene::new();
        ask_at(&s, 100);
        assert_eq!(s.ask(), (0, 1));
        assert_eq!(ask_at(&s, 200), 1);
        assert_eq!(s.ask(), (0, 0));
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
