//! The pull request's state (Issue 388).

use super::*;

/// The fields of the state read: the state (Issue 388), the merge state (Issue 387) and the base
/// branch (Issue 2566).
const STATE_FIELDS: &str = "state,mergedAt,mergedBy,headRefOid,mergeCommit,title,mergeable,mergeStateStatus,isDraft,baseRefName";

/// A pull request a run follows, and the generation it is followed at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::daemon) struct Followed {
    pub task: String,
    /// As the run's current registration spells it.
    pub repo: String,
    pub pr: i64,
    /// The newest `pr_opened` or `fix_pushed` of the run (0: none).
    pub gen_reg: i64,
    /// The newest `pr_closed` or `pr_reopened` of the run (0: none).
    pub gen_close: i64,
    /// Read closed unmerged with nothing since (`pr_closed_sql`).
    pub closed: bool,
    /// The pull request has a merge act of makibad awaiting its landing (`door::act_awaiting`,
    /// Issue 434), or an open stay in the queue that makibad did not make (`open_stay`, Issue
    /// 476): its state is read through GraphQL, which carries the merge queue.
    pub act: bool,
}

/// The pull requests the runs follow (of `task` only, when given): each run's current pull
/// request (`current_pr_sql`) with no `pr_merged` of it, while the run is open, a completed run of
/// a range, a run an open design-only run waits for (`AWAITED`, not abandoned), or, unless its
/// pull request was read closed, a run outside a range completed, or any run closed with
/// `--abandon` (Issue 385: its work may still land), within a day of its close; and, whatever the
/// run's status or age, while the pull request has a merge act awaiting its landing (Issue 434).
///
/// Read without a task after every change (`followed_kept`), so that read's history is read once
/// for all runs (`all_sql`); one task's is read through its run's own events (`one_sql`), which
/// costs that one less (Issue 2782). This file's tests hold the two to the same rows.
pub(in crate::daemon) fn followed(c: &Connection, task: Option<&str>) -> Result<Vec<Followed>> {
    match task {
        Some(t) => follows_of(c, candidates(c, &one_sql(), params![t])?, Now::Clock),
        None => follows_of(c, candidates(c, &all_sql(), params![])?, Now::Clock),
    }
}

/// `followed` of every run, at `now`.
pub(super) fn followed_at(c: &Connection, now: Now) -> Result<Vec<Followed>> {
    follows_of(c, candidates(c, &all_sql_at(now), params![])?, now)
}

/// The time a read is made at; as text, its `julianday` in SQL.
#[derive(Debug, Clone, Copy)]
pub(super) enum Now {
    /// Each query reads the clock.
    Clock,
    /// Milliseconds since 1970.
    At(i64),
}

impl std::fmt::Display for Now {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Now::Clock => write!(f, "julianday('now')"),
            Now::At(ms) => write!(f, "(({ms} + {EPOCH_MS}) / 86400000.0)"),
        }
    }
}

/// The first moment of 1970 in milliseconds of `julianday`.
const EPOCH_MS: i64 = 210_866_760_000_000;

/// The pull requests followed at `now`, of the candidates `rows`.
fn follows_of(c: &Connection, rows: Vec<Candidate>, now: Now) -> Result<Vec<Followed>> {
    let mut out = Vec::new();
    for Candidate {
        run,
        mut f,
        plain,
        attempted,
        dequeued,
    } in rows
    {
        // Each run records its own landing: another run's `pr_merged` of the same pull request
        // does not end the act for this one.
        f.act = attempted && super::door::act_awaiting_for(c, &f.repo, f.pr, Some(run))?.is_some();
        // A queue act makibad took out of the queue as UNMERGEABLE (Issue 575) stays followed,
        // whatever the run's status or age, until a day after its head is told ready again, or
        // until it lands, is closed or another attempt is made: its wait, its update and the merge
        // the ready notice invites all read the follows.
        if plain || f.act || ((attempted || dequeued) && recovering(c, &f.repo, f.pr, now)?) {
            // A pull request followed open with a stay in the queue of its own (Issue 476) is
            // read through GraphQL as an act's is; the stay never makes a pull request followed.
            if !f.act && !f.closed && open_stay(c, &f.repo, f.pr)?.is_some() {
                f.act = true;
            }
            out.push(f);
        }
    }
    Ok(out)
}

/// `followed` of every run, kept until the ledger changes or a day is over that may end a follow
/// (`day_ends`): what the passes of makibad's loop read (Issue 2962).
pub(in crate::daemon) fn followed_kept(w: &StateWriter) -> Result<Vec<Followed>> {
    followed_kept_at(w, w.now_ms())
}

/// `followed_kept` at `now` (`StateWriter::now_ms`).
pub(super) fn followed_kept_at(w: &StateWriter, now: i64) -> Result<Vec<Followed>> {
    w.kept_until(now, "prwatch: followed", || {
        let ends = day_ends(w.conn(), now)?;
        Ok((followed_at(w.conn(), Now::At(now))?, ends))
    })
}

/// The pull requests followed at `now` and what `read` makes of them. `read` runs again while the
/// list is another one after it, so nothing is made of a list from before a commit that changed
/// it, and what is committed meanwhile is seen as soon as each of the reads sees it (Issue 2962).
/// `read` writes nothing.
pub(in crate::daemon) fn of_followed<T>(
    w: &StateWriter,
    now: i64,
    mut read: impl FnMut(&[Followed]) -> Result<T>,
) -> Result<(Vec<Followed>, T)> {
    let mut follows = followed_kept_at(w, now)?;
    loop {
        let out = read(&follows)?;
        let after = followed_kept_at(w, now)?;
        if after == follows {
            return Ok((follows, out));
        }
        follows = after;
    }
}

/// A day in milliseconds: how long a run is followed or scouted after its close (`plain_sql`,
/// `scouted_runs`) and a head told ready keeps its pull request followed (`recovering`).
const DAY_MS: i64 = 86_400_000;

/// Before which time, the ledger unchanged, no such day ends that has not at `now` (milliseconds
/// since 1970): a day after the close of any run or the record of any `queue_readiness`, whether a
/// follow rests on it or not; `i64::MAX` when none is to come. The day is measured in fractions of
/// a day there, so the millisecond on each side of its end is left to a fresh read.
pub(super) fn day_ends(c: &Connection, now: i64) -> Result<i64> {
    let next: Option<i64> = c.query_row(
        "SELECT min(at) FROM (
           SELECT CAST(round(julianday(began) * 86400000.0) AS INTEGER) + ?2 AS at
           FROM (SELECT completed_at AS began FROM runs WHERE completed_at IS NOT NULL
                 UNION ALL
                 SELECT occurred_at FROM events WHERE kind = 'queue_readiness'))
         WHERE at >= ?1 - 1",
        [now, DAY_MS - EPOCH_MS],
        |r| r.get(0),
    )?;
    Ok(next.map_or(i64::MAX, |at| at - 1))
}

/// A row of `one_sql` or `all_sql`: a run whose pull request may be followed.
#[derive(Debug, PartialEq, Eq)]
struct Candidate {
    run: i64,
    /// `act` is not known yet (false).
    f: Followed,
    /// Followed by the run's status, its age, a wait for it or a hand merge asked for.
    plain: bool,
    /// A `merge_attempted` names its pull request.
    attempted: bool,
    /// A `merge_dequeued` with `why` `unmergeable` names its pull request.
    dequeued: bool,
}

