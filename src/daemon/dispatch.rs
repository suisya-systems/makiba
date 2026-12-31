//! Taking queued runs within capacity (Issue M3-1): the secretary asks, the dispatcher decides
//! when there is room.
//!
//! Each pass takes `queued` runs oldest `dispatched_at` first while the runs `in_use` (and those
//! in `review` with their fix due, Issue 654) plus the launches not yet `verified` or `failed`
//! are fewer than `max_concurrent_workers`. A run is taken
//! by one `run_taken` event naming its `task_id` and the `spawn_id` of its newest `run_launch`
//! row, which is `planned`. Nothing else changes here: the steps that move that row on (the
//! worktree, the settings, the launch, M3-2 to M3-6) start from a `run_taken` event, and until
//! they do the taken launch keeps counting against capacity.

use crate::db::Result;
use crate::db::writer::{StateWriter, write_event};
use serde_json::json;

/// The default of `max_concurrent_workers`.
pub const DEFAULT_CAPACITY: usize = 4;
/// Where the organization setting is read from while the person has set none.
pub const CAPACITY_ENV: &str = "MAKIBA_MAX_CONCURRENT_WORKERS";

/// `max_concurrent_workers`: the variable when it holds a number, otherwise the default.
pub fn capacity_from_env() -> usize {
    std::env::var(CAPACITY_ENV)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(DEFAULT_CAPACITY)
}

/// A number the person may set (Issue 1740): digits only, from 1.
pub fn capacity_value(value: &str) -> Option<usize> {
    let n: u32 = value.parse().ok()?;
    (n >= 1 && value.bytes().all(|b| b.is_ascii_digit())).then_some(n as usize)
}

/// The number the person set with `config set max_concurrent_workers`, if any. Read at each use,
/// so it holds with no restart.
pub(super) fn stored_capacity(c: &rusqlite::Connection) -> rusqlite::Result<Option<usize>> {
    let stored = super::language::get(c, "", super::settings::CAPACITY_KEY)?;
    Ok(stored.and_then(|v| capacity_value(&v)))
}

/// `max_concurrent_workers`: the person's number, otherwise [`capacity_from_env`].
pub(super) fn capacity(c: &rusqlite::Connection) -> rusqlite::Result<usize> {
    Ok(stored_capacity(c)?.unwrap_or_else(capacity_from_env))
}

/// A launch of `l` has been taken: its `run_taken` event exists.
const TAKEN: &str = "EXISTS (SELECT 1 FROM events e WHERE e.kind = 'run_taken'
                      AND json_valid(e.payload_json)
                      AND json_extract(e.payload_json, '$.spawn_id') = +l.spawn_id)";

/// The runs counted against `max_concurrent_workers`: `in_use`, `review` with its fix due
/// (`belt::FIX_DUE`, Issue 654), or `queued` / `suspended` with a taken launch not yet `verified`
/// or `failed`; not a run that waits only for the person (an escalated pending entry, belt.md
/// 4.1).
pub fn busy(w: &StateWriter) -> Result<usize> {
    Ok(busy_in(w.conn())?)
}

/// `busy` on a connection, for the read surface (Issue 613).
pub(super) fn busy_in(c: &rusqlite::Connection) -> rusqlite::Result<usize> {
    // A run counts once, however it is counted. Only a run still `queued` or `in_use` can be
    // waiting on a launch (ponytail: a launch left open on a run that ended is not counted).
    // A run of a triage lane is on top of `max_concurrent_workers` (Issue 1430): not counted.
    let n: i64 = c.query_row(
        &format!(
            "SELECT count(*) FROM runs r WHERE {} AND NOT {}",
            at_work_sql(),
            super::belt::lane_run_sql("r")
        ),
        [],
        |r| r.get(0),
    )?;
    Ok(n as usize)
}

/// SQL: the run `r` is at work, as `busy` counts it: `in_use`, in `review` with its fix due, or
/// `queued` / `suspended` with a taken launch not yet `verified` or `failed`; and not waiting.
fn at_work_sql() -> String {
    format!(
        "((r.status = 'in_use' OR {}
           OR (r.status IN ('queued', 'suspended')
           AND EXISTS (SELECT 1 FROM run_launch l WHERE l.run_id = r.id
                       AND l.stage NOT IN ('verified', 'failed') AND {TAKEN})))
          AND NOT {})",
        super::belt::FIX_DUE,
        super::belt::WAITING
    )
}

/// Whether the lane run `run` may be taken now (Issue 1430): its project's lane runs at work,
/// of every lane range of the project (ended ones too), are fewer than its range's `at_once`. The
/// belt checked the lane's count at the dispatch; a run that waited for the person since and was
/// answered counts again, and is not launched beside the task that took its place.
fn lane_has_room(c: &rusqlite::Connection, run: i64) -> rusqlite::Result<bool> {
    c.query_row(
        &format!(
            "SELECT (SELECT count(*) FROM runs r JOIN ranges lg ON lg.id = r.range_id
                     WHERE lg.project_id = g.project_id AND r.id != x.id AND {} AND {})
                    < g.at_once
             FROM runs x JOIN ranges g ON g.id = x.range_id WHERE x.id = ?1",
            super::belt::lane_run_sql("r"),
            at_work_sql()
        ),
        [run],
        |r| r.get(0),
    )
}

