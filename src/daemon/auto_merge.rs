//! makibad asks for the merge of a ready head itself (Issue 844, docs/design/auto-merge.md).
//!
//! A head the PR watch told ready for the queue (`queue_readiness` `ready`, the "can be queued"
//! notice) that no merge request named is asked for once, by makibad, at once (Issue 1556; after
//! the set time when one is set), through the door's `merge` verb as the secretary's request
//! would be (`Door::merge_by_makibad`): the gate judges it, and a stop of the gate stops it. The
//! secretary is told afterwards, from the ledger (`merge_auto_requested` and one notice). A hold
//! (`merge` action `hold`), recorded before the head is ready, keeps it from being asked until it
//! is lifted. Nor is one asked for while a push of its branch waits for the order of skills and
//! roles (Issue 1867), or is accepted and may still come to (Issue 1876, `serial::push_held`): it
//! is asked once that push has ended. Nor while the check of the other open tasks' declared tests
//! on the tree the head would land has not ended (Issue 2078, `crosscheck::pending`).
//!
//! A head whose request was refused for a merge-order wait that passes by itself (Issue 1663: the
//! `acceptance_gate` record's `merge_order.waits`) is asked for again once none of the pull
//! requests it waited for is open, after its readiness is read again against the base.
//!
//! A head whose newest merge request (anyone's) could not be run (Issue 1805) is asked for again,
//! through the same gate, at the same head and by the same method, `AGAIN_AFTER_MS` after it
//! ended, at most `AGAIN_TRIES` times: the gate answered `unavailable` with no pending entry, or
//! the merge act ended `merge_unknown` with the pull request still open. The head must still be
//! one makibad would ask for (told ready, no hold, no act); a refusal, a pending answer, an
//! outcome of the person's `merge approve` or a merge act whose pull request could not be read is
//! not asked again. Once the tries are used up, one `merge_auto_again_spent` and one notice say so.
//!
//! A head whose newest request the gate refused as `tests_edited` (Issue 2252) is asked for again
//! once the yes to pending entries of its task names every edited test the refusal named, read by
//! the gate's own reader (`door::tests_yeses`: the person's yes, or the operator's where it counts):
//! once per newest such entry (`tests_idem`), under every other condition above. Issue 2406: the
//! person's yes to the `tests` stop makibad wrote for that head (the gate's `tests_answer`, the
//! newest answer of the pull request) counts the same; a no or another head asks nothing.
//!
//! A head whose newest request the gate refused until a diff round reads it (Issue 2511: the
//! `acceptance_gate` record's `waits_for_round`) is asked for again once its worker reported done
//! after that refusal, naming no newer head: once per such report (`round_idem`), under every other
//! condition above. Where the round passed the gate allows it; where it did not, or never ran, the
//! gate stops it as it did before, so no such refusal waits for good. Issue 2857: with no such
//! report, it is asked for again once per start of makibad while the head's newest round is one the
//! makibad before left without an answer (`lost_with_makibad`), so that its worker is told.
//!
//! A head the gate refused because a workflow run or a check there has not finished (Issue 2657:
//! the `acceptance_gate` record's `waits_for_ci`) is asked for again once all of them have, read
//! once a `AGAIN`: once per such refusal (`ci_idem`). Nobody is asked meanwhile. When one is still
//! open `CI_WAIT_MS` after the wait began (`ci_wait_over`), makibad asks the gate all the same,
//! and that refusal is the person's stop.

use super::door::{self, Door};
use super::prwatch::ReadyCounted;
use crate::db::Result;
use crate::db::writer::{StateWriter, write_event};
use crate::pending::PendingContext;
use crate::spec::AGENT_SECRETARY;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long a ready head waits for a merge request before makibad makes it (section 5).
pub const AFTER_ENV: &str = "MAKIBA_AUTO_MERGE_AFTER_MS";

/// The set time when `MAKIBA_AUTO_MERGE_AFTER_MS` is unset or unreadable: none (Issue 1556).
pub const AFTER: Duration = Duration::ZERO;

/// The idem of makibad's own request starts with this.
pub const IDEM_PREFIX: &str = "auto-merge:";

/// How long after a request that follows a merge-order wait, or a refusal for an unfinished run
/// (Issue 2657), it is tried again, when it recorded nothing.
const AGAIN: Duration = Duration::from_secs(60);

/// Issue 2657: how long a refusal for an unfinished run or check asks nobody, in ms.
pub const CI_WAIT_MS: i64 = 60 * 60 * 1000;

/// Issue 1805: how many times makibad asks again for a head whose request could not be run.
pub const AGAIN_TRIES: i64 = 3;

/// Issue 1805: how long after such a request ended makibad asks again, in ms.
pub const AGAIN_AFTER_MS: i64 = 5 * 60 * 1000;

/// The idem of makibad's request of `head` of `repo#pr`: one per head, and one more per merge-order
/// wait it follows (`after_gate`, the wait's record).
pub(super) fn idem(repo: &str, pr: i64, head: &str, after_gate: Option<i64>) -> String {
    let one = format!(
        "{IDEM_PREFIX}{}#{pr}@{}",
        repo.to_ascii_lowercase(),
        head.to_ascii_lowercase()
    );
    match after_gate {
        Some(id) => format!("{one}#{id}"),
        None => one,
    }
}

/// Issue 1805: the idem of makibad's request of `head` of `repo#pr` asked again after the merge
/// request `ended` could not be run.
pub(super) fn again_idem(repo: &str, pr: i64, head: &str, ended: i64) -> String {
    format!("{}#again-{ended}", idem(repo, pr, head, None))
}

/// Issue 2252: the idem of makibad's request of `head` of `repo#pr` asked again because the yes to
/// pending entry `entry` (the newest of those that cover it) lifts the gate's `tests_edited`
/// refusal of that head.
pub(super) fn tests_idem(repo: &str, pr: i64, head: &str, entry: i64) -> String {
    format!("{}#tests-{entry}", idem(repo, pr, head, None))
}

/// Issue 2511: the idem of makibad's request of `head` of `repo#pr` asked again because its worker
/// reported done (`report`, the `worker_reported` event) after a refusal that waited for a round.
pub(super) fn round_idem(repo: &str, pr: i64, head: &str, report: i64) -> String {
    format!("{}#round-{report}", idem(repo, pr, head, None))
}

/// Issue 2657: the idem of makibad's request of `head` of `repo#pr` asked again after the gate's
/// refusal `gate` (its `acceptance_gate` record) for an unfinished run or check.
pub(super) fn ci_idem(repo: &str, pr: i64, head: &str, gate: i64) -> String {
    format!("{}#ci-{gate}", idem(repo, pr, head, None))
}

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
    /// The `acceptance_gate` record of the merge-order wait that is over, when the head was
    /// requested before (Issue 1663).
    pub after_gate: Option<i64>,
    /// Issue 1805: the request that could not be run, when the head is asked for again after it.
    pub again: Option<Again>,
    /// Issue 2252: the `tests_edited` refusal a yes now covers, when the head is asked for again
    /// after it.
    pub after_tests: Option<TestsYes>,
    /// Issue 2511: the refusal that waited for a diff round, when the head is asked for again
    /// after its worker's done report.
    pub after_round: Option<RoundReported>,
}

/// Issue 2511: a refusal of the gate that waited for a diff round of the head, and the done report
/// that followed it, or (Issue 2857) the start of makibad that did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RoundReported {
    /// The refusal's `acceptance_gate` record.
    pub gate: i64,
    /// The report's `worker_reported` event, or makibad's `dispatcher_started`: the request's
    /// idem names it.
    pub report: i64,
    /// Issue 2857: whether `report` is makibad's start.
    pub restarted: bool,
}

/// Issue 2252: a refusal of the gate for edited tests that the yes to pending entries covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TestsYes {
    /// The refusal's `acceptance_gate` record.
    pub gate: i64,
    /// The newest of `entries`: the request's idem names it.
    pub entry: i64,
    /// The entries answered yes that name the edited tests, oldest first.
    pub entries: Vec<i64>,
    /// The edited tests the refusal named.
    pub paths: Vec<String>,
}

/// Issue 1805: the newest merge request of a head, which could not be run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Again {
    /// Its command.
    pub ended: i64,
    /// `unavailable` or `not known`.
    pub how: &'static str,
    /// Its method.
    pub method: String,
    /// When it ended.
    pub at: String,
    /// How many times makibad has asked again for the head.
    pub tries: i64,
}

/// Issue 1805: the newest merge request of `head` of `repo#pr`, anyone's (but one refused for a
/// hold, Issue 1976, for a head never told ready, Issue 2021, or for an `update` or `hold`
/// readiness, Issue 2042), when it could not be
/// run (the gate answered `unavailable` with no pending entry, or its act ended `merge_unknown`
/// with the pull request open), no merge act of the head came after it and makibad has not asked
/// again after it.
fn again_due(c: &Connection, repo: &str, pr: i64, head: &str) -> Result<Option<Again>> {
    // The command, its method, the answer's status, whether it names a pending entry, its end.
    type Newest = (i64, String, Option<String>, bool, Option<String>);
    let newest: Option<Newest> = c
        .query_row(
            // Read as text only: a request refused for a malformed field is recorded too.
            &format!(
                "SELECT id, CASE WHEN json_type(args_json, '$.method') = 'text'
                             THEN json_extract(args_json, '$.method') ELSE 'squash' END,
                    CASE WHEN json_type(result_json, '$.result.status') = 'text'
                         THEN json_extract(result_json, '$.result.status') END,
                    json_extract(result_json, '$.result.pending_id') IS NOT NULL, finished_at
             FROM commands m WHERE verb = 'merge'
               AND json_valid(args_json)
               AND coalesce(json_extract(args_json, '$.action'), 'request') = 'request'
               AND lower(json_extract(args_json, '$.repo')) = lower(?1)
               AND json_extract(args_json, '$.pr') = ?2
               AND lower(json_extract(args_json, '$.head')) = lower(?3)
               AND NOT {NOT_COUNTED}
             ORDER BY id DESC LIMIT 1"
            ),
            params![repo, pr, head],
            |q| q.try_into(),
        )
        .optional()?;
    let Some((ended, method, status, pending, finished)) = newest else {
        return Ok(None);
    };
    let (how, at) = match (status.as_deref(), finished) {
        (Some("unavailable"), Some(at)) if !pending => ("unavailable", at),
        _ => {
            let unknown: Option<String> = c
                .query_row(
                    "SELECT u.occurred_at FROM events a JOIN events u
                       ON u.kind = 'merge_unknown'
                      AND json_extract(u.payload_json, '$.attempt') = a.id
                     WHERE a.kind = 'merge_attempted'
                       AND json_extract(a.payload_json, '$.command') = ?1
                       AND json_extract(u.payload_json, '$.observed') = 'open'
                     ORDER BY u.id LIMIT 1",
                    [ended],
                    |q| q.get(0),
                )
                .optional()?;
            match unknown {
                Some(at) => ("not known", at),
                None => return Ok(None),
            }
        }
    };
    // A merge act of the head after it (the person's `merge approve`, whose command names no
    // head, among them) takes the head out.
    let later: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'merge_attempted'
           AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
           AND json_extract(payload_json, '$.pr') = ?2
           AND lower(json_extract(payload_json, '$.head')) = lower(?3)
           AND json_extract(payload_json, '$.command') > ?4)",
        params![repo, pr, head, ended],
        |q| q.get(0),
    )?;
    // So does the person's `merge approve` of an entry of the head after it, also one that
    // ended with no act (its command names only the entry).
    let approved: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM commands m JOIN pending p
             ON p.id = json_extract(m.args_json, '$.id')
           WHERE m.verb = 'merge' AND json_extract(m.args_json, '$.action') = 'approve'
             AND m.id > ?4 AND json_valid(p.context_json)
             AND lower(json_extract(p.context_json, '$.repo')) = lower(?1)
             AND json_extract(p.context_json, '$.pr') = ?2
             AND lower(json_extract(p.context_json, '$.head')) = lower(?3))",
        params![repo, pr, head, ended],
        |q| q.get(0),
    )?;
    let asked: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM commands WHERE verb = 'merge' AND actor = 'makibad'
           AND idem = ?1)",
        [again_idem(repo, pr, head, ended)],
        |q| q.get(0),
    )?;
    if later || approved || asked {
        return Ok(None);
    }
    let prefix = format!("{}#again-", idem(repo, pr, head, None));
    let tries: i64 = c.query_row(
        "SELECT count(*) FROM commands WHERE verb = 'merge' AND actor = 'makibad'
           AND substr(idem, 1, length(?1)) = ?1",
        [&prefix],
        |q| q.get(0),
    )?;
    Ok(Some(Again {
        ended,
        how,
        method,
        at,
        tries,
    }))
}

