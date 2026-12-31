//! The helpers of the fill: free slots, pull-request SQL, the pick of the next candidate, the brief and the dispatch.

use crate::db::Result;
use crate::db::writer::{RunUpsert, StateWriter};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use crate::daemon::belt::admission::{DECISION, issue_model, starts_design_first};
use crate::daemon::belt::lane::{LANE_DESIGNS_MAX, designs_open, is_lane, lane_run_sql};
use crate::daemon::belt::read::{CloneCheck, admitted_dependencies, read_repo};
use crate::daemon::belt::verb::newest_complete_read;
use crate::daemon::belt::{
    CHAIN, FIX_DUE, NOT_TAKEN, WAITING, early_line, event, index_line, issue_ref,
};
use crate::daemon::issue_authors::{HOLDS, LEFT_OUT_KEY};
use crate::daemon::request_mark::Hold;

// ---- the fill ------------------------------------------------------------------------------

/// The newest read of a range, when it may be dispatched from: complete, and started after the
/// range's newest approval or resume and after what holds older reads back
/// (`issue_authors::HOLDS`). Its event id.
pub(super) fn fresh_read(w: &StateWriter, id: i64) -> Result<Option<i64>> {
    Ok(fresh_read_in(w.conn(), id)?)
}

/// `fresh_read` on a connection, for the read surface (Issue 613).
pub(super) fn fresh_read_in(c: &Connection, id: i64) -> rusqlite::Result<Option<i64>> {
    c.query_row(
        &format!(
            "SELECT r.id FROM events r WHERE r.kind = 'range_read'
           AND json_valid(r.payload_json) AND json_extract(r.payload_json, '$.range_id') = ?1
           AND json_extract(r.payload_json, '$.complete') = 1
           AND json_extract(r.payload_json, '$.activation') IS (
               SELECT max(a.id) FROM events a WHERE a.kind IN ('range_approved','range_resumed')
                 AND json_valid(a.payload_json)
                 AND json_extract(a.payload_json, '$.range_id') = ?1)
           AND r.id = (SELECT max(n.id) FROM events n WHERE n.kind = 'range_read'
                         AND json_valid(n.payload_json)
                         AND json_extract(n.payload_json, '$.range_id') = ?1)
           AND coalesce(json_extract(r.payload_json, '$.through'), 0) >=
               (SELECT coalesce(max(e.id), 0) FROM events e WHERE {HOLDS})"
        ),
        [id],
        |r| r.get(0),
    )
    .optional()
}

pub(super) fn count(w: &StateWriter, sql: &str, p: impl rusqlite::Params) -> Result<i64> {
    Ok(w.conn().query_row(sql, p, |r| r.get(0))?)
}

/// The room left under `max_concurrent_workers`: its count (`dispatch::busy`), and the queued runs
/// whose launch is not taken yet, which will count once it is.
pub(super) fn global_free(w: &StateWriter, capacity: usize) -> Result<usize> {
    Ok(capacity.saturating_sub(busy_in(w.conn())?))
}

/// The count `global_free` holds against `max_concurrent_workers`: `dispatch::busy`, and the
/// queued runs whose launch is not taken yet. The read surface shows it (`ranges[].slots.busy`).
pub(super) fn busy_in(c: &Connection) -> rusqlite::Result<usize> {
    let waiting: i64 = c.query_row(
        &format!(
            "SELECT count(*) FROM runs r WHERE r.status = 'queued' AND NOT {WAITING}
               AND NOT {lane}
               AND NOT EXISTS (SELECT 1 FROM run_launch l WHERE l.run_id = r.id
                   AND l.stage NOT IN ('verified', 'failed')
                   AND EXISTS (SELECT 1 FROM events e WHERE e.kind = 'run_taken'
                               AND json_valid(e.payload_json)
                               AND json_extract(e.payload_json, '$.spawn_id') = +l.spawn_id))",
            lane = lane_run_sql("r")
        ),
        [],
        |r| r.get(0),
    )?;
    Ok(crate::daemon::dispatch::busy_in(c)? + waiting as usize)
}

/// The runs of a range (and of the ranges it replaced) that count against its `at_once`: queued,
/// at work or suspended, less those waiting only for the person. A run whose launch failed holds
/// no slot: two failures in a row pause the range instead (`launch_failed`).
pub(super) fn range_count(w: &StateWriter, id: i64) -> Result<i64> {
    Ok(range_count_in(w.conn(), id)?)
}

/// `range_count` on a connection, for the read surface (`ranges[].slots.in_range`).
pub(super) fn range_count_in(c: &Connection, id: i64) -> rusqlite::Result<i64> {
    c.query_row(
        &format!(
            "{CHAIN} SELECT count(*) FROM runs r WHERE r.range_id IN (SELECT id FROM chain)
               AND {}",
            counts_sql()
        ),
        [id],
        |r| r.get(0),
    )
}

/// A run `r` of a range that counts against its `at_once` (`range_count`, and `belt[].counts` of
/// the read surface): queued, at work or suspended, or in review with its fix due (`FIX_DUE`),
/// and not waiting (`WAITING`).
pub(super) fn counts_sql() -> String {
    format!("((r.status IN ('queued', 'in_use', 'suspended') OR {FIX_DUE}) AND NOT {WAITING})")
}

/// The runs of the range and its chain not closed.
pub(super) fn open_runs(w: &StateWriter, id: i64) -> Result<i64> {
    count(
        w,
        &format!(
            "{CHAIN} SELECT count(*) FROM runs r WHERE r.range_id IN (SELECT id FROM chain)
               AND r.status NOT IN ('completed', 'abandoned')"
        ),
        [id],
    )
}

