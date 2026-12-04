//! The full-suite grant (Issue 667, lines S-1 and S-2 of docs/design/lines.md): one run at a time
//! may run the project's full suite. A worker asks through the door's verb `suite`; makibad grants
//! it when no run holds it, and otherwise names the holder.
//!
//! A run holds the grant
//!
//! - (a) from the ledger: its newest `suite_granted`, until its worker's next `done` or `blocked`
//!   report, a `suite_released`, or the run turning `completed`, `abandoned` or `failed` (a
//!   failed run's worker is gone);
//! - (b) while a `cargo` or `cargo-nextest` process lives in its worktree, read from `/proc`,
//!   whatever the run's status (a closed run's terminal is torn down after its status changes): a
//!   suite started under a grant holds it until the suite ends.
//!
//! The grant of (a) is what the door and makibad's pass write as a marker
//! (`prepare::suite_markers`), which the worker's hook `full-suite` reads.
//!
//! A run refused while another holds the grant waits in a first-come queue (Issue 749, line S-20,
//! `queued`); when no run holds it, the door and makibad's pass hand it to the first queued run
//! (`door::suite_hand_off`).

use rusqlite::{Connection, OptionalExtension};
use std::path::{Path, PathBuf};

/// The marker folder under `<state>/git-hooks`: one file per task holding the grant (a).
pub const SUITE_GRANT: &str = "suite-grant";

/// The marker folder of the organization whose state folder is `state`:
/// `<state>/git-hooks/suite-grant`, where `prepare::hooks_dir` puts the hooks path.
pub fn marker_dir(state: &Path) -> PathBuf {
    state.join("git-hooks").join(SUITE_GRANT)
}

/// Writes the marker of `task`'s grant `event` in `dir` at once, so that the worker's hook does
/// not wait for makibad's next pass; the pass makes the folder agree with the ledger again.
pub fn write_marker(dir: &Path, task: &str, event: i64) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(task), format!("{event}\n"))
}