/// Issue 1663: the record of the merge-order wait of `head` of `repo#pr` that is over: its newest
/// `merge` judgement (`record`, when given) waits by itself, none of the pull requests it waited
/// for is open, and makibad has not asked after it.
fn wait_over(
    c: &Connection,
    follows: &[super::prwatch::Followed],
    repo: &str,
    pr: i64,
    head: &str,
    record: Option<i64>,
) -> Result<Option<i64>> {
    let row: Option<(i64, String)> = c
        .query_row(
            "SELECT id, payload_json FROM events WHERE kind = 'acceptance_gate'
               AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
               AND json_extract(payload_json, '$.pr') = ?2
               AND lower(json_extract(payload_json, '$.head')) = lower(?3)
               AND json_extract(payload_json, '$.via') = 'merge'
               AND (?4 IS NULL OR id = ?4)
             ORDER BY id DESC LIMIT 1",
            params![repo, pr, head, record],
            |q| q.try_into(),
        )
        .optional()?;
    let Some((id, payload)) = row else {
        return Ok(None);
    };
    let payload: Value = serde_json::from_str(&payload).unwrap_or_default();
    let order = &payload["merge_order"];
    if order["waits"] != json!(true) {
        return Ok(None);
    }
    let list = |key: &str| order[key].as_array().into_iter().flatten();
    let open = list("waits_for")
        .chain(list("not_read"))
        .filter_map(|x| x["pr"].as_i64())
        .chain(
            list("after")
                .filter(|x| x["after"] == "pr")
                .filter_map(|x| x["number"].as_i64()),
        )
        .any(|n| {
            follows
                .iter()
                .any(|f| !f.closed && f.pr == n && f.repo.eq_ignore_ascii_case(repo))
        });
    let asked: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM commands WHERE verb = 'merge' AND actor = 'makibad'
           AND idem = ?1)",
        [self::idem(repo, pr, head, Some(id))],
        |q| q.get(0),
    )?;
    Ok((!open && !asked).then_some(id))
}

/// Issue 2252: the refusal of `head` of `repo#pr` for edited tests that the yes to pending entries
/// of `task` now covers: its newest `merge` judgement (`record`, when given) has verdict
/// `tests_edited`, every edited test it names is named by an entry the gate itself counts
/// (`door::tests_yeses`), and makibad has not asked on the newest of those entries. The gate
/// refuses `tests_edited` only while those entries do not cover the edits, so a yes came after the
/// refusal; the idem asks once per such entry, so a refusal again asks nothing until a new one.
fn tests_yes_due(
    c: &Connection,
    task: &str,
    (repo, pr, head): (&str, i64, &str),
    record: Option<i64>,
) -> Result<Option<TestsYes>> {
    let row: Option<(i64, String)> = c
        .query_row(
            "SELECT id, payload_json FROM events WHERE kind = 'acceptance_gate'
               AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
               AND json_extract(payload_json, '$.pr') = ?2
               AND lower(json_extract(payload_json, '$.head')) = lower(?3)
               AND json_extract(payload_json, '$.via') = 'merge'
               AND (?4 IS NULL OR id = ?4)
             ORDER BY id DESC LIMIT 1",
            params![repo, pr, head, record],
            |q| q.try_into(),
        )
        .optional()?;
    let Some((gate, payload)) = row else {
        return Ok(None);
    };
    let payload: Value = serde_json::from_str(&payload).unwrap_or_default();
    if payload["verdict"] != json!("tests_edited") {
        return Ok(None);
    }
    let paths: Vec<String> = payload["edited_tests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_str().map(str::to_string))
        .collect();
    if paths.is_empty() {
        return Ok(None);
    }
    let yeses = door::tests_yeses(c, task)?;
    let mut entries: Vec<i64> = Vec::new();
    if paths
        .iter()
        .all(|p| yeses.iter().any(|(_, l)| l.contains(p)))
    {
        entries = yeses
            .iter()
            .filter(|(_, l)| paths.iter().any(|p| l.contains(p)))
            .map(|(id, _)| *id)
            .collect();
    }
    // Issue 2406: or the yes to the `tests` stop makibad wrote for this head (the gate's own
    // reader, `tests_answer`): the newest answer decides, and it is the stop's of this head.
    let stop = tests_stop_yes(c, task, (repo, pr, head), &paths)?;
    let entry = match (entries.iter().max().copied(), stop) {
        (Some(e), Some(s)) if s > e => {
            entries = vec![s];
            s
        }
        (Some(e), _) => e,
        (None, Some(s)) => {
            entries = vec![s];
            s
        }
        (None, None) => return Ok(None),
    };
    let asked: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM commands WHERE verb = 'merge' AND actor = 'makibad'
           AND idem = ?1)",
        [tests_idem(repo, pr, head, entry)],
        |q| q.get(0),
    )?;
    Ok((!asked).then_some(TestsYes {
        gate,
        entry,
        entries,
        paths,
    }))
}

/// Issue 2511: the refusal of `head` of `repo#pr` that waited for a diff round, once its worker has
/// had its turn: the head's newest `merge` judgement (`record`, when given) has `waits_for_round`,
/// the newest report of `task` came after it and says done, with the run in review, and makibad
/// has not asked on that report. A report that names another head, not held at origin already
/// (`head_covered`), asks nothing: that head is still to be pushed. Whatever the round gave, the
/// gate judges again: it allows a head that is read, and stops one that is not.
///
/// Issue 2857: or once makibad has started again, while no done report followed that refusal:
/// `lost_with_makibad`.
fn round_due(
    c: &Connection,
    task: &str,
    (repo, pr, head): (&str, i64, &str),
    record: Option<i64>,
) -> Result<Option<RoundReported>> {
    let row: Option<(i64, bool, bool)> = c
        .query_row(
            "SELECT id, json_type(payload_json, '$.waits_for_round') IS 'true',
                    json_extract(payload_json, '$.review_round_asked') IS NOT NULL FROM events
             WHERE kind = 'acceptance_gate'
               AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
               AND json_extract(payload_json, '$.pr') = ?2
               AND lower(json_extract(payload_json, '$.head')) = lower(?3)
               AND json_extract(payload_json, '$.via') = 'merge'
             ORDER BY id DESC LIMIT 1",
            params![repo, pr, head],
            |q| q.try_into(),
        )
        .optional()?;
    let Some((gate, true, told)) = row else {
        return Ok(None);
    };
    // Issue 2857: another request judged the head since.
    if record.is_some_and(|r| r != gate) {
        return Ok(None);
    }
    let due = match reported_since(c, task, head, gate)? {
        Some(report) => Some((report, false)),
        None if told => None,
        None => lost_with_makibad(c, task, head, gate)?.map(|start| (start, true)),
    };
    let Some((report, restarted)) = due else {
        return Ok(None);
    };
    let asked: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM commands WHERE verb = 'merge' AND actor = 'makibad'
           AND idem = ?1)",
        [round_idem(repo, pr, head, report)],
        |q| q.get(0),
    )?;
    Ok((!asked).then_some(RoundReported {
        gate,
        report,
        restarted,
    }))
}

/// Issue 2857: the start of this makibad (its `dispatcher_started`), when the refusal `gate` of
/// `head` came before it and waits for a round that ended with the makibad before: the newest diff
/// round at the head started before it and is not over, and no done report of `task` came after the
/// refusal (such a report asks by itself, `reported_since`). This only asks the gate again, which
/// reads from the door whether a round runs.
fn lost_with_makibad(c: &Connection, task: &str, head: &str, gate: i64) -> Result<Option<i64>> {
    let start: Option<i64> = c.query_row(
        "SELECT max(id) FROM events WHERE kind = 'dispatcher_started'",
        [],
        |q| q.get(0),
    )?;
    let Some(start) = start.filter(|s| *s > gate) else {
        return Ok(None);
    };
    let reported: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events e JOIN runs r ON r.id = e.run_id
           WHERE r.task_id = ?1 AND e.kind = 'worker_reported' AND e.id > ?2
             AND json_extract(e.payload_json, '$.state') = 'done')",
        params![task, gate],
        |q| q.get(0),
    )?;
    Ok((!reported && door::newest_round_lost(c, task, head, start)?).then_some(start))
}

/// Issue 2511: the done report of `task` after the refusal `gate` of `head`, as `round_due` says.
fn reported_since(c: &Connection, task: &str, head: &str, gate: i64) -> Result<Option<i64>> {
    let newest: Option<(i64, String)> = c
        .query_row(
            "SELECT e.id, e.payload_json FROM events e JOIN runs r ON r.id = e.run_id
             WHERE r.task_id = ?1 AND r.status = 'review' AND e.kind = 'worker_reported'
             ORDER BY e.id DESC LIMIT 1",
            [task],
            |q| q.try_into(),
        )
        .optional()?;
    let Some((report, payload)) = newest.filter(|(id, _)| *id > gate) else {
        return Ok(None);
    };
    let payload: Value = serde_json::from_str(&payload).unwrap_or_default();
    let newer_head = payload["head"]
        .as_str()
        .is_some_and(|h| !h.eq_ignore_ascii_case(head))
        && payload["head_covered"] != json!(true);
    Ok((payload["state"] == json!("done") && !newer_head).then_some(report))
}

