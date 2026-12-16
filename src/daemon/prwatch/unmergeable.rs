//! An `UNMERGEABLE` queue entry (Issue 575).

use super::*;

/// What a dequeue request is for: a queue act (its attempt) or a stay queued outside makibad (its
/// `merge_queue_entered`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::daemon) enum DequeueKey {
    Act(i64),
    Stay(i64),
}

impl DequeueKey {
    fn column(self) -> (&'static str, i64) {
        match self {
            DequeueKey::Act(a) => ("$.attempt", a),
            DequeueKey::Stay(s) => ("$.stay", s),
        }
    }
}

/// The outcomes of every `queue_dequeue_requested` of `key`, oldest first: `None` while open.
fn dequeue_outcomes(c: &Connection, key: DequeueKey) -> Result<Vec<Option<String>>> {
    let (path, id) = key.column();
    let mut st = c.prepare(&format!(
        "SELECT (SELECT json_extract(o.payload_json, '$.outcome') FROM events o
                  WHERE o.kind = 'queue_dequeue_ended'
                    AND json_extract(o.payload_json, '$.request') = r.id
                  ORDER BY o.id LIMIT 1)
         FROM events r WHERE r.kind = 'queue_dequeue_requested'
           AND json_extract(r.payload_json, '{path}') = ?1
         ORDER BY r.id"
    ))?;
    let rows = st.query_map([id], |q| q.get::<_, Option<String>>(0))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Whether `key` has a dequeue request no outcome ends yet.
pub(super) fn dequeue_open(c: &Connection, key: DequeueKey) -> Result<bool> {
    Ok(dequeue_outcomes(c, key)?.iter().any(Option::is_none))
}

/// In the caller's transaction: for a read in the queue at `head` whose entry is `UNMERGEABLE`,
/// one `queue_dequeue_requested` of `key`, unless it has one open or one that ended other than
/// `not_sent` (nothing was sent and the entry may turn `UNMERGEABLE` again). No notice.
pub(super) fn request_dequeue(
    w: &StateWriter,
    r: &MergeRead,
    head: &str,
    key: DequeueKey,
) -> Result<()> {
    let Some(entry) = r.entry.as_ref() else {
        return Ok(());
    };
    if entry["state"].as_str() != Some("UNMERGEABLE") {
        return Ok(());
    }
    if dequeue_outcomes(w.conn(), key)?
        .iter()
        .any(|o| o.as_deref() != Some("not_sent"))
    {
        return Ok(());
    }
    let (attempt, stay) = match key {
        DequeueKey::Act(a) => (Some(a), None),
        DequeueKey::Stay(s) => (None, Some(s)),
    };
    write_event(
        w,
        "queue_dequeue_requested",
        "makibad",
        Some(&r.f.task),
        &json!({
            "repo": r.f.repo, "pr": r.f.pr, "head": head, "task_id": r.f.task,
            "attempt": attempt, "stay": stay, "entry": entry, "boot": super::merge::boot(),
        }),
    )?;
    Ok(())
}

/// In the caller's transaction, with `MAKIBA_UNMERGEABLE_HAND` off (Issue 618): for a read in the
/// queue at `head` of a stay queued outside makibad whose entry is `UNMERGEABLE`, one notice to the
/// secretary naming the pull request and its head, once per head: a stored notice of the same
/// pull request and head (its first words) means nothing is written.
pub(super) fn tell_hand_unmergeable(w: &StateWriter, r: &MergeRead, head: &str) -> Result<()> {
    if r.entry.as_ref().and_then(|e| e["state"].as_str()) != Some("UNMERGEABLE") {
        return Ok(());
    }
    let (repo, pr) = (r.f.repo.as_str(), r.f.pr);
    let start = format!("{repo}#{pr} at {head} was queued outside makibad");
    let told: bool = w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM messages WHERE sender = 'makibad' AND recipient = ?1
           AND kind = 'notice' AND lower(substr(body, 1, length(?2))) = lower(?2))",
        params![AGENT_SECRETARY, start],
        |q| q.get(0),
    )?;
    if told {
        return Ok(());
    }
    super::door::notice(
        w,
        AGENT_SECRETARY,
        &r.f.task,
        &format!(
            "{start} and its merge queue entry is UNMERGEABLE; makibad leaves it in the queue ({HAND_ENV} is not dequeue). Read why on the pull request and fix the cause, or take it out of the queue. https://github.com/{repo}/pull/{pr}"
        ),
    )?;
    Ok(())
}