/// Removes the marker of `task` from `dir` at once, if it is there.
pub fn remove_marker(dir: &Path, task: &str) -> std::io::Result<()> {
    match std::fs::remove_file(dir.join(task)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Removes the marker of `task` in the state folder of `w`'s database, after a write that ended
/// its grant was committed (Issue 1104). A failure is logged, not returned: the ledger holds the
/// grant, and makibad's next pass (`prepare::suite_markers`) repairs the folder.
pub(crate) fn remove_marker_of(w: &crate::db::StateWriter, task: &str) {
    let file: rusqlite::Result<String> = w.conn().query_row(
        "SELECT file FROM pragma_database_list WHERE name = 'main'",
        [],
        |r| r.get(0),
    );
    let done = match file {
        Ok(f) => match Path::new(&f).parent() {
            Some(state) => remove_marker(&marker_dir(state), task),
            None => return,
        },
        Err(e) => Err(std::io::Error::other(e)),
    };
    if let Err(e) = done {
        eprintln!("makibad: the full-suite marker of {task}: {e}");
    }
}

/// The markers made to agree with the committed ledger after a write that may have changed a
/// grant was committed (Issue 1244): the door's `suite`, `report` and `close` of `task`, and
/// makibad's hand-off to `task`. The marker of every run that holds the grant is written, and
/// `task`'s is removed when it holds none; a rolled-back verb reaches none of this, so its
/// markers stay as the ledger has them. The ledger is read under the write lock (an IMMEDIATE
/// transaction, read only, then rolled back), so that a write of makibad's loop comes wholly
/// before or after (Issue 727). A failure is logged, not returned: the ledger holds the grant,
/// and makibad's next pass (`prepare::suite_markers`) repairs the folder.
pub(crate) fn markers_agree(w: &crate::db::StateWriter, task: &str) {
    if let Err(e) = w.begin_as(&format!("suite markers after {task}")) {
        eprintln!("makibad: the full-suite markers after {task}: the write lock: {e}");
        return;
    }
    let r = markers_agree_locked(w.conn(), task);
    let _ = w.rollback();
    if let Err(e) = r {
        eprintln!("makibad: the full-suite markers after {task}: {e}");
    }
}

fn markers_agree_locked(conn: &Connection, task: &str) -> Result<(), String> {
    let file: String = conn
        .query_row(
            "SELECT file FROM pragma_database_list WHERE name = 'main'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    let Some(state) = Path::new(&file).parent() else {
        return Ok(());
    };
    let dir = marker_dir(state);
    let holders = granted(conn).map_err(|e| format!("the grants: {e}"))?;
    // The ended grant's marker goes first, and every marker is tried: a write that fails (a full
    // disk) leaves no ended grant allowed, nor another holder's marker unwritten.
    let mut failed = Vec::new();
    if !holders.iter().any(|h| h.task == task)
        && let Err(e) = remove_marker(&dir, task)
    {
        failed.push(format!("{task}: {e}"));
    }
    for h in &holders {
        let want = format!("{}\n", h.event);
        if std::fs::read_to_string(dir.join(&h.task)).ok().as_deref() != Some(want.as_str())
            && let Err(e) = write_marker(&dir, &h.task, h.event)
        {
            failed.push(format!("{}: {e}", h.task));
        }
    }
    match failed.is_empty() {
        true => Ok(()),
        false => Err(failed.join("; ")),
    }
}

/// The programs whose process in a worktree is a suite that runs there.
pub const SUITE_PROGRAMS: &[&str] = &["cargo", "cargo-nextest"];

/// A run that holds the grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    pub task: String,
    /// The id of its newest `suite_granted`, or 0 when it has none.
    pub event: i64,
    /// When that grant was made, or empty.
    pub since: String,
    /// True: held from the ledger (a); false: held by a suite that runs in its worktree (b).
    pub granted: bool,
}

/// The holders from the ledger (a), newest grant first.
pub fn granted(conn: &Connection) -> rusqlite::Result<Vec<Holder>> {
    let mut q = conn.prepare(
        "SELECT r.task_id, e.id, e.occurred_at
           FROM runs r
           JOIN events e ON e.id = (SELECT max(g.id) FROM events g
                                     WHERE g.run_id = r.id AND g.kind = 'suite_granted')
          WHERE r.status NOT IN ('completed', 'abandoned', 'failed')
            AND NOT EXISTS (
                SELECT 1 FROM events x
                 WHERE x.run_id = r.id AND x.id > e.id
                   AND (x.kind = 'suite_released'
                        OR (x.kind = 'worker_reported'
                            AND json_extract(x.payload_json, '$.state') IN ('done', 'blocked'))))
          ORDER BY e.id DESC",
    )?;
    q.query_map([], |r| {
        Ok(Holder {
            task: r.get(0)?,
            event: r.get(1)?,
            since: r.get(2)?,
            granted: true,
        })
    })?
    .collect()
}

/// Every holder: those of the ledger (a), then the runs not held under (a), whatever their status
/// (a closed run's terminal is torn down after its status changes), in whose worktree a suite
/// runs (b).
pub fn holders(conn: &Connection) -> rusqlite::Result<Vec<Holder>> {
    let mut all = granted(conn)?;
    let cwds = suite_cwds();
    if cwds.is_empty() {
        return Ok(all);
    }
    let mut q = conn.prepare(
        "SELECT r.task_id,
                (SELECT max(g.id) FROM events g WHERE g.run_id = r.id AND g.kind = 'suite_granted'),
                (SELECT l.worktree FROM run_launch l WHERE l.run_id = r.id ORDER BY l.id DESC LIMIT 1)
           FROM runs r
          ORDER BY r.id",
    )?;
    let rows: Vec<(String, Option<i64>, Option<String>)> = q
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (task, event, worktree) in rows {
        if all.iter().any(|h| h.task == task) {
            continue;
        }
        let Some(worktree) = worktree.filter(|w| !w.is_empty()) else {
            continue;
        };
        if !runs_in(&cwds, Path::new(&worktree)) {
            continue;
        }
        let since = match event {
            Some(id) => conn
                .query_row("SELECT occurred_at FROM events WHERE id = ?1", [id], |r| {
                    r.get(0)
                })
                .optional()?
                .unwrap_or_default(),
            None => String::new(),
        };
        all.push(Holder {
            task,
            event: event.unwrap_or(0),
            since,
            granted: false,
        });
    }
    Ok(all)
}

/// Whether a process of `SUITE_PROGRAMS` has its working folder in `folder` (or below it), read
/// from `/proc`. An entry that cannot be read is skipped; no `/proc`, or a folder that does not
/// exist, gives false.
pub fn running(folder: &Path) -> bool {
    runs_in(&suite_cwds(), folder)
}

/// Whether one of `cwds` is `folder` or below it; a folder that does not exist holds none.
fn runs_in(cwds: &[PathBuf], folder: &Path) -> bool {
    std::fs::canonicalize(folder).is_ok_and(|f| cwds.iter().any(|c| c.starts_with(&f)))
}

/// The working folders of the processes of `SUITE_PROGRAMS`, read from `/proc` once. An entry
/// that cannot be read is skipped; no `/proc` gives none.
fn suite_cwds() -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .bytes()
                .all(|b| b.is_ascii_digit())
        })
        .filter_map(|e| {
            let dir = e.path();
            let comm = std::fs::read_to_string(dir.join("comm")).ok()?;
            SUITE_PROGRAMS
                .contains(&comm.trim())
                .then(|| std::fs::read_link(dir.join("cwd")).ok())?
        })
        .collect()
}