/// Issue 2657: whether the wait of `head` of `repo#pr` for its unfinished runs and checks is over;
/// `None` when the gate's records hold none. It begins at the later of two recorded times: the
/// first refusal for an unfinished run (`ci_unfinished`) since the newest judgement that was
/// neither one nor `unavailable`, and the head's newest `ci_completed`. It is over `CI_WAIT_MS`
/// later. A refusal after that begins no new wait.
pub(super) fn ci_wait_over(
    c: &Connection,
    repo: &str,
    pr: i64,
    head: &str,
) -> rusqlite::Result<Option<bool>> {
    c.query_row(
        "WITH g AS (
           SELECT id, occurred_at,
                  coalesce(json_extract(payload_json, '$.ci_unfinished'), 0) AS unfinished,
                  coalesce(json_extract(payload_json, '$.verdict'),
                           json_extract(payload_json, '$.result'), '') AS verdict
           FROM events WHERE kind = 'acceptance_gate'
             AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
             AND json_extract(payload_json, '$.pr') = ?2
             AND lower(json_extract(payload_json, '$.head')) = lower(?3))
         SELECT (julianday('now') - max(julianday(g.occurred_at), coalesce(
                  (SELECT julianday(e.occurred_at) FROM events e WHERE e.kind = 'ci_completed'
                     AND json_valid(e.payload_json)
                     AND lower(json_extract(e.payload_json, '$.repo')) = lower(?1)
                     AND json_extract(e.payload_json, '$.pr') = ?2
                     AND lower(json_extract(e.payload_json, '$.head_oid')) = lower(?3)
                   ORDER BY e.id DESC LIMIT 1), 0))) * 86400000.0 >= ?4
         FROM g WHERE g.unfinished
           AND g.id > coalesce((SELECT max(x.id) FROM g x
                                WHERE NOT x.unfinished AND x.verdict != 'unavailable'), 0)
         ORDER BY g.id LIMIT 1",
        params![repo, pr, head, CI_WAIT_MS],
        |q| q.get(0),
    )
    .optional()
}

/// Issue 2657: a head the gate refused for an unfinished run or check, which makibad asks for again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CiDue {
    pub task: String,
    /// The refusal's `acceptance_gate` record.
    pub gate: i64,
    /// The `queue_readiness` `ready` of a head whose CI has passed since.
    pub readiness: Option<i64>,
    /// The `acceptance_approvable` that stands for a head whose CI failed (Issue 1784).
    pub approvable: Option<i64>,
    /// The wait is over (`ci_wait_over`): asked for though a run or check is still open.
    pub over: bool,
    /// A PR watch is at work on the head (a rerun): its result comes next, so the head is asked
    /// for only when the wait is over with a run or check still open.
    pub watching: bool,
    /// When it was refused.
    pub since: String,
}

/// Issue 2657: `ci_due_in` for the door's final transaction of makibad's request that follows the
/// refusal `gate`.
pub(super) fn ci_due(
    c: &Connection,
    repo: &str,
    pr: i64,
    head: &str,
    gate: i64,
) -> Result<Option<CiDue>> {
    let follows = super::prwatch::followed(c, None)?;
    ci_due_in(c, &follows, (repo, pr, head), Some(gate))
}

/// Issue 2810: whether the pass asks for `head` of `repo#pr`, now or once a pause or its CI ends:
/// the three ways it reads, for a notice.
pub(super) fn will_ask(c: &Connection, repo: &str, pr: i64, head: &str) -> Result<bool> {
    let follows = super::prwatch::followed(c, None)?;
    Ok(waiting(c, repo, pr, head, None)?.is_some()
        || ci_due_in(c, &follows, (repo, pr, head), None)?.is_some()
        || failed_waiting(c, repo, pr, head)?.is_some())
}

/// Issue 2657: whether makibad is to ask again for `head` of `repo#pr` after the gate refused it
/// for an unfinished run or check: the head's newest judgement that is not `unavailable` (`record`,
/// when given) has `waits_for_ci`, makibad has not asked after it, and nothing keeps makibad from
/// asking, as `judge_in` and `failed_waiting_in` read it. A head whose CI has passed since must be
/// told ready.
fn ci_due_in(
    c: &Connection,
    follows: &[super::prwatch::Followed],
    (repo, pr, head): (&str, i64, &str),
    record: Option<i64>,
) -> Result<Option<CiDue>> {
    let Some(f) = follows
        .iter()
        .find(|f| !f.closed && f.pr == pr && f.repo.eq_ignore_ascii_case(repo))
    else {
        return Ok(None);
    };
    let newest = super::prwatch::newest_head(c, &f.task)?;
    if !newest.is_some_and(|h| h.eq_ignore_ascii_case(head)) {
        return Ok(None);
    }
    let row: Option<(i64, String, bool)> = c
        .query_row(
            "SELECT id, occurred_at, json_type(payload_json, '$.waits_for_ci') IS 'true' FROM events
             WHERE kind = 'acceptance_gate'
               AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
               AND json_extract(payload_json, '$.pr') = ?2
               AND lower(json_extract(payload_json, '$.head')) = lower(?3)
               AND coalesce(json_extract(payload_json, '$.verdict'),
                            json_extract(payload_json, '$.result'), '') != 'unavailable'
               AND (?4 IS NULL OR id = ?4)
             ORDER BY id DESC LIMIT 1",
            params![repo, pr, head, record],
            |q| q.try_into(),
        )
        .optional()?;
    let Some((gate, since, true)) = row else {
        return Ok(None);
    };
    let asked: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM commands WHERE verb = 'merge' AND actor = 'makibad'
           AND idem = ?1)",
        [ci_idem(repo, pr, head, gate)],
        |q| q.get(0),
    )?;
    if asked
        || f.act
        || door::act_awaiting(c, &f.repo, pr)?.is_some()
        || standing_hold(c, &f.task, &f.repo, pr, head)?.is_some()
        || answer_waits_in(c, follows, &f.repo, pr)?.is_some()
        || super::prwatch::update_running(c, &f.task)?.is_some()
    {
        return Ok(None);
    }
    let passed: bool = c
        .query_row(
            "SELECT json_extract(payload_json, '$.status') = 'passed' FROM events
             WHERE kind = 'ci_completed'
               AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
               AND json_extract(payload_json, '$.pr') = ?2
               AND lower(json_extract(payload_json, '$.head_oid')) = lower(?3)
             ORDER BY id DESC LIMIT 1",
            params![repo, pr, head],
            |q| q.get(0),
        )
        .optional()?
        .unwrap_or(false);
    let readiness = if passed {
        match super::prwatch::newest_readiness(c, &f.repo, pr, head)? {
            // Issue 2689: not one a merge hold put behind a later one, as in `judge_in`.
            Some(r)
                if r.verdict == "ready"
                    && !super::prwatch::overtaken(c, follows, f, head, r.id)? =>
            {
                Some(r.id)
            }
            _ => return Ok(None),
        }
    } else {
        None
    };
    Ok(Some(CiDue {
        task: f.task.clone(),
        gate,
        readiness,
        approvable: approvable_record(c, repo, pr, head)?.map(|(id, _)| id),
        over: ci_wait_over(c, repo, pr, head)?.unwrap_or(false),
        watching: watch_at_work(c, &f.task)?,
        since,
    }))
}