/// Whether `key` is still the pull request's act or stay in the queue.
pub(in crate::daemon) fn dequeue_key_holds(
    c: &Connection,
    repo: &str,
    pr: i64,
    key: DequeueKey,
) -> Result<bool> {
    Ok(match key {
        DequeueKey::Act(attempt) => {
            super::door::act_awaiting(c, repo, pr)?.is_some_and(|a| a.queue && a.attempt == attempt)
        }
        DequeueKey::Stay(stay) => open_stay(c, repo, pr)?.is_some_and(|(s, _)| s == stay),
    })
}

/// The project's default branch of `task`'s run, and whether the run has a code worktree.
pub(in crate::daemon) fn run_base(c: &Connection, task: &str) -> Result<Option<(String, bool)>> {
    Ok(c.query_row(
        "SELECT COALESCE(p.default_branch, 'main'),
                (SELECT worktree FROM run_launch WHERE run_id = r.id AND kind = 'code'
                 ORDER BY id DESC LIMIT 1) IS NOT NULL
         FROM runs r LEFT JOIN projects p ON p.id = r.project_id WHERE r.task_id = ?1",
        [task],
        |q| q.try_into(),
    )
    .optional()?)
}

/// The wait of a head makibad took out of the merge queue (Issue 575), in the caller's
/// transaction: a `queue_readiness` with verdict `update`, reason `unmergeable`, `waiting` true and
/// the entries ahead (`waits_for`); `dequeue` is the `merge_dequeued` that took it out. Its verdict
/// makes the `merge` verb refuse the head and keeps it out of the readiness candidates until the
/// wait ends (`end_wait`).
#[allow(clippy::too_many_arguments)]
pub(in crate::daemon) fn unmergeable_wait(
    w: &StateWriter,
    task: &str,
    repo: &str,
    pr: i64,
    head: &str,
    dequeue: i64,
    ahead: &[i64],
    pr_base: Option<&str>,
) -> Result<i64> {
    let base = run_base(w.conn(), task)?.map(|(b, _)| b);
    write_event(
        w,
        "queue_readiness",
        "makibad",
        Some(task),
        &json!({
            "repo": repo, "pr": pr, "head_oid": head, "task_id": task, "base": base,
            "base_tip": null, "ci_base": null, "merge_state": null, "verdict": "update",
            "reason": "unmergeable", "landings": [], "watched": false, "command": null,
            "waiting": true, "waits_for": ahead, "dequeue": dequeue, "pr_base": pr_base,
        }),
    )
}

/// An open wait (`unmergeable_wait`): the newest `queue_readiness` of the run's newest recorded
/// head of a followed pull request read open.
#[derive(Debug, Clone)]
pub(super) struct Wait {
    id: i64,
    pub(super) f: Followed,
    head: String,
    pub(super) waits_for: Vec<i64>,
}

/// Every open wait (of `task` only, when given).
pub(super) fn open_waits(c: &Connection, task: Option<&str>) -> Result<Vec<Wait>> {
    open_waits_of(c, followed(c, task)?)
}

/// `open_waits` of the followed pull requests `follows`, as `followed` read them.
pub(super) fn open_waits_of(c: &Connection, follows: Vec<Followed>) -> Result<Vec<Wait>> {
    let mut out = Vec::new();
    for f in follows {
        if f.closed {
            continue;
        }
        let Some(head) = newest_head(c, &f.task)? else {
            continue;
        };
        let Some(r) = newest_readiness(c, &f.repo, f.pr, &head)? else {
            continue;
        };
        if r.verdict != "update" || r.reason.as_deref() != Some("unmergeable") || !r.waiting {
            continue;
        }
        let payload: Option<String> = c.query_row(
            "SELECT payload_json FROM events WHERE id = ?1",
            [r.id],
            |q| q.get(0),
        )?;
        let v: Value = payload
            .and_then(|p| serde_json::from_str(&p).ok())
            .unwrap_or(Value::Null);
        let waits_for = v["waits_for"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_i64).collect())
            .unwrap_or_default();
        out.push(Wait {
            id: r.id,
            f,
            head,
            waits_for,
        });
    }
    Ok(out)
}

/// Whether a pull request as the membership read answered it has left the merge queue: merged,
/// closed, or open out of the queue.
fn gone_from_queue(v: &Value) -> Option<&'static str> {
    match v["state"].as_str()? {
        "MERGED" => Some("merged"),
        "CLOSED" => Some("closed"),
        "OPEN" if v["isInMergeQueue"].as_bool() == Some(false) => Some("left the queue"),
        _ => None,
    }
}