/// Issue 2932: `open_runs`, less the runs whose design still waits for the person's own yes
/// (`design_approval::undecided_sql`): these do not hold a spent lane of the setting open.
pub(super) fn open_runs_decided(w: &StateWriter, id: i64) -> Result<i64> {
    count(
        w,
        &format!(
            "{CHAIN} SELECT count(*) FROM runs r WHERE r.range_id IN (SELECT id FROM chain)
               AND r.status NOT IN ('completed', 'abandoned') AND NOT {}",
            crate::daemon::design_approval::undecided_sql("r")
        ),
        [id],
    )
}

/// Whether the run `alias` has its pull request read closed unmerged (`pr_closed`, Issue 284)
/// with nothing since: no pull request recorded again (`pr_opened`, `fix_pushed`) and no read of
/// it open again (`pr_reopened`).
pub(crate) fn pr_closed_sql(alias: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM events pc WHERE pc.run_id = {alias}.id AND pc.kind = 'pr_closed'
           AND pc.id > coalesce((SELECT max(po.id) FROM events po WHERE po.run_id = {alias}.id
                                 AND po.kind IN ('pr_opened', 'fix_pushed', 'pr_reopened')), 0))"
    )
}

/// The current pull request of the run `alias` (Issue 345), its `field` (`repo` or `pr`): that of
/// its newest registration (`pr_opened` or `fix_pushed`, which every `makiba pr` writes, also one
/// that returns to a pull request registered before, whose watch row is then left older than
/// another's). Without any such event (rows older than the events), its newest watch's. The one
/// definition every reader of a run's current pull request uses.
pub(crate) fn current_pr_sql(alias: &str, field: &str) -> String {
    debug_assert!(field == "repo" || field == "pr");
    format!(
        "coalesce((SELECT json_extract(cp.payload_json, '$.{field}') FROM events cp
                   WHERE cp.run_id = {alias}.id AND cp.kind IN ('pr_opened', 'fix_pushed')
                   ORDER BY cp.id DESC LIMIT 1),
                  (SELECT cw.{field} FROM pr_watches cw WHERE cw.run_id = {alias}.id
                   ORDER BY cw.id DESC LIMIT 1))"
    )
}

/// The newest registered head of the pull request `repo`, `pr` (SQL expressions; Issue 569): the
/// `head_oid` of the newest `pr_opened` or `fix_pushed` of that repository (any case) and number,
/// of any run, so that a run that replaced another on the same pull request gives its head to
/// both. Null when none was registered.
pub(crate) fn pr_head_sql(repo: &str, pr: &str) -> String {
    format!(
        "(SELECT json_extract(ph.payload_json, '$.head_oid') FROM events ph
          WHERE ph.kind IN ('pr_opened', 'fix_pushed')
            AND json_valid(ph.payload_json)
            AND lower(json_extract(ph.payload_json, '$.repo')) = lower({repo})
            AND json_extract(ph.payload_json, '$.pr') = {pr}
          ORDER BY ph.id DESC LIMIT 1)"
    )
}

/// The CI of `repo#pr` at `head` (Issue 405; one read for `pull_requests[].ci` and a review
/// item's stage, Issue 569): `running` while a watch of it is `watching`; else the status of its
/// newest `ci_completed` written after the newest `pr_closed` of the pull request (any, when the
/// head was recorded again after that close); else None.
pub(crate) fn pr_ci(
    conn: &Connection,
    repo: &str,
    pr: i64,
    head: &str,
) -> rusqlite::Result<Option<String>> {
    let running: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pr_watches WHERE status = 'watching'
           AND lower(repo) = lower(?1) AND pr = ?2 AND lower(head_oid) = lower(?3))",
        params![repo, pr, head],
        |r| r.get(0),
    )?;
    if running {
        return Ok(Some("running".into()));
    }
    let of = "json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
              AND json_extract(payload_json, '$.pr') = ?2";
    let head_is = "lower(json_extract(payload_json, '$.head_oid')) = lower(?3)";
    Ok(conn
        .query_row(
            &format!(
                "SELECT json_extract(payload_json, '$.status') FROM events
                 WHERE kind = 'ci_completed' AND {of} AND {head_is}
                   AND id > (SELECT CASE WHEN EXISTS (
                                 SELECT 1 FROM events g WHERE g.kind IN ('pr_opened', 'fix_pushed')
                                   AND json_valid(g.payload_json)
                                   AND lower(json_extract(g.payload_json, '$.repo')) = lower(?1)
                                   AND json_extract(g.payload_json, '$.pr') = ?2
                                   AND lower(json_extract(g.payload_json, '$.head_oid')) = lower(?3)
                                   AND g.id > c.cut)
                               THEN 0 ELSE c.cut END
                             FROM (SELECT coalesce(max(id), 0) AS cut FROM events
                                   WHERE kind = 'pr_closed' AND {of}) c)
                 ORDER BY id DESC LIMIT 1"
            ),
            params![repo, pr, head],
            |r| r.get(0),
        )
        .optional()?
        .flatten())
}

/// Whether the pull request `repo`, `pr` (SQL expressions) is the current pull request of the run
/// `alias`: the same repository (any case, as GitHub reads it) and number.
pub(in crate::daemon) fn is_current_pr_sql(alias: &str, repo: &str, pr: &str) -> String {
    format!(
        "(lower({repo}) = lower({}) AND {pr} = {})",
        current_pr_sql(alias, "repo"),
        current_pr_sql(alias, "pr")
    )
}

/// The tasks open design-only runs wait for (Issue 284), and every other run that may land what
/// they wait for (`ahead::LANDERS`, Issue 488): their landings and closures are read whatever
/// their status.
pub(in crate::daemon) const AWAITED: &str = crate::daemon::ahead::AWAITED;

