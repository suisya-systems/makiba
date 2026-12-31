//! Queue readiness (Issue 475): its records and candidates.

use super::*;

/// The head of the run's current pull request, as `current_pr_sql` finds its number: the newest
/// registration, else the newest watch of the run (a watch with no registration).
pub(in crate::daemon) fn newest_head(c: &Connection, task: &str) -> Result<Option<String>> {
    Ok(c.query_row(
        "SELECT coalesce(
           (SELECT json_extract(e.payload_json, '$.head_oid') FROM events e
            WHERE e.run_id = u.id AND e.kind IN ('pr_opened', 'fix_pushed')
            ORDER BY e.id DESC LIMIT 1),
           (SELECT p.head_oid FROM pr_watches p WHERE p.run_id = u.id
            ORDER BY p.id DESC LIMIT 1))
         FROM runs u WHERE u.task_id = ?1",
        [task],
        |q| q.get(0),
    )
    .optional()?
    .flatten())
}

/// A `queue_readiness` as recorded: its event id, verdict and reason, and, for reason
/// `unmergeable` (Issue 575), whether it is the wait for the entries ahead; its base tip, and the
/// mark of the rule that wrote it (Issue 914; none on a record of a rule before, or not an integer).
pub(in crate::daemon) struct Recorded {
    pub id: i64,
    pub verdict: String,
    pub reason: Option<String>,
    pub waiting: bool,
    pub base_tip: Option<String>,
    pub rule: Option<i64>,
}

/// The newest `queue_readiness` of `repo#pr` at `head`.
pub(in crate::daemon) fn newest_readiness(
    c: &Connection,
    repo: &str,
    pr: i64,
    head: &str,
) -> Result<Option<Recorded>> {
    Ok(c.query_row(
        "SELECT id, json_extract(payload_json, '$.verdict'), json_extract(payload_json, '$.reason'),
                coalesce(json_extract(payload_json, '$.waiting'), 0),
                CASE WHEN json_type(payload_json, '$.base_tip') = 'text'
                     THEN json_extract(payload_json, '$.base_tip') END,
                CASE WHEN json_type(payload_json, '$.rule') = 'integer'
                     THEN json_extract(payload_json, '$.rule') END
         FROM events WHERE kind = 'queue_readiness'
           AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
           AND json_valid(payload_json) AND json_extract(payload_json, '$.pr') = ?2
           AND lower(json_extract(payload_json, '$.head_oid')) = lower(?3)
         ORDER BY id DESC LIMIT 1",
        params![repo, pr, head],
        |q| {
            Ok(Recorded {
                id: q.get(0)?,
                verdict: q.get(1)?,
                reason: q.get(2)?,
                waiting: q.get::<_, i64>(3)? != 0,
                base_tip: q.get(4)?,
                rule: q.get(5)?,
            })
        },
    )
    .optional()?)
}

/// The `update` command of `task` still `accepted`, if any.
pub(in crate::daemon) fn update_running(c: &Connection, task: &str) -> Result<Option<i64>> {
    Ok(c.query_row(
        "SELECT id FROM commands WHERE verb = 'update' AND status = 'accepted'
           AND json_extract(args_json, '$.task') = ?1 ORDER BY id LIMIT 1",
        [task],
        |q| q.get(0),
    )
    .optional()?)
}

/// Where the readiness of `task`'s head is read: the project's clone, its default branch and the
/// run's branch; `None` while it is no candidate (Issue 1663, for makibad's own merge request).
pub(in crate::daemon) fn reading_of(
    w: &StateWriter,
    repos: &Path,
    task: &str,
) -> Result<Option<(PathBuf, String, String)>> {
    let all = followed_kept(w)?;
    let judged = all.iter().filter(|f| f.task == task).cloned().collect();
    Ok(ready_candidates_of(w.conn(), repos, &all, judged)?
        .into_iter()
        .next()
        .map(|c| (c.dir, c.base, c.branch)))
}

/// A head's newest `queue_readiness` `hold` (Issue 573): its event id, its base tip and the pull
/// requests it named, each with its head and the files of the conflict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Held {
    pub(super) id: i64,
    pub(super) base_tip: Option<String>,
    pub(super) holds: Vec<(i64, String, Vec<String>)>,
}

impl Held {
    /// The pull requests and heads the hold named, by number.
    pub(super) fn set(&self) -> Vec<(i64, String)> {
        let mut s: Vec<(i64, String)> = self
            .holds
            .iter()
            .map(|(pr, head, _)| (*pr, head.to_lowercase()))
            .collect();
        s.sort();
        s
    }
}

