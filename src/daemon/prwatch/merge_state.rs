//! The merge state (Issue 387) and what an open read saw.

use super::*;

/// An open read of a followed pull request: its head and merge state, and when the call began.
#[derive(Debug, Clone)]
pub(super) struct MergeRead {
    pub(super) f: Followed,
    pub(super) head: String,
    /// `mergeStateStatus`, empty when absent.
    pub(super) status: String,
    /// `isDraft`.
    pub(super) draft: bool,
    /// `title`, when given.
    pub(super) title: Option<String>,
    pub(super) started: Instant,
    /// When the call began, on the wall clock (milliseconds since 1970), compared with the
    /// ledger's times (Issue 434).
    pub(super) started_ms: i64,
    /// `isInMergeQueue`; `None` when the read does not carry it (`gh pr view`).
    pub(super) queued: Option<bool>,
    /// The queue items of the timeline (`queue_items`).
    pub(super) timeline: Option<Vec<(bool, i64)>>,
    /// GitHub's reason of the newest queue item when it is a removal (`removal_reason`, Issue
    /// 476).
    pub(super) removal_reason: Option<String>,
    /// `mergeQueueEntry` as read (`id`, `state`, `position`), when the read carries one (Issue
    /// 575).
    pub(super) entry: Option<Value>,
}

/// An open read of a pull request with no act of makibad awaiting its landing, in the caller's
/// transaction (Issue 476): when it has an open stay in the queue that makibad did not make
/// (`open_stay`), its rules are those of a queue act (`apply_queue`) but for the removal: with no
/// attempt to bound the timeline, and a stay recorded perhaps long after GitHub answered the
/// membership read, a removal ends the stay when it is the newest queue item of the timeline
/// (newer than every addition, so after the one the stay began with), whatever makibad's clock
/// says. The note is the stay's (its event id).
pub(super) fn stay_queue(
    w: &StateWriter,
    r: &MergeRead,
    notes: &HashMap<i64, (String, i64, Instant)>,
    interval: Duration,
    hand: bool,
) -> Result<QueueStep> {
    let (task, repo, pr) = (r.f.task.as_str(), r.f.repo.as_str(), r.f.pr);
    let Some((stay, head)) = open_stay(w.conn(), repo, pr)? else {
        return Ok(QueueStep::Nothing);
    };
    // A read begun before the outcome of an attempt made during the stay is not the stay's.
    if act_holds(w.conn(), repo, pr, r.started_ms)? {
        return Ok(QueueStep::Nothing);
    }
    let end = |why: &str, reason: Option<&str>| {
        super::door::merge_dequeued_with(w, task, repo, pr, &head, None, why, reason)
    };
    if !r.head.is_empty() && !r.head.eq_ignore_ascii_case(&head) {
        end("head moved", None)?;
        return Ok(QueueStep::Ended(stay));
    }
    let key = DequeueKey::Stay(stay);
    match r.queued {
        Some(true) => {
            if hand {
                request_dequeue(w, r, &head, key)?;
            } else {
                tell_hand_unmergeable(w, r, &head)?;
            }
            Ok(QueueStep::Clear(stay))
        }
        Some(false) if dequeue_open(w.conn(), key)? => Ok(QueueStep::Nothing),
        Some(false) => {
            let removed = r.timeline.as_ref().is_some_and(|items| {
                items
                    .iter()
                    .max_by_key(|(_, t)| *t)
                    .is_some_and(|(added, _)| !added)
            });
            if !removed {
                return Ok(QueueStep::Clear(stay));
            }
            match notes.get(&stay).map(|n| n.2) {
                Some(t) if r.started >= t + interval => {
                    end("left the queue", r.removal_reason.as_deref())?;
                    Ok(QueueStep::Ended(stay))
                }
                Some(_) => Ok(QueueStep::Nothing),
                None => Ok(QueueStep::Note(stay)),
            }
        }
        None => Ok(QueueStep::Nothing),
    }
}