/// The task of the range `id` (or its chain) that a design-only candidate may wait for, for the
/// Issue `issue` (belt.md 4.3): the run dispatched for it, not abandoned or failed, with a pull
/// request recorded, no pull request read closed unmerged, and not waiting for the person (4.2: a
/// candidate does not go in on an answer not given yet). `None` when there is no such task.
pub(in crate::daemon) fn ahead_of(
    c: &Connection,
    id: i64,
    issue: i64,
) -> rusqlite::Result<Option<String>> {
    c.query_row(
        &format!(
            "{CHAIN} SELECT r.task_id FROM runs r
             WHERE r.range_id IN (SELECT id FROM chain)
               AND r.task_id IN (SELECT json_extract(e.payload_json, '$.task_id') FROM events e
                   WHERE e.kind = 'belt_dispatched'
                     AND json_valid(e.payload_json)
                     AND json_extract(e.payload_json, '$.range_id') IN (SELECT id FROM chain)
                     AND json_extract(e.payload_json, '$.issue') = ?2)
               AND r.status NOT IN ('abandoned', 'failed')
               AND {current} IS NOT NULL
               AND NOT {closed}
               AND NOT EXISTS (SELECT 1 FROM pending q WHERE q.run_id = r.id
                               AND q.status = 'escalated')
             ORDER BY r.id LIMIT 1",
            closed = pr_closed_sql("r"),
            current = current_pr_sql("r", "pr")
        ),
        params![id, issue],
        |r| r.get(0),
    )
    .optional()
}

pub(super) struct Next {
    pub(super) issue: i64,
    pub(super) title: String,
    pub(super) body: String,
    pub(super) comments: String,
    /// A design-only candidate: the Issues it waits for and their tasks (belt.md 4.3).
    pub(super) waits: Option<(Vec<i64>, Vec<String>)>,
    /// A ready candidate: the landings of its dependencies its base must hold (Issue 490).
    pub(super) landed: Vec<Landed>,
    /// Taken only as a follow-up inside the range: its run does not count toward `budget_tasks`.
    pub(super) follow_up: bool,
    /// The text of the Issues the candidate names and the ledger it asks for, as its read kept it
    /// (Issue 2454); empty when there is none.
    pub(super) named: String,
}

/// A dependency's merge seen in the project's clone, which a ready candidate's worktree starts
/// on (Issue 490, belt.md 11.4).
pub(super) struct Landed {
    pub(super) issue: i64,
    pub(super) task: String,
    pub(super) merge: String,
}

/// A run of a project whose `issue_refs` names a dependency, with its current pull request
/// recorded, and either not read closed unmerged or read merged since.
#[derive(Clone)]
pub(super) struct DepRun {
    task: String,
    /// Its `issue_refs`, as recorded.
    refs: String,
    repo: String,
    pr: i64,
    /// Its current pull request has a `pr_merged`.
    merged: bool,
    /// That merge's commit (none for a merge recorded before Issue 284).
    merge: Option<String>,
    /// The merge commit of a `landed_in_clone` of the run for that merge: by its commit, or, for
    /// a merge recorded without one, by the pull request the clone check wrote (as `clone_checks`).
    seen: Option<String>,
}

/// The runs that name each dependency, by project slug and Issue number.
type DepTable = HashMap<(String, i64), Vec<DepRun>>;

/// The runs of the project `slug` that name the Issue `d` (Issue 490), for each `(slug, d)` of
/// `wanted`: not abandoned or failed, with a current pull request (`current_pr_sql`) not read
/// closed unmerged, or read merged after a closure (a merge read with no read of it open between).
/// Each wanted dependency is in the table, also one that no run names. One statement for them
/// all: the merges are read once, and a run's current pull request only when it names one of them.
fn dep_table(c: &Connection, wanted: &[(String, i64)]) -> Result<DepTable> {
    let mut table: DepTable = wanted.iter().map(|k| (k.clone(), Vec::new())).collect();
    if table.is_empty() {
        return Ok(table);
    }
    let asked: Vec<Value> = table
        .keys()
        .map(|(slug, d)| json!([slug, issue_ref(slug, *d), d]))
        .collect();
    let mut q = c.prepare(&format!(
        "WITH wanted AS MATERIALIZED (
           SELECT w.value ->> 0 AS slug, w.value ->> 1 AS ref, w.value ->> 2 AS d
           FROM json_each(?1) w),
         named AS MATERIALIZED (
           SELECT DISTINCT w.slug, w.d, r.id AS run
           FROM runs r
           CROSS JOIN projects p ON p.id = r.project_id
           CROSS JOIN json_each(CASE WHEN json_valid(r.issue_refs)
                                     THEN r.issue_refs ELSE '[]' END) j
           CROSS JOIN wanted w ON w.slug = p.slug AND w.ref = j.value
           WHERE r.status NOT IN ('abandoned', 'failed'))
         SELECT r.task_id, {repo}, {pr}, m.run_id IS NOT NULL, m.merge,
                CASE WHEN m.run_id IS NOT NULL THEN (
                    SELECT json_extract(x.payload_json, '$.merge_commit') FROM events x
                    WHERE x.run_id = r.id AND x.kind = 'landed_in_clone'
                      AND json_valid(x.payload_json)
                      AND (json_extract(x.payload_json, '$.merge_commit') = m.merge
                           OR (m.merge IS NULL
                               AND lower(json_extract(x.payload_json, '$.repo')) = lower(m.repo)
                               AND json_extract(x.payload_json, '$.pr') = +m.pr))
                    ORDER BY x.id LIMIT 1) END,
                named.slug, named.d, r.issue_refs
         FROM named
         CROSS JOIN runs r ON r.id = named.run
         LEFT JOIN (SELECT run_id, json_extract(payload_json, '$.repo') AS repo,
                           json_extract(payload_json, '$.pr') AS pr,
                           json_extract(payload_json, '$.merge_commit') AS merge, min(id)
                    FROM events WHERE kind = 'pr_merged'
                    GROUP BY run_id, lower(json_extract(payload_json, '$.repo')), pr) m
              ON m.run_id = r.id AND {merged}
         WHERE {repo} IS NOT NULL AND {pr} IS NOT NULL
           AND (NOT {closed} OR m.run_id IS NOT NULL)
         ORDER BY r.id",
        repo = current_pr_sql("r", "repo"),
        pr = current_pr_sql("r", "pr"),
        merged = is_current_pr_sql("r", "m.repo", "m.pr"),
        closed = pr_closed_sql("r"),
    ))?;
    let rows = q.query_map([json!(asked).to_string()], |r| {
        let run = DepRun {
            task: r.get(0)?,
            refs: r.get(8)?,
            repo: r.get(1)?,
            pr: r.get(2)?,
            merged: r.get(3)?,
            merge: r.get(4)?,
            seen: r.get(5)?,
        };
        Ok(((r.get::<_, String>(6)?, r.get::<_, i64>(7)?), run))
    })?;
    for row in rows {
        let (key, run) = row?;
        table.entry(key).or_default().push(run);
    }
    Ok(table)
}