/// Issue 2406: the newest `tests` stop makibad wrote for `repo#pr` on the run of `task`, when the
/// person (or the operator) answered it yes, it was asked at `head`, and it names every one of
/// `paths`: its id. The gate reads the same entry (`gate_rows`' `tests_answer`) and lets those
/// edits through at that head; a no, a withdrawal or another head gives `None`.
fn tests_stop_yes(
    c: &Connection,
    task: &str,
    (repo, pr, head): (&str, i64, &str),
    paths: &[String],
) -> Result<Option<i64>> {
    let newest: Option<(i64, Option<String>, Option<String>, PendingContext)> = c
        .query_row(
            "SELECT p.id, p.answer, p.answered_by, p.context_json FROM pending p
               JOIN runs r ON r.id = p.run_id
             WHERE r.task_id = ?1 AND p.kind = 'question' AND p.status = 'answered'
               AND json_extract(p.context_json, '$.by') = 'makibad'
               AND json_extract(p.context_json, '$.stop_line') = 'tests'
               AND json_extract(p.context_json, '$.pr') = ?2
             ORDER BY p.id DESC LIMIT 1",
            params![task, format!("{}#{pr}", repo.to_lowercase())],
            |q| {
                Ok((
                    q.get(0)?,
                    q.get(1)?,
                    q.get(2)?,
                    q.get::<_, PendingContext>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((id, answer, by, context)) = newest else {
        return Ok(None);
    };
    let covers = context
        .tests()
        .is_some_and(|t| paths.iter().all(|p| t.contains(p)));
    Ok((answer.as_deref() == Some("yes")
        && by
            .as_deref()
            .is_some_and(crate::spec::approved_for_the_person)
        && context.head() == Some(head)
        && covers)
        .then_some(id))
}

/// The kept hold of `task` that stands, if any (Issue 1556, section 4): its ordinary hold
/// (`ordinary_hold`), else its hold for the person (`person_hold`, Issue 1754). Each stands on its
/// own: the end of one does not end the other.
pub(super) fn kept_hold(c: &Connection, task: &str) -> Result<Option<i64>> {
    match ordinary_hold(c, task)? {
        Some(id) => Ok(Some(id)),
        None => Ok(person_hold(c, task)?.map(|(id, _)| id)),
    }
}

/// The ordinary kept hold of `task` that stands, if any: a `merge_held` with `keep` and no
/// `pending_id` on its run that no lift of an ordinary hold (no `pending_id`), landing or close
/// of the run follows. A new head, a close or a replacement of its pull request does not end it.
pub(super) fn ordinary_hold(c: &Connection, task: &str) -> Result<Option<i64>> {
    Ok(c.query_row(
        "SELECT h.id FROM events h JOIN runs r ON r.id = h.run_id
         WHERE r.task_id = ?1 AND h.kind = 'merge_held'
           AND json_extract(h.payload_json, '$.keep') = 1
           AND json_extract(h.payload_json, '$.pending_id') IS NULL
           AND NOT EXISTS (SELECT 1 FROM events e WHERE e.run_id = h.run_id AND e.id > h.id
                             AND (e.kind IN ('pr_merged', 'run_closed')
                                  OR (e.kind = 'merge_hold_lifted'
                                      AND json_extract(e.payload_json, '$.pending_id') IS NULL)))
         ORDER BY h.id DESC LIMIT 1",
        [task],
        |q| q.get(0),
    )
    .optional()?)
}

/// Issue 2411: what the ordinary hold of `task` that stands waits for (a pull request or an Issue
/// that must land), as a sentence for a notice that tells the worker to go on, or none when no
/// hold that names a landing stands. The notice says the wait stands, so it never contradicts the
/// wait the secretary decided.
pub(super) fn standing_wait(c: &Connection, task: &str) -> Result<Option<String>> {
    let Some(id) = ordinary_hold(c, task)? else {
        return Ok(None);
    };
    let (until, reason): (Option<String>, Option<String>) = c.query_row(
        "SELECT json_extract(payload_json, '$.until'), json_extract(payload_json, '$.reason')
         FROM events WHERE id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let Some(until) = until.and_then(|u| serde_json::from_str::<serde_json::Value>(&u).ok()) else {
        return Ok(None);
    };
    let (Some(after), Some(number), Some(repo)) = (
        until["after"].as_str(),
        until["number"].as_i64(),
        until["repo"].as_str(),
    ) else {
        return Ok(None);
    };
    let what = if after == "pr" {
        "pull request"
    } else {
        "Issue"
    };
    Ok(Some(format!(
        "A wait recorded for your task still stands: it is held until {what} {repo}#{number} lands{}. Do not commit the change before it lands; the secretary tells you when the wait ends.",
        reason
            .filter(|r| !r.trim().is_empty())
            .map(|r| format!(" ({})", r.trim()))
            .unwrap_or_default()
    )))
}

/// The hold of `task` for the person's answer that stands, with its pending entry, if any (Issue
/// 1754): the run's newest `merge_held` with a `pending_id`, while no lift of that entry, landing
/// or close of the run follows it and its entry is neither withdrawn nor answered yes. A newer
/// hold for the person replaces it; an ordinary lift does not end it.
pub(super) fn person_hold(c: &Connection, task: &str) -> Result<Option<(i64, i64)>> {
    Ok(c.query_row(
        "SELECT h.id, json_extract(h.payload_json, '$.pending_id') FROM events h
         JOIN runs r ON r.id = h.run_id
         WHERE h.id = (SELECT max(n.id) FROM events n WHERE n.run_id = r.id
                         AND n.kind = 'merge_held'
                         AND json_extract(n.payload_json, '$.pending_id') IS NOT NULL)
           AND r.task_id = ?1
           AND NOT EXISTS (SELECT 1 FROM events e WHERE e.run_id = h.run_id AND e.id > h.id
                             AND (e.kind IN ('pr_merged', 'run_closed')
                                  OR (e.kind = 'merge_hold_lifted'
                                      AND json_extract(e.payload_json, '$.pending_id')
                                          = json_extract(h.payload_json, '$.pending_id'))))
           AND EXISTS (SELECT 1 FROM pending p
                         WHERE p.id = json_extract(h.payload_json, '$.pending_id')
                           AND (p.status IN ('open', 'escalated')
                                OR (p.status = 'answered' AND p.answer IS NOT 'yes')))",
        [task],
        |q| q.try_into(),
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

/// Issue 2689: what the merge holds say of `repo#pr` among the followed pull requests `follows`,
/// on any run that follows it, at that run's newest head (as `door::hold_stands` reads a hold):
/// whether one stands, and the newest event that ended one: a `merge_hold_lifted` (a lift, the
/// landing it waited for, or the person's yes to its entry or that entry's withdrawal), or the head
/// recorded, the same one included, or the close that ended a hold with no `keep` (`old_hold`):
/// the first one after it, with no lift and no newer hold between. A later one ends nothing.
pub(super) fn hold_and_lift(
    c: &Connection,
    follows: &[super::prwatch::Followed],
    repo: &str,
    pr: i64,
) -> Result<(bool, Option<i64>)> {
    let (mut stands, mut lifted) = (false, None);
    for f in follows {
        if f.pr != pr || !f.repo.eq_ignore_ascii_case(repo) {
            continue;
        }
        if let Some(head) = super::prwatch::newest_head(c, &f.task)? {
            stands |= standing_hold(c, &f.task, repo, pr, &head)?.is_some();
        }
        let newest: Option<i64> = c.query_row(
            "SELECT max(e.id) FROM events e
             WHERE e.run_id = (SELECT id FROM runs WHERE task_id = ?1)
               AND (e.kind = 'merge_hold_lifted'
                    OR (e.kind IN ('pr_opened', 'fix_pushed', 'pr_closed')
                        AND EXISTS (SELECT 1 FROM events h WHERE h.kind = 'merge_held'
                                      AND h.id < e.id
                                      AND json_valid(h.payload_json)
                                      AND lower(json_extract(h.payload_json, '$.repo')) = lower(?2)
                                      AND json_extract(h.payload_json, '$.pr') = ?3
                                      AND json_extract(h.payload_json, '$.keep') IS NULL
                                      AND NOT EXISTS (
                                        SELECT 1 FROM events x WHERE x.run_id = e.run_id
                                          AND x.id > h.id AND x.id < e.id
                                          AND x.kind IN ('merge_hold_lifted', 'pr_opened',
                                                         'fix_pushed', 'pr_closed'))
                                      AND NOT EXISTS (
                                        SELECT 1 FROM events x
                                        WHERE x.kind IN ('merge_held', 'merge_hold_lifted')
                                          AND x.id > h.id AND x.id < e.id
                                          AND json_valid(x.payload_json)
                                          AND lower(json_extract(x.payload_json, '$.repo'))
                                              = lower(?2)
                                          AND json_extract(x.payload_json, '$.pr') = ?3))))",
            params![f.task, repo, pr],
            |q| q.get(0),
        )?;
        lifted = lifted.max(newest);
    }
    Ok((stands, lifted))
}

/// Issue 2476 (step S-29): a question of a task to the person that keeps its pull request from
/// landing: the entry, the task, the head the task's run records newest, and whether the person
/// answered it (with an answer other than yes) and no head was recorded since.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AnswerWait {
    pub entry: i64,
    pub task: String,
    pub head: String,
    pub answered: bool,
}

/// Issue 2476: the lines of makibad's own entries of a task's run that are not a question about
/// the change: the gate's and the tests' stops, which the gate itself reads, and a read of a path
/// outside the worktree, which is the sandbox's.
pub(crate) const NOT_ABOUT_THE_CHANGE: &[&str] = &["gate", "tests", "read_path"];

/// Issue 2476: each head a run recorded and when (`run`, `head`, `at`), from the two places
/// `prwatch::newest_head` reads a run's head: its `pr_opened` and `fix_pushed` events, and its
/// PR watches.
const RECORDED: &str = "SELECT run_id AS run, json_extract(payload_json, '$.head_oid') AS head,
                               occurred_at AS at FROM events
                        WHERE kind IN ('pr_opened', 'fix_pushed')
                        UNION ALL
                        SELECT run_id, head_oid, started_at FROM pr_watches";

/// Issue 2476 (step S-29): the question of `task` that keeps `head` from landing, if any: the
/// oldest `question` entry of the task's run, not made from a screen and not one of makibad's own
/// entries of `NOT_ABOUT_THE_CHANGE`, that is escalated, or answered other than yes while the run
/// first recorded `head` (`RECORDED`) at or before the answer, or never. Withdrawn, set aside,
/// open (not put to the person yet) and answered yes are none.
pub(super) fn answer_wait(c: &Connection, task: &str, head: &str) -> Result<Option<AnswerWait>> {
    let lines = NOT_ABOUT_THE_CHANGE
        .iter()
        .map(|l| format!("'{l}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let found: Option<(i64, bool)> = c
        .query_row(
            &format!(
                "SELECT p.id, p.status = 'answered' FROM pending p JOIN runs r ON r.id = p.run_id
                 WHERE r.task_id = ?1 AND p.kind = 'question' AND p.prompt_text IS NULL
                   AND CASE WHEN json_valid(p.context_json)
                            THEN coalesce(json_extract(p.context_json, '$.by') = 'makibad'
                                          AND json_extract(p.context_json, '$.stop_line')
                                              IN ({lines}), 0)
                            ELSE 0 END = 0
                   AND (p.status = 'escalated'
                        OR (p.status = 'answered' AND p.answer IS NOT 'yes'
                            AND coalesce((SELECT min(h.at) FROM ({RECORDED}) h
                                          WHERE h.run = r.id AND lower(h.head) = lower(?2)), '')
                                <= coalesce(p.answered_at, '')))
                 ORDER BY p.id LIMIT 1"
            ),
            params![task, head],
            |q| q.try_into(),
        )
        .optional()?;
    Ok(found.map(|(entry, answered)| AnswerWait {
        entry,
        task: task.to_string(),
        head: head.to_string(),
        answered,
    }))
}

/// Issue 2476: the question that keeps `repo#pr` from landing, on any run that follows it, at
/// that run's newest head (as `door::hold_stands` reads a hold); the first found.
pub(crate) fn answer_waits(c: &Connection, repo: &str, pr: i64) -> Result<Option<AnswerWait>> {
    answer_waits_in(c, &super::prwatch::followed(c, None)?, repo, pr)
}

/// `answer_waits` among the followed pull requests `follows`, as `prwatch::followed` read them:
/// one judgement reads them once (Issue 2962).
fn answer_waits_in(
    c: &Connection,
    follows: &[super::prwatch::Followed],
    repo: &str,
    pr: i64,
) -> Result<Option<AnswerWait>> {
    for f in follows {
        if f.pr != pr || !f.repo.eq_ignore_ascii_case(repo) {
            continue;
        }
        let Some(head) = super::prwatch::newest_head(c, &f.task)? else {
            continue;
        };
        if let Some(w) = answer_wait(c, &f.task, &head)? {
            return Ok(Some(w));
        }
    }
    Ok(None)
}

/// Issue 1985: for each `(repo, pr)` of `prs`, the hold that stands on it, as the door's refusal
/// reads it (Issue 1976): on any run that follows it, at that run's newest head, `standing_hold`;
/// the first found. `{event_id, by, reason, ends}`, where `ends` is what ends it: `{kind: lift}`,
/// `{kind: pr | issue, number}` (its `until`), `{kind: answer, number}` (its pending entry, not
/// answered yet) or `{kind: answered_no, number}` (that entry answered, a yes having ended the
/// hold already). `None` where no hold stands. Read only.
pub(crate) fn holds(c: &Connection, prs: &[(&str, i64)]) -> Result<Vec<Option<Value>>> {
    if prs.is_empty() {
        return Ok(Vec::new());
    }
    let follows = super::prwatch::followed(c, None)?;
    prs.iter()
        .map(|&(repo, pr)| hold_on(c, &follows, repo, pr))
        .collect()
}

/// `holds` of one pull request, among the followed pull requests `follows`.
fn hold_on(
    c: &Connection,
    follows: &[super::prwatch::Followed],
    repo: &str,
    pr: i64,
) -> Result<Option<Value>> {
    for f in follows {
        if f.pr != pr || !f.repo.eq_ignore_ascii_case(repo) {
            continue;
        }
        let Some(head) = super::prwatch::newest_head(c, &f.task)? else {
            continue;
        };
        let Some(hold) = standing_hold(c, &f.task, repo, pr, &head)? else {
            continue;
        };
        let payload: Value = c
            .query_row(
                "SELECT payload_json FROM events WHERE id = ?1",
                [hold],
                |q| q.get::<_, Option<String>>(0),
            )?
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let ends = if let Some(entry) = payload["pending_id"].as_i64() {
            let answered: bool = c
                .query_row(
                    "SELECT status = 'answered' FROM pending WHERE id = ?1",
                    [entry],
                    |q| q.get(0),
                )
                .optional()?
                .unwrap_or(false);
            let kind = if answered { "answered_no" } else { "answer" };
            json!({"kind": kind, "number": entry})
        } else if let (Some(after @ ("pr" | "issue")), Some(number)) = (
            payload["until"]["after"].as_str(),
            payload["until"]["number"].as_i64(),
        ) {
            json!({"kind": after, "number": number})
        } else {
            json!({"kind": "lift"})
        };
        return Ok(Some(json!({"event_id": hold, "by": payload["by"],
                              "reason": payload["reason"], "ends": ends})));
    }
    Ok(None)
}

/// A hold with no `keep`: the pull request's newest `merge_held` names the head, and neither a
/// lift of the pull request or of the run, nor a head recorded, a close, a landing, the run's
/// close or an ordinary kept hold recorded over it (Issue 1754) on the task's run follows it.
pub(super) fn old_hold(
    c: &Connection,
    task: &str,
    repo: &str,
    pr: i64,
    head: &str,
) -> Result<Option<i64>> {
    Ok(c.query_row(
        "SELECT h.id FROM events h
         WHERE h.id = (SELECT max(id) FROM events WHERE kind = 'merge_held'
                         AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
                         AND json_extract(payload_json, '$.pr') = ?2)
           AND json_extract(h.payload_json, '$.keep') IS NULL
           AND lower(json_extract(h.payload_json, '$.head')) = lower(?3)
           AND NOT EXISTS (SELECT 1 FROM events l WHERE l.kind = 'merge_hold_lifted' AND l.id > h.id
                             AND json_valid(l.payload_json)
                             AND lower(json_extract(l.payload_json, '$.repo')) = lower(?1)
                             AND json_extract(l.payload_json, '$.pr') = ?2)
           AND NOT EXISTS (SELECT 1 FROM events e JOIN runs r ON r.id = e.run_id
                             WHERE r.task_id = ?4 AND e.id > h.id
                               AND (e.kind IN ('merge_hold_lifted', 'pr_opened', 'fix_pushed',
                                               'pr_closed', 'pr_merged', 'run_closed')
                                    OR (e.kind = 'merge_held'
                                        AND json_extract(e.payload_json, '$.keep') = 1
                                        AND json_extract(e.payload_json, '$.pending_id') IS NULL)))",
        params![repo, pr, head, task],
        |q| q.get(0),
    )
    .optional()?)
}

/// The merge request command `m` was refused for a hold (Issue 1976, a `merge_request_held` names
/// it), or for a head never told ready (Issue 2021) or whose readiness is `update` or `hold` (Issue
/// 2042), a `merge_request_unready` naming it: it is not the head's request, so makibad asks for
/// the head after the lift, or once it is told ready.
const NOT_COUNTED: &str = "EXISTS (SELECT 1 FROM events h
                      WHERE h.kind IN ('merge_request_held', 'merge_request_unready',
                                       'merge_request_unanswered')
                      AND json_extract(h.payload_json, '$.command_id') = m.id)";

/// Whether a merge request for `head` of `repo#pr` was made, by anyone (makibad included), but a
/// request refused for a hold (Issue 1976), for a head never told ready (Issue 2021) or for an
/// `update` or `hold` readiness (Issue 2042).
pub(super) fn requested(c: &Connection, repo: &str, pr: i64, head: &str) -> Result<bool> {
    Ok(c.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM commands m WHERE verb = 'merge'
               AND json_valid(args_json)
               AND coalesce(json_extract(args_json, '$.action'), 'request') = 'request'
               AND lower(json_extract(args_json, '$.repo')) = lower(?1)
               AND json_extract(args_json, '$.pr') = ?2
               AND lower(json_extract(args_json, '$.head')) = lower(?3)
               AND NOT {NOT_COUNTED})"
        ),
        params![repo, pr, head],
        |q| q.get(0),
    )?)
}

/// Section 2's rule for `head` of `repo#pr`, the set time aside: `Some` while it waits; never while
/// an update of its task runs (Issue 893). Run by the pass, and again by the door's final
/// transaction of makibad's request (`waiting_after`). A ready head makibad is to ask for again
/// after a refusal for an unfinished run (`ci_due_in`, Issue 2657) waits too.
pub(super) fn waiting(
    c: &Connection,
    repo: &str,
    pr: i64,
    head: &str,
    after_gate: Option<i64>,
) -> Result<Option<Waiting>> {
    if let Some(wt) = waiting_after(c, repo, pr, head, after_gate, None, None)? {
        return Ok(Some(wt));
    }
    let follows = super::prwatch::followed(c, None)?;
    let due = ci_due_in(c, &follows, (repo, pr, head), None)?;
    Ok(due.and_then(|d| {
        Some(Waiting {
            task: d.task,
            readiness: d.readiness?,
            since: d.since,
            after_gate: None,
            again: None,
            after_tests: None,
            after_round: None,
        })
    }))
}

/// Whether a PR watch of the run of `task` is at work.
fn watch_at_work(c: &Connection, task: &str) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS (SELECT 1 FROM pr_watches p JOIN runs r ON r.id = p.run_id
           WHERE r.task_id = ?1 AND p.status = 'watching')",
        [task],
        |q| q.get(0),
    )?)
}

/// The `acceptance_approvable` of `head` of `repo#pr` that no `ci_completed` of it followed, and
/// its time (Issue 1784).
fn approvable_record(
    c: &Connection,
    repo: &str,
    pr: i64,
    head: &str,
) -> Result<Option<(i64, String)>> {
    Ok(c.query_row(
        "SELECT a.id, a.occurred_at FROM events a WHERE a.kind = 'acceptance_approvable'
           AND json_valid(a.payload_json) AND lower(json_extract(a.payload_json, '$.repo')) = lower(?1)
           AND json_extract(a.payload_json, '$.pr') = ?2
           AND lower(json_extract(a.payload_json, '$.head_oid')) = lower(?3)
           AND NOT EXISTS (SELECT 1 FROM events n WHERE n.kind = 'ci_completed' AND n.id > a.id
                             AND json_valid(n.payload_json)
                             AND lower(json_extract(n.payload_json, '$.repo')) = lower(?1)
                             AND json_extract(n.payload_json, '$.pr') = ?2
                             AND lower(json_extract(n.payload_json, '$.head_oid')) = lower(?3))
         ORDER BY a.id DESC LIMIT 1",
        params![repo, pr, head],
        |q| q.try_into(),
    )
    .optional()?)
}

/// `waiting`, with the record a request asked again after a merge-order wait (`after_gate`),
/// after a `tests_edited` refusal a yes covers (`after_tests`, Issue 2252) or after a refusal
/// that waited for a diff round (`after_round`, Issue 2511) names: the door's final transaction
/// of makibad's request.
pub(super) fn waiting_after(
    c: &Connection,
    repo: &str,
    pr: i64,
    head: &str,
    after_gate: Option<i64>,
    after_tests: Option<i64>,
    after_round: Option<i64>,
) -> Result<Option<Waiting>> {
    let follows = super::prwatch::followed(c, None)?;
    let of = (repo, pr, head);
    Ok(
        match judge_in(c, &follows, of, after_gate, after_tests, after_round)? {
            Judged::Waits(wt) => Some(wt),
            _ => None,
        },
    )
}

/// `waiting` among the followed pull requests `follows`, as `prwatch::followed` read them: the
/// pass reads them once and asks for each (Issue 1203).
fn waiting_in(
    c: &Connection,
    follows: &[super::prwatch::Followed],
    (repo, pr, head): (&str, i64, &str),
    after_gate: Option<i64>,
    after_tests: Option<i64>,
) -> Result<Option<Waiting>> {
    Ok(
        match judge_in(c, follows, (repo, pr, head), after_gate, after_tests, None)? {
            Judged::Waits(wt) => Some(wt),
            _ => None,
        },
    )
}

/// What section 2's rule says of a head.
enum Judged {
    No,
    Waits(Waiting),
    /// Issue 1805: it would wait to be asked again, but the tries are used up.
    Spent {
        task: String,
        again: Again,
    },
}

fn judge_in(
    c: &Connection,
    follows: &[super::prwatch::Followed],
    (repo, pr, head): (&str, i64, &str),
    after_gate: Option<i64>,
    after_tests: Option<i64>,
    after_round: Option<i64>,
) -> Result<Judged> {
    let Some(f) = follows
        .iter()
        .find(|f| !f.closed && f.pr == pr && f.repo.eq_ignore_ascii_case(repo))
        .cloned()
    else {
        return Ok(Judged::No);
    };
    let newest = super::prwatch::newest_head(c, &f.task)?;
    if !newest.is_some_and(|h| h.eq_ignore_ascii_case(head)) {
        return Ok(Judged::No);
    }
    let Some(r) = super::prwatch::newest_readiness(c, &f.repo, pr, head)? else {
        return Ok(Judged::No);
    };
    if r.verdict != "ready"
        || f.act
        || door::act_awaiting(c, &f.repo, pr)?.is_some()
        || standing_hold(c, &f.task, &f.repo, pr, head)?.is_some()
        // Issue 2476: nor while a question of a task that follows it waits for the person.
        || answer_waits_in(c, follows, &f.repo, pr)?.is_some()
        // Issue 893: a head under a running update is not ready for the queue (the door's
        // `merge_check`), so it does not wait: the pass starts no request the door would refuse.
        || super::prwatch::update_running(c, &f.task)?.is_some()
        // Issue 2689: nor on a `ready` that a merge hold put behind a later one (`merge_check`).
        || super::prwatch::overtaken(c, follows, &f, head, r.id)?
    {
        return Ok(Judged::No);
    }
    let of = (f.repo.as_str(), pr, head);
    let mut round = None;
    let (after_gate, again, after_tests) = if !requested(c, &f.repo, pr, head)? {
        (None, None, None)
    } else if after_round.is_some() {
        // Issue 2511: a request that follows such a refusal is that refusal's or nothing.
        round = round_due(c, &f.task, of, after_round)?;
        if round.is_none() {
            return Ok(Judged::No);
        }
        (None, None, None)
    } else if after_tests.is_some() {
        // Issue 2252: a request that follows a `tests_edited` refusal is that refusal's or nothing.
        match tests_yes_due(c, &f.task, of, after_tests)? {
            Some(t) => (None, None, Some(t)),
            None => return Ok(Judged::No),
        }
    } else {
        match wait_over(c, follows, &f.repo, pr, head, after_gate)? {
            Some(id) => (Some(id), None, None),
            // A request that follows a merge-order wait is that wait's or nothing.
            None if after_gate.is_some() => return Ok(Judged::No),
            None => match tests_yes_due(c, &f.task, of, None)? {
                Some(t) => (None, None, Some(t)),
                None => match again_due(c, &f.repo, pr, head)? {
                    Some(a) if a.tries < AGAIN_TRIES => (None, Some(a), None),
                    Some(a) => {
                        return Ok(Judged::Spent {
                            task: f.task,
                            again: a,
                        });
                    }
                    None => {
                        round = round_due(c, &f.task, of, None)?;
                        if round.is_none() {
                            return Ok(Judged::No);
                        }
                        (None, None, None)
                    }
                },
            },
        }
    };
    let since: String = c.query_row(
        "SELECT max(occurred_at) FROM events
         WHERE id = ?1
            OR (kind = 'merge_hold_lifted'
                AND run_id = (SELECT id FROM runs WHERE task_id = ?2))",
        params![r.id, f.task],
        |q| q.get(0),
    )?;
    Ok(Judged::Waits(Waiting {
        task: f.task,
        readiness: r.id,
        since,
        after_gate,
        again,
        after_tests,
        after_round: round,
    }))
}

/// Issue 1784: whether `head` of `repo#pr` waits for a merge request though its CI failed: the PR
/// watch recorded that only `acceptance` failed with approvable lines only (`acceptance_approvable`,
/// newer than the head's newest `ci_completed`), and nothing keeps makibad from asking, as
/// `waiting_in` reads it. `readiness` of the answer is that record's id and `since` its time.
pub(super) fn failed_waiting(
    c: &Connection,
    repo: &str,
    pr: i64,
    head: &str,
) -> Result<Option<Waiting>> {
    failed_waiting_in(c, &super::prwatch::followed(c, None)?, repo, pr, head)
}

fn failed_waiting_in(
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
    let Some((readiness, since)) = approvable_record(c, repo, pr, head)? else {
        return Ok(None);
    };
    // A watch at work on the head (a rerun of its CI) makes the record no word on it yet.
    if watch_at_work(c, &f.task)?
        || f.act
        || door::act_awaiting(c, &f.repo, pr)?.is_some()
        || standing_hold(c, &f.task, &f.repo, pr, head)?.is_some()
        || answer_waits_in(c, follows, &f.repo, pr)?.is_some()
        || super::prwatch::update_running(c, &f.task)?.is_some()
        || requested(c, &f.repo, pr, head)?
    {
        return Ok(None);
    }
    Ok(Some(Waiting {
        task: f.task,
        readiness,
        since,
        after_gate: None,
        again: None,
        after_tests: None,
        after_round: None,
    }))
}

/// Issue 1587 (docs/design/auto-merge.md section 11): for each `(repo, pr, head)` of `passed`,
/// open pull requests whose CI passed at `head`, what it waits for when nothing moves it, as
/// `{what, number?, state?}` (empty when nothing is known); `None` while something does. Read
/// only: nothing is stored, asked or retried.
pub(crate) fn stalled(
    c: &Connection,
    passed: &[(&str, i64, &str)],
) -> Result<Vec<Option<Vec<Value>>>> {
    if passed.is_empty() {
        return Ok(Vec::new());
    }
    let follows = super::prwatch::followed(c, None)?;
    passed
        .iter()
        .map(|&(repo, pr, head)| stalled_one(c, &follows, repo, pr, head))
        .collect()
}

/// `stalled` of one pull request, among the followed pull requests `follows`.
fn stalled_one(
    c: &Connection,
    follows: &[super::prwatch::Followed],
    repo: &str,
    pr: i64,
    head: &str,
) -> Result<Option<Vec<Value>>> {
    // Every run that follows it: one at work on it is enough for it to move.
    let runs: Vec<_> = follows
        .iter()
        .filter(|f| !f.closed && f.pr == pr && f.repo.eq_ignore_ascii_case(repo))
        .collect();
    // Issue 1845: a push of a run of it waits for another task's pull request; said before an
    // `update` under way counts as work, since that update is the one that waits.
    for f in &runs {
        if let Some(other) = super::serial::waits_for_pr(c, &f.task)? {
            return Ok(Some(vec![json!({"what": "pr", "number": other})]));
        }
    }
    let (mut current, mut held) = (false, false);
    for f in &runs {
        current |=
            super::prwatch::newest_head(c, &f.task)?.is_some_and(|h| h.eq_ignore_ascii_case(head));
        let at_work: bool = c.query_row(
            "SELECT EXISTS (SELECT 1 FROM runs WHERE task_id = ?1
               AND status IN ('queued', 'in_use', 'suspended'))",
            [&f.task],
            |q| q.get(0),
        )?;
        // An entry of the run or of the pull request: it is shown where entries are.
        let entry: bool = c.query_row(
            "SELECT EXISTS (SELECT 1 FROM pending p LEFT JOIN runs r ON r.id = p.run_id
               WHERE p.status IN ('open', 'escalated')
                 AND (r.task_id = ?1
                      OR CASE WHEN json_valid(p.context_json) THEN
                           lower(json_extract(p.context_json, '$.repo')) = lower(?2)
                           AND json_extract(p.context_json, '$.pr') = ?3
                         END))",
            params![f.task, repo, pr],
            |q| q.get(0),
        )?;
        if at_work || entry || f.act || super::prwatch::update_running(c, &f.task)?.is_some() {
            return Ok(None);
        }
        held |= standing_hold(c, &f.task, &f.repo, pr, head)?.is_some();
    }
    if !current || door::act_awaiting(c, repo, pr)?.is_some() {
        return Ok(None);
    }
    let readiness = super::prwatch::newest_readiness(c, repo, pr, head)?;
    // The PR watch moves a held head, and one that waits for the entries ahead, by itself.
    if readiness
        .as_ref()
        .is_some_and(|r| r.verdict == "hold" || r.waiting)
    {
        return Ok(None);
    }
    // makibad does not ask for it: a request was made, a hold stands, or it was judged not ready
    // with no update running. A head it is still about to ask for is none of these.
    let not_ready = readiness.is_some_and(|r| r.verdict == "update" || r.verdict == "unknown");
    if !(held || not_ready || requested(c, repo, pr, head)?) {
        return Ok(None);
    }
    // Issue 1805: a head makibad is to ask for again moves by itself.
    if waiting_in(c, follows, (repo, pr, head), None, None)?.is_some()
        || ci_due_in(c, follows, (repo, pr, head), None)?.is_some()
    {
        return Ok(None);
    }
    Ok(Some(waits_for(c, follows, &runs, (repo, pr, head), held)?))
}

