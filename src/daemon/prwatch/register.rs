//! `makiba pr`: the watch of a head, and a rerun.

use super::*;

/// What `makiba pr` did to the row of the head.
#[derive(Debug, PartialEq, Eq)]
pub struct Registered {
    pub watch_id: i64,
    pub status: String,
}

/// `pr opened|pushed`: the event, every other `watching` row of the PR `superseded`, and the row
/// of `head` `watching` (a new row; a `superseded` or `failed` one of the same head is taken up
/// again as a new activation; a `completed` or already `watching` one is left as it is).
pub fn register(
    w: &StateWriter,
    kind: &str,
    task: &str,
    repo: &str,
    pr: i64,
    head: &str,
) -> Result<Registered> {
    register_with(w, kind, task, repo, pr, head, false)
}

/// As `register`; `base_merge` (Issues 358, 1194) marks a `fix_pushed` head that is a merge commit
/// of the base onto the head recorded before, which the fix budget of a range task does not count.
pub fn register_with(
    w: &StateWriter,
    kind: &str,
    task: &str,
    repo: &str,
    pr: i64,
    head: &str,
    base_merge: bool,
) -> Result<Registered> {
    register_replacing(w, kind, task, repo, pr, head, base_merge, None)
}

/// As `register_with`; `replaces` (Issue 2375): the pull request a `pr_opened` replaces and the
/// test commit whose failed run there it takes as its test-first proof, written into the event
/// as `replaces` and `proof_head` (read by `door::failed_heads`).
#[allow(clippy::too_many_arguments)]
pub fn register_replacing(
    w: &StateWriter,
    kind: &str,
    task: &str,
    repo: &str,
    pr: i64,
    head: &str,
    base_merge: bool,
    replaces: Option<&(i64, String)>,
) -> Result<Registered> {
    let mut payload = json!({"repo": repo, "pr": pr, "head_oid": head});
    if base_merge {
        payload["base_merge"] = json!(true);
    }
    if let Some((n1, m)) = replaces {
        payload["replaces"] = json!(n1);
        payload["proof_head"] = json!(m);
    }
    w.transaction(|w| {
        write_event(w, kind, "makibad", Some(task), &payload)?;
        w.conn().execute(
            "UPDATE pr_watches SET status = 'superseded',
               finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE lower(repo) = lower(?1) AND pr = ?2 AND head_oid != ?3 AND status = 'watching'",
            params![repo, pr, head],
        )?;
        let run_id: Option<i64> = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .optional()?;
        let existing: Option<(i64, String)> = w
            .conn()
            .query_row(
                "SELECT id, status FROM pr_watches
                 WHERE lower(repo) = lower(?1) AND pr = ?2 AND head_oid = ?3
                 ORDER BY id DESC LIMIT 1",
                params![repo, pr, head],
                |r| r.try_into(),
            )
            .optional()?;
        let (watch_id, status) = match existing {
            None => {
                w.conn().execute(
                    "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES (?1, ?2, ?3, ?4)",
                    params![repo, pr, head, run_id],
                )?;
                (w.conn().last_insert_rowid(), "watching".to_string())
            }
            Some((id, s)) if s == "superseded" || s == "failed" => {
                w.conn().execute(
                    "UPDATE pr_watches SET status = 'watching', conclusion = NULL, finished_at = NULL,
                       run_id = ?2, started_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                     WHERE id = ?1",
                    params![id, run_id],
                )?;
                (id, "watching".to_string())
            }
            Some((id, s)) => return Ok(Registered { watch_id: id, status: s }),
        };
        write_event(
            w,
            "ci_watch_started",
            "makibad",
            Some(task),
            &json!({"repo": repo, "pr": pr, "head_oid": head}),
        )?;
        Ok(Registered { watch_id, status })
    })
}

/// Whether the activation `stamp` of watch `id` is a rerun (Issue 375): `pr rerun` began it,
/// which its `ci_rerun` event names. Read from the ledger, so it holds across a restart.
pub(super) fn is_rerun(w: &StateWriter, id: i64, stamp: &str) -> Result<bool> {
    Ok(w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'ci_rerun'
           AND json_extract(payload_json, '$.watch_id') = ?1
           AND json_extract(payload_json, '$.started_at') = ?2)",
        params![id, stamp],
        |r| r.get(0),
    )?)
}

/// Why `pr rerun` watched nothing.
#[derive(Debug, PartialEq, Eq)]
pub enum RerunRefused {
    /// No watch of the head was ever recorded for the pull request.
    NotRecorded,
    /// The head recorded last for the pull request is this other one.
    NotCurrent(String),
    /// The newest `ci_completed` of the head is passed.
    Passed,
}

/// `pr rerun` (Issue 375): the head recorded last for the pull request, whose CI was decided
/// (`completed`) or could not be read (`failed`), is watched again as a new activation, which
/// `ci_rerun` (with the watch's id and its new `started_at`) marks as a rerun's; a `watching`
/// row is left as it is. No new head is recorded: no `pr_opened` or `fix_pushed`, and no other
/// watch is touched.
pub fn rerun(
    w: &StateWriter,
    task: &str,
    repo: &str,
    pr: i64,
    head: &str,
) -> Result<std::result::Result<Registered, RerunRefused>> {
    w.transaction(|w| {
        let row = match rerun_row(w.conn(), repo, pr, head)? {
            Ok(row) if row.status == "watching" => return Ok(Ok(row)),
            Ok(row) => row,
            Err(e) => return Ok(Err(e)),
        };
        Ok(Ok(take_up(w, row.watch_id, task, repo, pr, head, None)?))
    })
}

