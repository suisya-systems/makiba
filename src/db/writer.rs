//! The writes to `state.db` (carried from claude-org-ja `writer.py`).
//!
//! Every mutation is one SQL statement or a few. A write made outside `begin`/`transaction` is
//! committed by SQLite at once. `None` in an option means "the caller did not supply this": an
//! update never clears a column by omission (use `Patch::Clear` where clearing is allowed).

use std::cell::Cell;
use std::panic::Location;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde_json::Value;

use super::{Result, Row, migrate, queries};

const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ','now')";

/// A hold of the write lock this long or longer is logged with its call site (Issue 561).
const SLOW_HOLD: Duration = Duration::from_secs(1);

/// A write handle on a migrated `state.db`.
///
/// Every write transaction it opens is timed from its `BEGIN IMMEDIATE` to its end (commit,
/// rollback, or the handle dropped): a hold of `SLOW_HOLD` or more is logged as
/// `state.db: the write lock was held {secs:.1} s by {site}`, the site being the caller's
/// `file:line`, or `<label> (<file>:<line>)` from `begin_as`. The log is stderr unless
/// `with_hold_log` gives another; the time lives only in this handle, not in the ledger.
pub struct StateWriter {
    conn: Connection,
    /// The open transaction's start and site; `None` in autocommit.
    hold: Cell<Option<Hold>>,
    /// An autocommit write is being timed by `write`, so a helper it calls is not timed again.
    timing: Cell<bool>,
    hold_log: Box<dyn Fn(&str) + Send>,
    /// The path `open` was given; `None` for a handle made from a connection.
    opened: Option<PathBuf>,
    /// Results of reads, good until the ledger changes (Issue 2562).
    kept: super::kept::Kept,
}

struct Hold {
    since: Instant,
    site: String,
}

fn site(at: &Location<'_>) -> String {
    format!("{}:{}", at.file(), at.line())
}

/// SQLite refused a statement because another connection holds the write lock, or committed
/// since this transaction began reading (`SQLITE_BUSY` and its extended codes).
fn busy(e: &rusqlite::Error) -> bool {
    e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy)
}

/// Rolls a transaction back when dropped inside one: on an error, and on a panic that unwinds past it.
struct RollbackOnDrop<'a>(&'a StateWriter);

impl Drop for RollbackOnDrop<'_> {
    fn drop(&mut self) {
        let _ = self.0.rollback();
    }
}

impl Drop for StateWriter {
    /// A transaction still open is rolled back (as closing the connection would), and its hold
    /// ends here. A ROLLBACK that fails leaves the transaction open (SQLite rolled nothing back),
    /// so the connection closed after this ends it: its hold ends here too (Issue 904).
    fn drop(&mut self) {
        let _ = self.rollback();
        self.log_hold();
    }
}

/// A column of the one `org_sessions` row.
#[derive(Clone, Copy, Debug)]
pub enum SessionField {
    Status,
    StartedAt,
    UpdatedAt,
    SuspendedAt,
    ResumedAt,
    Objective,
    ResumeInstructions,
    DispatcherPaneId,
    DispatcherPeerId,
    CuratorPaneId,
    CuratorPeerId,
}

impl SessionField {
    fn column(self) -> &'static str {
        match self {
            SessionField::Status => "status",
            SessionField::StartedAt => "started_at",
            SessionField::UpdatedAt => "updated_at",
            SessionField::SuspendedAt => "suspended_at",
            SessionField::ResumedAt => "resumed_at",
            SessionField::Objective => "objective",
            SessionField::ResumeInstructions => "resume_instructions",
            SessionField::DispatcherPaneId => "dispatcher_pane_id",
            SessionField::DispatcherPeerId => "dispatcher_peer_id",
            SessionField::CuratorPaneId => "curator_pane_id",
            SessionField::CuratorPeerId => "curator_peer_id",
        }
    }
}

/// What to write to a session column: a value, or NULL.
#[derive(Clone, Debug)]
pub enum Patch {
    Set(String),
    Clear,
}

/// A worker folder to register. Only the fields given are written when the folder is already known.
#[derive(Default)]
pub struct WorkerDir<'a> {
    pub abs_path: &'a str,
    pub layout: Option<&'a str>,
    pub is_git_repo: Option<bool>,
    pub is_worktree: Option<bool>,
    pub origin_url: Option<&'a str>,
    pub current_branch: Option<&'a str>,
    pub size_mb: Option<f64>,
    pub lifecycle: Option<&'a str>,
}

