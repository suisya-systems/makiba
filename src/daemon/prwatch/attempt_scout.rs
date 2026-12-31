//! The attempt scout (Issue 427).

use super::*;

/// A row whose newer attempt would be taken up: decided (`completed`) or unreadable (`failed`),
/// of the head recorded last for its pull request, whose newest `ci_completed` is `failed`, of a
/// scouted run (`scouted_runs`). Keyed by `id` and `finished_at`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Candidate {
    pub(super) id: i64,
    pub(super) finished_at: String,
    pub(super) repo: String,
    pub(super) pr: i64,
    pub(super) head: String,
    /// The task that follows the pull request.
    task: String,
}

/// A newer attempt a scout saw, for the candidate it was started for.
pub(super) struct Seen {
    pub(super) id: i64,
    finished_at: String,
    repo: String,
    pr: i64,
    head: String,
    pub(super) run_id: i64,
    pub(super) run_attempt: i64,
}

pub(super) struct Scout {
    pub(super) finished_at: String,
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) handle: Option<JoinHandle<()>>,
}

impl Scout {
    pub(super) fn stop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// The runs whose pull request is scouted: each run of `follows` (as `followed` read them), and
/// each `failed` run closed less than a day before `now` (the window `followed` gives a completed
/// run outside every range; a run whose launch or terminal was lost is `failed`, and its pull
/// request may still be rerun). Of these, those whose current pull request has no `pr_merged` and
/// is not read closed: `(run id, task, repo, pr)`.
fn scouted_runs(
    c: &Connection,
    follows: &[Followed],
    now: Now,
) -> Result<Vec<(i64, String, String, i64)>> {
    let mut tasks: Vec<String> = follows.iter().map(|f| f.task.clone()).collect();
    let mut q = c.prepare(&format!(
        "SELECT task_id FROM runs WHERE status = 'failed' AND completed_at IS NOT NULL
           AND {now} - julianday(completed_at) <= 1.0 ORDER BY id",
    ))?;
    let failed: Vec<String> = q
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    for t in failed {
        if !tasks.contains(&t) {
            tasks.push(t);
        }
    }
    let mut q = c.prepare(&format!(
        // The run's current pull request is read once, as in `followed` (Issue 1203), not again
        // for each `pr_merged` of the ledger.
        "WITH cur AS MATERIALIZED (
           SELECT r.id, r.task_id, {repo} AS repo, {pr} AS pr FROM runs r WHERE r.task_id = ?1)
         SELECT r.id, r.task_id, r.repo, r.pr FROM cur r
         WHERE r.repo IS NOT NULL AND r.pr IS NOT NULL AND NOT {closed}
           AND NOT EXISTS (SELECT 1 FROM events e WHERE e.kind = 'pr_merged'
                           AND json_valid(e.payload_json)
                           AND lower(json_extract(e.payload_json, '$.repo')) = lower(r.repo)
                           AND json_extract(e.payload_json, '$.pr') = r.pr)",
        repo = current_pr_sql("r", "repo"),
        pr = current_pr_sql("r", "pr"),
        closed = pr_closed_sql("r"),
    ))?;
    let mut out = Vec::new();
    for t in tasks {
        if let Some(run) = q.query_row([&t], |r| r.try_into()).optional()? {
            out.push(run);
        }
    }
    Ok(out)
}

/// The candidates (`Candidate`), read from the ledger: the scan of every pass and the check in
/// the transaction that takes one up. The row is that of the head recorded last for the pull
/// request of a scouted run (`scouted_runs`), when that run recorded the head last (Issue 817).
pub(super) fn scout_candidates(c: &Connection) -> Result<Vec<Candidate>> {
    scout_candidates_of(c, &followed(c, None)?, Now::Clock)
}

/// The followed pull requests and the candidates among them, for the pass (Issue 2962): read
/// together (`of_followed`), at one time, and kept together until the ledger changes or a day is
/// over that may end a follow or a scouted run (`day_ends`). So no candidate is of a list from
/// before a commit that changed it.
pub(super) fn scouted_kept(w: &StateWriter) -> Result<(Vec<Followed>, Vec<Candidate>)> {
    let now = w.now_ms();
    w.kept_until(now, "prwatch: followed and scouted", || {
        let ends = day_ends(w.conn(), now)?;
        let both = of_followed(w, now, |follows| {
            scout_candidates_of(w.conn(), follows, Now::At(now))
        })?;
        Ok((both, ends))
    })
}