/// The dependencies of the admitted ready candidates not yet taken, of the range `range`, or of
/// every active one.
fn wanted(c: &Connection, range: Option<i64>) -> Result<Vec<(String, i64)>> {
    let rows: Vec<(String, String, i64)> = c
        .prepare(
            "SELECT p.slug, c.body, c.range_id
             FROM range_candidates c
             JOIN ranges g ON g.id = c.range_id
             JOIN projects p ON p.id = g.project_id
             WHERE (CASE WHEN ?1 IS NULL THEN g.status = 'active' ELSE g.id = ?1 END)
               AND c.admitted = 1 AND c.waits_json IS NULL
               AND NOT EXISTS (SELECT 1 FROM runs t WHERE t.task_id = 'r' || g.id || '-' || c.issue)",
        )?
        .query_map([range], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let mut repos: HashMap<i64, Option<String>> = HashMap::new();
    let mut out = Vec::new();
    for (slug, body, range) in rows {
        let repo = match repos.get(&range) {
            Some(repo) => repo.clone(),
            None => {
                let repo = read_repo(c, range)?;
                repos.insert(range, repo.clone());
                repo
            }
        };
        for d in admitted_dependencies(&body, repo.as_deref()) {
            out.push((slug.clone(), d));
        }
    }
    Ok(out)
}

/// Where a `Deps` reads.
enum Source<'a> {
    /// The belt: its reads are kept until the ledger changes (Issue 2970).
    Belt(&'a StateWriter),
    /// The read surface, for one range; without a range each dependency is read singly.
    Surface(&'a Connection, Option<i64>),
}

/// What one call reads of the history to judge dependencies (Issue 2970): the runs that name them
/// and the pull requests followed, each read at most once, when first asked for. A fill changes
/// neither, but that a design-only dispatch makes runs followed again (`awaits`).
pub(super) struct Deps<'a> {
    from: Source<'a>,
    table: OnceCell<Arc<DepTable>>,
    /// The tasks of the pull requests followed (the belt's alone).
    follows: OnceCell<HashSet<String>>,
    /// What the design-only dispatches of this call wait for, as `issue_refs` names it, and the
    /// tasks: those runs may be followed since `follows` was read.
    awaited: RefCell<HashSet<String>>,
}

impl<'a> Deps<'a> {
    fn new(from: Source<'a>) -> Deps<'a> {
        Deps {
            from,
            table: OnceCell::new(),
            follows: OnceCell::new(),
            awaited: RefCell::default(),
        }
    }

    pub(super) fn of(w: &'a StateWriter) -> Deps<'a> {
        Deps::new(Source::Belt(w))
    }

    pub(super) fn surface(c: &'a Connection, range: Option<i64>) -> Deps<'a> {
        Deps::new(Source::Surface(c, range))
    }

    fn conn(&self) -> &Connection {
        match self.from {
            Source::Belt(w) => w.conn(),
            Source::Surface(c, _) => c,
        }
    }

    fn table(&self) -> Result<&DepTable> {
        if let Some(t) = self.table.get() {
            return Ok(t);
        }
        let t = match self.from {
            Source::Belt(w) => w.kept("belt: dependencies", || -> Result<_> {
                Ok(Arc::new(dep_table(w.conn(), &wanted(w.conn(), None)?)?))
            })?,
            Source::Surface(c, Some(range)) => Arc::new(dep_table(c, &wanted(c, Some(range))?)?),
            Source::Surface(_, None) => Arc::default(),
        };
        Ok(self.table.get_or_init(|| t))
    }

    /// The runs that name the Issue `d` of the project `slug`.
    fn runs(&self, slug: &str, d: i64) -> Result<Vec<DepRun>> {
        let key = (slug.to_string(), d);
        if let Some(runs) = self.table()?.get(&key) {
            return Ok(runs.clone());
        }
        Ok(dep_table(self.conn(), std::slice::from_ref(&key))?
            .remove(&key)
            .unwrap_or_default())
    }

    /// Whether the PR watch follows the pull request of the run `r`.
    fn followed(&self, r: &DepRun) -> Result<bool> {
        let one = || -> Result<bool> {
            Ok(!crate::daemon::prwatch::followed(self.conn(), Some(&r.task))?.is_empty())
        };
        let Source::Belt(w) = self.from else {
            return one();
        };
        let follows = match self.follows.get() {
            Some(f) => f,
            None => {
                let f = crate::daemon::prwatch::followed_kept(w)?;
                self.follows
                    .get_or_init(|| f.into_iter().map(|f| f.task).collect())
            }
        };
        if follows.contains(&r.task) {
            return Ok(true);
        }
        let awaited = self.awaited.borrow();
        // Refs that are no list are asked singly: the watch's SQL reads them its own way.
        let newly = !awaited.is_empty()
            && (awaited.contains(&r.task)
                || serde_json::from_str::<Vec<Value>>(&r.refs).map_or(true, |refs| {
                    refs.iter()
                        .filter_map(Value::as_str)
                        .any(|x| awaited.contains(x))
                }));
        Ok(newly && one()?)
    }

    /// A run of `slug` was dispatched: for its design only, when `n` waits for something.
    pub(super) fn dispatched(&self, slug: &str, n: &Next) {
        if let Some((issues, tasks)) = &n.waits {
            let mut awaited = self.awaited.borrow_mut();
            awaited.extend(issues.iter().map(|d| issue_ref(slug, *d)));
            awaited.extend(tasks.iter().cloned());
        }
    }
}

/// The landings a ready candidate with the body `body` is dispatched on (Issue 490), or `None`
/// while one of its `Depends on` Issues is held: a run naming it has a merge recorded that the
/// project's clone has not been seen to hold (`landed_in_clone`), or has no merge recorded while
/// the PR watch still reads its pull request (`prwatch::followed`). A dependency no such run
/// names, or whose run the watch no longer reads, holds nothing.
/// `repo` is the project's repository as the range's read recorded it (`read_repo`, Issue 1160).
#[cfg(test)]
pub(super) fn landings(
    c: &Connection,
    slug: &str,
    repo: Option<&str>,
    body: &str,
) -> Result<Option<Vec<Landed>>> {
    Ok(landings_or_held(&Deps::surface(c, None), slug, repo, body)?.ok())
}

/// `landings`, or the dependency that holds the candidate, which the read names (Issue 613).
pub(super) fn landings_or_held(
    deps: &Deps,
    slug: &str,
    repo: Option<&str>,
    body: &str,
) -> Result<std::result::Result<Vec<Landed>, i64>> {
    let mut out = Vec::new();
    for d in admitted_dependencies(body, repo) {
        for r in deps.runs(slug, d)? {
            if r.merged {
                let Some(merge) = r.seen else {
                    return Ok(Err(d));
                };
                out.push(Landed {
                    issue: d,
                    task: r.task,
                    merge,
                });
            } else if deps.followed(&r)? {
                return Ok(Err(d));
            }
        }
    }
    Ok(Ok(out))
}

/// The clone checks of the held ready candidates of the active ranges (Issue 490): each run a
/// dependency names whose merge is recorded and not yet seen in the project's clone. A merge
/// recorded without its commit is checked by its pull request, read again (`check_clone`).
pub(super) fn held_checks(w: &StateWriter) -> Result<Vec<CloneCheck>> {
    w.kept("belt: held_checks", || read_held_checks(w))
}

fn read_held_checks(w: &StateWriter) -> Result<Vec<CloneCheck>> {
    let deps = Deps::of(w);
    let rows: Vec<(String, String, String, i64)> = w
        .conn()
        .prepare(
            "SELECT p.slug, coalesce(p.default_branch, 'main'), c.body, c.range_id
             FROM range_candidates c
             JOIN ranges g ON g.id = c.range_id
             JOIN projects p ON p.id = g.project_id
             WHERE g.status = 'active' AND c.admitted = 1 AND c.waits_json IS NULL
               AND NOT EXISTS (SELECT 1 FROM runs t WHERE t.task_id = 'r' || g.id || '-' || c.issue)
             ORDER BY c.range_id, c.position",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let mut out: Vec<CloneCheck> = Vec::new();
    for (slug, branch, body, range) in rows {
        let repo = read_repo(w.conn(), range)?;
        for d in admitted_dependencies(&body, repo.as_deref()) {
            for r in deps.runs(&slug, d)? {
                if !r.merged || r.seen.is_some() {
                    continue;
                }
                if out.iter().any(|c| c.task == r.task && c.merge == r.merge) {
                    continue;
                }
                out.push(CloneCheck {
                    task: r.task,
                    slug: slug.clone(),
                    branch: branch.clone(),
                    merge: r.merge,
                    pr: Some((r.repo, r.pr)),
                });
            }
        }
    }
    Ok(out)
}

/// The first admitted candidate of the range's newest read that the records still allow: not
/// dispatched or skipped by the range or its chain, no run of this task id, no open run of any
/// range or none naming the Issue. Ready candidates go before those admitted for their design
/// only, and one of these goes in only while each Issue it waits for is still a task it may wait
/// for (`ahead_of`, checked again here since the read). A ready candidate goes in only once the
/// project's clone holds the landings of its dependencies (`landings`, Issue 490).
pub(super) fn next_candidate(
    w: &StateWriter,
    id: i64,
    slug: &str,
    deps: &Deps,
) -> Result<Option<Next>> {
    Ok(pick(w, id, slug, deps)?.0)
}

/// `next_candidate`, and whether a ready candidate was passed over for a landing its base must
/// hold (Issue 490), for the request it came from (Issue 2884) or for the designs that wait for the
/// person's yes (Issue 2932): such a range is not used up.
pub(super) fn pick(
    w: &StateWriter,
    id: i64,
    slug: &str,
    deps: &Deps,
) -> Result<(Option<Next>, bool)> {
    let (next, held) = pick_only(w, id, slug, None, deps)?;
    Ok((next, held.any))
}

/// What `pick_only` passed over for a hold: any (`pick`), and one that only the lane's full places
/// for designs keep from starting (Issue 2932).
#[derive(Default)]
pub(super) struct Held {
    any: bool,
    pub(super) by_designs: bool,
}

/// `pick`, of the one Issue `only` when it is given (Issue 2496): whether the range would take that
/// Issue now but for its budget, by every check `pick` makes.
pub(super) fn pick_only(
    w: &StateWriter,
    id: i64,
    slug: &str,
    only: Option<i64>,
    deps: &Deps,
) -> Result<(Option<Next>, Held)> {
    let mut held = Held::default();
    let repo = read_repo(w.conn(), id)?;
    let sql = format!(
        "{CHAIN} SELECT c.issue, c.title, c.body, c.comments_json, c.waits_json,
                coalesce((SELECT 1 FROM events rd JOIN json_each(rd.payload_json, '$.follow_ups') f
                          WHERE rd.id = c.read_id AND rd.kind = 'range_read'
                            AND f.value = c.issue), 0) = 1,
                (SELECT json_extract(rd.payload_json, '$.named_text')
                 FROM events rd WHERE rd.id = c.read_id AND rd.kind = 'range_read')
         FROM range_candidates c
         WHERE c.range_id = ?1 AND c.admitted = 1
           AND {NOT_TAKEN}
           AND NOT EXISTS (SELECT 1 FROM runs t WHERE t.task_id = 'r' || ?1 || '-' || c.issue)
           AND NOT EXISTS (SELECT 1 FROM runs o
                 JOIN json_each(CASE WHEN json_valid(o.issue_refs) THEN o.issue_refs ELSE '[]' END) j
                 WHERE o.status NOT IN ('completed', 'abandoned') AND j.value = ?2 || '#' || c.issue)
           AND (?3 IS NULL OR c.issue = ?3)
         ORDER BY c.waits_json IS NOT NULL, c.position"
    );
    type Row = (
        i64,
        String,
        String,
        String,
        Option<String>,
        bool,
        Option<String>,
    );
    let rows: Vec<Row> = w
        .conn()
        .prepare(&sql)?
        .query_map(params![id, slug, only], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })?
        .collect::<std::result::Result<_, _>>()?;
    let hold = if rows.is_empty() {
        None
    } else {
        let read = newest_complete_read(w, id)?;
        Hold::of(w.conn(), id, read, repo.as_deref())?
    };
    // Issue 2932: a lane at its limit of designs passes over the next Issue that starts with one.
    let designs_full = is_lane(w.conn(), id)? && designs_open(w.conn(), id)? >= LANE_DESIGNS_MAX;
    for (issue, title, body, comments, waits, follow_up, named_all) in rows {
        let no_place = designs_full && starts_design_first(&body);
        held.any |= no_place;
        // Issue 2884: it came from a request the approval did not show; the next read says so.
        if hold.as_ref().is_some_and(|h| h.holds(issue)) {
            held.any = true;
            continue;
        }
        // Issue 2454: the text the read kept for this candidate, by its number.
        let named = named_all
            .and_then(|j| serde_json::from_str::<Value>(&j).ok())
            .and_then(|v| v[issue.to_string()].as_str().map(str::to_string))
            .unwrap_or_default();
        let mut landed = Vec::new();
        let waits = match waits {
            None => {
                match landings_or_held(deps, slug, repo.as_deref(), &body)? {
                    Ok(l) => landed = l,
                    Err(_) => {
                        held.any = true;
                        continue;
                    }
                }
                None
            }
            Some(j) => {
                let issues: Vec<i64> = serde_json::from_str(&j).unwrap_or_default();
                let mut tasks = Vec::new();
                for d in &issues {
                    match ahead_of(w.conn(), id, *d)? {
                        Some(t) => tasks.push(t),
                        None => break,
                    }
                }
                if issues.is_empty() || tasks.len() != issues.len() {
                    continue;
                }
                Some((issues, tasks))
            }
        };
        if no_place {
            held.by_designs = true;
            continue;
        }
        return Ok((
            Some(Next {
                issue,
                title,
                body,
                comments,
                waits,
                landed,
                follow_up,
                named,
            }),
            held,
        ));
    }
    Ok((None, held))
}

/// The Issues a design-only task waits for, as the brief and the notices name them: `#1` or
/// `#1, #3`.
pub(in crate::daemon) fn named(issues: &[i64]) -> String {
    issues
        .iter()
        .map(|n| format!("#{n}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The brief of a range task: the range's head, then the Issue's title, body and comments, then,
/// for a task dispatched for its design only, what it waits for and what to do (belt.md 4.3), then,
/// with `decision`, that the person decides on its design first (Issue 2932), then `early`
/// (`early_line`), then the line naming the curated index (`index_line`).
pub(super) fn brief(head: &str, n: &Next, decision: bool, early: &str) -> String {
    let comments: Vec<Value> = serde_json::from_str(&n.comments).unwrap_or_default();
    let mut b = format!(
        "{}{}",
        head.trim_end(),
        issue_text(n.issue, &n.title, &n.body, &comments)
    );
    b.push_str(&n.named);
    if let Some((issues, _)) = &n.waits {
        let (what, verb) = if issues.len() == 1 {
            (named(issues), "has")
        } else {
            (named(issues), "have")
        };
        b.push_str(&format!(
            "\nDesign only: {what} {verb} not landed. Write the design and have it read as the brief head says, then report blocked with the design, and stop: no code and no commit. When {what} {verb} landed you are woken on this conversation, told what landed, and you bring your branch up to the base and build.\n"
        ));
    }
    if decision {
        b.push_str(DECISION_BRIEF);
    }
    b.push_str(early);
    b.push_str(&index_line());
    b
}

/// What a worker is told of an Issue a lane starts with its design (Issue 2932).
const DECISION_BRIEF: &str = "\nDesign first: this Issue's stop line is `decision`, so the person decides on its design before anything is built. Write the design, have it reviewed (`review`, kind design), then report it blocked. Begin that report with \"Design for the person's decision\", and give the options, your recommendation and, in plain words, what changes for the person. Name each finding of the last review round that is still open and each change you made after that round. Until the person's own yes is recorded, make no commit: the commit hook refuses it and makibad pushes nothing of your branch, documents and tests included. makibad does not approve this design itself. The answer reaches you on this conversation.\n";

/// An Issue as a brief carries it after its head, a range's or a dispatch's own (Issue 317): its
/// title, body and comments, each comment `{author, at, body}`, and how many were left out
/// (Issue 2884).
pub(in crate::daemon) fn issue_text(
    issue: i64,
    title: &str,
    body: &str,
    comments: &[Value],
) -> String {
    let mut b = format!("\n\nIssue #{issue}: {title}\n\n{}\n", body.trim_end());
    let (out, kept): (Vec<&Value>, Vec<&Value>) =
        comments.iter().partition(|c| c.get(LEFT_OUT_KEY).is_some());
    if !out.is_empty() {
        b.push_str(&format!(
            "\nComments left out: {}, not only by accounts the project takes text from. Ask the secretary if you need them.\n",
            out.len()
        ));
    }
    if !kept.is_empty() {
        b.push_str("\nComments:\n");
        for c in kept {
            b.push_str(&format!(
                "- {} ({}):\n{}\n",
                c["author"].as_str().unwrap_or("-"),
                c["at"].as_str().unwrap_or("-"),
                c["body"].as_str().unwrap_or_default().trim_end()
            ));
        }
    }
    b
}

pub(super) fn dispatch(
    w: &StateWriter,
    agent: &str,
    id: i64,
    slug: &str,
    head: &str,
    n: &Next,
) -> Result<String> {
    dispatch_with(w, agent, id, slug, head, n, None)
}

/// `dispatch`, for a task the person's yes to entry `outside_budget` started outside the range's
/// spent budget (Issue 2496), when one is given.
pub(super) fn dispatch_with(
    w: &StateWriter,
    agent: &str,
    id: i64,
    slug: &str,
    head: &str,
    n: &Next,
    outside_budget: Option<i64>,
) -> Result<String> {
    let task = format!("r{id}-{}", n.issue);
    let spawn = crate::daemon::door::random_key()
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?[..32]
        .to_string();
    let worktree = crate::daemon::prepare::Places::from_env(Path::new(""))
        .workplace("code", slug, &task)
        .display()
        .to_string();
    let r = issue_ref(slug, n.issue);
    // Issue 2932: read from the body the admission judged.
    let decision = is_lane(w.conn(), id)? && starts_design_first(&n.body);
    let title = if n.title.trim().is_empty() {
        format!("#{}", n.issue)
    } else {
        n.title.clone()
    };
    w.upsert_run(&RunUpsert {
        task_id: &task,
        project_slug: slug,
        title: Some(&title),
        status: Some("queued"),
        issue_refs: Some(&[r.as_str()]),
        ..Default::default()
    })?;
    w.conn().execute(
        "UPDATE runs SET range_id = ?2 WHERE task_id = ?1",
        params![task, id],
    )?;
    w.conn().execute(
        "INSERT INTO run_launch (run_id, spawn_id, kind, agent, model, brief, worktree)
         VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, 'code', ?3, ?4, ?5, ?6)",
        params![
            task,
            spawn,
            agent,
            // Issue 1513: the Issue's own line, else the range's model.
            match issue_model(&n.body) {
                Some(m) => Some(m.to_string()),
                None => model(w.conn(), id)?,
            },
            brief(head, n, decision, &early_line(w.conn(), slug)?),
            worktree
        ],
    )?;
    // Issue 2812: held while its changes touch the hold list and no design is approved.
    let mut sent = json!({"task_id": task, "spawn_id": spawn, "kind": "code", "trust_hold": true});
    if decision || design_first(w.conn(), id)? {
        sent["design_first"] = json!(true);
    }
    // Issue 2932: nothing of it is pushed before the person's own yes (`design_approval`).
    if decision {
        sent["stop_line"] = json!(DECISION);
    }
    // Issue 2483: the goal clause the Issue names; left out when it names none.
    if let Some(c) = crate::work_discovery::goals::named_clause(&n.body) {
        sent["goal_clause"] = json!(c);
    }
    event(w, "delegate_sent", "makibad", Some(&task), sent)?;
    let mut payload = match &n.waits {
        None if !n.landed.is_empty() => {
            json!({"range_id": id, "issue": n.issue, "task_id": task,
                       "design_only": false,
                       "landed": n.landed.iter()
                           .map(|l| json!({"issue": l.issue, "task_id": l.task,
                                           "merge_commit": l.merge}))
                           .collect::<Vec<_>>()})
        }
        None => json!({"range_id": id, "issue": n.issue, "task_id": task,
                           "design_only": false}),
        Some((issues, tasks)) => json!({"range_id": id, "issue": n.issue, "task_id": task,
                                            "design_only": true, "waits_for": issues,
                                            "waits_tasks": tasks}),
    };
    if n.follow_up {
        payload["follow_up"] = json!(true);
    }
    // Issue 2496: started by the person's yes outside the budget, naming that entry; the
    // dispatcher takes it on top of its counts.
    if let Some(pending) = outside_budget {
        payload["outside_budget"] = json!(pending);
    }
    event(w, "belt_dispatched", "makibad", Some(&task), payload)?;
    crate::daemon::belt::idle::settle(w, id)?;
    Ok(task)
}

/// The model the range `id` was proposed with (Issue 1258): its `range_proposed`'s `model`, none
/// when it names none.
pub(super) fn model(c: &Connection, id: i64) -> rusqlite::Result<Option<String>> {
    c.query_row(
        "SELECT json_extract(payload_json, '$.model') FROM events WHERE kind = 'range_proposed'
           AND json_valid(payload_json)
           AND json_extract(payload_json, '$.range_id') = ?1 ORDER BY id LIMIT 1",
        [id],
        |r| r.get(0),
    )
    .optional()
    .map(Option::flatten)
}

/// Whether the range `id` was proposed `design_first` (Issue 337): its `range_proposed` says so.
pub(super) fn design_first(c: &Connection, id: i64) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'range_proposed'
                        AND json_valid(payload_json)
                        AND json_extract(payload_json, '$.range_id') = ?1
                        AND json_extract(payload_json, '$.design_first') = 1)",
        [id],
        |r| r.get(0),
    )
}

/// Issue 1856: how many candidates of range `id` its newest read left out as `waits_for` only for
/// Issues its chain already built, which hold the range open no more. A `#d` is built when it was
/// dispatched in the chain and the run of that dispatch closed with its pull request merged
/// (`pr_merged`), and the newest complete read began after that close (its `through`, which a
/// chain run's `run_closed` makes due): GitHub closes an Issue at the merge of a pull request that
/// closes it, so one such a read still finds open will not close by itself. A wait that names an
/// Issue of another repository, or any `#d` not built so, still holds the range open.
pub(super) fn built_waits(w: &StateWriter, id: i64) -> Result<i64> {
    let Some(read) = fresh_read(w, id)? else {
        return Ok(0);
    };
    let through: Option<i64> = w.conn().query_row(
        "SELECT json_extract(payload_json, '$.through') FROM events WHERE id = ?1",
        [read],
        |r| r.get(0),
    )?;
    let Some(through) = through else {
        return Ok(0);
    };
    let waits: Vec<String> = w
        .conn()
        .prepare(
            "SELECT left_out_why FROM range_candidates
             WHERE range_id = ?1 AND left_out_why LIKE 'waits_for%'",
        )?
        .query_map([id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let built = |d: i64| -> Result<bool> {
        Ok(count(
            w,
            &format!(
                "{CHAIN} SELECT count(*) FROM events e JOIN runs r ON r.id = e.run_id
                 WHERE e.kind = 'belt_dispatched'
                   AND json_valid(e.payload_json)
                   AND json_extract(e.payload_json, '$.range_id') IN (SELECT id FROM chain)
                   AND json_extract(e.payload_json, '$.issue') = ?2
                   AND r.status = 'completed'
                   AND EXISTS (SELECT 1 FROM events m WHERE m.run_id = r.id
                                 AND m.kind = 'pr_merged')
                   AND EXISTS (SELECT 1 FROM events c WHERE c.run_id = r.id
                                 AND c.kind = 'run_closed' AND c.id <= ?3)"
            ),
            params![id, d, through],
        )? > 0)
    };
    let mut n = 0;
    'candidates: for why in waits {
        let mut any = false;
        for dep in why.trim_start_matches("waits_for").split_whitespace() {
            match dep.strip_prefix('#').and_then(|d| d.parse::<i64>().ok()) {
                Some(d) if built(d)? => any = true,
                _ => continue 'candidates,
            }
        }
        if any {
            n += 1;
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::belt::read::clone_checks;

    /// Issue 2975: a landing that is no JSON is passed over, and the one beside it is read: by the
    /// dependencies of the candidates and by the clone checks.
    #[test]
    fn a_landing_that_is_no_json_is_passed_over() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.conn()
            .execute_batch(
                r#"INSERT INTO projects (id, slug, display_name) VALUES (1, 'p', 'p');
                   INSERT INTO runs (id, task_id, project_id, pattern, title, status, issue_refs)
                   VALUES (1, 't1', 1, 'A', 't', 'completed', '["p#5"]'),
                          (2, 't2', 1, 'A', 't', 'in_use', '["p#6"]');
                   INSERT INTO events (kind, run_id, payload_json) VALUES
                     ('pr_opened', 1, '{"repo": "o/p", "pr": 7}'),
                     ('pr_merged', 1, '{"repo": "o/p", "pr": 7, "merge_commit": "c"}'),
                     ('belt_dispatched', 2,
                      '{"design_only": true, "waits_for": [5], "waits_tasks": ["t1"]}');
                   PRAGMA ignore_check_constraints = ON;
                   INSERT INTO events (kind, run_id, payload_json)
                   VALUES ('landed_in_clone', 1, '{no');"#,
            )
            .unwrap();
        let seen = || {
            let wanted = ("p".to_string(), 5);
            let runs = dep_table(w.conn(), std::slice::from_ref(&wanted)).unwrap();
            runs[&wanted][0].seen.clone()
        };
        assert_eq!(seen(), None);
        assert_eq!(clone_checks(&w).unwrap().len(), 1);
        w.conn()
            .execute(
                r#"INSERT INTO events (kind, run_id, payload_json)
                   VALUES ('landed_in_clone', 1, '{"merge_commit": "c"}')"#,
                [],
            )
            .unwrap();
        assert_eq!(seen(), Some("c".into()));
        assert_eq!(clone_checks(&w).unwrap().len(), 0);
    }
}