/// The answer to a worker's ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    /// No run holds the grant: it is the asker's now.
    Grant,
    /// The asker holds it already (a).
    Held(Holder),
    /// Another run holds it.
    Refused(Holder),
}

/// What an ask of `task` gets.
pub fn ask(conn: &Connection, task: &str) -> rusqlite::Result<Ask> {
    let all = holders(conn)?;
    if let Some(other) = all.iter().find(|h| h.task != task) {
        return Ok(Ask::Refused(other.clone()));
    }
    Ok(
        match all.into_iter().find(|h| h.task == task && h.granted) {
            Some(own) => Ask::Held(own),
            None => Ask::Grant,
        },
    )
}

/// The grant (a) `task` holds, if it holds one.
pub fn granted_to(conn: &Connection, task: &str) -> rusqlite::Result<Option<Holder>> {
    Ok(granted(conn)?.into_iter().find(|h| h.task == task))
}

/// The queue of the grant (Issue 749, line S-20): the runs not `completed`, `abandoned` or
/// `failed` with a `suite_refused` newer than their newest `suite_granted` and `suite_released`,
/// first come first, by the oldest such refusal. A second ask of a queued run keeps its place; its
/// own done or blocked report keeps it too; a grant, a release or the run's close takes it out.
pub fn queued(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut q = conn.prepare(
        "SELECT task_id FROM (
            SELECT r.task_id AS task_id,
                   (SELECT min(q.id) FROM events q
                     WHERE q.run_id = r.id AND q.kind = 'suite_refused'
                       AND q.id > coalesce((SELECT max(x.id) FROM events x
                                             WHERE x.run_id = r.id
                                               AND x.kind IN ('suite_granted', 'suite_released')),
                                           0)) AS since
              FROM runs r
             WHERE r.status NOT IN ('completed', 'abandoned', 'failed'))
          WHERE since IS NOT NULL
          ORDER BY since",
    )?;
    q.query_map([], |r| r.get(0))?.collect()
}

/// The place of `task` in the queue (1 first), if it is queued.
pub fn place(conn: &Connection, task: &str) -> rusqlite::Result<Option<usize>> {
    Ok(queued(conn)?.iter().position(|t| t == task).map(|i| i + 1))
}

/// The first queued run, when no run holds the grant (a or b): the run to hand it to. The queue
/// is read first, so that `/proc` is read only while a run waits.
pub fn next(conn: &Connection) -> rusqlite::Result<Option<String>> {
    let Some(first) = queued(conn)?.into_iter().next() else {
        return Ok(None);
    };
    Ok(holders(conn)?.is_empty().then_some(first))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_with_no_suite_or_that_does_not_exist_is_not_running() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!running(dir.path()));
        assert!(!running(&dir.path().join("missing")));
    }
}