/// What is known now that `repo#pr` at `head` waits for.
fn waits_for(
    c: &Connection,
    follows: &[super::prwatch::Followed],
    runs: &[&super::prwatch::Followed],
    (repo, pr, head): (&str, i64, &str),
    held: bool,
) -> Result<Vec<Value>> {
    // The newest payload of the events `kind` of the pull request whose `key` is `head`.
    let newest = |kind: &str, key: &str| -> Result<Value> {
        let text: Option<String> = c
            .query_row(
                "SELECT payload_json FROM events WHERE kind = ?1
                   AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?2)
                   AND json_extract(payload_json, '$.pr') = ?3
                 ORDER BY id DESC LIMIT 1",
                params![kind, repo, pr],
                |q| q.get(0),
            )
            .optional()?;
        let payload: Value = text
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let of_head = payload[key]
            .as_str()
            .is_some_and(|h| h.eq_ignore_ascii_case(head));
        Ok(if of_head { payload } else { Value::Null })
    };
    let gate = newest("acceptance_gate", "head")?;
    let mut first: Vec<(String, i64)> = Vec::new();
    for o in super::gate::person_orders(c, repo, pr)? {
        if !o.landed {
            first.push((o.after, o.number));
        }
    }
    for w in gate["merge_order"]["waits_for"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| w["pr"].as_i64())
    {
        let open = follows
            .iter()
            .any(|f| !f.closed && f.pr == w && f.repo.eq_ignore_ascii_case(repo));
        let one = ("pr".to_string(), w);
        if open && !first.contains(&one) {
            first.push(one);
        }
    }
    let mut out: Vec<Value> = first
        .into_iter()
        .map(|(what, number)| json!({"what": what, "number": number}))
        .collect();
    if held {
        out.push(json!({"what": "hold"}));
    }
    if let Some(state @ ("none" | "stale" | "not-established")) = gate["review"]["state"].as_str() {
        // Heads, not record order: a passed review of this head ends the reason for good.
        let mut reviewed = false;
        for f in runs {
            // Issue 2829: unless a later round ended and its answer was lost.
            reviewed |= door::newest_diff_review(c, &f.task, true)?.is_some_and(|(_, r)| {
                r["head"]
                    .as_str()
                    .is_some_and(|h| h.eq_ignore_ascii_case(head))
            }) && door::lost_ended_round(c, &f.task)?.is_none();
        }
        if !reviewed {
            out.push(json!({"what": "review", "state": state}));
        }
    }
    let read = newest("pr_read", "head_oid")?;
    if let Some(state @ ("conflict" | "behind" | "blocked" | "draft")) =
        read["merge_state"].as_str()
    {
        out.push(json!({"what": "merge_state", "state": state}));
    }
    // A change to the language check that no answer can approve: only the web UI lands it.
    let language = &gate["language_check"];
    if language.is_object() && language["question"].is_null() && language["approved"].is_null() {
        out.push(json!({"what": "web"}));
    }
    Ok(out)
}