fn candidates(c: &Connection, sql: &str, bound: &[&dyn rusqlite::ToSql]) -> Result<Vec<Candidate>> {
    Ok(c.prepare(sql)?
        .query_map(bound, |r| {
            Ok(Candidate {
                run: r.get(0)?,
                f: Followed {
                    task: r.get(1)?,
                    repo: r.get(2)?,
                    pr: r.get(3)?,
                    gen_reg: r.get(4)?,
                    gen_close: r.get(5)?,
                    closed: r.get(6)?,
                    act: false,
                },
                plain: r.get(7)?,
                attempted: r.get(8)?,
                dequeued: r.get(9)?,
            })
        })?
        .collect::<std::result::Result<_, _>>()?)
}

/// Whether the run `r`, of the pull request `r.repo`, `r.pr`, is followed whatever was attempted;
/// `closed` tells whether its pull request was read closed.
fn plain_sql(closed: &str, now: Now) -> String {
    format!(
        "(r.status IN ('queued', 'in_use', 'review', 'suspended', 'parked')
          OR (r.range_id IS NOT NULL AND r.status = 'completed')
          OR (r.status != 'abandoned' AND r.task_id IN ({AWAITED}))
          OR (NOT {closed} AND r.completed_at IS NOT NULL
              AND {now} - julianday(r.completed_at) <= 1.0
              AND ((r.range_id IS NULL AND r.status = 'completed')
                   OR r.status = 'abandoned'))
          OR {hand_waits})",
        // Issue 1847: a request for the person's hand merge of the pull request keeps the run's
        // pull request followed, so the merge is read and closes the request. An entry whose
        // context is not JSON asks for none, and does not fail the read (Issue 2782).
        hand_waits = "EXISTS (SELECT 1 FROM pending h WHERE h.run_id = r.id AND h.kind = 'merge'
                       AND h.status = 'escalated'
                       AND CASE WHEN json_valid(h.context_json)
                           THEN json_extract(h.context_json, '$.hand') = 1
                                AND lower(json_extract(h.context_json, '$.repo')) = lower(r.repo)
                                AND json_extract(h.context_json, '$.pr') = r.pr END)",
    )
}

/// The candidates of every run. The kinds read of the history are each read once, from the kind;
/// a search per run made one call cost all runs there ever were times their events (Issue 2782).
fn all_sql() -> String {
    all_sql_at(Now::Clock)
}

/// `all_sql`, the days measured at `now`.
fn all_sql_at(now: Now) -> String {
    format!(
        "WITH reg AS MATERIALIZED (
           SELECT g.run_id, max(g.id) AS id FROM events g
           WHERE g.kind IN ('pr_opened', 'fix_pushed') GROUP BY g.run_id),
         seen AS MATERIALIZED (
           SELECT w.run_id, max(w.id) AS id FROM pr_watches w GROUP BY w.run_id),
         ends AS MATERIALIZED (
           SELECT p.run_id, max(CASE WHEN p.kind = 'pr_closed' THEN p.id END) AS closed,
                  max(CASE WHEN p.kind = 'pr_reopened' THEN p.id END) AS reopened
           FROM events p WHERE p.kind IN ('pr_closed', 'pr_reopened') GROUP BY p.run_id),
         merged AS MATERIALIZED (
           SELECT e.run_id, lower(json_extract(e.payload_json, '$.repo')) AS repo,
                  json_extract(e.payload_json, '$.pr') AS pr
           FROM events e WHERE e.kind = 'pr_merged'),
         tried AS MATERIALIZED (
           SELECT DISTINCT lower(json_extract(a.payload_json, '$.repo')) AS repo,
                  json_extract(a.payload_json, '$.pr') AS pr
           FROM events a WHERE a.kind = 'merge_attempted'),
         refused AS MATERIALIZED (
           SELECT DISTINCT lower(json_extract(d.payload_json, '$.repo')) AS repo,
                  json_extract(d.payload_json, '$.pr') AS pr
           FROM events d WHERE d.kind = 'merge_dequeued'
             AND json_extract(d.payload_json, '$.why') = 'unmergeable'),
         -- The current pull request as `current_pr_sql` reads it, closed as `pr_closed_sql` does.
         cur AS MATERIALIZED (
           SELECT r.id, r.task_id, r.status, r.range_id, r.completed_at,
                  coalesce(json_extract(g.payload_json, '$.repo'), w.repo) AS repo,
                  coalesce(json_extract(g.payload_json, '$.pr'), w.pr) AS pr,
                  coalesce(reg.id, 0) AS gen_reg,
                  max(coalesce(ends.closed, 0), coalesce(ends.reopened, 0)) AS gen_close,
                  coalesce(ends.closed > max(coalesce(reg.id, 0), coalesce(ends.reopened, 0)), 0)
                    AS closed
           FROM runs r
           LEFT JOIN reg ON reg.run_id = r.id LEFT JOIN events g ON g.id = reg.id
           LEFT JOIN seen ON seen.run_id = r.id LEFT JOIN pr_watches w ON w.id = seen.id
           LEFT JOIN ends ON ends.run_id = r.id)
         SELECT * FROM (
           SELECT r.id AS run, r.task_id, r.repo, r.pr, r.gen_reg, r.gen_close, r.closed,
                  {plain} AS plain,
                  EXISTS (SELECT 1 FROM tried t
                          WHERE t.repo = lower(r.repo) AND t.pr = r.pr) AS attempted,
                  EXISTS (SELECT 1 FROM refused t
                          WHERE t.repo = lower(r.repo) AND t.pr = r.pr) AS dequeued
           FROM cur r
           WHERE r.repo IS NOT NULL AND r.pr IS NOT NULL
             AND NOT EXISTS (SELECT 1 FROM merged m WHERE m.run_id = r.id
                             AND m.repo = lower(r.repo) AND m.pr = r.pr))
         WHERE plain OR attempted OR dequeued
         ORDER BY run",
        plain = plain_sql("r.closed", now),
    )
}

/// The candidate of the run of the task `?1`. A null `?1` reads every run's, at the cost
/// `all_sql` avoids: only the comparison of the two does so.
fn one_sql() -> String {
    // The run's current pull request is read once (the CTE is materialized, so the planner
    // does not put `current_pr_sql` back into each comparison below): compared per event of
    // `merge_attempted`, `merge_dequeued` and `pr_merged` as `is_current_pr_sql`, it was read
    // again for each of those events (Issue 1203).
    let of_current = |t: &str| {
        format!(
            "(json_valid({t}.payload_json)
              AND lower(json_extract({t}.payload_json, '$.repo')) = lower(r.repo)
              AND json_extract({t}.payload_json, '$.pr') = r.pr)"
        )
    };
    let closed = pr_closed_sql("r");
    format!(
        "WITH cur AS MATERIALIZED (
           SELECT r.id, r.task_id, r.status, r.range_id, r.completed_at,
                  {repo} AS repo, {pr} AS pr
           FROM runs r
           WHERE (?1 IS NULL OR r.task_id = ?1))
         SELECT * FROM (
           SELECT r.id AS run, r.task_id, r.repo, r.pr,
                  coalesce((SELECT max(g.id) FROM events g WHERE g.run_id = r.id
                            AND g.kind IN ('pr_opened', 'fix_pushed')), 0),
                  coalesce((SELECT max(g.id) FROM events g WHERE g.run_id = r.id
                            AND g.kind IN ('pr_closed', 'pr_reopened')), 0),
                  {closed},
                  {plain} AS plain,
                  EXISTS (SELECT 1 FROM events a WHERE a.kind = 'merge_attempted'
                          AND {attempted}) AS attempted,
                  EXISTS (SELECT 1 FROM events d WHERE d.kind = 'merge_dequeued'
                          AND {dequeued}
                          AND json_extract(d.payload_json, '$.why') = 'unmergeable') AS dequeued
           FROM cur r
           WHERE r.repo IS NOT NULL AND r.pr IS NOT NULL
             AND NOT EXISTS (SELECT 1 FROM events e WHERE e.kind = 'pr_merged'
                             AND e.run_id = r.id AND {merged}))
         WHERE plain OR attempted OR dequeued
         ORDER BY run",
        repo = current_pr_sql("r", "repo"),
        pr = current_pr_sql("r", "pr"),
        plain = plain_sql(&closed, Now::Clock),
        merged = of_current("e"),
        attempted = of_current("a"),
        dequeued = of_current("d"),
    )
}

