//! makibad asks for the merge of a ready head itself (Issue 844, docs/design/auto-merge.md).
//!
//! A head the PR watch told ready for the queue (`queue_readiness` `ready`, the "can be queued"
//! notice) that no merge request named is asked for once, by makibad, at once (Issue 1556; after
//! the set time when one is set), through the door's `merge` verb as the secretary's request
//! would be (`Door::merge_by_makibad`): the gate judges it, and a stop of the gate stops it. The
//! secretary is told afterwards, from the ledger (`merge_auto_requested` and one notice). A hold
//! (`merge` action `hold`), recorded before the head is ready, keeps it from being asked until it
//! is lifted.

use super::door::{self, Door};
use super::prwatch::ReadyCounted;
use crate::db::Result;
use crate::db::writer::{NewEvent, StateWriter};
use crate::spec::AGENT_SECRETARY;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

/// How long a ready head waits for a merge request before makibad makes it (section 5).
pub const AFTER_ENV: &str = "MAKIBA_AUTO_MERGE_AFTER_MS";

/// The set time when `MAKIBA_AUTO_MERGE_AFTER_MS` is unset or unreadable: none (Issue 1556).
pub const AFTER: Duration = Duration::ZERO;

/// The idem of makibad's own request starts with this.
pub const IDEM_PREFIX: &str = "auto-merge:";

/// `MAKIBA_AUTO_MERGE_AFTER_MS`, read once at start.
pub fn after_from_env() -> Duration {
    std::env::var(AFTER_ENV)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(AFTER)
}

/// A head that waits for a merge request (section 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Waiting {
    pub task: String,
    /// The `queue_readiness` `ready` of the head.
    pub readiness: i64,
    /// When the wait began: the later of that record and the task's last hold lift.
    pub since: String,
}

/// The kept hold of `task` that stands, if any (Issue 1556, section 4): a `merge_held` with
/// `keep` on its run that no lift, landing or close of the run follows. A new head, a close or a
/// replacement of its pull request does not end it.
pub(super) fn kept_hold(c: &Connection, task: &str) -> Result<Option<i64>> {
    Ok(c.query_row(
        "SELECT h.id FROM events h JOIN runs r ON r.id = h.run_id
         WHERE r.task_id = ?1 AND h.kind = 'merge_held'
           AND json_extract(h.payload_json, '$.keep') = 1
           AND NOT EXISTS (SELECT 1 FROM events e WHERE e.run_id = h.run_id AND e.id > h.id
                             AND e.kind IN ('merge_hold_lifted', 'pr_merged', 'run_closed'))
         ORDER BY h.id DESC LIMIT 1",
        [task],
        |q| q.get(0),
    )
    .optional()?)
}

/// The hold that stands for `head` of `repo#pr` of `task`, if any (section 4): the task's kept
/// hold, else one recorded before Issue 1556 (`old_hold`).
pub(super) fn standing_hold(
    c: &Connection,
    task: &str,
    repo: &str,
    pr: i64,
    head: &str,
) -> Result<Option<i64>> {
    match kept_hold(c, task)? {
        Some(id) => Ok(Some(id)),
        None => old_hold(c, task, repo, pr, head),
    }
}

/// A hold with no `keep`: the pull request's newest `merge_held` names the head, and neither a
/// lift of the pull request or of the run, nor a head recorded, a close, a landing or the run's
/// close on the task's run follows it.
fn old_hold(c: &Connection, task: &str, repo: &str, pr: i64, head: &str) -> Result<Option<i64>> {
    Ok(c.query_row(
        "SELECT h.id FROM events h
         WHERE h.id = (SELECT max(id) FROM events WHERE kind = 'merge_held'
                         AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
                         AND json_extract(payload_json, '$.pr') = ?2)
           AND json_extract(h.payload_json, '$.keep') IS NULL
           AND lower(json_extract(h.payload_json, '$.head')) = lower(?3)
           AND NOT EXISTS (SELECT 1 FROM events l WHERE l.kind = 'merge_hold_lifted' AND l.id > h.id
                             AND lower(json_extract(l.payload_json, '$.repo')) = lower(?1)
                             AND json_extract(l.payload_json, '$.pr') = ?2)
           AND NOT EXISTS (SELECT 1 FROM events e JOIN runs r ON r.id = e.run_id
                             WHERE r.task_id = ?4 AND e.id > h.id
                               AND e.kind IN ('merge_hold_lifted', 'pr_opened', 'fix_pushed',
                                              'pr_closed', 'pr_merged', 'run_closed'))",
        params![repo, pr, head, task],
        |q| q.get(0),
    )
    .optional()?)
}