/// The row a rerun of `head` is watched on, as it stands, or why none is: the checks of `rerun`,
/// which the door asks too before it reruns the failed jobs itself (Issue 2734).
pub(in crate::daemon) fn rerun_row(
    c: &Connection,
    repo: &str,
    pr: i64,
    head: &str,
) -> Result<std::result::Result<Registered, RerunRefused>> {
    let recorded: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM pr_watches
           WHERE lower(repo) = lower(?1) AND pr = ?2 AND head_oid = ?3)",
        params![repo, pr, head],
        |r| r.get(0),
    )?;
    if !recorded {
        return Ok(Err(RerunRefused::NotRecorded));
    }
    // The head recorded last; `register` keeps one row of a head whatever the case of the
    // repository (Issue 584), and the newest is the one it took up.
    let current_head: Option<String> = c
        .query_row(
            "SELECT json_extract(payload_json, '$.head_oid')
             FROM events
             WHERE kind IN ('pr_opened', 'fix_pushed')
               AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
               AND json_extract(payload_json, '$.pr') = ?2
             ORDER BY id DESC LIMIT 1",
            params![repo, pr],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    if current_head.as_deref() != Some(head) {
        return Ok(Err(RerunRefused::NotCurrent(
            current_head.unwrap_or_default(),
        )));
    }
    let existing: Option<(i64, String)> = c
        .query_row(
            "SELECT id, status FROM pr_watches
             WHERE lower(repo) = lower(?1) AND pr = ?2 AND head_oid = ?3
             ORDER BY id DESC LIMIT 1",
            params![repo, pr, head],
            |r| r.try_into(),
        )
        .optional()?;
    let Some((watch_id, status)) = existing else {
        return Ok(Err(RerunRefused::NotRecorded));
    };
    if status == "watching" {
        return Ok(Ok(Registered { watch_id, status }));
    }
    let newest: Option<String> = c
        .query_row(
            "SELECT json_extract(payload_json, '$.status') FROM events
             WHERE kind = 'ci_completed'
               AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
               AND json_extract(payload_json, '$.pr') = ?2
               AND json_extract(payload_json, '$.head_oid') = ?3
             ORDER BY id DESC LIMIT 1",
            params![repo, pr, head],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    if newest.as_deref() == Some("passed") {
        return Ok(Err(RerunRefused::Passed));
    }
    if status == "superseded" {
        // The head recorded last always has its row taken up; kept for a row edited by hand.
        return Ok(Err(RerunRefused::NotCurrent(head.to_string())));
    }
    Ok(Ok(Registered { watch_id, status }))
}

/// Whether the attempt scout reads `head` of the pull request now, so that a newer attempt of its
/// runs is seen without any record (Issue 2734).
pub(in crate::daemon) fn scouted(c: &Connection, repo: &str, pr: i64, head: &str) -> Result<bool> {
    Ok(scout_candidates(c)?
        .iter()
        .any(|s| s.pr == pr && s.head == head && s.repo.eq_ignore_ascii_case(repo)))
}

/// The take-up of `pr rerun` and of a newer attempt seen (Issue 427), in the caller's
/// transaction: the row `id` `watching` as a new activation, and its `ci_rerun` (with the watch's
/// id and its new `started_at`, and the run and attempt `seen` when makibad saw it) and
/// `ci_watch_started`.
pub(super) fn take_up(
    w: &StateWriter,
    id: i64,
    task: &str,
    repo: &str,
    pr: i64,
    head: &str,
    seen: Option<(i64, i64)>,
) -> Result<Registered> {
    let c = w.conn();
    let run_id: Option<i64> = c
        .query_row("SELECT id FROM runs WHERE task_id = ?1", [task], |r| {
            r.get(0)
        })
        .optional()?;
    c.execute(
        "UPDATE pr_watches SET status = 'watching', conclusion = NULL, finished_at = NULL,
           run_id = ?2, started_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE id = ?1",
        params![id, run_id],
    )?;
    let stamp: String = c.query_row(
        "SELECT started_at FROM pr_watches WHERE id = ?1",
        [id],
        |r| r.get(0),
    )?;
    let watched = json!({"repo": repo, "pr": pr, "head_oid": head});
    let mut payload = watched.clone();
    payload["watch_id"] = json!(id);
    payload["started_at"] = json!(stamp);
    if let Some((run, attempt)) = seen {
        payload["run_id"] = json!(run);
        payload["run_attempt"] = json!(attempt);
    }
    for (kind, payload) in [("ci_rerun", &payload), ("ci_watch_started", &watched)] {
        write_event(w, kind, "makibad", Some(task), payload)?;
    }
    Ok(Registered {
        watch_id: id,
        status: "watching".into(),
    })
}