/// A run to create or update, keyed by `task_id`. Only the fields given are written on update.
#[derive(Default)]
pub struct RunUpsert<'a> {
    pub task_id: &'a str,
    pub project_slug: &'a str,
    pub pattern: Option<&'a str>,
    pub title: Option<&'a str>,
    pub status: Option<&'a str>,
    pub branch: Option<&'a str>,
    pub pr_url: Option<&'a str>,
    pub pr_state: Option<&'a str>,
    pub issue_refs: Option<&'a [&'a str]>,
    pub verification: Option<&'a str>,
    pub worker_dir_abs_path: Option<&'a str>,
    pub commit_short: Option<&'a str>,
    pub commit_full: Option<&'a str>,
    pub outcome_note: Option<&'a str>,
    pub workstream_slug: Option<&'a str>,
}

/// An event to append. The run, project and workstream are looked up from the names given.
#[derive(Default)]
pub struct NewEvent<'a> {
    pub kind: &'a str,
    pub actor: Option<&'a str>,
    pub payload: Option<&'a Value>,
    pub occurred_at: Option<&'a str>,
    pub run_task_id: Option<&'a str>,
    pub project_slug: Option<&'a str>,
    pub workstream_slug: Option<&'a str>,
}

/// Append an event that names only its kind, actor, run and payload (Issue 2224): the row
/// `append_event` writes for a `NewEvent` with just those fields. A free function, not a method,
/// so that tests/sql_names_writers.rs follows each call's `kind` to the kinds `src/spec.rs` lists.
#[track_caller]
pub fn write_event(
    w: &StateWriter,
    kind: &str,
    actor: &str,
    task: Option<&str>,
    payload: &Value,
) -> Result<i64> {
    w.append_event(&NewEvent {
        kind,
        actor: Some(actor),
        payload: Some(payload),
        run_task_id: task,
        ..Default::default()
    })
}

/// The `SET` clause of an update built from the fields that were supplied.
#[derive(Default)]
struct Sets {
    cols: Vec<String>,
    vals: Vec<Sql>,
}

impl Sets {
    fn put(&mut self, col: &str, val: impl Into<Sql>) {
        self.cols.push(format!("{col} = ?"));
        self.vals.push(val.into());
    }

    fn maybe(&mut self, col: &str, val: Option<&str>) {
        if let Some(v) = val {
            self.put(col, v.to_string());
        }
    }
}

fn id_of(conn: &Connection, sql: &str, p: impl rusqlite::Params) -> Result<Option<i64>> {
    Ok(conn.query_row(sql, p, |r| r.get(0)).optional()?)
}

impl StateWriter {
    /// Take a connection and bring its database to v4. Fails if it is inside a transaction.
    pub fn new(mut conn: Connection) -> Result<Self> {
        migrate(&mut conn)?;
        super::configure(&conn)?;
        Ok(StateWriter {
            conn,
            hold: Cell::new(None),
            timing: Cell::new(false),
            hold_log: Box::new(|line| eprintln!("{line}")),
            opened: None,
            kept: Default::default(),
        })
    }