/// Whether a merge request for `head` of `repo#pr` was made, by anyone (makibad included).
fn requested(c: &Connection, repo: &str, pr: i64, head: &str) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS (SELECT 1 FROM commands WHERE verb = 'merge'
           AND coalesce(json_extract(args_json, '$.action'), 'request') = 'request'
           AND lower(json_extract(args_json, '$.repo')) = lower(?1)
           AND json_extract(args_json, '$.pr') = ?2
           AND lower(json_extract(args_json, '$.head')) = lower(?3))",
        params![repo, pr, head],
        |q| q.get(0),
    )?)
}

/// Section 2's rule for `head` of `repo#pr`, the set time aside: `Some` while it waits; never while
/// an update of its task runs (Issue 893). Run by the pass, and again by the door's final
/// transaction of makibad's request.
pub(super) fn waiting(c: &Connection, repo: &str, pr: i64, head: &str) -> Result<Option<Waiting>> {
    waiting_in(c, &super::prwatch::followed(c, None)?, repo, pr, head)
}

/// `waiting` among the followed pull requests `follows`, as `prwatch::followed` read them: the
/// pass reads them once and asks for each (Issue 1203).
fn waiting_in(
    c: &Connection,
    follows: &[super::prwatch::Followed],
    repo: &str,
    pr: i64,
    head: &str,
) -> Result<Option<Waiting>> {
    let Some(f) = follows
        .iter()
        .find(|f| !f.closed && f.pr == pr && f.repo.eq_ignore_ascii_case(repo))
        .cloned()
    else {
        return Ok(None);
    };
    let newest = super::prwatch::newest_head(c, &f.task)?;
    if !newest.is_some_and(|h| h.eq_ignore_ascii_case(head)) {
        return Ok(None);
    }
    let Some(r) = super::prwatch::newest_readiness(c, &f.repo, pr, head)? else {
        return Ok(None);
    };
    if r.verdict != "ready"
        || f.act
        || door::act_awaiting(c, &f.repo, pr)?.is_some()
        || requested(c, &f.repo, pr, head)?
        || standing_hold(c, &f.task, &f.repo, pr, head)?.is_some()
        // Issue 893: a head under a running update is not ready for the queue (the door's
        // `merge_check`), so it does not wait: the pass starts no request the door would refuse.
        || super::prwatch::update_running(c, &f.task)?.is_some()
    {
        return Ok(None);
    }
    let since: String = c.query_row(
        "SELECT max(occurred_at) FROM events
         WHERE id = ?1
            OR (kind = 'merge_hold_lifted'
                AND run_id = (SELECT id FROM runs WHERE task_id = ?2))",
        params![r.id, f.task],
        |q| q.get(0),
    )?;
    Ok(Some(Waiting {
        task: f.task,
        readiness: r.id,
        since,
    }))
}

/// The pass of makibad's own merge requests (docs/design/auto-merge.md section 3).
pub struct AutoMerge {
    door: Arc<Door>,
    after: Duration,
    /// The requests in flight, by (repository, pull request, head).
    running: HashMap<(String, i64, String), JoinHandle<()>>,
    /// The `ready` records this process counts (Issue 919), when given: a head whose record is not
    /// among them is not asked for yet.
    counted: Option<ReadyCounted>,
    /// The time a pass measures the wait to (Issue 1254), when given; SQLite's `'now'` otherwise.
    now: Option<Clock>,
}