/// Whether `repo#pr` has a `merge_dequeued` with `why` `unmergeable` (Issue 575: a queue act, or a
/// stay queued outside makibad with `MAKIBA_UNMERGEABLE_HAND=dequeue`) that nothing has followed
/// yet: no `pr_merged`, `pr_closed` or `merge_attempted` of it after it, and the newest
/// `queue_readiness` after it of the pull request's current head (Issue 633: a later `hold` or
/// `update` keeps it followed) is not one with verdict `ready` or `unknown` made more than a day
/// ago (so that the secretary can still ask for the merge its ready notice invites: the `merge`
/// verb requires the pull request to be followed). The current head: that of the newest
/// registration of `repo#pr`, else of its newest watch.
fn recovering(c: &Connection, repo: &str, pr: i64, now: Now) -> Result<bool> {
    let of = |t: &str| {
        format!(
            "json_valid({t}.payload_json)
             AND lower(json_extract({t}.payload_json, '$.repo')) = lower(?1)
             AND json_extract({t}.payload_json, '$.pr') = ?2"
        )
    };
    Ok(c.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM events d WHERE d.kind = 'merge_dequeued' AND {d}
               AND json_extract(d.payload_json, '$.why') = 'unmergeable'
               AND NOT EXISTS (SELECT 1 FROM events e WHERE e.id > d.id AND {e}
                     AND e.kind IN ('pr_merged', 'pr_closed', 'merge_attempted'))
               AND NOT EXISTS (
                     SELECT 1 FROM (SELECT q.payload_json, q.occurred_at FROM events q
                                    WHERE q.id > d.id AND q.kind = 'queue_readiness' AND {q}
                                      AND lower(json_extract(q.payload_json, '$.head_oid'))
                                          = lower(coalesce({head},
                                              (SELECT w.head_oid FROM pr_watches w
                                               WHERE lower(w.repo) = lower(?1) AND w.pr = ?2
                                               ORDER BY w.id DESC LIMIT 1)))
                                    ORDER BY q.id DESC LIMIT 1) n
                     WHERE json_extract(n.payload_json, '$.verdict') IN ('ready', 'unknown')
                       AND {now} - julianday(n.occurred_at) > 1.0))",
            d = of("d"),
            e = of("e"),
            q = of("q"),
            head = super::belt::pr_head_sql("?1", "?2"),
        ),
        params![repo, pr],
        |q| q.get(0),
    )?)
}

/// A state read worth writing, for the pull request and generation it was read for, and when
/// the read began (milliseconds since 1970, the wall clock).
pub(super) struct StateDone {
    pub(super) f: Followed,
    pub(super) read: Value,
    pub(super) started_ms: i64,
}

pub(super) struct StatePoller {
    pub(super) key: Followed,
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) handle: Option<JoinHandle<()>>,
}

impl StatePoller {
    pub(super) fn stop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// The state read of a pull request with a merge act awaiting its landing (Issue 434): the fields
/// of `STATE_FIELDS`, under the same names, and the merge queue (whether the pull request is in
/// it, its entry, and the timeline's additions to and removals from it). gh's `--json` has no
/// queue field (merge-act.md section 10, claim 3). The timeline items and a removal's `reason` and
/// `actor` were observed on landed pull requests (claim 5, Issue 1559).
const STATE_QUERY: &str = "query($owner:String!,$name:String!,$number:Int!){repository(owner:$owner,name:$name){pullRequest(number:$number){state mergedAt mergedBy{login} headRefOid mergeCommit{oid} title mergeable mergeStateStatus isDraft baseRefName isInMergeQueue mergeQueueEntry{id state position} timelineItems(last:50,itemTypes:[ADDED_TO_MERGE_QUEUE_EVENT,REMOVED_FROM_MERGE_QUEUE_EVENT]){nodes{__typename ... on AddedToMergeQueueEvent{createdAt} ... on RemovedFromMergeQueueEvent{createdAt reason actor{login}}}}}}}";

pub(super) use crate::db::kept::now_ms;

/// The merge queue items of a state read, `(added, at)` (`at` in milliseconds since 1970);
/// `None` when the read carries no timeline or an item cannot be read.
fn queue_items(v: &Value) -> Option<Vec<(bool, i64)>> {
    v["timelineItems"]["nodes"]
        .as_array()?
        .iter()
        .map(|n| {
            let added = match n["__typename"].as_str()? {
                "AddedToMergeQueueEvent" => true,
                "RemovedFromMergeQueueEvent" => false,
                _ => return None,
            };
            Some((added, parse_time(n["createdAt"].as_str()?)?))
        })
        .collect()
}

/// The queue items of a read of a landed pull request without the removal GitHub's merge queue
/// itself writes when it lands it (Issue 1559: reason `merged`, actor `github-merge-queue`): that
/// removal is the landing, not an interruption. A removal missing either field stays.
fn items_before_landing(read: &Value) -> Option<Vec<(bool, i64)>> {
    let mut read = read.clone();
    if let Some(nodes) = read
        .pointer_mut("/timelineItems/nodes")
        .and_then(Value::as_array_mut)
    {
        nodes.retain(|n| {
            !(n["__typename"] == "RemovedFromMergeQueueEvent"
                && n["reason"] == "merged"
                && n["actor"]["login"] == "github-merge-queue")
        });
    }
    queue_items(&read)
}

/// GitHub's `reason` of the newest queue item of a state read's timeline, when that item is a
/// removal and carries one (Issue 476; the field is [unverified], merge-act.md section 10 claim
/// 5). Of two items at the same time the later listed is the newer.
fn removal_reason(v: &Value) -> Option<String> {
    let nodes = v["timelineItems"]["nodes"].as_array()?;
    let newest = nodes
        .iter()
        .filter_map(|n| Some((parse_time(n["createdAt"].as_str()?)?, n)))
        .max_by_key(|(t, _)| *t)?
        .1;
    if newest["__typename"].as_str() != Some("RemovedFromMergeQueueEvent") {
        return None;
    }
    newest["reason"]
        .as_str()
        .filter(|r| !r.is_empty())
        .map(str::to_string)
}

/// The open stay of `repo#pr` in the merge queue that makibad did not make (Issue 476): its newest
/// `merge_queue_entered`, when no `merge_dequeued`, `pr_merged` or `pr_closed` of the pull request
/// (the repository in any case) is newer. Its event id and head.
pub(in crate::daemon) fn open_stay(
    c: &Connection,
    repo: &str,
    pr: i64,
) -> rusqlite::Result<Option<(i64, String)>> {
    let newest: Option<(i64, Option<String>)> = c
        .query_row(
            "SELECT id, json_extract(payload_json, '$.head') FROM events
             WHERE kind = 'merge_queue_entered'
               AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
               AND json_extract(payload_json, '$.pr') = ?2
             ORDER BY id DESC LIMIT 1",
            params![repo, pr],
            |r| r.try_into(),
        )
        .optional()?;
    let Some((id, head)) = newest else {
        return Ok(None);
    };
    let ended: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE id > ?3
           AND kind IN ('merge_dequeued', 'pr_merged', 'pr_closed')
           AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
           AND json_extract(payload_json, '$.pr') = ?2)",
        params![repo, pr, id],
        |r| r.get(0),
    )?;
    Ok((!ended).then(|| (id, head.unwrap_or_default())))
}