    /// `read`'s result, kept under `key` until the ledger changes (`src/db/kept.rs`, Issue 2562).
    /// `read` reads the ledger alone, never the clock, a file or a value read earlier; `key` names
    /// the read and every argument it takes.
    pub(crate) fn kept<T, E>(
        &self,
        key: impl Into<String>,
        read: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E>
    where
        T: Clone + Send + 'static,
        E: From<rusqlite::Error>,
    {
        self.kept.get(&self.conn, key.into(), read)
    }

    /// As `kept`, for a read that also depends on the time (Issue 2962): `now`, from `now_ms`,
    /// which every query of `read` takes in place of `'now'`. `read` says with its result before
    /// which time, the ledger unchanged, it would read the same again (`i64::MAX`: always). The
    /// result is good from `now` to that time; a clock set back before `now` reads again.
    pub(crate) fn kept_until<T, E>(
        &self,
        now: i64,
        key: impl Into<String>,
        read: impl FnOnce() -> std::result::Result<(T, i64), E>,
    ) -> std::result::Result<T, E>
    where
        T: Clone + Send + 'static,
        E: From<rusqlite::Error>,
    {
        self.kept.get_until(&self.conn, now, key.into(), read)
    }

    /// The wall clock for `kept_until`, in milliseconds since 1970.
    pub(crate) fn now_ms(&self) -> i64 {
        self.kept.now()
    }

    /// Run the write `f` so that it ends no kept result. For the heartbeat alone: it changes
    /// `dispatcher`, which no kept read reads (`tests/idle_cost_2562.rs` holds that).
    pub(crate) fn unmarked<T>(&self, f: impl FnOnce() -> T) -> T {
        self.kept.unmarked(&self.conn, f)
    }

    /// Let `now_ms` give `at` in place of the wall clock.
    #[cfg(test)]
    pub(crate) fn set_now_ms(&self, at: i64) {
        self.kept.clock.set(Some(at));
    }

    /// How many results are kept.
    #[cfg(test)]
    pub(super) fn kept_results(&self) -> usize {
        self.kept.len()
    }

    /// The same handle, logging its slow holds to `log` instead of stderr (a test reads them).
    pub fn with_hold_log(mut self, log: impl Fn(&str) + Send + 'static) -> Self {
        self.hold_log = Box::new(log);
        self
    }

    /// Write `line` where this handle logs its slow holds (makibad's stderr, or `with_hold_log`'s).
    pub(crate) fn log(&self, line: &str) {
        (self.hold_log)(line);
    }

    /// Open (or create) the database at `path`, migrated.
    pub fn open(path: &Path) -> Result<Self> {
        let mut w = Self::new(super::open(path)?)?;
        w.opened = Some(path.to_path_buf());
        Ok(w)
    }

    /// The path `open` was given, links as they were (SQLite's own name resolves them).
    pub(crate) fn opened(&self) -> Option<&Path> {
        self.opened.as_deref()
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    /// The connection, for what rusqlite only sets on `&mut` (a test's busy handler or commit hook).
    pub fn conn_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    /// Run the autocommit write `f`, timed from before its first statement, the wait for the
    /// write lock included (Issue 625): one of `SLOW_HOLD` or more, failed or not, is logged as
    /// `state.db: a write took {secs:.1} s at {file}:{line}`, the caller's site. Inside a
    /// transaction, or inside a write already timed, `f` only runs: that time is already counted.
    /// The error is `f`'s own, so a bare statement on `conn()` keeps its error (Issue 904).
    #[track_caller]
    pub(crate) fn write<T, E>(
        &self,
        f: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        if !self.conn.is_autocommit() || self.timing.get() {
            return f();
        }
        let at = Location::caller();
        struct Timing<'a>(&'a Cell<bool>);
        impl Drop for Timing<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        self.timing.set(true);
        let _timing = Timing(&self.timing);
        let since = Instant::now();
        let out = f();
        let took = since.elapsed();
        if took >= SLOW_HOLD {
            (self.hold_log)(&format!(
                "state.db: a write took {:.1} s at {}",
                took.as_secs_f64(),
                site(at)
            ));
        }
        out
    }

    // ---- transactions -------------------------------------------------------------------

    /// Open a transaction. A no-op when one is already open.
    ///
    /// `IMMEDIATE` takes the write lock first, waiting the busy timeout for it. A deferred one that
    /// reads, then writes, holds a WAL snapshot when it asks for the lock, and SQLite then answers
    /// `database is locked` at once, without waiting (Issue 181).
    #[track_caller]
    pub fn begin(&self) -> Result<()> {
        if self.conn.is_autocommit() {
            self.open_at(site(Location::caller()))?;
        }
        Ok(())
    }

    /// As `begin`, with `label` in the site its hold is logged with. It opens a transaction and
    /// never joins one: with one already open it is refused with `InTransaction`.
    #[track_caller]
    pub fn begin_as(&self, label: &str) -> Result<()> {
        if !self.conn.is_autocommit() {
            return Err(super::Error::InTransaction("begin_as"));
        }
        self.open_at(format!("{label} ({})", site(Location::caller())))
    }

    fn open_at(&self, site: String) -> Result<()> {
        // A transaction SQLite ended by itself left its hold behind: that hold ends now.
        self.end_hold();
        // The wait for the lock is timed apart from the hold (Issue 625), failed or not.
        let asked = Instant::now();
        let begun = self.conn.execute_batch("BEGIN IMMEDIATE");
        let waited = asked.elapsed();
        if waited >= SLOW_HOLD {
            (self.hold_log)(&format!(
                "state.db: waited {:.1} s for the write lock at {site}",
                waited.as_secs_f64(),
            ));
        }
        begun?;
        self.hold.set(Some(Hold {
            since: Instant::now(),
            site,
        }));
        Ok(())
    }

    /// The hold is over once the connection is back in autocommit; a slow one is logged.
    fn end_hold(&self) {
        if !self.conn.is_autocommit() {
            return;
        }
        self.log_hold();
    }

    /// End the hold, whatever the connection's state, logging a slow one.
    fn log_hold(&self) {
        if let Some(h) = self.hold.take() {
            let held = h.since.elapsed();
            if held >= SLOW_HOLD {
                (self.hold_log)(&format!(
                    "state.db: the write lock was held {:.1} s by {}",
                    held.as_secs_f64(),
                    h.site
                ));
            }
        }
    }

    /// Commit the open transaction. A COMMIT that fails and leaves the connection in autocommit
    /// (SQLite rolled it back) still ends and logs its hold (Issue 625).
    pub fn commit(&self) -> Result<()> {
        let done = if self.conn.is_autocommit() {
            Ok(())
        } else {
            self.conn.execute_batch("COMMIT")
        };
        self.end_hold();
        Ok(done?)
    }

    /// Roll back the open transaction. With none open it only ends the hold a transaction SQLite
    /// rolled back by itself left.
    pub fn rollback(&self) -> Result<()> {
        if !self.conn.is_autocommit() {
            self.conn.execute_batch("ROLLBACK")?;
        }
        self.end_hold();
        Ok(())
    }

    /// Run `f` in a transaction: commit if it returns `Ok`, roll back if it returns `Err` or panics.
    /// Inside a transaction already open, `f` joins it and whoever opened it commits or rolls back.
    #[track_caller]
    pub fn transaction<T>(&self, f: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        if !self.conn.is_autocommit() {
            return f(self);
        }
        self.open_at(site(Location::caller()))?;
        let _rollback = RollbackOnDrop(self);
        let out = f(self)?;
        self.commit()?;
        Ok(out)
    }

    /// As `transaction`, taking the write lock only when `f` writes (Issue 578): a pass that
    /// often has nothing to write does not ask for the lock on every tick.
    ///
    /// Inside a transaction already open, `f` joins it. Otherwise `f` first runs in a deferred
    /// transaction, whose reads take no lock. When it returns `Ok` and wrote nothing (the
    /// connection never became a write transaction, a write that changed no row included), that
    /// transaction ends and nothing was locked. When it wrote, or a write was refused because
    /// another connection holds the lock or committed since this one began reading (SQLite then
    /// answers busy at once, without the busy timeout: Issue 181), it is rolled back and `f`
    /// runs again in `transaction` (`BEGIN IMMEDIATE`, timed as every write transaction is), so
    /// what it writes is written as before. `f` may thus run twice: it must change nothing but
    /// the database. The attempt thrown away held the lock from its first write to its rollback;
    /// one of `SLOW_HOLD` or more is logged with its site, timed from its begin (an upper bound).
    #[track_caller]
    pub fn transaction_read_first<T>(&self, mut f: impl FnMut(&Self) -> Result<T>) -> Result<T> {
        if !self.conn.is_autocommit() {
            return f(self);
        }
        let at = site(Location::caller());
        // A transaction SQLite ended by itself left its hold behind: that hold ends now.
        self.end_hold();
        self.conn.execute_batch("BEGIN DEFERRED")?;
        let since = Instant::now();
        {
            let _rollback = RollbackOnDrop(self);
            let out = f(self);
            let wrote = !self.conn.is_autocommit()
                && self.conn.transaction_state(None::<&str>)? == rusqlite::TransactionState::Write;
            match out {
                Ok(v) if !wrote => {
                    if !self.conn.is_autocommit() {
                        self.conn.execute_batch("COMMIT")?;
                    }
                    return Ok(v);
                }
                Err(crate::db::Error::Sqlite(e)) if !busy(&e) => {
                    return Err(crate::db::Error::Sqlite(e));
                }
                Err(e @ crate::db::Error::InTransaction(_)) => return Err(e),
                // It wrote, or a write was refused busy: rolled back as `_rollback` drops.
                _ => {}
            }
        }
        let held = since.elapsed();
        if held >= SLOW_HOLD {
            (self.hold_log)(&format!(
                "state.db: the write lock was held {:.1} s by {at} (read first, from its begin)",
                held.as_secs_f64(),
            ));
        }
        self.open_at(at)?;
        let _rollback = RollbackOnDrop(self);
        let out = f(self)?;
        self.commit()?;
        Ok(out)
    }

    // ---- the session row ----------------------------------------------------------------

    /// Write the given columns of the session row. With none given it only stamps `last_writer_at`.
    #[track_caller]
    pub fn update_session(&self, fields: &[(SessionField, Patch)]) -> Result<()> {
        self.write(|| {
            let mut sets = Sets::default();
            for (field, patch) in fields {
                match patch {
                    Patch::Set(v) => sets.put(field.column(), v.clone()),
                    Patch::Clear => sets.put(field.column(), Sql::Null),
                }
            }
            sets.cols.push(format!("last_writer_at = {NOW}"));
            self.conn.execute(
                &format!(
                    "UPDATE org_sessions SET {} WHERE id = 1",
                    sets.cols.join(", ")
                ),
                params_from_iter(sets.vals),
            )?;
            Ok(())
        })
    }

    pub fn get_session(&self) -> Result<Option<Row>> {
        queries::get_session(&self.conn)
    }

    // ---- worker folders -----------------------------------------------------------------

    /// Insert a worker folder, or update the fields given of one already registered. Returns its id.
    #[track_caller]
    pub fn register_worker_dir(&self, d: &WorkerDir) -> Result<i64> {
        self.write(|| {
            let existing = id_of(
                &self.conn,
                "SELECT id FROM worker_dirs WHERE abs_path = ?1",
                [d.abs_path],
            )?;
            let Some(id) = existing else {
                self.conn.execute(
                    "INSERT INTO worker_dirs (abs_path, layout, is_git_repo, is_worktree, origin_url, \
                     current_branch, size_mb, lifecycle) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        d.abs_path,
                        d.layout.unwrap_or("flat"),
                        d.is_git_repo.unwrap_or(false),
                        d.is_worktree.unwrap_or(false),
                        d.origin_url,
                        d.current_branch,
                        d.size_mb,
                        d.lifecycle.unwrap_or("active"),
                    ],
                )?;
                return Ok(self.conn.last_insert_rowid());
            };
            let mut sets = Sets::default();
            sets.maybe("layout", d.layout);
            if let Some(b) = d.is_git_repo {
                sets.put("is_git_repo", b);
            }
            if let Some(b) = d.is_worktree {
                sets.put("is_worktree", b);
            }
            sets.maybe("origin_url", d.origin_url);
            sets.maybe("current_branch", d.current_branch);
            if let Some(mb) = d.size_mb {
                sets.put("size_mb", mb);
            }
            sets.maybe("lifecycle", d.lifecycle);
            sets.cols.push(format!("last_seen_at = {NOW}"));
            sets.vals.push(Sql::from(d.abs_path.to_string()));
            self.conn.execute(
                &format!(
                    "UPDATE worker_dirs SET {} WHERE abs_path = ?",
                    sets.cols.join(", ")
                ),
                params_from_iter(sets.vals),
            )?;
            Ok(id)
        })
    }