/// A time in the ledger's own form, as SQLite's `julianday` reads it.
type Clock = Arc<dyn Fn() -> String + Send + Sync>;

impl AutoMerge {
    pub fn new(door: Arc<Door>, after: Duration) -> AutoMerge {
        AutoMerge {
            door,
            after,
            running: HashMap::new(),
            counted: None,
            now: None,
        }
    }

    /// Measure each wait to the time `now` gives, read once per pass (Issue 1254), instead of
    /// SQLite's `'now'`: for tests, so that "before the time" does not hang on the runner's speed.
    /// makibad does not set it.
    pub fn clock(mut self, now: impl Fn() -> String + Send + Sync + 'static) -> AutoMerge {
        self.now = Some(Arc::new(now));
        self
    }

    /// Ask only for a head whose `ready` record `counted` holds (Issue 919): one the PR watch of
    /// this process wrote or covered, never a record of a process before that it has not read.
    pub fn counting(mut self, counted: ReadyCounted) -> AutoMerge {
        self.counted = Some(counted);
        self
    }

    /// The requests still in flight.
    pub fn in_flight(&self) -> usize {
        self.running.len()
    }

    /// One pass: end the finished requests, record makibad's requests the ledger holds with no
    /// record yet, then start a request for each head that waited past the set time.
    pub fn pass(&mut self, w: &StateWriter) -> Result<()> {
        let done: Vec<_> = self
            .running
            .iter()
            .filter(|(_, t)| t.is_finished())
            .map(|(k, _)| k.clone())
            .collect();
        for k in done {
            if let Some(t) = self.running.remove(&k) {
                let _ = t.join();
            }
        }
        record(w)?;
        let after_ms = self.after.as_millis() as i64;
        let now = self
            .now
            .as_ref()
            .map(|f| f())
            .unwrap_or_else(|| "now".to_owned());
        let follows = super::prwatch::followed(w.conn(), None)?;
        for f in &follows {
            if f.closed {
                continue;
            }
            let Some(head) = super::prwatch::newest_head(w.conn(), &f.task)? else {
                continue;
            };
            let key = (f.repo.to_ascii_lowercase(), f.pr, head.to_ascii_lowercase());
            if self.running.contains_key(&key) {
                continue;
            }
            let Some(wt) = waiting_in(w.conn(), &follows, &f.repo, f.pr, &head)? else {
                continue;
            };
            if self
                .counted
                .as_ref()
                .is_some_and(|c| !c.holds(wt.readiness))
            {
                continue;
            }
            let waited: f64 = w.conn().query_row(
                "SELECT (julianday(?2) - julianday(?1)) * 86400000.0",
                params![wt.since, now],
                |q| q.get(0),
            )?;
            if waited < after_ms as f64 {
                continue;
            }
            let door = Arc::clone(&self.door);
            let (repo, pr) = (f.repo.clone(), f.pr);
            let auto = json!({"task": wt.task, "readiness": wt.readiness, "since": wt.since,
                              "after_ms": after_ms, "waited_ms": waited as i64});
            let thread = std::thread::spawn(move || {
                let _ = door.merge_by_makibad(&repo, pr, &head, auto);
            });
            self.running.insert(key, thread);
        }
        Ok(())
    }
}