/// The fields of the membership read of one pull request (Issue 476; merge-act.md section 10
/// claim 3 verified them, but for `baseRefName`, added for the base of a wait, Issue 575, and
/// `isMergeQueueEnabled`, which the merge act reads too, added for Issue 1589).
const MEMBER_FIELDS: &str = "number state headRefOid baseRefName isMergeQueueEnabled isInMergeQueue mergeQueueEntry{id state position}";

/// The membership read of `prs` of `repo` (Issue 476): one `gh api graphql` call, the pull
/// request `prs[i]` under the alias `p<i>` with the variable `n<i>`. `None`: the call failed, its
/// answer could not be read, or it was cancelled; a pull request missing from the answer is left
/// out.
pub(super) fn read_membership(
    gh: &str,
    repo: &str,
    prs: &[i64],
    cancel: &AtomicBool,
) -> Option<Vec<(i64, Value)>> {
    let (owner, name) = repo.split_once('/')?;
    let vars: String = (0..prs.len()).map(|i| format!(",$n{i}:Int!")).collect();
    let fields: String = (0..prs.len())
        .map(|i| format!(" p{i}:pullRequest(number:$n{i}){{{MEMBER_FIELDS}}}"))
        .collect();
    let mut args = vec![
        "api".to_string(),
        "graphql".into(),
        "--hostname".into(),
        "github.com".into(),
        "-f".into(),
        format!(
            "query=query($owner:String!,$name:String!{vars}){{repository(owner:$owner,name:$name){{{}}}}}",
            fields.trim_start()
        ),
        "-f".into(),
        format!("owner={owner}"),
        "-f".into(),
        format!("name={name}"),
    ];
    for (i, pr) in prs.iter().enumerate() {
        args.push("-F".into());
        args.push(format!("n{i}={pr}"));
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let text = run_gh(gh, &args, cancel).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let data = v["data"]["repository"].as_object()?;
    Some(
        prs.iter()
            .enumerate()
            .filter_map(|(i, pr)| {
                let read = data.get(&format!("p{i}")).filter(|r| r.is_object())?;
                Some((*pr, read.clone()))
            })
            .collect(),
    )
}

/// Write what a membership read found (Issue 476), in one transaction: for each pull request read
/// open and in the merge queue that is still followed open, by the same task at the same
/// generation as it was read for (a new head recorded, a close or a reopen, or another run's
/// follow since makes the read stale), with no act awaiting its landing and no open stay, and of
/// which no queue record was written since the read was started (`mark`: such a record may say
/// the pull request's stay already ended or is an act's), one
/// `merge_queue_entered` with `attempt` null. Nothing else is written, and no notice.
pub(super) fn apply_entered(w: &StateWriter, m: &Membership) -> Result<()> {
    w.transaction(|w| {
        let follows = followed(w.conn(), None)?;
        for (read_for, v) in &m.reads {
            if v["state"].as_str() != Some("OPEN") || v["isInMergeQueue"].as_bool() != Some(true) {
                continue;
            }
            let Some(f) = follows.iter().find(|f| {
                f.task == read_for.task
                    && f.pr == read_for.pr
                    && f.repo.eq_ignore_ascii_case(&read_for.repo)
                    && f.gen_reg == read_for.gen_reg
                    && f.gen_close == read_for.gen_close
            }) else {
                continue;
            };
            if f.closed || f.act || super::door::act_awaiting(w.conn(), &f.repo, f.pr)?.is_some() {
                continue;
            }
            let since: bool = w.conn().query_row(
                "SELECT EXISTS (SELECT 1 FROM events WHERE id > ?3
                   AND kind IN ('merge_attempted', 'merge_dequeued', 'merge_queue_entered',
                                'pr_merged', 'pr_closed')
                   AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
                   AND json_extract(payload_json, '$.pr') = ?2)",
                params![f.repo, f.pr, m.mark],
                |r| r.get(0),
            )?;
            if since {
                continue;
            }
            write_event(
                w,
                "merge_queue_entered",
                "makibad",
                Some(&f.task),
                &json!({"repo": f.repo, "pr": f.pr, "head": v["headRefOid"],
                        "entry": v["mergeQueueEntry"], "attempt": null}),
            )?;
        }
        Ok(())
    })
}

/// The key a merged read carries, from its poller to `apply_state`, saying whether the project's
/// clone holds the merge after the poller's fetch (Issue 1220). makibad's own: the read is held in
/// memory only, and `apply_state` records named fields of it, never this one.
const CLONE_HOLDS_KEY: &str = "clone_holds";

/// The project's clone (in `repos`) and default branch the state poller of `f` fetches a landing
/// into (Issue 1220): none when the run's project has no clone folder.
pub(super) fn clone_of(
    c: &Connection,
    repos: &Path,
    f: &Followed,
) -> Result<Option<(PathBuf, String)>> {
    let found: Option<(String, String)> = c
        .query_row(
            "SELECT p.slug, coalesce(p.default_branch, 'main')
             FROM runs r JOIN projects p ON p.id = r.project_id WHERE r.task_id = ?1",
            [&f.task],
            |r| r.try_into(),
        )
        .optional()?;
    Ok(found
        .map(|(slug, branch)| (repos.join(slug), branch))
        .filter(|(dir, _)| dir.is_dir()))
}

/// Fetch the default branch `branch` into the clone `dir` and see `merge` in it
/// (`merge::landing_in_clone`: one such fetch at a time per clone, the merge act's included, with
/// a cancel flag that is never set, since a `git fetch` killed while it holds the ref lock would
/// leave the lock behind), on a thread of its own. Whether the clone holds the merge; `None` when
/// `cancel` is set first (the fetch then ends on its own, unwaited).
fn fetch_landing(dir: &Path, branch: &str, merge: &str, cancel: &AtomicBool) -> Option<bool> {
    let (tx, rx) = channel();
    let (dir, branch, merge) = (dir.to_path_buf(), branch.to_string(), merge.to_string());
    std::thread::spawn(move || {
        let _ = tx.send(super::merge::landing_in_clone(&dir, &branch, &merge));
    });
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(held) => return Some(held),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Some(false),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if cancel.load(Ordering::SeqCst) {
                    return None;
                }
            }
        }
    }
}

/// The arguments of the state read of `f`: `gh pr view`, or, while it has a merge act awaiting
/// its landing, `gh api graphql` (Issue 434). Both name github.com, whatever `GH_HOST` says.
pub(super) fn state_args(f: &Followed) -> Vec<String> {
    if f.act {
        let (owner, name) = f.repo.split_once('/').unwrap_or((&f.repo, ""));
        vec![
            "api".into(),
            "graphql".into(),
            "--hostname".into(),
            "github.com".into(),
            "-f".into(),
            format!("query={STATE_QUERY}"),
            "-f".into(),
            format!("owner={owner}"),
            "-f".into(),
            format!("name={name}"),
            "-F".into(),
            format!("number={}", f.pr),
        ]
    } else {
        vec![
            "pr".into(),
            "view".into(),
            f.pr.to_string(),
            "--repo".into(),
            format!("github.com/{}", f.repo),
            "--json".into(),
            STATE_FIELDS.into(),
        ]
    }
}