/// Record what an open read saw (`pr_read`, Issue 405), in one transaction, while its task still
/// follows the same pull request at the same generation: only when its head or its merge state's
/// class differs from the newest `pr_read` of that pull request, or its title from the newest
/// title recorded for it. Whether it was recorded.
pub(super) fn record_read(w: &StateWriter, r: &MergeRead) -> Result<bool> {
    if r.head.is_empty() {
        return Ok(false);
    }
    let class = merge_class(&r.status, r.draft);
    w.transaction(|w| {
        if followed(w.conn(), Some(&r.f.task))?.first() != Some(&r.f) {
            return Ok(false);
        }
        let (repo, pr) = (r.f.repo.as_str(), r.f.pr);
        // The newest `field` of the events `kinds` of this pull request: `None` with no event.
        let newest = |kinds: &str, field: &str| -> Result<Option<Option<String>>> {
            Ok(w.conn()
                .query_row(
                    &format!(
                        "SELECT json_extract(payload_json, '$.{field}') FROM events
                         WHERE kind IN ({kinds})
                           AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
                           AND json_extract(payload_json, '$.pr') = ?2
                         ORDER BY id DESC LIMIT 1"
                    ),
                    params![repo, pr],
                    |q| q.get::<_, Option<String>>(0),
                )
                .optional()?)
        };
        let head = newest("'pr_read'", "head_oid")?.flatten();
        let seen = newest("'pr_read'", "merge_state")?.flatten();
        let title = newest("'pr_read', 'pr_closed', 'pr_merged'", "title")?;
        let same = head.is_some_and(|h| h.eq_ignore_ascii_case(&r.head))
            && seen.as_deref() == Some(class.as_str())
            && title.is_some_and(|t| t == r.title);
        if same {
            return Ok(false);
        }
        write_event(
            w,
            "pr_read",
            "makibad",
            Some(&r.f.task),
            &json!({"repo": repo, "pr": pr, "task_id": r.f.task,
                    "head_oid": r.head, "title": r.title, "merge_state": class,
                    "merge_state_status": r.status, "is_draft": r.draft}),
        )?;
        Ok(true)
    })
}

/// The newest of `reads` for each task, in the order of those newest reads: an older read queued
/// in the same pass is never told after the newer one the CI notice may already have used.
pub(super) fn newest_per_task(reads: Vec<MergeRead>) -> Vec<MergeRead> {
    let mut out: Vec<MergeRead> = Vec::new();
    for r in reads {
        out.retain(|o| o.f.task != r.f.task);
        out.push(r);
    }
    out
}

/// Whether `r` began before the loop received its head's passed CI result (`ci`): such a read
/// may have been answered before the CI passed, so it is no change of a green head.
pub(super) fn began_before_ci(r: &MergeRead, ci: Option<&Instant>) -> bool {
    ci.is_some_and(|t| r.started < *t)
}

pub(super) fn told_key(repo: &str, pr: i64, head: &str) -> (String, i64, String) {
    (repo.to_lowercase(), pr, head.to_lowercase())
}

/// The class of a merge state: `draft` (whatever the status), `ready`, `behind`, `conflict`,
/// `blocked`, `unknown` (not computed yet) or `other:<status>`.
pub(super) fn merge_class(status: &str, draft: bool) -> String {
    if draft {
        return "draft".into();
    }
    match status {
        "CLEAN" | "HAS_HOOKS" | "UNSTABLE" => "ready".into(),
        "BEHIND" => "behind".into(),
        "DIRTY" => "conflict".into(),
        "BLOCKED" => "blocked".into(),
        "UNKNOWN" | "" => "unknown".into(),
        other => format!("other:{other}"),
    }
}

/// What is known of a head's merge state when its notice is written.
pub(super) enum MergeSeen<'a> {
    /// A read of that head: `mergeStateStatus` and `isDraft`.
    Read(&'a str, bool),
    /// Followed, but no read of that head came in time.
    NotRead,
    /// No state poller reads the pull request.
    NotFollowed,
}