/// The record of each request of makibad's the ledger holds with no `merge_auto_requested` yet:
/// the event and one notice to the secretary, in one transaction each, from the command's
/// stored arguments and answer, whatever the head's state is now.
fn record(w: &StateWriter) -> Result<()> {
    let rows: Vec<(i64, String, String)> = w
        .conn()
        .prepare(
            "SELECT c.id, c.args_json, coalesce(c.result_json, '{}') FROM commands c
             WHERE c.actor = 'makibad' AND c.verb = 'merge' AND c.idem LIKE ?1 || '%'
               AND NOT EXISTS (SELECT 1 FROM events e WHERE e.kind = 'merge_auto_requested'
                                 AND json_extract(e.payload_json, '$.command') = c.id)
             ORDER BY c.id",
        )?
        .query_map([IDEM_PREFIX], |q| Ok((q.get(0)?, q.get(1)?, q.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (command, args, result) in rows {
        let args: Value = serde_json::from_str(&args).unwrap_or_default();
        let line: Value = serde_json::from_str(&result).unwrap_or_default();
        w.transaction(|w| {
            let again: bool = w.conn().query_row(
                "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'merge_auto_requested'
                   AND json_extract(payload_json, '$.command') = ?1)",
                [command],
                |q| q.get(0),
            )?;
            if again {
                return Ok(());
            }
            write_one(w, command, &args, &line)
        })?;
    }
    Ok(())
}

fn write_one(w: &StateWriter, command: i64, args: &Value, line: &Value) -> Result<()> {
    let auto = &args["auto"];
    let task = auto["task"].as_str().unwrap_or_default();
    let repo = args["repo"].as_str().unwrap_or_default();
    let pr = args["pr"].as_i64().unwrap_or_default();
    let head = args["head"].as_str().unwrap_or_default();
    let r = &line["result"];
    let (status, verdict, reason) = if line["ok"] == json!(true) {
        (
            r["status"].as_str().unwrap_or("done").to_string(),
            r["verdict"].clone(),
            r["reason"].clone(),
        )
    } else {
        let e = &line["error"];
        (
            e["kind"].as_str().unwrap_or("internal").to_string(),
            Value::Null,
            e["message"].clone(),
        )
    };
    let payload = json!({"repo": repo, "pr": pr, "head": head, "task_id": task,
                         "readiness": auto["readiness"], "after_ms": auto["after_ms"],
                         "waited_ms": auto["waited_ms"], "command": command, "status": status,
                         "verdict": verdict, "reason": reason,
                         "attempt": r.get("attempt").cloned().unwrap_or(Value::Null),
                         "pending_id": r.get("pending_id").cloned().unwrap_or(Value::Null)});
    w.append_event(&NewEvent {
        kind: "merge_auto_requested",
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: (!task.is_empty()).then_some(task),
        ..Default::default()
    })?;
    let text = |v: &Value| {
        v.as_str()
            .map(str::to_string)
            .unwrap_or_else(|| v.to_string())
    };
    let answer = match status.as_str() {
        "accepted" => {
            // Issue 1499: what the gate showed without asking.
            let noted: String = r["warnings"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|w| format!(" Warning: {w}."))
                .collect();
            format!(
                "The gate allowed it (attempt {}); the merge act's notice follows.{noted}",
                text(&payload["attempt"])
            )
        }
        "pending" => format!(
            "The gate needs the person: pending entry {0} (makiba merge approve {0}).",
            text(&payload["pending_id"])
        ),
        "refused" => format!(
            "The gate refused it ({}): {}. Nothing runs.",
            text(&verdict),
            text(&reason)
        ),
        other => format!(
            "The door answered {other}: {}. Nothing runs.",
            text(&reason)
        ),
    };
    let minutes = auto["waited_ms"].as_i64().unwrap_or_default() / 60_000;
    let short = &head[..head.len().min(7)];
    let body = format!(
        "makibad asked for the merge of {repo}#{pr} at {short} itself: it was told ready for the queue (queue_readiness {}) {minutes} min ago and no merge request for that head came. {answer} https://github.com/{repo}/pull/{pr}",
        text(&auto["readiness"])
    );
    let told = if task.is_empty() {
        door::notice_untasked(w, AGENT_SECRETARY, &body)?
    } else {
        door::notice(w, AGENT_SECRETARY, task, &body)?
    };
    // An allowed request asks nothing of the secretary (Issue 1571).
    if status == "accepted" {
        super::delivery::hold(w, told)?;
    }
    Ok(())
}