/// Read the state of `f` each interval until it is merged, or read in the other state than the
/// one it was followed in (`closed`): that read is sent to `states`. A failed read is read again,
/// without bound; it returns when cancelled. Each read open of a pull request followed open is
/// sent to `merges` (Issue 387). While the pull request has a merge act awaiting its landing
/// (`f.act`, Issue 434) the read is GraphQL's, and the poller does not return after sending a
/// merge, a close or a reopen: the loop holds such a read while the attempt is open, so it reads
/// again on its interval until the loop writes one and stops it.
///
/// Issue 1220: a read merged with a merge commit is sent only after the default branch was
/// fetched into the project's clone (`clone`, when it has one), which the workers' `git fetch
/// origin` reads; the read carries whether the clone then holds the merge (`CLONE_HOLDS_KEY`).
pub(super) fn poll_state(
    gh: &str,
    f: &Followed,
    clone: Option<&(PathBuf, String)>,
    interval: Duration,
    cancel: &AtomicBool,
    states: &Sender<StateDone>,
    merges: &Sender<MergeRead>,
) {
    let closed = f.closed;
    let owned = state_args(f);
    let args: Vec<&str> = owned.iter().map(String::as_str).collect();
    loop {
        if cancel.load(Ordering::SeqCst) {
            return;
        }
        let (started, started_ms) = (Instant::now(), now_ms());
        match run_gh(gh, &args, cancel) {
            Err(GhError::Cancelled) => return,
            Err(_) => {}
            Ok(text) => {
                let read = serde_json::from_str::<Value>(&text).ok().map(|v| {
                    if f.act {
                        v["data"]["repository"]["pullRequest"].clone()
                    } else {
                        v
                    }
                });
                if let Some(mut v) = read.filter(Value::is_object) {
                    let state = v["state"].as_str().unwrap_or("").to_string();
                    let state = state.as_str();
                    if state == "MERGED"
                        && let (Some(merge), Some((dir, branch))) =
                            (v["mergeCommit"]["oid"].as_str(), clone)
                    {
                        let Some(held) = fetch_landing(dir, branch, merge, cancel) else {
                            return;
                        };
                        v[CLONE_HOLDS_KEY] = json!(held);
                    }
                    if state == "OPEN" && !closed {
                        let _ = merges.send(MergeRead {
                            f: f.clone(),
                            head: v["headRefOid"].as_str().unwrap_or("").to_string(),
                            status: v["mergeStateStatus"].as_str().unwrap_or("").to_string(),
                            draft: v["isDraft"].as_bool().unwrap_or(false),
                            title: v["title"].as_str().map(str::to_string),
                            started,
                            started_ms,
                            queued: v["isInMergeQueue"].as_bool(),
                            timeline: queue_items(&v),
                            removal_reason: removal_reason(&v),
                            entry: v.get("mergeQueueEntry").filter(|e| e.is_object()).cloned(),
                        });
                        // Its base branch (`pr_base_read`, Issue 2566): the poller goes on.
                        if v["baseRefName"].is_string() {
                            let _ = states.send(StateDone {
                                f: f.clone(),
                                read: v.clone(),
                                started_ms,
                            });
                        }
                    }
                    if matches!(
                        (state, closed),
                        ("MERGED", _) | ("CLOSED", false) | ("OPEN", true)
                    ) {
                        let _ = states.send(StateDone {
                            f: f.clone(),
                            read: v,
                            started_ms,
                        });
                        if !f.act {
                            return;
                        }
                    }
                }
            }
        }
        sleep_unless(cancel, interval);
    }
}

/// Whether a state read of `repo#pr` begun at `started_ms` is not written (Issue 434): the pull
/// request's newest attempt of makibad's merge is open (held: the act's own answer is recorded
/// first), or its outcome was recorded at or after the read began (dropped: the read may show
/// GitHub before the act; the ledger keeps milliseconds only, so an equal time is dropped too).
pub(super) fn act_holds(c: &Connection, repo: &str, pr: i64, started_ms: i64) -> Result<bool> {
    let newest: Option<i64> = c
        .query_row(
            "SELECT id FROM events WHERE kind = 'merge_attempted'
               AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
               AND json_extract(payload_json, '$.pr') = ?2
             ORDER BY id DESC LIMIT 1",
            params![repo, pr],
            |r| r.get(0),
        )
        .optional()?;
    let Some(attempt) = newest else {
        return Ok(false);
    };
    let outcome_at: Option<String> = c
        .query_row(
            &format!(
                "SELECT occurred_at FROM events WHERE kind IN ({})
                   AND json_extract(payload_json, '$.attempt') = ?1 ORDER BY id LIMIT 1",
                super::door::MERGE_OUTCOMES
            ),
            [attempt],
            |r| r.get(0),
        )
        .optional()?;
    Ok(match outcome_at {
        None => true,
        Some(at) => parse_time(&at).is_none_or(|t| t >= started_ms),
    })
}

/// The time of event `id` in milliseconds since 1970, moved a minute early: the boundary after
/// which a queue item counts as the act's (makibad's clock and GitHub's are compared).
pub(super) fn boundary_of(c: &Connection, id: i64) -> Result<Option<i64>> {
    let at: Option<String> = c
        .query_row("SELECT occurred_at FROM events WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(at.and_then(|a| parse_time(&a)).map(|t| t - 60_000))
}

/// How a landing at `head` came about, from makibad's act records only (merge-act.md section 7):
/// `gate`, `unknown` or `hand`, and the attempt that decided it. The newest attempt at that head
/// decides: `merge_done` is `gate`; `merge_unknown` (not observed `merged_other_head`) is
/// `unknown`; `merge_enqueued` is `gate` only when the read's timeline shows exactly one addition
/// to the queue and no removal after the attempt (the queue's own removal at the landing aside,
/// `items_before_landing`), and no `merge_dequeued` ended it, else `unknown`; anything else is
/// `hand`. An allowance of the gate is never read.
fn merged_via(
    c: &Connection,
    repo: &str,
    pr: i64,
    head: &str,
    read: &Value,
) -> Result<(&'static str, Option<i64>)> {
    let attempt: Option<i64> = c
        .query_row(
            "SELECT id FROM events WHERE kind = 'merge_attempted'
               AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
               AND json_extract(payload_json, '$.pr') = ?2
               AND lower(json_extract(payload_json, '$.head')) = lower(?3)
             ORDER BY id DESC LIMIT 1",
            params![repo, pr, head],
            |r| r.get(0),
        )
        .optional()?;
    let Some(attempt) = attempt else {
        return Ok(("hand", None));
    };
    let outcome: Option<(String, Option<String>)> = c
        .query_row(
            &format!(
                "SELECT kind, json_extract(payload_json, '$.observed') FROM events
                 WHERE kind IN ({}) AND json_extract(payload_json, '$.attempt') = ?1
                 ORDER BY id LIMIT 1",
                super::door::MERGE_OUTCOMES
            ),
            [attempt],
            |r| r.try_into(),
        )
        .optional()?;
    let via = match outcome.as_ref().map(|(k, o)| (k.as_str(), o.as_deref())) {
        Some(("merge_done", _)) => "gate",
        Some(("merge_unknown", Some("merged_other_head"))) => return Ok(("hand", None)),
        Some(("merge_unknown", _)) => "unknown",
        Some(("merge_enqueued", _)) => {
            let dequeued: bool = c.query_row(
                "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'merge_dequeued'
                   AND json_extract(payload_json, '$.attempt') = ?1)",
                [attempt],
                |r| r.get(0),
            )?;
            let after = match (boundary_of(c, attempt)?, items_before_landing(read)) {
                (Some(b), Some(items)) if !dequeued => Some(
                    items
                        .into_iter()
                        .filter(|(_, t)| *t >= b)
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            };
            match after {
                Some(items) if items.len() == 1 && items[0].0 => "gate",
                _ => "unknown",
            }
        }
        // An attempt still open is held before this is read (`act_holds`).
        None => "unknown",
        Some(_) => return Ok(("hand", None)),
    };
    Ok((via, Some(attempt)))
}

/// Whether a watch that ended without a result for `reason` is watched again: a reason the
/// poller wrote, never one that ended the row for a merge or a close (`end_row`).
pub(super) fn retryable(reason: &str) -> bool {
    reason != "merged" && reason != "closed"
}

/// Issue 1892: whether a watch of `repo` that ended for `reason` is a `no_checks:` end in a
/// repository known to have no CI: the newest fetch of its project (`project` command) found no
/// CI file on the default branch, and no `ci_completed` was ever recorded for it. Such an end is
/// not watched again; the merge gate reads the base itself when the landing is asked for.
pub(super) fn known_without_ci(c: &Connection, repo: &str, reason: &str) -> Result<bool> {
    if !reason.starts_with("no_checks:") {
        return Ok(false);
    }
    Ok(c.query_row(
        "SELECT coalesce((SELECT json_extract(result_json, '$.result.no_ci') = 1 FROM commands
           WHERE verb = 'project' AND status = 'done'
             AND lower(json_extract(result_json, '$.result.repo')) = lower(?1)
             AND json_extract(result_json, '$.result.no_ci') IS NOT NULL
           ORDER BY id DESC LIMIT 1), 0)
         AND NOT EXISTS (SELECT 1 FROM events WHERE kind = 'ci_completed'
           AND lower(json_extract(payload_json, '$.repo')) = lower(?1))",
        [repo],
        |r| r.get(0),
    )?)
}