/// The pass of makibad's own merge requests (docs/design/auto-merge.md section 3).
pub struct AutoMerge {
    door: Arc<Door>,
    after: Duration,
    /// The requests in flight, by (repository, pull request, head), each with the merge-order
    /// wait it follows.
    running: HashMap<(String, i64, String), InFlight>,
    /// Issue 1663: per merge-order wait followed, when it may be tried again; `None`: never, as a
    /// landing since the head's base counts and the PR watch updates the head.
    again: HashMap<i64, Option<Instant>>,
    /// The project clones, read before a request that follows a merge-order wait.
    repos: PathBuf,
    /// The `ready` records this process counts (Issue 919), when given: a head whose record is not
    /// among them is not asked for yet.
    counted: Option<ReadyCounted>,
    /// The time a pass measures the wait to (Issue 1254), when given; SQLite's `'now'` otherwise.
    now: Option<Clock>,
}

/// A request's thread, with the merge-order wait it follows.
type InFlight = (Option<i64>, JoinHandle<Asked>);

/// How a request's thread ended.
enum Asked {
    /// The door was asked, or its readiness could not be read.
    Tried,
    /// A landing since the base the head holds counts (Issues 475 and 567): not asked.
    NotReady,
}

/// Issue 1663: whether `head` is still ready against the base as it is now, read whole: the pass
/// runs as soon as the awaited landing is recorded, before the PR watch has read the new base.
/// `None`: not read.
fn still_ready(
    task: &str,
    head: &str,
    (dir, base, branch): &(PathBuf, String, String),
    lists: &super::design_approval::Door,
) -> Option<bool> {
    // Refs of its own: the PR watch's reader of the task may be fetching.
    let read = super::ready::read_with_door(
        Path::new(dir),
        &format!("{task}-ask"),
        base,
        branch,
        head,
        None,
        lists,
        &AtomicBool::new(false),
    );
    match read {
        Ok(super::ready::Reading::Read { landings, .. }) => Some(landings.is_empty()),
        Ok(_) => None,
        Err(e) => {
            eprintln!("makibad: auto merge: {task}: queue readiness not read: {e}");
            None
        }
    }
}