/// SQL: the run `r` was dispatched by the person's yes outside its range's spent budget (Issue
/// 2496): its `belt_dispatched` names the entry answered.
const OUTSIDE_BUDGET: &str = "EXISTS (SELECT 1 FROM events ob WHERE ob.run_id = r.id
    AND ob.kind = 'belt_dispatched'
    AND json_extract(ob.payload_json, '$.outside_budget') IS NOT NULL)";

pub struct Dispatch {
    capacity: usize,
    /// The repositories folder (Issue 2424): a project never scanned waits for its first landing's
    /// scan only when its clone is there.
    repos: Option<std::path::PathBuf>,
}

impl Dispatch {
    pub fn new(capacity: usize) -> Dispatch {
        Dispatch {
            capacity,
            repos: None,
        }
    }

    /// The dispatch that reads the project clones of `repos` (Issue 2424, `deps_fetch::held`).
    pub fn with_repos(mut self, repos: std::path::PathBuf) -> Dispatch {
        self.repos = Some(repos);
        self
    }

    /// One pass: returns the task ids taken, oldest first.
    pub fn pass(&self, w: &StateWriter) -> Result<Vec<String>> {
        let mut taken = Vec::new();
        // One transaction per run, so the count and the event are never apart. Read first (Issue
        // 578): a pass with nothing to take takes no write lock.
        while let Some(task) = w.transaction_read_first(|w| self.take_one(w))? {
            super::crash::point("run_taken");
            taken.push(task);
        }
        Ok(taken)
    }

    fn take_one(&self, w: &StateWriter) -> Result<Option<String>> {
        // With the count full, only a run of a triage lane is taken: its worker is on top of
        // `max_concurrent_workers`, and the belt admitted it by the lane's own count (Issue 1430).
        let capacity = stored_capacity(w.conn())?.unwrap_or(self.capacity);
        let lanes_only = busy(w)? >= capacity;
        // The oldest queued run whose newest launch is `planned` and not taken yet; a run that
        // waits only for the person is not launched while it waits, and a lane's run only while
        // its lane has room (`lane_has_room`), nor a run of a project whose landed dependencies
        // are not fetched yet (Issue 2424, `deps_fetch::held`).
        // Issue 2496: a run the person's yes started outside a range's spent budget is taken on top
        // of both counts, as that yes said.
        let rows: Vec<(i64, String, String, bool, i64, bool)> = {
            let mut st = w.conn().prepare(&format!(
                "SELECT r.id, r.task_id, l.spawn_id, {lane}, r.project_id, {outside} FROM runs r
                 JOIN run_launch l ON l.id = (SELECT max(id) FROM run_launch WHERE run_id = r.id)
                 WHERE r.status = 'queued' AND l.stage = 'planned' AND NOT {TAKEN} AND NOT {}
                   AND (?1 = 0 OR {lane} OR {outside})
                 ORDER BY r.dispatched_at, r.id",
                super::belt::WAITING,
                lane = super::belt::lane_run_sql("r"),
                outside = OUTSIDE_BUDGET
            ))?;
            st.query_map([lanes_only], |r| r.try_into())?
                .collect::<rusqlite::Result<_>>()?
        };
        let mut next = None;
        for (id, task, spawn, lane, project, outside) in rows {
            if super::deps_fetch::held(w.conn(), project, self.repos.as_deref())? {
                continue;
            }
            if !lane || outside || lane_has_room(w.conn(), id)? {
                next = Some((task, spawn));
                break;
            }
        }
        let Some((task, spawn)) = next else {
            return Ok(None);
        };
        write_event(
            w,
            "run_taken",
            "makibad",
            Some(&task),
            &json!({"task_id": task, "spawn_id": spawn}),
        )?;
        Ok(Some(task))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::writer::RunUpsert;

    fn run(w: &StateWriter, task: &str, status: &str, at: &str, stage: &str) {
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some(status),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "UPDATE runs SET dispatched_at = ?2 WHERE task_id = ?1",
                [task, at],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, 'fake', 'b', '/w', ?3)",
                [task, &format!("s-{task}"), stage],
            )
            .unwrap();
    }

    /// Issue M3-1: the count is runs `in_use` plus launches not yet `verified` or `failed`.
    #[test]
    fn runs_in_use_and_launches_under_way_both_count() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        run(&w, "busy", "in_use", "2026-11-18T10:00:00.000Z", "verified");
        run(&w, "old", "failed", "2026-11-18T10:00:01.000Z", "failed");
        run(&w, "a", "queued", "2026-11-18T10:00:10.000Z", "planned");
        run(&w, "b", "queued", "2026-11-18T10:00:20.000Z", "planned");
        let d = Dispatch::new(2);
        assert_eq!(d.pass(&w).unwrap(), vec!["a"]);
        assert!(
            d.pass(&w).unwrap().is_empty(),
            "a taken launch is not taken twice"
        );
        // The taken launch ends: its place is free.
        w.conn()
            .execute(
                "UPDATE run_launch SET stage = 'failed' WHERE spawn_id = 's-a'",
                [],
            )
            .unwrap();
        w.conn()
            .execute("UPDATE runs SET status = 'failed' WHERE task_id = 'a'", [])
            .unwrap();
        assert_eq!(d.pass(&w).unwrap(), vec!["b"]);
    }
}