/// The sentence that says whether GitHub lets the pull request merge now. Its first parenthesised
/// token is the state, which `told_from_notice` reads back.
pub(super) fn merge_sentence(seen: MergeSeen, repo: &str, pr: i64) -> String {
    let (status, draft) = match seen {
        MergeSeen::Read(s, d) => (s, d),
        MergeSeen::NotRead => {
            return " Whether it can merge is not known yet (not read); makibad tells you once it reads it.".into();
        }
        MergeSeen::NotFollowed => {
            return format!(
                " makibad does not read this pull request's merge state (not followed): read it with the tool pull (action view, repo {repo}, pr {pr}) before telling anyone it is ready. Where it is its task's current pull request, makibad asks the person to merge it by hand itself, and a notice names the request."
            );
        }
    };
    match merge_class(status, draft).as_str() {
        "draft" => " It is a draft and cannot merge (DRAFT).".into(),
        "ready" => format!(" GitHub reads it as mergeable now ({status})."),
        "behind" => " It is behind its base (BEHIND); that alone is no reason to update it: makibad tells you when it is ready for the queue, or updates it itself.".into(),
        "conflict" => " It conflicts with its base and cannot merge (DIRTY): the base must be merged in and the conflict resolved.".into(),
        "blocked" => " GitHub blocks its merge (BLOCKED): find what blocks it (reviews, required checks, rules) before telling anyone it is ready.".into(),
        "unknown" => " Whether it can merge is not known yet (UNKNOWN); makibad tells you once GitHub has computed it.".into(),
        _ => format!(" GitHub reads a merge state makiba does not know ({status}): find out whether it can merge before telling anyone it is ready."),
    }
}

/// The class a stored notice told, from its first parenthesised token; `None` for a pull request
/// not followed, or a notice with no token.
fn told_from_notice(body: &str) -> Option<String> {
    let open = body.find('(')?;
    let close = open + body[open..].find(')')?;
    Some(match &body[open + 1..close] {
        "not followed" => return None,
        "not read" => "unknown".into(),
        "DRAFT" => "draft".into(),
        token => merge_class(token, false),
    })
}

/// A change of the merge state of a green head, told once (Issue 387). Only a computed state of
/// the run's newest recorded head, whose newest CI result is `passed`, of the pull request and
/// generation still followed, is a change; one equal to the class last told is not. With none
/// told by this process (a restart), the class is read back from the newest stored notice of that
/// head; when no notice names one (one written before Issue 387, or of a pull request not followed
/// then), the first computed state is told. The class now told, if it is to be remembered.
pub(super) fn apply_merge(
    w: &StateWriter,
    r: &MergeRead,
    told: Option<&String>,
) -> Result<Option<String>> {
    let class = merge_class(&r.status, r.draft);
    if class == "unknown" || r.head.is_empty() {
        return Ok(None);
    }
    w.transaction(|w| {
        if followed(w.conn(), Some(&r.f.task))?.first() != Some(&r.f) {
            return Ok(None);
        }
        let (repo, pr, task) = (r.f.repo.as_str(), r.f.pr, r.f.task.as_str());
        let newest = newest_head(w.conn(), task)?;
        if !newest.is_some_and(|h| h.eq_ignore_ascii_case(&r.head)) {
            return Ok(None);
        }
        let ci: Option<String> = w
            .conn()
            .query_row(
                "SELECT json_extract(payload_json, '$.status') FROM events
                 WHERE kind = 'ci_completed'
                   AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
                   AND json_extract(payload_json, '$.pr') = ?2
                   AND lower(json_extract(payload_json, '$.head_oid')) = lower(?3)
                 ORDER BY id DESC LIMIT 1",
                params![repo, pr, r.head],
                |q| q.get(0),
            )
            .optional()?
            .flatten();
        if ci.as_deref() != Some("passed") {
            return Ok(None);
        }
        let short = &r.head[..r.head.len().min(7)];
        let before = match told {
            Some(c) => Some(c.clone()),
            None => w
                .conn()
                .query_row(
                    "SELECT body FROM messages WHERE recipient = ?1 AND kind = 'notice'
                       AND (lower(substr(body, 1, length(?2))) = lower(?2)
                            OR lower(substr(body, 1, length(?3))) = lower(?3))
                     ORDER BY id DESC LIMIT 1",
                    params![
                        AGENT_SECRETARY,
                        format!("CI passed for {repo}#{pr} at {short}:"),
                        format!("The merge state of {repo}#{pr} at {short},")
                    ],
                    |q| q.get::<_, String>(0),
                )
                .optional()?
                .and_then(|b| told_from_notice(&b)),
        };
        if before.as_ref() == Some(&class) {
            return Ok(Some(class));
        }
        super::verify::notify_secretary(
            w,
            Some(task),
            &format!(
                "The merge state of {repo}#{pr} at {short}, whose CI passed, changed:{}",
                merge_sentence(MergeSeen::Read(&r.status, r.draft), repo, pr)
            ),
        )?;
        Ok(Some(class))
    })
}