/// A time in the ledger's own form, as SQLite's `julianday` reads it.
type Clock = Arc<dyn Fn() -> String + Send + Sync>;

impl AutoMerge {
    pub fn new(door: Arc<Door>, after: Duration) -> AutoMerge {
        AutoMerge {
            door,
            after,
            running: HashMap::new(),
            again: HashMap::new(),
            repos: super::prepare::repos_from_env(),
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
            .filter(|(_, (_, t))| t.is_finished())
            .map(|(k, _)| k.clone())
            .collect();
        for k in done {
            if let Some((after_gate, t)) = self.running.remove(&k) {
                let asked = t.join();
                if let Some(id) = after_gate {
                    let next = match asked {
                        Ok(Asked::NotReady) => None,
                        _ => Some(Instant::now() + AGAIN),
                    };
                    self.again.insert(id, next);
                }
            }
        }
        record(w)?;
        let after_ms = self.after.as_millis() as i64;
        let now = self
            .now
            .as_ref()
            .map(|f| f())
            .unwrap_or_else(|| "now".to_owned());
        for f in &super::prwatch::followed_kept(w)? {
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
            let of = (f.repo.as_str(), f.pr, head.as_str());
            // Judged again when the followed pull requests change meanwhile (Issue 2962).
            let (_, (judged, due, failed)) =
                super::prwatch::of_followed(w, w.now_ms(), |follows| {
                    let c = w.conn();
                    let judged = judge_in(c, follows, of, None, None, None)?;
                    if !matches!(judged, Judged::No) {
                        return Ok((judged, None, None));
                    }
                    // Issue 2657: first of these, so that a head whose runs are still open is read
                    // before it is asked for.
                    let due = ci_due_in(c, follows, of, None)?;
                    let failed = match due {
                        Some(_) => None,
                        None => failed_waiting_in(c, follows, &f.repo, f.pr, &head)?,
                    };
                    Ok((judged, due, failed))
                })?;
            let waiting = match judged {
                Judged::Waits(wt) => Some(wt),
                Judged::Spent { task, again } => {
                    spent(w, &task, &f.repo, f.pr, &head, &again)?;
                    continue;
                }
                Judged::No => None,
            };
            // Issue 1784: a head whose CI failed in `acceptance` alone, by construction, is asked
            // for at once, with no set time.
            let approvable = waiting.is_none();
            if let Some(due) = due {
                self.ask_after_ci(w, key, (&f.repo, f.pr, &head), due)?;
                continue;
            }
            let Some(wt) = waiting.or(failed) else {
                continue;
            };
            // Issue 1867: here and not in `judge_in`, so the head still counts as one makibad
            // will ask for, and the "can be queued" notice stays one that wakes nobody.
            if super::serial::push_held(w.conn(), &wt.task)? {
                continue;
            }
            // Issue 2078: nor while the check of the other open tasks' declared tests on the tree
            // this head would land has not ended (`crosscheck::pending`).
            if super::crosscheck::pending(w.conn(), &wt.task, &f.repo, f.pr, &head)? {
                continue;
            }
            let mut auto = if approvable {
                json!({"task": wt.task, "readiness": Value::Null, "since": wt.since,
                       "approvable": wt.readiness, "after_ms": 0, "waited_ms": 0})
            } else {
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
                json!({"task": wt.task, "readiness": wt.readiness, "since": wt.since,
                       "after_ms": after_ms, "waited_ms": waited as i64})
            };
            let mut read = None;
            if let Some(a) = &wt.again {
                let since: f64 = w.conn().query_row(
                    "SELECT (julianday(?2) - julianday(?1)) * 86400000.0",
                    params![a.at, now],
                    |q| q.get(0),
                )?;
                if since < AGAIN_AFTER_MS as f64 {
                    continue;
                }
                auto["again_of"] = json!(a.ended);
                auto["again_how"] = json!(a.how);
                auto["again_try"] = json!(a.tries + 1);
                auto["method"] = json!(a.method);
            }
            // Issue 2252: no readiness read: a yes, not a landing, moved the head.
            if let Some(t) = &wt.after_tests {
                auto["after_tests"] = json!(t.gate);
                auto["tests_yes"] = json!(t.entry);
                auto["tests_entries"] = json!(t.entries);
                auto["tests_paths"] = json!(t.paths);
            }
            // Issue 2511: nor here, the worker's report did.
            if let Some(r) = &wt.after_round {
                auto["after_round"] = json!(r.gate);
                auto["round_report"] = json!(r.report);
                auto["round_restarted"] = json!(r.restarted);
            }
            if let Some(id) = wt.after_gate {
                if self
                    .again
                    .get(&id)
                    .is_some_and(|at| at.is_none_or(|at| Instant::now() < at))
                {
                    continue;
                }
                let Some(of) = super::prwatch::reading_of(w, &self.repos, &wt.task)? else {
                    continue;
                };
                read = Some(of);
                auto["after_gate"] = json!(id);
            }
            // Issue 2394: the check paths the person set at the door for the task's project.
            let lists = match super::gate::project_of(w.conn(), &wt.task)? {
                Some(slug) => super::design_approval::Door::load(w.conn(), &slug)?,
                None => Default::default(),
            };
            let door = Arc::clone(&self.door);
            let (repo, pr, task) = (f.repo.clone(), f.pr, wt.task);
            let thread = std::thread::spawn(move || {
                if let Some(of) = read {
                    match still_ready(&task, &head, &of, &lists) {
                        Some(true) => {}
                        Some(false) => return Asked::NotReady,
                        None => return Asked::Tried,
                    }
                }
                let _ = door.merge_by_makibad(&repo, pr, &head, auto);
                Asked::Tried
            });
            self.running.insert(key, (wt.after_gate, thread));
        }
        Ok(())
    }

    /// Issue 2657: read the runs and checks of the head `due`, and ask for it again once all have
    /// finished, or once its wait is over. Read once a `AGAIN`; while one is open nothing is asked
    /// or recorded.
    fn ask_after_ci(
        &mut self,
        w: &StateWriter,
        key: (String, i64, String),
        (repo, pr, head): (&str, i64, &str),
        due: CiDue,
    ) -> Result<()> {
        if self
            .again
            .get(&due.gate)
            .is_some_and(|at| at.is_none_or(|at| Instant::now() < at))
            || (due.watching && !due.over)
            || super::serial::push_held(w.conn(), &due.task)?
            || super::crosscheck::pending(w.conn(), &due.task, repo, pr, head)?
            || due
                .readiness
                .is_some_and(|r| self.counted.as_ref().is_some_and(|c| !c.holds(r)))
        {
            return Ok(());
        }
        let mut auto = json!({"task": due.task, "readiness": due.readiness, "since": due.since,
                              "approvable": due.approvable, "after_ms": 0, "waited_ms": 0,
                              "after_ci": due.gate});
        let door = Arc::clone(&self.door);
        let (repo, head) = (repo.to_string(), head.to_string());
        let (over, watching) = (due.over, due.watching);
        let thread = std::thread::spawn(move || {
            let finished = super::gate::ci_finished(&super::gh::program(), &repo, &head);
            let ask = match finished {
                Some(true) => !watching,
                _ => over,
            };
            if ask {
                auto["ci_finished"] = json!(finished);
                let _ = door.merge_by_makibad(&repo, pr, &head, auto);
            }
            Asked::Tried
        });
        self.running.insert(key, (Some(due.gate), thread));
        Ok(())
    }
}

/// Issue 1805: once, that makibad asks no more for `head` of `repo#pr` after its request `again`
/// could not be run: `merge_auto_again_spent` and one notice to the secretary, in one transaction.
fn spent(
    w: &StateWriter,
    task: &str,
    repo: &str,
    pr: i64,
    head: &str,
    again: &Again,
) -> Result<()> {
    w.transaction(|w| {
        let told: bool = w.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'merge_auto_again_spent'
               AND json_extract(payload_json, '$.command') = ?1)",
            [again.ended],
            |q| q.get(0),
        )?;
        if told {
            return Ok(());
        }
        let payload = json!({"repo": repo, "pr": pr, "head": head, "task_id": task,
                             "tries": again.tries, "command": again.ended, "how": again.how});
        write_event(w, "merge_auto_again_spent", "makibad", Some(task), &payload)?;
        let short = &head[..head.len().min(7)];
        let body = format!(
            "makibad asked again for the merge of {repo}#{pr} at {short} {} times after it could not be run (unavailable or not known), and the last ended so too ({}): it asks no more for that head. Deal with the cause, then call merge for that head. https://github.com/{repo}/pull/{pr}",
            again.tries, again.how
        );
        door::notice(w, AGENT_SECRETARY, task, &body)?;
        Ok(())
    })
}