    /// Move a worker folder to another lifecycle (`active`, `scratch`, `archived`, `delete_pending`).
    #[track_caller]
    pub fn update_worker_dir_lifecycle(&self, abs_path: &str, lifecycle: &str) -> Result<()> {
        self.write(|| {
            self.conn.execute(
                &format!(
                    "UPDATE worker_dirs SET lifecycle = ?1, last_seen_at = {NOW} WHERE abs_path = ?2"
                ),
                [lifecycle, abs_path],
            )?;
            Ok(())
        })
    }

    /// Delete a worker folder's row. Runs keep their history (`runs.worker_dir_id` becomes NULL).
    #[track_caller]
    pub fn remove_worker_dir(&self, abs_path: &str) -> Result<()> {
        self.write(|| {
            self.conn
                .execute("DELETE FROM worker_dirs WHERE abs_path = ?1", [abs_path])?;
            Ok(())
        })
    }

    // ---- projects and runs --------------------------------------------------------------

    /// The id of the project `slug`, created if it is new (named after its slug unless a name is given).
    /// A name or URL given replaces the stored one; one not given leaves it.
    #[track_caller]
    pub fn ensure_project(
        &self,
        slug: &str,
        display_name: Option<&str>,
        origin_url: Option<&str>,
    ) -> Result<i64> {
        self.write(|| {
            self.conn.execute(
                "INSERT INTO projects (slug, display_name, origin_url) VALUES (?1, COALESCE(?2, ?1), ?3) \
                 ON CONFLICT(slug) DO UPDATE SET \
                   display_name = COALESCE(?2, projects.display_name), \
                   origin_url = COALESCE(?3, projects.origin_url)",
                params![slug, display_name, origin_url],
            )?;
            Ok(self
                .conn
                .query_row("SELECT id FROM projects WHERE slug = ?1", [slug], |r| {
                    r.get(0)
                })?)
        })
    }