/// How many `kind` events makibad recorded for `head` of `repo#pr`: with `ci_watch_retried`, how
/// many times it watched that head again; with `ci_watch_failed`, how many watches of it already
/// ended without a result, so that an activation another path begins again (the attempt scout)
/// cannot keep the secretary from hearing for good.
pub(super) fn watch_events(
    c: &Connection,
    kind: &str,
    repo: &str,
    pr: i64,
    head: &str,
) -> Result<i64> {
    Ok(c.query_row(
        "SELECT COUNT(*) FROM events WHERE kind = ?1
           AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?2)
           AND json_extract(payload_json, '$.pr') = ?3
           AND json_extract(payload_json, '$.head_oid') = ?4",
        params![kind, repo, pr, head],
        |r| r.get(0),
    )?)
}

/// Issue 1892: whether the newest end without a result of `head` of `repo#pr` was told to the
/// secretary at once as one of a repository known to have no CI (`no_ci` in its
/// `ci_watch_failed`). An end held for a watch again is watched again even when the repository
/// became known to have no CI since: its next end is the one told.
fn told_without_ci(c: &Connection, repo: &str, pr: i64, head: &str) -> Result<bool> {
    Ok(c.query_row(
        "SELECT coalesce((SELECT json_extract(payload_json, '$.no_ci') = 1 FROM events
           WHERE kind = 'ci_watch_failed'
             AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
             AND json_extract(payload_json, '$.pr') = ?2
             AND json_extract(payload_json, '$.head_oid') = ?3
           ORDER BY id DESC LIMIT 1), 0)",
        params![repo, pr, head],
        |r| r.get(0),
    )?)
}

/// The head registered last for `repo#pr`, by any run.
fn registered_head(c: &Connection, repo: &str, pr: i64) -> Result<Option<String>> {
    Ok(c.query_row(
        "SELECT json_extract(payload_json, '$.head_oid') FROM events
         WHERE kind IN ('pr_opened', 'fix_pushed')
           AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
           AND json_extract(payload_json, '$.pr') = ?2
         ORDER BY id DESC LIMIT 1",
        params![repo, pr],
        |r| r.get(0),
    )
    .optional()?
    .flatten())
}

/// A row `watch_again` watches again once its delay is over, while it has tries left.
#[derive(Clone)]
pub(super) struct Ended {
    id: i64,
    repo: String,
    pr: i64,
    head: String,
    task: String,
    /// When this activation of the row began and ended: another path may begin it again.
    started_at: String,
    finished_at: Option<String>,
    /// `finished_at` as SQLite's `julianday`.
    finished: Option<f64>,
    /// How many times its head was watched again.
    tried: i64,
}

/// The rows `watch_again` speaks of, but for its delay and its bound: ledger only, so the pass
/// keeps them until the ledger changes and compares the time itself (Issue 2962).
pub(super) fn ended_without_result(c: &Connection) -> Result<Vec<Ended>> {
    let rows: Vec<(Ended, String)> = c
        .prepare(
            "SELECT p.id, p.repo, p.pr, p.head_oid, r.task_id, p.started_at, p.finished_at,
                    julianday(p.finished_at),
                    (SELECT json_extract(e.payload_json, '$.reason') FROM events e
                      WHERE e.kind = 'ci_watch_failed'
                        AND json_valid(e.payload_json)
                        AND lower(json_extract(e.payload_json, '$.repo')) = lower(p.repo)
                        AND json_extract(e.payload_json, '$.pr') = +p.pr
                        AND json_extract(e.payload_json, '$.head_oid') = p.head_oid
                      ORDER BY e.id DESC LIMIT 1)
             FROM pr_watches p JOIN runs r ON r.id = p.run_id
             WHERE p.status = 'failed' AND p.conclusion IS NULL
               AND p.id = (SELECT max(q.id) FROM pr_watches q
                           WHERE lower(q.repo) = lower(p.repo) AND q.pr = p.pr
                             AND q.head_oid = p.head_oid)
             ORDER BY p.id",
        )?
        .query_map([], |r| {
            Ok((
                Ended {
                    id: r.get(0)?,
                    repo: r.get(1)?,
                    pr: r.get(2)?,
                    head: r.get(3)?,
                    task: r.get(4)?,
                    started_at: r.get(5)?,
                    finished_at: r.get(6)?,
                    finished: r.get(7)?,
                    tried: 0,
                },
                r.get::<_, Option<String>>(8)?.unwrap_or_default(),
            ))
        })?
        .collect::<std::result::Result<_, _>>()?;
    let mut out = Vec::new();
    for (mut e, reason) in rows {
        if retryable(&reason) && still_wanted(c, &e)? {
            e.tried = watch_events(c, "ci_watch_retried", &e.repo, e.pr, &e.head)?;
            out.push(e);
        }
    }
    Ok(out)
}

/// Whether the head of `e` is still the one to watch: recorded last for a pull request that is
/// neither read closed nor merged (`end_merged` ends the rows of a merged one with the reason
/// `merged`), its end not told as one without CI.
fn still_wanted(c: &Connection, e: &Ended) -> Result<bool> {
    let gone: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'pr_merged'
           AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
           AND json_extract(payload_json, '$.pr') = ?2)
         OR coalesce((SELECT kind = 'pr_closed' FROM events
           WHERE kind IN ('pr_closed', 'pr_reopened', 'pr_opened', 'fix_pushed')
           AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
           AND json_extract(payload_json, '$.pr') = ?2
           ORDER BY id DESC LIMIT 1), 0)",
        params![e.repo, e.pr],
        |r| r.get(0),
    )?;
    Ok(!gone
        && !told_without_ci(c, &e.repo, e.pr, &e.head)?
        && registered_head(c, &e.repo, e.pr)?.as_deref() == Some(e.head.as_str()))
}