/// `scout_candidates` of the followed pull requests `follows`, as `followed` read them, at `now`.
pub(super) fn scout_candidates_of(
    c: &Connection,
    follows: &[Followed],
    now: Now,
) -> Result<Vec<Candidate>> {
    let mut out: Vec<Candidate> = Vec::new();
    for (run, task, f_repo, f_pr) in scouted_runs(c, follows, now)? {
        // The head recorded last; its row whatever the case of the repository, as `rerun`. The
        // run that recorded it is the one the head is scouted for (Issue 817), whichever run the
        // row was first made for.
        let current: Option<(Option<String>, Option<String>, Option<i64>)> = c
            .query_row(
                "SELECT json_extract(payload_json, '$.repo'), json_extract(payload_json, '$.head_oid'),
                        run_id
                 FROM events
                 WHERE kind IN ('pr_opened', 'fix_pushed')
                   AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
                   AND json_extract(payload_json, '$.pr') = ?2
                 ORDER BY id DESC LIMIT 1",
                params![f_repo, f_pr],
                |r| r.try_into(),
            )
            .optional()?;
        let Some((Some(repo), Some(head), Some(by))) = current else {
            continue;
        };
        if by != run {
            continue;
        }
        // The newest row of the head first, then whether it ended: an older row of another case
        // (written before Issue 584) is not taken up while a newer watches.
        let row: Option<(i64, String)> = c
            .query_row(
                "SELECT id, finished_at FROM
                   (SELECT id, status, finished_at FROM pr_watches
                    WHERE lower(repo) = lower(?1) AND pr = ?2 AND head_oid = ?3
                    ORDER BY id DESC LIMIT 1)
                 WHERE status IN ('completed', 'failed') AND finished_at IS NOT NULL",
                params![repo, f_pr, head],
                |r| r.try_into(),
            )
            .optional()?;
        let Some((id, finished_at)) = row else {
            continue;
        };
        let newest: Option<String> = c
            .query_row(
                "SELECT json_extract(payload_json, '$.status') FROM events
                 WHERE kind = 'ci_completed'
                   AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
                   AND json_extract(payload_json, '$.pr') = ?2
                   AND json_extract(payload_json, '$.head_oid') = ?3
                 ORDER BY id DESC LIMIT 1",
                params![repo, f_pr, head],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        if newest.as_deref() != Some("failed") || out.iter().any(|o| o.id == id) {
            continue;
        }
        out.push(Candidate {
            id,
            finished_at,
            repo,
            pr: f_pr,
            head,
            task,
        });
    }
    Ok(out)
}

/// The attempts of `repo#pr` at `head` already concluded on, by run, from the ledger: the
/// `run_attempts` of every `ci_completed` of the head, and the `run_attempt` of every `ci_rerun`
/// makibad saw of it whose activation concluded: a `ci_completed` of the head after it with no
/// other activation of the head (`ci_watch_started` after the take-up's own) begun between. A
/// take-up that ended unreadable and was then watched again by `pr pushed` has not concluded on
/// its attempt, whatever that later watch writes.
pub(super) fn consumed_attempts(
    c: &Connection,
    repo: &str,
    pr: i64,
    head: &str,
) -> Result<HashMap<i64, i64>> {
    let mut out: HashMap<i64, i64> = HashMap::new();
    let mut put = |run: i64, attempt: i64| {
        let e = out.entry(run).or_insert(attempt);
        *e = (*e).max(attempt);
    };
    let of_head = |t: &str| {
        format!(
            "json_valid({t}.payload_json)
             AND lower(json_extract({t}.payload_json, '$.repo')) = lower(?1)
             AND json_extract({t}.payload_json, '$.pr') = ?2
             AND json_extract({t}.payload_json, '$.head_oid') = ?3"
        )
    };
    let mut q = c.prepare(&format!(
        "SELECT json_extract(e.payload_json, '$.run_attempts') FROM events e
         WHERE e.kind = 'ci_completed' AND {}
           AND json_extract(e.payload_json, '$.run_attempts') IS NOT NULL",
        of_head("e")
    ))?;
    let baselines: Vec<String> = q
        .query_map(params![repo, pr, head], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    for text in baselines {
        let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        for (run, n) in m {
            if let (Ok(run), Some(n)) = (run.parse::<i64>(), n.as_i64()) {
                put(run, n);
            }
        }
    }
    let mut q = c.prepare(&format!(
        "SELECT json_extract(r.payload_json, '$.run_id'), json_extract(r.payload_json, '$.run_attempt')
         FROM events r
         WHERE r.kind = 'ci_rerun' AND {}
           AND json_extract(r.payload_json, '$.run_id') IS NOT NULL
           AND json_extract(r.payload_json, '$.run_attempt') IS NOT NULL
           AND EXISTS (SELECT 1 FROM events e WHERE e.kind = 'ci_completed' AND e.id > r.id
                       AND {}
                       AND NOT EXISTS (
                         SELECT 1 FROM events s WHERE s.kind = 'ci_watch_started'
                           AND s.id < e.id AND {}
                           AND s.id > (SELECT min(s0.id) FROM events s0
                                       WHERE s0.kind = 'ci_watch_started' AND s0.id > r.id
                                         AND {})))",
        of_head("r"),
        of_head("e"),
        of_head("s"),
        of_head("s0")
    ))?;
    let seen: Vec<(i64, i64)> = q
        .query_map(params![repo, pr, head], |r| r.try_into())?
        .collect::<std::result::Result<_, _>>()?;
    for (run, attempt) in seen {
        put(run, attempt);
    }
    Ok(out)
}

/// Whether `attempt` of `run` is newer than every attempt of it concluded on (none: the first).
pub(super) fn newer(consumed: &HashMap<i64, i64>, run: i64, attempt: i64) -> bool {
    attempt >= 2 && attempt > consumed.get(&run).copied().unwrap_or(1)
}

/// Read the runs of the candidate's head each interval until one has a newer attempt. A failed
/// read, the program missing included, is read again without bound; `None`: cancelled.
pub(super) fn scout(
    prog: &str,
    c: &Candidate,
    consumed: &HashMap<i64, i64>,
    interval: Duration,
    cancel: &AtomicBool,
) -> Option<Seen> {
    loop {
        if cancel.load(Ordering::SeqCst) {
            return None;
        }
        match run_attempts(prog, &c.repo, &c.head, cancel) {
            Err(GhError::Cancelled) => return None,
            Err(_) => {}
            Ok(runs) => {
                if let Some((run_id, run_attempt, _)) =
                    runs.into_iter().find(|(r, a, _)| newer(consumed, *r, *a))
                {
                    return Some(Seen {
                        id: c.id,
                        finished_at: c.finished_at.clone(),
                        repo: c.repo.clone(),
                        pr: c.pr,
                        head: c.head.clone(),
                        run_id,
                        run_attempt,
                    });
                }
            }
        }
        sleep_unless(cancel, interval);
    }
}

/// Take up the row of a newer attempt seen, in one transaction, only while it is still the same
/// candidate and the attempt is still newer than every attempt concluded on. Whether it was.
pub(super) fn apply_seen(w: &StateWriter, s: &Seen) -> Result<bool> {
    w.transaction(|w| {
        let Some(c) = scout_candidates(w.conn())?
            .into_iter()
            .find(|c| c.id == s.id && c.finished_at == s.finished_at)
        else {
            return Ok(false);
        };
        if !(c.repo == s.repo && c.pr == s.pr && c.head == s.head) {
            return Ok(false);
        }
        if !newer(
            &consumed_attempts(w.conn(), &c.repo, c.pr, &c.head)?,
            s.run_id,
            s.run_attempt,
        ) {
            return Ok(false);
        }
        take_up(
            w,
            c.id,
            &c.task,
            &c.repo,
            c.pr,
            &c.head,
            Some((s.run_id, s.run_attempt)),
        )?;
        Ok(true)
    })
}

#[cfg(test)]
mod tests;