/// The `hold` event `id` as a `Held`.
fn held_of(c: &Connection, id: i64, base_tip: Option<String>) -> Result<Held> {
    let raw: Option<String> = c
        .query_row(
            "SELECT json_extract(payload_json, '$.holds') FROM events WHERE id = ?1",
            [id],
            |q| q.get(0),
        )
        .optional()?
        .flatten();
    let listed: Value = raw
        .and_then(|r| serde_json::from_str(&r).ok())
        .unwrap_or(Value::Null);
    let holds = listed
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|h| {
                    Some((
                        h["pr"].as_i64()?,
                        h["head"].as_str()?.to_string(),
                        h["files"]
                            .as_array()
                            .map(|f| {
                                f.iter()
                                    .filter_map(|x| x.as_str().map(String::from))
                                    .collect()
                            })
                            .unwrap_or_default(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Held {
        id,
        base_tip,
        holds,
    })
}

/// Whether `from` waits for `to` by the person's merge orders (Issue 338) not yet landed, directly
/// or through other followed pull requests of `all` (Issue 1195): an order after a pull request
/// names the followed one of that number in the same repository, and an order after an Issue
/// names each followed pull request whose run is of the order's project and names the Issue in
/// its `issue_refs`. Ledger only.
fn order_waits(c: &Connection, all: &[Followed], from: &Followed, to: &Followed) -> Result<bool> {
    let same = |a: &Followed, b: &Followed| a.pr == b.pr && a.repo.eq_ignore_ascii_case(&b.repo);
    let mut seen: Vec<&Followed> = vec![from];
    let mut next: Vec<&Followed> = vec![from];
    while let Some(f) = next.pop() {
        for o in super::gate::person_orders(c, &f.repo, f.pr)? {
            if o.landed {
                continue;
            }
            for g in all {
                if g.closed
                    || !g.repo.eq_ignore_ascii_case(&f.repo)
                    || seen.iter().any(|s| same(s, g))
                {
                    continue;
                }
                let named = if o.after == "pr" {
                    g.pr == o.number
                } else {
                    let Some(project) = o.project.as_deref() else {
                        continue;
                    };
                    c.query_row(
                        "SELECT EXISTS (SELECT 1 FROM runs r JOIN projects p ON p.id = r.project_id
                           WHERE r.task_id = ?1 AND p.slug = ?2
                             AND EXISTS (SELECT 1 FROM json_each(CASE WHEN json_valid(r.issue_refs)
                                                                 THEN r.issue_refs ELSE '[]' END) j
                                         WHERE j.value = ?3))",
                        params![g.task, project, super::belt::issue_ref(project, o.number)],
                        |q| q.get::<_, bool>(0),
                    )?
                };
                if !named {
                    continue;
                }
                if same(g, to) {
                    return Ok(true);
                }
                seen.push(g);
                next.push(g);
            }
        }
    }
    Ok(false)
}

/// The place of a pull request told ready among those out of the queue (Issue 2689); the earlier
/// goes first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    /// Since this event: its `ready` record, or the end of a merge hold that came after it. What
    /// was told ready during the hold goes before it, so it is judged against that.
    At(i64),
    /// Under a merge hold: it cannot land, so it goes after every one that can.
    Held,
}

/// What `auto_merge::hold_and_lift` read of each pull request (repository lowercased, number), so
/// that one judging of the candidates reads each once.
type HoldsRead = HashMap<(String, i64), (bool, Option<i64>)>;

/// The place of `f`, told ready at `head` by the event `ready`. A hold with a hand-merge request
/// for the head (`merge hand`) is not counted: that pull request can land, by the person's hand,
/// and no reader judges it again meanwhile (Issue 1589).
fn place_of(
    c: &Connection,
    all: &[Followed],
    holds: &mut HoldsRead,
    f: &Followed,
    head: &str,
    ready: i64,
) -> Result<Place> {
    let key = (f.repo.to_lowercase(), f.pr);
    let (stands, lifted) = match holds.get(&key) {
        Some(read) => *read,
        None => {
            let read = super::auto_merge::hold_and_lift(c, all, &f.repo, f.pr)?;
            holds.insert(key, read);
            read
        }
    };
    if stands && !super::door::hand_requested(c, &f.repo, f.pr, head)? {
        return Ok(Place::Held);
    }
    Ok(Place::At(lifted.map_or(ready, |l| l.max(ready))))
}

/// The peers of `x` among the followed pull requests `all` (queue-overlap.md section 3.2): of the
/// same repository, not read closed, at their newest recorded head, and in the merge queue, or
/// told ready (their head's newest `queue_readiness`) before `x` was and not being updated (no
/// `update` of their task `accepted`), one per pull request (the run that registered it last).
/// `x` is a candidate of `ready_candidates`, so it is not in the queue itself. Out of the queue,
/// the person's merge orders (Issue 1195) come before the order of the ready verdicts: a pull
/// request that waits for `x` is no peer, and one `x` waits for is a peer once told ready,
/// whenever that was. Then the merge holds (Issue 2689, `place_of`): one under a hold is no peer.
/// `mine`: the place of `x` when it was told ready. With the peers comes the newest place of one
/// that goes before `x` by its place (not by an order alone), one in the queue included.
fn peers_of(
    c: &Connection,
    all: &[Followed],
    holds: &mut HoldsRead,
    x: &Followed,
    mine: Option<Place>,
) -> Result<(Vec<super::ready::Peer>, Option<Place>)> {
    let mut out = Vec::new();
    let mut newest = None;
    for (i, o) in all.iter().enumerate() {
        if o.task == x.task || o.pr == x.pr || o.closed || !o.repo.eq_ignore_ascii_case(&x.repo) {
            continue;
        }
        // A pull request two runs follow is one peer: the run that registered it last (a later
        // run on ties), so one peer ref is never fetched twice.
        let superseded = all.iter().enumerate().any(|(j, p)| {
            j != i
                && p.pr == o.pr
                && p.repo.eq_ignore_ascii_case(&o.repo)
                && (p.gen_reg, j) > (o.gen_reg, i)
        });
        if superseded {
            continue;
        }
        let Some(head) = newest_head(c, &o.task)? else {
            continue;
        };
        if o.act {
            // It goes first by the queue, whatever holds it. Its `ready` record alone says whether
            // `x` could be read against it: `x` was not when a hold put it behind that record.
            if let Some(r) = newest_readiness(c, &o.repo, o.pr, &head)? {
                let theirs = Place::At(r.id);
                if r.verdict == "ready" && mine.is_none_or(|mine| mine > theirs) {
                    newest = newest.max(Some(theirs));
                }
            }
        } else {
            let Some(r) = newest_readiness(c, &o.repo, o.pr, &head)? else {
                continue;
            };
            // A pull request out of the queue that is being updated holds nobody: its head will
            // change, and its new head is judged again.
            if r.verdict != "ready" || update_running(c, &o.task)?.is_some() {
                continue;
            }
            // Issue 1195: a recorded merge order decides who goes first. One that waits for `x`
            // (through orders not landed) holds nothing of `x`; one that `x` waits for comes
            // before it whenever it was told ready.
            if order_waits(c, all, o, x)? {
                continue;
            }
            let theirs = place_of(c, all, holds, o, &head, r.id)?;
            let behind = theirs == Place::Held || mine.is_some_and(|mine| mine < theirs);
            if !behind {
                newest = newest.max(Some(theirs));
            } else if !order_waits(c, all, x, o)? {
                continue;
            }
        }
        let branch: String = c.query_row(
            "SELECT COALESCE(branch, 'makiba/' || task_id) FROM runs WHERE task_id = ?1",
            [&o.task],
            |q| q.get(0),
        )?;
        out.push(super::ready::Peer {
            pr: o.pr,
            task: o.task.clone(),
            branch,
            head,
            queued: o.act,
        });
    }
    out.sort_by_key(|p| p.pr);
    Ok((out, newest))
}

/// Whether the event `ready`, which told `f` ready at `head`, is overtaken (Issue 2689): a merge
/// hold after it put `f` behind a pull request whose place is newer than that event, so `f` was
/// never read against it as one that goes first. Such a record says nothing any more: the PR watch
/// judges the head again as a first judgement, whose record is newer than that place, and no merge
/// request goes on until then. Never of a head kept for the person's merge by hand, which no reader
/// judges again. Ledger only.
pub(in crate::daemon) fn overtaken(
    c: &Connection,
    all: &[Followed],
    f: &Followed,
    head: &str,
    ready: i64,
) -> Result<bool> {
    let mut holds = HoldsRead::new();
    let place = place_of(c, all, &mut holds, f, head, ready)?;
    if place == Place::At(ready) || super::door::hand_requested(c, &f.repo, f.pr, head)? {
        return Ok(false);
    }
    let (_, newest) = peers_of(c, all, &mut holds, f, Some(place))?;
    Ok(newest > Some(Place::At(ready)))
}

/// The first pull request a hold named whose landing (`pr_merged`) was recorded after the hold:
/// its number, its head as the hold named it, and the landing's event id.
pub(super) fn landed_peer(
    c: &Connection,
    repo: &str,
    h: &Held,
) -> Result<Option<(i64, String, i64)>> {
    for (pr, head, _) in &h.holds {
        let merged: Option<i64> = c
            .query_row(
                "SELECT id FROM events WHERE kind = 'pr_merged'
                   AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
                   AND json_valid(payload_json) AND json_extract(payload_json, '$.pr') = ?2 AND id > ?3
                 ORDER BY id LIMIT 1",
                params![repo, pr, h.id],
                |q| q.get(0),
            )
            .optional()?;
        if let Some(m) = merged {
            return Ok(Some((*pr, head.clone(), m)));
        }
    }
    Ok(None)
}

/// The candidates (of `task` only, when given): a followed pull request, open, of a run whose
/// project has a git repository in `repos`, at the run's newest recorded head, whose newest
/// `ci_completed` is `passed`, with no merge act awaiting its landing, no open stay in the merge
/// queue that makibad did not make (Issue 587) and no `update` of the task `accepted`, and whose
/// head has no `queue_readiness` yet, or a `ready` or (Issue 573) a `hold` one newest; each with
/// its peers.
pub(super) fn ready_candidates(
    c: &Connection,
    repos: &Path,
    task: Option<&str>,
) -> Result<Vec<ReadyCand>> {
    let all = followed(c, None)?;
    // With no task, the pull requests judged are all of them: the same read (Issue 1203).
    let judged = match task {
        None => all.clone(),
        Some(_) => followed(c, task)?,
    };
    ready_candidates_of(c, repos, &all, judged)
}

/// `ready_candidates` of the followed pull requests `judged`, among all of them, `all`.
pub(super) fn ready_candidates_of(
    c: &Connection,
    repos: &Path,
    all: &[Followed],
    judged: Vec<Followed>,
) -> Result<Vec<ReadyCand>> {
    let mut out = Vec::new();
    let mut holds = HoldsRead::new();
    for f in judged {
        if f.closed {
            continue;
        }
        let row: Option<(String, Option<String>, String, Option<String>)> = c
            .query_row(
                "SELECT COALESCE(r.branch, 'makiba/' || r.task_id), p.slug,
                        COALESCE(p.default_branch, 'main'),
                        (SELECT worktree FROM run_launch WHERE run_id = r.id AND kind = 'code'
                         ORDER BY id DESC LIMIT 1)
                 FROM runs r LEFT JOIN projects p ON p.id = r.project_id WHERE r.task_id = ?1",
                [&f.task],
                |q| q.try_into(),
            )
            .optional()?;
        let Some((branch, Some(slug), base, worktree)) = row else {
            continue;
        };
        let dir = repos.join(&slug);
        if slug.is_empty() || !dir.join(".git").exists() {
            continue;
        }
        let Some(head) = newest_head(c, &f.task)? else {
            continue;
        };
        let ci: Option<String> = c
            .query_row(
                "SELECT json_extract(payload_json, '$.status') FROM events
                 WHERE kind = 'ci_completed'
                   AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
                   AND json_valid(payload_json) AND json_extract(payload_json, '$.pr') = ?2
                   AND lower(json_extract(payload_json, '$.head_oid')) = lower(?3)
                 ORDER BY id DESC LIMIT 1",
                params![f.repo, f.pr, head],
                |q| q.get(0),
            )
            .optional()?
            .flatten();
        // A pull request in the merge queue (an act of makibad, or a stay the person queued by
        // hand, `f.act`, Issue 587) is no candidate: an update would move its queued head.
        if ci.as_deref() != Some("passed")
            || f.act
            || super::door::act_awaiting(c, &f.repo, f.pr)?.is_some()
            || update_running(c, &f.task)?.is_some()
        {
            continue;
        }
        // The stamp first, then the lists: a set between the two pairs the old stamp with newer
        // lists, which a later read finds different and reads again; never new stamp, old lists.
        let door_stamp = crate::daemon::design_approval::Door::stamp(c, &slug)?;
        let door = crate::daemon::design_approval::Door::load(c, &slug)?;
        let (ready, ready_id, held) = match newest_readiness(c, &f.repo, f.pr, &head)? {
            None => (None, None, None),
            // A `ready` record of today's rule (Issue 914: its mark is `ready::RULE`) covers its
            // base tip. Any other covers none: it may have been judged by a rule before today's
            // (Issue 567: the head's own checks; Issue 585: a landing of the acceptance checker),
            // so the first reading of this process reads the landings since the base the head
            // holds whole, by the rule of today. What a reading of this process covers is kept in
            // memory (`covered`).
            Some(r) if r.verdict == "ready" => {
                // Issue 2394: a list the person set at the door after the record was written
                // (its stamp is a later event) changes what its base tip covered.
                let tip = r
                    .base_tip
                    .filter(|_| r.rule == Some(super::ready::RULE) && door_stamp < r.id);
                (Some(tip), Some(r.id), None)
            }
            Some(r) if r.verdict == "hold" => (None, None, Some(held_of(c, r.id, None)?)),
            // Issue 575: the end of a wait for the entries ahead, released by the secretary's
            // update that merged nothing, or by the same head recorded again: judged again, as a
            // first judgement.
            Some(r)
                if r.reason.as_deref() == Some("unmergeable")
                    && !r.waiting
                    && wait_released(c, &f.task, r.id, &head)? =>
            {
                (None, None, None)
            }
            // Issue 631: an `unknown` read against peers that are no longer the head's: judged
            // again, as a first judgement.
            Some(r)
                if r.verdict == "unknown"
                    && unknown_released(c, r.id, &peers_of(c, all, &mut holds, &f, None)?.0)? =>
            {
                (None, None, None)
            }
            Some(_) => continue,
        };
        let place = match ready_id {
            Some(id) => Some(place_of(c, all, &mut holds, &f, &head, id)?),
            None => None,
        };
        let (peers, newest) = peers_of(c, all, &mut holds, &f, place)?;
        let hand = super::door::hand_requested(c, &f.repo, f.pr, &head)?;
        // Issue 2689 (`overtaken`): judged again, as a first judgement.
        let ready = ready.filter(|_| hand || newest <= ready_id.map(Place::At));
        out.push(ReadyCand {
            hand,
            f,
            head,
            base,
            branch,
            dir,
            has_worktree: worktree.is_some(),
            ready,
            held,
            peers,
            door,
            door_stamp,
        });
    }
    Ok(out)
}

/// Whether the `unknown` event `id` was read against peers (its `peers`) other than `now`, by
/// number and head (Issue 631). An `unknown` that names no peers is never released.
fn unknown_released(c: &Connection, id: i64, now: &[super::ready::Peer]) -> Result<bool> {
    let raw: Option<String> = c
        .query_row(
            "SELECT json_extract(payload_json, '$.peers') FROM events WHERE id = ?1",
            [id],
            |q| q.get(0),
        )
        .optional()?
        .flatten();
    let Some(Value::Array(read)) = raw.and_then(|r| serde_json::from_str::<Value>(&r).ok()) else {
        return Ok(false);
    };
    let mut then: Vec<(i64, String)> = read
        .iter()
        .map(|p| {
            (
                p["pr"].as_i64().unwrap_or(0),
                p["head"].as_str().unwrap_or_default().to_lowercase(),
            )
        })
        .collect();
    let mut set: Vec<(i64, String)> = now.iter().map(|p| (p.pr, p.head.to_lowercase())).collect();
    then.sort();
    set.sort();
    Ok(then != set)
}

/// What a reader and its readings are for: the pull request as followed (its generation
/// included), the head, the base and branch read, and the mode (watching a `ready` head or a first
/// judgement). A reading is written only while the candidate has this same key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ReadKey {
    pub(super) f: Followed,
    pub(super) head: String,
    pub(super) base: String,
    pub(super) branch: String,
    pub(super) watch: bool,
}

impl ReadyCand {
    pub(super) fn key(&self) -> ReadKey {
        ReadKey {
            f: self.f.clone(),
            head: self.head.clone(),
            base: self.base.clone(),
            branch: self.branch.clone(),
            watch: self.ready.is_some(),
        }
    }
}

impl ReadyCand {
    /// Whether its reader watches the base: a head told ready, or held (Issue 573).
    pub(super) fn watches(&self) -> bool {
        self.ready.is_some() || self.held.is_some()
    }

    /// Whether its reader reads the head against its peers on its first reading (Issue 573): it
    /// has peers, or it is held (a held head with no peers left is read so that it is told
    /// ready).
    pub(super) fn reads_peers(&self) -> bool {
        !self.peers.is_empty() || self.held.is_some()
    }
}