/// Issue 1806: each `failed` row whose newest watch result is a `ci_watch_failed` that ended
/// without a result (not a merge or a close), of the head recorded last for a pull request that
/// that is not closed or merged, finished at least `delay` ago, with tries left (`retries`), is watched
/// again as a new activation: `watching`, with `ci_watch_retried` and `ci_watch_started`. The
/// ledger holds the count, so the bound holds across a restart. A new head already replaced the
/// row (`superseded`), so it is not read here.
pub(super) fn watch_again(w: &StateWriter, delay: Duration, retries: i64) -> Result<()> {
    if retries <= 0 {
        return Ok(());
    }
    let ended = w.kept("prwatch: ended without a result", || {
        ended_without_result(w.conn())
    })?;
    if ended.is_empty() {
        return Ok(());
    }
    let now: f64 = w
        .conn()
        .query_row("SELECT julianday('now')", [], |r| r.get(0))?;
    let delay = delay.as_millis() as f64;
    for e in &ended {
        // A row whose end has no time that can be read is not watched again.
        let waited = e
            .finished
            .is_some_and(|at| (now - at) * 86400000.0 >= delay);
        if waited && e.tried < retries {
            watch_one_again(w, e, retries)?;
        }
    }
    Ok(())
}

/// Watch the row of `e` again, if what `ended_without_result` read of it still holds.
pub(super) fn watch_one_again(w: &StateWriter, e: &Ended, retries: i64) -> Result<()> {
    let Ended {
        id,
        repo,
        pr,
        head,
        task,
        started_at,
        finished_at,
        ..
    } = e;
    w.transaction(|w| {
        let c = w.conn();
        let done = watch_events(c, "ci_watch_retried", repo, *pr, head)?;
        if done >= retries || !still_wanted(c, e)? {
            return Ok(());
        }
        // The rerun this activation began as, with the attempt it took up (`take_up`).
        let rerun: Option<Value> = c
            .query_row(
                "SELECT payload_json FROM events WHERE kind = 'ci_rerun'
                   AND json_extract(payload_json, '$.watch_id') = ?1
                   AND json_extract(payload_json, '$.started_at') = ?2
                 ORDER BY id DESC LIMIT 1",
                params![id, started_at],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .and_then(|t| serde_json::from_str(&t).ok());
        let n = c.execute(
            "UPDATE pr_watches SET status = 'watching', conclusion = NULL,
               finished_at = NULL, started_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE id = ?1 AND status = 'failed' AND conclusion IS NULL
               AND started_at = ?2 AND finished_at = ?3",
            params![id, started_at, finished_at],
        )?;
        if n == 0 {
            return Ok(());
        }
        let stamp: String = c.query_row(
            "SELECT started_at FROM pr_watches WHERE id = ?1",
            [id],
            |r| r.get(0),
        )?;
        let watched = json!({"repo": repo, "pr": pr, "head_oid": head});
        let mut retried = watched.clone();
        retried["watch_id"] = json!(id);
        retried["started_at"] = json!(stamp);
        retried["attempt"] = json!(done + 1);
        // A watch that began as a rerun stays one (`is_rerun`).
        for (kind, payload) in [
            ("ci_watch_retried", &retried),
            ("ci_rerun", &retried),
            ("ci_watch_started", &watched),
        ] {
            let mut rerun_payload;
            let payload = if kind == "ci_rerun" {
                let Some(old) = &rerun else { continue };
                rerun_payload = retried.clone();
                for k in ["run_id", "run_attempt"] {
                    if let Some(v) = old.get(k) {
                        rerun_payload[k] = v.clone();
                    }
                }
                &rerun_payload
            } else {
                payload
            };
            write_event(w, kind, "makibad", Some(task), payload)?;
        }
        Ok(())
    })
}

/// End the `watching` row `id` (`failed`) with its `ci_watch_failed` and `reason`, no notice.
fn end_row(w: &StateWriter, id: i64, reason: &str) -> Result<()> {
    let (repo, pr, head, task): (String, i64, String, Option<String>) = w.conn().query_row(
        "SELECT p.repo, p.pr, p.head_oid, r.task_id FROM pr_watches p
         LEFT JOIN runs r ON r.id = p.run_id WHERE p.id = ?1",
        [id],
        |r| r.try_into(),
    )?;
    let n = w.conn().execute(
        "UPDATE pr_watches SET status = 'failed', conclusion = NULL,
           finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE id = ?1 AND status = 'watching'",
        [id],
    )?;
    if n == 0 {
        return Ok(());
    }
    write_event(
        w,
        "ci_watch_failed",
        "makibad",
        task.as_deref(),
        &json!({"repo": repo, "pr": pr, "head_oid": head, "reason": reason}),
    )?;
    Ok(())
}

/// End every `watching` row of `repo#pr` (the repository in any case) with `reason`.
fn end_watches(w: &StateWriter, repo: &str, pr: i64, reason: &str) -> Result<()> {
    let ids: Vec<i64> = {
        let mut q = w.conn().prepare(
            "SELECT id FROM pr_watches WHERE status = 'watching'
               AND lower(repo) = lower(?1) AND pr = ?2 ORDER BY id",
        )?;
        q.query_map(params![repo, pr], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?
    };
    for id in ids {
        end_row(w, id, reason)?;
    }
    Ok(())
}

/// The durable end: a `watching` row of a pull request with a `pr_merged` (also one registered
/// after the merge was recorded) ends with the reason `merged`.
pub(super) fn end_merged(w: &StateWriter) -> Result<()> {
    let ids = w.kept("prwatch: watching a merged one", || -> Result<Vec<i64>> {
        let mut q = w.conn().prepare(
            "SELECT p.id FROM pr_watches p WHERE p.status = 'watching'
               AND EXISTS (SELECT 1 FROM events e WHERE e.kind = 'pr_merged'
                           AND json_valid(e.payload_json)
                           AND lower(json_extract(e.payload_json, '$.repo')) = lower(p.repo)
                           AND json_extract(e.payload_json, '$.pr') = +p.pr)
             ORDER BY p.id",
        )?;
        Ok(q.query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?)
    })?;
    if ids.is_empty() {
        return Ok(());
    }
    w.transaction(|w| {
        for id in ids {
            end_row(w, id, "merged")?;
        }
        Ok(())
    })
}

/// Write one state read, in one transaction, only while its task still follows the same pull
/// request at the same generation. Whether anything was written.
pub(super) fn apply_state(w: &StateWriter, d: &StateDone) -> Result<bool> {
    w.transaction(|w| {
        let Some(f) = followed(w.conn(), Some(&d.f.task))?.into_iter().next() else {
            return Ok(false);
        };
        if !(f.repo.eq_ignore_ascii_case(&d.f.repo)
            && f.pr == d.f.pr
            && f.gen_reg == d.f.gen_reg
            && f.gen_close == d.f.gen_close)
        {
            return Ok(false);
        }
        let (task, repo, pr, v) = (f.task.as_str(), d.f.repo.as_str(), f.pr, &d.read);
        // While makibad's attempt is open, or for a read begun before its outcome was recorded,
        // nothing is written (Issue 434): the act's own answer comes first.
        if act_holds(w.conn(), repo, pr, d.started_ms)? {
            return Ok(false);
        }
        let event = |kind: &str, payload: Value| -> Result<i64> {
            write_event(w, kind, "makibad", Some(task), &payload)
        };
        match v["state"].as_str() {
            Some("MERGED") => {
                let head = v["headRefOid"].as_str();
                let allowed: bool = w.conn().query_row(
                    "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'acceptance_gate'
                       AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
                       AND json_extract(payload_json, '$.pr') = ?2
                       AND json_extract(payload_json, '$.head') = ?3
                       AND json_extract(payload_json, '$.allow') = 1)",
                    params![repo, pr, head],
                    |r| r.get(0),
                )?;
                // An allowance of the gate at that head is no proof that the allowed command ran
                // (Issue 424): the merge is classed from makibad's act records only (Issue 434),
                // and the allowance only chooses the text of a `hand` notice.
                let (via, attempt) = merged_via(w.conn(), repo, pr, head.unwrap_or(""), v)?;
                let mut payload = json!({"repo": repo, "pr": pr, "title": v["title"],
                       "merged_at": v["mergedAt"], "merge_commit": v["mergeCommit"]["oid"],
                       "task_id": task, "merged_by": v["mergedBy"]["login"],
                       "head_oid": v["headRefOid"], "merged_via": via});
                if let Some(attempt) = attempt {
                    payload["attempt"] = json!(attempt);
                }
                event("pr_merged", payload)?;
                end_watches(w, repo, pr, "merged")?;
                // Issue 1447: the merge closes the request for it.
                super::door::hand_merged(w, repo, pr)?;
                // Issue 432: a pending merge of a pull request that landed is nobody's to approve.
                super::door::withdraw_merge_entries(w, task, repo, pr, None, false, "the pull request landed")?;
                // Issue 1754: the landing ends the run's holds, and their questions with them.
                super::door::withdraw_hold_questions(w, task)?;
                // Issue 1810: the holds that waited for this landing are lifted.
                super::door::lift_holds_landed(w)?;
                let at = v["mergedAt"].as_str().unwrap_or("an unknown time");
                // A parked run whose pull request landed is brought back with that reason, and
                // told (Issue 283).
                super::park::wake_with_notice(
                    w,
                    task,
                    "landed",
                    json!({"repo": repo, "pr": pr}),
                    &format!("Your pull request {repo}#{pr} landed (merged at {at})."),
                )?;
                let by = v["mergedBy"]["login"]
                    .as_str()
                    .unwrap_or("an unknown account");
                let merge = v["mergeCommit"]["oid"]
                    .as_str()
                    .map_or("unknown", |m| &m[..m.len().min(7)]);
                // Issue 1557: makibad closes a task that left nothing to the secretary, however
                // it landed.
                let closed = super::close::landed(w, task, repo, pr)?;
                let next = if closed {
                    "makibad closed the task: nothing is left open."
                } else {
                    "close the task."
                };
                // Every merge is told (Issue 424), whatever made it.
                let notice = if via == "gate" {
                    format!(
                        "Pull request {repo}#{pr} of task {task} landed (makibad's merge) (by {by}, at {at}, merge commit {merge}): {next}"
                    )
                } else if via == "unknown" {
                    format!(
                        "Pull request {repo}#{pr} of task {task} landed; makibad cannot tell whether its attempt or another merge landed it (by {by}, at {at}, merge commit {merge}): {next}"
                    )
                } else if allowed {
                    format!(
                        "Pull request {repo}#{pr} of task {task} was merged by hand (by {by}, at {at}, merge commit {merge}); the gate allowed that head, but makiba saw no gated merge command run: {next}"
                    )
                } else {
                    format!(
                        "Pull request {repo}#{pr} of task {task} was merged by hand outside makiba's gate (by {by}, at {at}, merge commit {merge}): {next}"
                    )
                };
                // Issue 1220: whether the project's clone, which the workers fetch, holds the
                // landing, as the merge act tells it (Issue 1210).
                let notice = match v[CLONE_HOLDS_KEY].as_bool() {
                    Some(true) => format!("{notice} {}", super::merge::CLONE_HOLDS),
                    Some(false) => format!("{notice} {}", super::merge::CLONE_LACKS),
                    None => notice,
                };
                // A task closed here asks nothing of the secretary (Issue 1557).
                if closed {
                    let told = super::door::notice(w, AGENT_SECRETARY, task, &notice)?;
                    super::delivery::hold(w, told)?;
                } else {
                    super::verify::notify_secretary(w, Some(task), &notice)?;
                }
                Ok(true)
            }
            // A pull request closed without its merge: it will not land as it is (belt.md 4.3).
            Some("CLOSED") if !f.closed => {
                // A queue act of a pull request read closed ends first (Issue 434).
                match super::door::act_awaiting(w.conn(), repo, pr)? {
                    Some(a) if a.queue => {
                        super::door::merge_dequeued(w, task, repo, pr, &a, "closed")?;
                    }
                    Some(_) => {}
                    // And a stay in the queue makibad did not make (Issue 476).
                    None => {
                        if let Some((_, head)) = open_stay(w.conn(), repo, pr)? {
                            super::door::merge_dequeued_with(
                                w, task, repo, pr, &head, None, "closed", None,
                            )?;
                        }
                    }
                }
                event(
                    "pr_closed",
                    json!({"repo": repo, "pr": pr, "title": v["title"], "task_id": task}),
                )?;
                end_watches(w, repo, pr, "closed")?;
                super::door::withdraw_merge_entries(w, task, repo, pr, None, false, "the pull request was closed")?;
                super::verify::notify_secretary(
                    w,
                    Some(task),
                    &format!(
                        "Pull request {repo}#{pr} of task {task} was closed without a merge outside makiba; if it is reopened, record its head with makiba pr pushed to watch its CI again."
                    ),
                )?;
                Ok(true)
            }
            Some("OPEN") if f.closed => {
                event(
                    "pr_reopened",
                    json!({"repo": repo, "pr": pr, "task_id": task}),
                )?;
                super::verify::notify_secretary(
                    w,
                    Some(task),
                    &format!(
                        "Pull request {repo}#{pr} of task {task} was reopened outside makiba; record its head with makiba pr pushed to watch its CI again."
                    ),
                )?;
                Ok(true)
            }
            // Issue 2566: the base branch of an open one, when it is not the one recorded last.
            Some("OPEN") => {
                let Some(base) = v["baseRefName"].as_str() else {
                    return Ok(false);
                };
                if base_read(w.conn(), repo, pr)?.as_deref() == Some(base) {
                    return Ok(false);
                }
                event(
                    "pr_base_read",
                    json!({"repo": repo, "pr": pr, "task_id": task, "base": base}),
                )?;
                Ok(true)
            }
            _ => Ok(false),
        }
    })
}

/// Issue 2566: the base branch of `repo#pr` as an open read saw it last (`pr_base_read`, written
/// when it changes), `None` before the first one.
pub(in crate::daemon) fn base_read(
    c: &Connection,
    repo: &str,
    pr: i64,
) -> rusqlite::Result<Option<String>> {
    c.query_row(
        "SELECT json_extract(payload_json, '$.base') FROM events
         WHERE kind = 'pr_base_read'
           AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
           AND json_extract(payload_json, '$.pr') = ?2
         ORDER BY id DESC LIMIT 1",
        params![repo, pr],
        |r| r.get(0),
    )
    .optional()
}

#[cfg(test)]
mod tests;