/// The record of each request of makibad's the ledger holds with no `merge_auto_requested` yet:
/// the event and one notice to the secretary, in one transaction each, from the command's
/// stored arguments and answer, whatever the head's state is now. The recorded ones are read once
/// for all requests, not searched again for each there ever was (Issue 2782).
fn record(w: &StateWriter) -> Result<()> {
    let rows = w.kept("auto_merge: requests not recorded", || {
        w.conn()
            .prepare(
                "SELECT c.id, c.args_json, coalesce(c.result_json, '{}') FROM commands c
                 WHERE c.actor = 'makibad' AND c.verb = 'merge' AND c.idem LIKE ?1 || '%'
                   AND c.id NOT IN (SELECT json_extract(e.payload_json, '$.command') FROM events e
                                    WHERE e.kind = 'merge_auto_requested'
                                      AND json_extract(e.payload_json, '$.command') IS NOT NULL)
                 ORDER BY c.id",
            )?
            .query_map([IDEM_PREFIX], |q| q.try_into())?
            .collect::<rusqlite::Result<Vec<(i64, String, String)>>>()
    })?;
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
    write_event(
        w,
        "merge_auto_requested",
        "makibad",
        (!task.is_empty()).then_some(task),
        &payload,
    )?;
    let text = |v: &Value| {
        v.as_str()
            .map(str::to_string)
            .unwrap_or_else(|| v.to_string())
    };
    // A head of a failed acceptance is not asked for again after a merge-order wait.
    let waits = status == "refused" && r["waits"] == json!(true) && !auto["approvable"].is_i64();
    // Issue 2511: refused until a diff round of the worker reads the head.
    let round = status == "refused" && r["waits_for_round"] == json!(true);
    // Issue 2657: refused until the head's runs and checks have finished.
    let ci = status == "refused" && r["waits_for_ci"] == json!(true);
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
        "refused" if waits => format!(
            "The gate refused it ({}): {}. It waits for the pull requests it names, and makibad asks again once they are gone: nothing to do, and nothing to ask the person.",
            text(&verdict),
            text(&reason)
        ),
        "refused" if round => format!(
            "The gate refused it ({}): {}. It waits for the worker's diff round at that head, and makibad asks again once the worker has reported done: nothing to ask the person.",
            text(&verdict),
            text(&reason)
        ),
        "refused" if ci => format!(
            "The gate refused it ({}): {}. makibad reads that head's runs and asks again once they have finished: nothing to do, and nothing to ask the person.",
            text(&verdict),
            text(&reason)
        ),
        // Issue 2865: refused only because the state changed while the gate judged it.
        "refused" if r["ask_again"] == json!(true) => format!(
            "The gate refused it ({}): {}. The state changed while the gate judged it, so nothing is settled: call merge again for that head. There is nothing to ask the person.",
            text(&verdict),
            text(&reason)
        ),
        "refused" => format!(
            "The gate refused it ({}): {}. Nothing runs.",
            text(&verdict),
            text(&reason)
        ),
        // Issue 1805.
        "unavailable" if r["pending_id"].is_i64() => format!(
            "GitHub could not be read, so the gate could not judge: {}. The gate's stop for the person is pending entry {}; makibad does not ask again.",
            text(&reason),
            text(&payload["pending_id"])
        ),
        "unavailable" => format!(
            "GitHub could not be read, so the gate could not judge: {}. makibad asks again for that head itself, at most {AGAIN_TRIES} times, while it stays ready for the queue with no hold.",
            text(&reason)
        ),
        other => format!(
            "The door answered {other}: {}. Nothing runs.",
            text(&reason)
        ),
    };
    let minutes = auto["waited_ms"].as_i64().unwrap_or_default() / 60_000;
    let short = &head[..head.len().min(7)];
    let why = if auto["again_of"].is_i64() {
        format!(
            "its merge request at that head ended {}; ask {} of {AGAIN_TRIES}",
            text(&auto["again_how"]),
            text(&auto["again_try"])
        )
    } else if auto["after_tests"].is_i64() {
        let list = |v: &Value| -> String {
            v.as_array()
                .into_iter()
                .flatten()
                .map(text)
                .collect::<Vec<_>>()
                .join(", ")
        };
        format!(
            "the gate refused that head for the existing tests it edits ({}), and the yes to pending entries {} covers them",
            list(&auto["tests_paths"]),
            list(&auto["tests_entries"])
        )
    } else if auto["round_restarted"] == json!(true) {
        "the gate's refusal of that head waits for a diff round, and makibad has started again since, with no answer of the round started there"
            .to_string()
    } else if auto["after_round"].is_i64() {
        "the gate refused that head until a diff round reads it, and its worker has reported done since"
            .to_string()
    } else if auto["after_ci"].is_i64() {
        let since = match auto["ci_finished"].as_bool() {
            Some(true) => "all of them have finished since".to_string(),
            Some(false) => format!("one is still open after {} min", CI_WAIT_MS / 60_000),
            None => format!(
                "GitHub could not be read for them after {} min",
                CI_WAIT_MS / 60_000
            ),
        };
        format!(
            "the gate refused that head because a run or check there had not finished, and {since}"
        )
    } else if auto["approvable"].is_i64() {
        "its CI failed in acceptance alone, and every acceptance-check line of its log is approvable"
            .to_string()
    } else if auto["after_gate"].is_i64() {
        "the pull requests its merge waited for are no longer open".to_string()
    } else {
        format!(
            "it was told ready for the queue (queue_readiness {}) {minutes} min ago and no merge request for that head came",
            text(&auto["readiness"])
        )
    };
    let body = format!(
        "makibad asked for the merge of {repo}#{pr} at {short} itself: {why}. {answer} https://github.com/{repo}/pull/{pr}"
    );
    let told = if task.is_empty() {
        door::notice_untasked(w, AGENT_SECRETARY, &body)?
    } else {
        door::notice(w, AGENT_SECRETARY, task, &body)?
    };
    // An allowed request asks nothing of the secretary (Issue 1571), and neither does one that
    // waits by itself (Issues 1663 and 2657).
    if status == "accepted" || waits || ci {
        super::delivery::hold(w, told)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{StateWriter, Value, json, record, requested, waits_for, write_event};

    /// Issue 2975: a guarded read passes over a row that is no JSON on every plan, so its guard
    /// stands before the first field it reads. Without the indexes of v19 it reads each row of the
    /// kind.
    #[test]
    fn a_row_that_is_no_json_is_passed_over_without_the_index_too() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.conn()
            .execute_batch(
                "DROP INDEX idx_events_pr;
                 DROP INDEX idx_commands_merge_pr;
                 PRAGMA ignore_check_constraints = ON;",
            )
            .unwrap();
        let put = |kind: &str, text: &str| {
            w.conn()
                .execute(
                    "INSERT INTO events (kind, payload_json) VALUES (?1, ?2)",
                    [kind, text],
                )
                .unwrap();
        };
        let ask = |text: &str| {
            w.conn()
                .execute(
                    "INSERT INTO commands (actor, verb, status, args_json)
                     VALUES ('makibad', 'merge', 'done', ?1)",
                    [text],
                )
                .unwrap();
        };
        let of = r#"{"repo": "o/r", "pr": 7, "head": "h"}"#;
        put("merge_attempted", of);
        put("merge_attempted", "{no");
        put("pr_merged", "{no");
        ask("{no");
        let act = || crate::daemon::door::act_awaiting(w.conn(), "o/r", 7).unwrap();
        let asked = || requested(w.conn(), "o/r", 7, "h").unwrap();
        assert_eq!(act().map(|a| a.head), Some("h".into()));
        assert!(!asked());
        put("pr_merged", of);
        ask(of);
        assert!(act().is_none());
        assert!(asked());
    }

    /// Issue 2829: a head a passed round read waits for no review while a later round may still
    /// run, and does once that round ended with no answer.
    #[test]
    fn a_head_waits_for_a_review_only_once_the_later_round_ended() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        let put = |kind: &str, payload: Value| {
            write_event(&w, kind, "makibad", None, &payload).unwrap();
            w.conn().last_insert_rowid()
        };
        let start = |round: i64| {
            put(
                "codex_round_started",
                json!({"task": "t", "mode": "diff", "round": round, "head": "h",
                       "ended_recorded": true}),
            )
        };
        let answer = json!({"result": {"kind": "diff", "verdict": "passed", "head": "h",
                                       "round": 1, "started": start(1)}});
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                [crate::spec::worker_agent_id("t"), answer.to_string()],
            )
            .unwrap();
        put(
            "acceptance_gate",
            json!({"repo": "o/r", "pr": 7, "head": "h", "review": {"state": "stale"}}),
        );
        let run = crate::daemon::prwatch::Followed {
            task: "t".into(),
            repo: "o/r".into(),
            pr: 7,
            gen_reg: 1,
            gen_close: 0,
            closed: false,
            act: false,
        };
        let waits = || waits_for(w.conn(), &[], &[&run], ("o/r", 7, "h"), false).unwrap();
        let later = start(2);
        assert_eq!(waits(), Vec::<Value>::new());
        put(
            "codex_round_ended",
            json!({"task": "t", "mode": "diff", "started": later, "cause": "unrecorded"}),
        );
        assert_eq!(waits(), [json!({"what": "review", "state": "stale"})]);
    }

    /// The commands named by a `merge_auto_requested`, in the order they were recorded, those of
    /// `answers` left out.
    fn recorded(w: &StateWriter, answers: i64) -> Vec<i64> {
        w.conn()
            .prepare(
                "SELECT json_extract(payload_json, '$.command') FROM events
                 WHERE kind = 'merge_auto_requested' AND id > ?1 ORDER BY id",
            )
            .unwrap()
            .query_map([answers], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// Issue 2782: the requests recorded are those no record names, whatever the other records
    /// hold where a command's number belongs, and each is recorded once.
    #[test]
    fn a_request_is_recorded_when_no_record_names_it() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        let ask = |actor: &str, idem: &str| -> i64 {
            w.conn()
                .execute(
                    "INSERT INTO commands (actor, verb, idem, status, args_json, result_json)
                     VALUES (?1, 'merge', ?2, 'done',
                             '{\"repo\": \"o/r\", \"pr\": 1, \"head\": \"1111111\", \"auto\": {}}',
                             '{\"ok\": true, \"result\": {\"status\": \"accepted\"}}')",
                    [actor, idem],
                )
                .unwrap();
            w.conn().last_insert_rowid()
        };
        let ids: Vec<i64> = (0..6)
            .map(|n| ask("makibad", &format!("auto-merge:{n}")))
            .collect();
        ask("makibad", "other:1");
        ask("person", "auto-merge:1");
        let put = |payload: Value| {
            write_event(&w, "merge_auto_requested", "makibad", None, &payload).unwrap();
            w.conn().last_insert_rowid()
        };
        put(json!({"command": ids[1]}));
        put(json!({"command": ids[3].to_string()}));
        put(json!({"command": ids[4]}));
        put(json!({"command": ids[4]}));
        put(json!({"command": null}));
        put(json!({"command": "none"}));
        put(json!({"command": 1_000_000}));
        let answers = put(json!({"other": ids[0]}));

        record(&w).unwrap();
        assert_eq!(recorded(&w, answers), [ids[0], ids[2], ids[5]]);
        record(&w).unwrap();
        assert_eq!(recorded(&w, answers), [ids[0], ids[2], ids[5]]);
    }
}