/// The open waits of the read's repository that existed when it was started (`mark`), whose every
/// entry ahead it answered as gone from the queue, and which it answered for the pull request
/// itself with its base (`baseRefName`) and out of the queue, end (`end_wait`). A wait with no
/// entry ahead needs that answer too: no wait ends on the base the dequeue read. An entry not
/// answered or still queued, or the pull request itself unanswered, without its base, or queued
/// again, ends nothing. An entry answered `OPEN` out of the queue counts as gone only when an
/// earlier read of the same wait (`seen`, a smaller `seq`) answered it gone too: one answer of a
/// pull request that is landing may show it out of the queue before it shows it merged. How each
/// entry left is this read's answer.
///
/// `apply_waits`, with the entries ahead earlier reads answered gone (`seen`), which it updates.
pub(super) fn apply_waits_seen(
    w: &StateWriter,
    read: &MemberRead,
    seen: &mut GoneSeen,
) -> Result<()> {
    let waits = open_waits(w.conn(), None)?;
    seen.retain(|id, _| waits.iter().any(|o| o.id == *id));
    for wait in waits {
        if !wait.f.repo.eq_ignore_ascii_case(&read.m.repo) || wait.id > read.m.mark {
            continue;
        }
        // Diff review round 3: only a read made for the pull request's current follow (the same
        // generation: no close, reopen or new head recorded since the read began).
        if !read.m.reads.iter().any(|(f, _)| *f == wait.f) {
            continue;
        }
        let Some((_, own)) = read.waited.iter().find(|(p, _)| *p == wait.f.pr) else {
            continue;
        };
        let Some(current) = own["baseRefName"].as_str() else {
            continue;
        };
        if own["state"].as_str() != Some("OPEN") || own["isInMergeQueue"].as_bool() != Some(false) {
            continue;
        }
        let earlier = seen.entry(wait.id).or_default();
        let mut left: Vec<(i64, &str)> = Vec::new();
        let mut all = true;
        for n in &wait.waits_for {
            let Some((_, v)) = read.waited.iter().find(|(p, _)| p == n) else {
                all = false;
                continue;
            };
            let Some(how) = gone_from_queue(v) else {
                earlier.remove(n);
                all = false;
                continue;
            };
            let first = *earlier.entry(*n).or_insert(read.seq);
            if how == "left the queue" && first >= read.seq {
                all = false;
            }
            left.push((*n, how));
        }
        if all {
            end_wait(w, &wait, &left, current)?;
        }
    }
    Ok(())
}