    /// Insert a run, or update the fields given of the one with this `task_id`. Returns `runs.id`.
    /// A worker folder or workstream that is named but not found is written as NULL.
    #[track_caller]
    pub fn upsert_run(&self, r: &RunUpsert) -> Result<i64> {
        self.write(|| {
            let project_id = self.ensure_project(r.project_slug, None, None)?;
            let existing = id_of(
                &self.conn,
                "SELECT id FROM runs WHERE task_id = ?1",
                [r.task_id],
            )?;
            let worker_dir_id = match r.worker_dir_abs_path {
                Some(p) => Some(id_of(
                    &self.conn,
                    "SELECT id FROM worker_dirs WHERE abs_path = ?1",
                    [p],
                )?),
                None => None,
            };
            let workstream_id = match r.workstream_slug {
                Some(s) => Some(id_of(
                    &self.conn,
                    "SELECT id FROM workstreams WHERE project_id = ?1 AND slug = ?2",
                    params![project_id, s],
                )?),
                None => None,
            };
            let issue_refs = r
                .issue_refs
                .map(|v| serde_json::to_string(v).expect("strings serialize"));

            let Some(id) = existing else {
                self.conn.execute(
                    "INSERT INTO runs (task_id, project_id, workstream_id, pattern, title, status, \
                     branch, pr_url, pr_state, issue_refs, verification, worker_dir_id, commit_short, \
                     commit_full, outcome_note) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                    params![
                        r.task_id,
                        project_id,
                        workstream_id.flatten(),
                        r.pattern.unwrap_or("B"),
                        r.title.unwrap_or(r.task_id),
                        r.status.unwrap_or("in_use"),
                        r.branch,
                        r.pr_url,
                        r.pr_state,
                        issue_refs,
                        r.verification.unwrap_or("standard"),
                        worker_dir_id.flatten(),
                        r.commit_short,
                        r.commit_full,
                        r.outcome_note,
                    ],
                )?;
                return Ok(self.conn.last_insert_rowid());
            };
            let mut sets = Sets::default();
            sets.put("project_id", project_id);
            sets.maybe("pattern", r.pattern);
            sets.maybe("title", r.title);
            sets.maybe("status", r.status);
            sets.maybe("branch", r.branch);
            sets.maybe("pr_url", r.pr_url);
            sets.maybe("pr_state", r.pr_state);
            sets.maybe("verification", r.verification);
            sets.maybe("commit_short", r.commit_short);
            sets.maybe("commit_full", r.commit_full);
            sets.maybe("outcome_note", r.outcome_note);
            if let Some(j) = issue_refs {
                sets.put("issue_refs", j);
            }
            if let Some(w) = worker_dir_id {
                sets.put("worker_dir_id", w);
            }
            if let Some(w) = workstream_id {
                sets.put("workstream_id", w);
            }
            sets.vals.push(Sql::from(r.task_id.to_string()));
            self.conn.execute(
                &format!("UPDATE runs SET {} WHERE task_id = ?", sets.cols.join(", ")),
                params_from_iter(sets.vals),
            )?;
            Ok(id)
        })
    }

    /// Set a run's status. `completed_at` and `outcome_note` are kept when not given.
    /// Returns whether a run with this `task_id` exists.
    #[track_caller]
    pub fn update_run_status(
        &self,
        task_id: &str,
        status: &str,
        completed_at: Option<&str>,
        outcome_note: Option<&str>,
    ) -> Result<bool> {
        self.write(|| {
            let n = self.conn.execute(
                "UPDATE runs SET status = ?1, completed_at = COALESCE(?2, completed_at), \
                 outcome_note = COALESCE(?3, outcome_note) WHERE task_id = ?4",
                params![status, completed_at, outcome_note, task_id],
            )?;
            Ok(n > 0)
        })
    }

    // ---- events -------------------------------------------------------------------------

    /// Append one event and return its id. The payload is stored as JSON with sorted keys.
    #[track_caller]
    pub fn append_event(&self, e: &NewEvent) -> Result<i64> {
        self.write(|| {
            let (mut run_id, mut project_id, mut workstream_id) = (None, None, None);
            if let Some(t) = e.run_task_id.filter(|t| !t.is_empty()) {
                let row = self
                    .conn
                    .query_row(
                        "SELECT id, project_id, workstream_id FROM runs WHERE task_id = ?1",
                        [t],
                        |r| <(i64, i64, Option<i64>)>::try_from(r),
                    )
                    .optional()?;
                if let Some((r, p, w)) = row {
                    (run_id, project_id, workstream_id) = (Some(r), Some(p), w);
                }
            }
            if let (Some(s), None) = (e.project_slug.filter(|s| !s.is_empty()), project_id) {
                project_id = id_of(&self.conn, "SELECT id FROM projects WHERE slug = ?1", [s])?;
            }
            if let (Some(s), None, Some(p)) = (
                e.workstream_slug.filter(|s| !s.is_empty()),
                workstream_id,
                project_id,
            ) {
                workstream_id = id_of(
                    &self.conn,
                    "SELECT id FROM workstreams WHERE project_id = ?1 AND slug = ?2",
                    params![p, s],
                )?;
            }
            let payload = match e.payload {
                Some(v) => serde_json::to_string(v).expect("a JSON value serializes"),
                None => "{}".to_string(),
            };
            let at = e.occurred_at.filter(|a| !a.is_empty());
            self.conn.execute(
                &format!(
                    "INSERT INTO events (occurred_at, actor, kind, run_id, workstream_id, project_id, \
                     payload_json) VALUES (COALESCE(?1, {NOW}), ?2, ?3, ?4, ?5, ?6, ?7)"
                ),
                params![
                    at,
                    e.actor,
                    e.kind,
                    run_id,
                    workstream_id,
                    project_id,
                    payload
                ],
            )?;
            Ok(self.conn.last_insert_rowid())
        })
    }

    // ---- the delivery ledger ------------------------------------------------------------
    //
    // `events` is the record; `event_deliveries` says whether each event reached a recipient.
    // `UNIQUE (source_event_id, recipient)` is the idempotency key, so a lost push can never leave an
    // event undelivered without a trace. Only `delivered` is terminal; `failed` is retried.

    /// Events of the given kinds not yet `delivered` to `recipient`, oldest first, each with its
    /// ledger `attempt` count (0 if never attempted).
    ///
    /// `since` is a floor on `occurred_at` that keeps pre-ledger history out. It only gates events never
    /// attempted: one that already has a ledger row is returned whatever its age, so a delivery that keeps
    /// failing is retried without end.
    pub fn pending_deliveries(
        &self,
        recipient: &str,
        kinds: &[&str],
        since: Option<&str>,
        limit: Option<i64>,
    ) -> Result<Vec<Row>> {
        if kinds.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; kinds.len()].join(",");
        let mut vals: Vec<Sql> = vec![recipient.to_string().into()];
        vals.extend(kinds.iter().map(|k| Sql::from(k.to_string())));
        vals.push(recipient.to_string().into());
        let mut sql = format!(
            "SELECT e.id AS id, e.kind AS kind, e.occurred_at AS occurred_at, \
             e.payload_json AS payload_json, COALESCE(d.attempt, 0) AS attempt \
             FROM events e \
             LEFT JOIN event_deliveries d ON d.source_event_id = e.id AND d.recipient = ? \
             WHERE e.kind IN ({marks}) \
               AND NOT EXISTS (SELECT 1 FROM event_deliveries dd \
                               WHERE dd.source_event_id = e.id AND dd.recipient = ? \
                                 AND dd.status = 'delivered') "
        );
        if let Some(s) = since {
            sql.push_str("AND (e.occurred_at >= ? OR d.id IS NOT NULL) ");
            vals.push(s.to_string().into());
        }
        sql.push_str("ORDER BY e.id ASC");
        if let Some(n) = limit {
            sql.push_str(" LIMIT ?");
            vals.push(n.into());
        }
        super::query_rows(&self.conn, &sql, params_from_iter(vals))
    }

    /// Record that a relay of the event is being attempted, before the send, and return the attempt
    /// number. The first call creates the row as `pending`; later calls count up. A `delivered` row
    /// keeps its status.
    #[track_caller]
    pub fn begin_delivery_attempt(&self, source_event_id: i64, recipient: &str) -> Result<i64> {
        self.write(|| {
            self.conn.execute(
                &format!(
                    "INSERT INTO event_deliveries (source_event_id, recipient, status, attempt, \
                     first_attempt_at, last_attempt_at) VALUES (?1, ?2, 'pending', 1, {NOW}, {NOW}) \
                     ON CONFLICT(source_event_id, recipient) DO UPDATE SET \
                       attempt = attempt + 1, last_attempt_at = {NOW}"
                ),
                params![source_event_id, recipient],
            )?;
            Ok(self.conn.query_row(
                "SELECT attempt FROM event_deliveries WHERE source_event_id = ?1 AND recipient = ?2",
                params![source_event_id, recipient],
                |r| r.get(0),
            )?)
        })
    }

    /// Mark the event delivered to `recipient`, after a confirmed send. Creates the row if no attempt
    /// was recorded, and is harmless to repeat.
    #[track_caller]
    pub fn mark_delivered(&self, source_event_id: i64, recipient: &str) -> Result<()> {
        self.write(|| {
            self.conn.execute(
                &format!(
                    "INSERT INTO event_deliveries (source_event_id, recipient, status, attempt, \
                     first_attempt_at, last_attempt_at, delivered_at) \
                     VALUES (?1, ?2, 'delivered', 1, {NOW}, {NOW}, {NOW}) \
                     ON CONFLICT(source_event_id, recipient) DO UPDATE SET \
                       status = 'delivered', delivered_at = {NOW}, last_attempt_at = {NOW}"
                ),
                params![source_event_id, recipient],
            )?;
            Ok(())
        })
    }

    /// Record a failed delivery, to be retried. A row already `delivered` stays delivered.
    #[track_caller]
    pub fn mark_delivery_failed(
        &self,
        source_event_id: i64,
        recipient: &str,
        error: &str,
    ) -> Result<()> {
        self.write(|| {
            self.conn.execute(
                &format!(
                    "INSERT INTO event_deliveries (source_event_id, recipient, status, attempt, \
                     first_attempt_at, last_attempt_at, last_error) \
                     VALUES (?1, ?2, 'failed', 1, {NOW}, {NOW}, ?3) \
                     ON CONFLICT(source_event_id, recipient) DO UPDATE SET \
                       status = CASE WHEN status = 'delivered' THEN 'delivered' ELSE 'failed' END, \
                       last_error = excluded.last_error, last_attempt_at = {NOW}"
                ),
                params![source_event_id, recipient, error],
            )?;
            Ok(())
        })
    }

    /// Record that a push of the event to `recipient` was accepted, after the send: the attempt
    /// goes up and `last_attempt_at` is now. A crash before this call leaves the row at its old
    /// `attempt`, so the message is pushed again. The status is not touched.
    #[track_caller]
    pub fn record_push(&self, source_event_id: i64, recipient: &str) -> Result<()> {
        self.write(|| {
            self.conn.execute(
                &format!(
                    "INSERT INTO event_deliveries (source_event_id, recipient, status, attempt, \
                     first_attempt_at, last_attempt_at) VALUES (?1, ?2, 'pending', 1, {NOW}, {NOW}) \
                     ON CONFLICT(source_event_id, recipient) DO UPDATE SET \
                       attempt = attempt + 1, last_attempt_at = {NOW}, \
                       first_attempt_at = COALESCE(first_attempt_at, {NOW})"
                ),
                params![source_event_id, recipient],
            )?;
            Ok(())
        })
    }

    /// A `pending` row becomes `delivered` on a confirmation. `last_attempt_at` stays the push time.
    #[track_caller]
    pub fn confirm_push(&self, source_event_id: i64, recipient: &str) -> Result<()> {
        self.write(|| {
            self.conn.execute(
                &format!(
                    "UPDATE event_deliveries SET status = 'delivered', delivered_at = {NOW} \
                     WHERE source_event_id = ?1 AND recipient = ?2 AND status = 'pending'"
                ),
                params![source_event_id, recipient],
            )?;
            Ok(())
        })
    }
}