/// End `wait` (Issue 575), in one transaction, when it is still open for the same follow and head
/// and the pull request has no act awaiting its landing, no open stay and no `update` running: a
/// second `queue_readiness` (`waiting` false, `left`: each entry ahead and how it left, `pr_base`:
/// the branch the pull request targets as the read that ended the wait shows it) and one notice to
/// the secretary. For a run with a code worktree (Issue 1807) the record's `command` is makibad's
/// own `update` of the waited head with that base, written here as the readiness pass writes one
/// (`readiness`: the record), which the push pass runs and whose new head it records and watches;
/// for a run with none, `command` is null and the notice says what to do. Whether it wrote.
pub(super) fn end_wait(
    w: &StateWriter,
    wait: &Wait,
    left: &[(i64, &str)],
    pr_base: &str,
) -> Result<bool> {
    let task = wait.f.task.as_str();
    w.transaction(|w| {
        let Some(now) = open_waits(w.conn(), Some(task))?
            .into_iter()
            .find(|o| o.id == wait.id && o.f == wait.f && o.head == wait.head)
        else {
            return Ok(false);
        };
        let (repo, pr) = (now.f.repo.as_str(), now.f.pr);
        // Queued again (by makibad's act, or a stay queued outside it), or an update running: the
        // wait stays open.
        if super::door::act_awaiting(w.conn(), repo, pr)?.is_some()
            || open_stay(w.conn(), repo, pr)?.is_some()
            || update_running(w.conn(), task)?.is_some()
        {
            return Ok(false);
        }
        let Some((base, has_worktree)) = run_base(w.conn(), task)? else {
            return Ok(false);
        };
        let listed: Vec<Value> = left
            .iter()
            .map(|(n, how)| json!({"pr": n, "how": how}))
            .collect();
        let record = write_event(
            w,
            "queue_readiness",
            "makibad",
            Some(task),
            &json!({
                "repo": repo, "pr": pr, "head_oid": now.head, "task_id": task, "base": base,
                "base_tip": null, "ci_base": null, "merge_state": null, "verdict": "update",
                "reason": "unmergeable", "landings": [], "watched": false, "command": null,
                "waiting": false, "waits_for": [], "left": listed, "dequeue_wait": wait.id,
                "pr_base": pr_base,
            }),
        )?;
        // Issue 1807: makibad's own update with the pull request's base, as the readiness pass
        // writes one, named by the record.
        let command = if has_worktree {
            let args = json!({"task": task, "base": pr_base, "repo": repo, "pr": pr,
                              "head": now.head, "readiness": record});
            w.conn().execute(
                "INSERT INTO commands (actor, verb, args_json) VALUES ('makibad', 'update', ?1)",
                [args.to_string()],
            )?;
            let command = w.conn().last_insert_rowid();
            w.conn().execute(
                "UPDATE events SET payload_json = json_set(payload_json, '$.command', ?1)
                 WHERE id = ?2",
                params![command, record],
            )?;
            Some(command)
        } else {
            None
        };
        let why = if left.is_empty() {
            "it was taken out of the merge queue as UNMERGEABLE, with no entry ahead of it"
                .to_string()
        } else {
            let named: Vec<String> = left.iter().map(|(n, how)| format!("#{n} {how}")).collect();
            format!(
                "the entries ahead of it in the merge queue have left it ({})",
                named.join(", ")
            )
        };
        let at = &now.head[..now.head.len().min(7)];
        let link = format!("https://github.com/{repo}/pull/{pr}");
        let what = if let Some(command) = command {
            format!(
                "makibad is updating it with {pr_base} (update command {command}): it records and watches the new head, and tells you whether it can be queued once its CI passes; if the update merges nothing, makibad judges {at} again. Do not call update for it."
            )
        } else {
            format!(
                "Its run has no code worktree, so update cannot run: have the branch take {pr_base} in and record the new head with pr pushed; if it already holds {pr_base}, record {} again with pr pushed and makibad judges it again.",
                now.head
            )
        };
        super::door::notice(
            w,
            AGENT_SECRETARY,
            task,
            &format!(
                "makibad's wait for {repo}#{pr} at {at} has ended: {why}. {what} Do not queue it at {at}. {link}"
            ),
        )?;
        Ok(true)
    })
}

/// Whether the end of a wait (`end_wait`'s record `record` of `head`) is released for a judgement
/// again (Issue 575, queue-ready.md rule 5): after the record, an `update` of `task` with the
/// record's `pr_base` ended `done` and no `branch_updated` of the task followed the record (the
/// update merged nothing), or the same head was recorded again (`fix_pushed`, `pr pushed`). An
/// update the door recorded (its `command_received`) is after the record only when that event
/// came after it, by event id (Issue 925: the wall clock can step back between the two); the
/// update the record names (`command`, makibad's own, Issue 1807) is after it by that name alone;
/// only another update with no `command_received` is placed by its time.
pub(super) fn wait_released(c: &Connection, task: &str, record: i64, head: &str) -> Result<bool> {
    Ok(c.query_row(
        "SELECT
           EXISTS (SELECT 1 FROM commands c
                    WHERE c.verb = 'update' AND c.status = 'done'
                      AND json_extract(c.args_json, '$.task') = ?1
                      AND json_extract(c.args_json, '$.base') = json_extract(e.payload_json, '$.pr_base')
                      AND (c.id = json_extract(e.payload_json, '$.command')
                           OR EXISTS (SELECT 1 FROM events r
                                    WHERE r.kind = 'command_received' AND r.id > e.id
                                      AND json_extract(r.payload_json, '$.command_id') = c.id)
                           OR (NOT EXISTS (SELECT 1 FROM events r
                                            WHERE r.kind = 'command_received'
                                              AND json_extract(r.payload_json, '$.command_id') = c.id)
                               AND c.received_at >= e.occurred_at)))
           AND NOT EXISTS (SELECT 1 FROM events b
                            WHERE b.kind = 'branch_updated' AND b.id > e.id
                              AND json_extract(b.payload_json, '$.task_id') = ?1)
           OR EXISTS (SELECT 1 FROM events f
                       WHERE f.kind = 'fix_pushed' AND f.id > e.id AND f.run_id = e.run_id
                         AND lower(json_extract(f.payload_json, '$.head_oid')) = lower(?3))
         FROM events e WHERE e.id = ?2",
        params![task, record, head],
        |q| q.get(0),
    )
    .optional()?
    .unwrap_or(false))
}
