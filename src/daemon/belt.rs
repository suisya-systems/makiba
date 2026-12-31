//! The belt, step 1 (Issue 257, `docs/design/belt.md`): a range of work the person approved once,
//! kept as a record, and `makibad` putting the range's next task in when a slot frees.
//!
//! - The verb `range` (`propose`, `approve`, `pause`, `resume`, `end`, `skip`, and `words`, which
//!   `language.rs` answers, Issue 1532), in the door's transaction. Only the person's key approves or resumes; one range of a project is `active` at
//!   a time, checked on every move to `active`.
//! - The read of a range's candidates: on a thread, outside any transaction, through `gh`; written
//!   with its `range_read` event in one transaction. A failed or truncated read is recorded as
//!   incomplete and nothing is dispatched from a range until its newest read is complete and was
//!   started after the range's newest approval or resume.
//! - `fill`: in the transaction of the event that freed a slot (a done report, a close, an
//!   escalation, a read) and once each tick, the next candidate of each active range is dispatched
//!   while the range's runs that count are below `at_once`, `max_concurrent_workers` has room and
//!   the budget allows. The task id `r<range id>-<issue>` is dispatched once whatever restarts.
//! - A run that waits only for the person (an escalated pending entry) counts in neither count.
//! - The proof of a landing: the run's registered pull request read merged (`pr_merged`), which
//!   the PR watch records (`prwatch.rs`, Issue 388); the belt only checks the project's clone.
//! - The read surface's `ranges[]` (spec section 12, table "Range field"). Its `approves_under`
//!   (the mode approving a draft would fix) is set by `status_local`, which owns the mode as each
//!   reader knows it (Issue 326); `approve` refuses as `stale` a mode shown that is not makibad's.
//!
//! Step 2 (Issue 282): the stops `makibad` writes itself, each a pending entry escalated at once
//! with `belt_stopped`, in the transaction of what caused it and before the fill there.
//!
//! - `gate_stop`: a refusal of the merge gate (line `gate`) or tests edited after the test commit
//!   (line `tests`) on a range task's pull request, for the head recorded last.
//! - `head_recorded`: the head that reaches the range's `budget_fixes` (line `budget`); the stops
//!   of an older head go.
//! - `fill`: `budget_hours`, and a budget of the range reached while a candidate is left (line
//!   `budget`, no task).
//! - The pauses: two refused pull requests in a row (`gate_stop`), two failed launches in a row
//!   (`launch_failed`); a failed run holds no slot.
//! - `stop_parts_missing`: what a range task's entry lacks to be escalated.
//!
//! Issue 665: a range that ends or pauses reaches the secretary and the person (`end_told`,
//! `pause`). Every end but the secretary's own and `replaced` is one notice naming the range, the
//! reason and what of it still runs; an end that needs the person's act (`scan_error`, line
//! `ended`; a budget end with Issues left inside, line `budget`) and `makibad`'s pause (line
//! `pause`) are a stop, whose notice is that one notice. A resume or an end withdraws a pause's
//! stop.
//!
//! Step 5 (Issue 248): the read surface's `belt[]` (spec section 12, table "Belt field"), one
//! row per open run of a range, placed by the same `run_item` as `ranges[].items[]` and counted
//! by the same `counts_sql` as the fill. Computed on each read; nothing is kept beside the ledger.

use super::door::usage;
use crate::db::Result;
#[cfg(test)]
use crate::db::writer::{NewEvent, RunUpsert};
use crate::db::writer::{StateWriter, write_event};
use crate::spec::DoorError;
#[cfg(test)]
use crate::spec::Role;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// `$MAKIBA_RANGE_READ_INTERVAL_MS`: how often an active range is read again (default 10 min).
pub const READ_INTERVAL_ENV: &str = "MAKIBA_RANGE_READ_INTERVAL_MS";
const DEFAULT_INTERVAL_MS: i64 = 10 * 60 * 1000;
/// A failed read is tried again after this; so is the clone check.
const RETRY_MS: i64 = 60 * 1000;
/// A read that lists this many open Issues or pull requests is not known to be whole.
const ISSUE_LIMIT: usize = 500;
const PR_LIMIT: usize = 200;
/// `gh` returns at most this many of an Issue's labels or comments, of a PR's closing references.
const NESTED_LIMIT: usize = 100;
/// The kinds of a stop of line 1 (belt.md 5.2).
const STOP_KINDS: [&str; 5] = ["design", "scope", "order", "naming", "other"];
/// `budget_fixes` of a proposal that names none (belt.md 2.1).
const DEFAULT_FIXES: i64 = 3;

/// The SQL of `LANDING_WAIT`, as a literal so that `WAITING` can be one constant.
macro_rules! landing_wait {
    () => {
        "(EXISTS (SELECT 1 FROM events lb WHERE lb.run_id = r.id AND lb.kind = 'belt_dispatched'
                 AND json_extract(lb.payload_json, '$.design_only') = 1)
          AND EXISTS (SELECT 1 FROM events lr WHERE lr.run_id = r.id AND lr.kind = 'design_reported')
          AND NOT EXISTS (SELECT 1 FROM events ls WHERE ls.run_id = r.id AND ls.kind = 'ahead_settled'))"
    };
}

/// A run `r` waits for a landing (belt.md 4.3, Issue 284): it was dispatched for its design
/// only, has reported its design, and what it waits for has not been settled (landed, dropped or
/// released). It may be parked (`park.rs`) as a run waiting for the person is.
pub const LANDING_WAIT: &str = landing_wait!();

/// A run `r` that counts in neither count (belt.md 3.2, 4.1, 4.3): it waits only for the person
/// (an escalated pending entry), or it waits for a landing. A run woken from parking
/// (`run_unparked`, Issue 283) is at work again: it counts from the wake until it is parked again,
/// escalates an entry newer than the wake (`pending_max`) or reports its design again, even while
/// an older entry is still escalated or its landing has not come.
pub const WAITING: &str = concat!(
    "(EXISTS (SELECT 1 FROM pending wp WHERE wp.run_id = r.id
    AND wp.status = 'escalated'
    AND (NOT EXISTS (SELECT 1 FROM events wu WHERE wu.run_id = r.id AND wu.kind = 'run_unparked')
         OR wp.id > (SELECT json_extract(wu.payload_json, '$.pending_max') FROM events wu
                     WHERE wu.run_id = r.id AND wu.kind = 'run_unparked'
                     ORDER BY wu.id DESC LIMIT 1)
         OR coalesce((SELECT max(wk.id) FROM events wk
                      WHERE wk.run_id = r.id AND wk.kind = 'run_parked'), 0)
            > (SELECT max(wu.id) FROM events wu
               WHERE wu.run_id = r.id AND wu.kind = 'run_unparked')))
    OR (",
    landing_wait!(),
    " AND (coalesce((SELECT max(lu.id) FROM events lu
                      WHERE lu.run_id = r.id AND lu.kind = 'run_unparked'), 0)
              < (SELECT max(ld.id) FROM events ld
                 WHERE ld.run_id = r.id AND ld.kind = 'design_reported')
           OR coalesce((SELECT max(lk.id) FROM events lk
                        WHERE lk.run_id = r.id AND lk.kind = 'run_parked'), 0)
              > coalesce((SELECT max(lu.id) FROM events lu
                          WHERE lu.run_id = r.id AND lu.kind = 'run_unparked'), 0))))"
);

/// A run `r` in `review` whose fix is due (Issue 654): it counts in both counts. Only a code run
/// (its newest launch `code`): a document run pushes nothing. Either it has a done report and no
/// head recorded at all (no `branch_pushed`, no `pr_opened` / `fix_pushed`), or its newest
/// `branch_pushed` (a push that succeeded) is of its test commit alone (`test_commit`, read by
/// push.rs; for an event written before that field, a `push` with that `head` that was done, Issue
/// 307) and newer than its newest done report. So a
/// run counts from a done report until its first head, and from the push of its test commit
/// alone until its next done report; after the fix's done it waits for its push and CI, and does
/// not count, whatever head `pr` records later. The done report is read from its message, which
/// `report` writes before the belt fills.
pub const FIX_DUE: &str = concat!(
    "(r.status = 'review'
  AND (SELECT fl.kind FROM run_launch fl WHERE fl.run_id = r.id ORDER BY fl.id DESC LIMIT 1)
      = 'code'
  AND NOT ",
    super::serial::push_waits_sql!("r.id", ""),
    "
  AND (
    (NOT EXISTS (SELECT 1 FROM events fp WHERE fp.run_id = r.id
                 AND fp.kind IN ('branch_pushed', 'pr_opened', 'fix_pushed'))
     AND EXISTS (SELECT 1 FROM messages fm WHERE fm.run_id = r.id AND fm.kind = 'report_done'))
    OR EXISTS (SELECT 1 FROM events fp WHERE fp.id = (
                   SELECT max(fq.id) FROM events fq WHERE fq.run_id = r.id
                   AND fq.kind = 'branch_pushed')
               AND fp.id > coalesce((SELECT max(fm.event_id) FROM messages fm
                                     WHERE fm.run_id = r.id AND fm.kind = 'report_done'), 0)
               AND (json_extract(fp.payload_json, '$.test_commit') = 1
                    OR json_type(fp.payload_json, '$.test_commit') IS NULL
                    AND EXISTS (SELECT 1 FROM commands fc WHERE fc.verb = 'push'
                               AND fc.status = 'done'
                               AND json_extract(fc.args_json, '$.task') = r.task_id
                               AND json_extract(fc.args_json, '$.head')
                                   = json_extract(fp.payload_json, '$.head'))))))"
);

/// `chain`: the range `?1` and every range it replaced (each `ended` `replaced`). Their runs stay
/// theirs (where a run came from), and count for the range that replaced them. A range replaced
/// is the one `replaces` names, or one its approval ended beside it (Issue 764: the approval's
/// `range_approved` lists every range it ended as `replaced`), or one a resume of it ended (Issue
/// 794: `range_resumed` lists it the same way). A `replaces` the range's approval ignored
/// (`replaces_ignored`) is not followed when the range it names had been approved (Issue 798):
/// another range replaced that one, and its runs count in that range's chain. A draft named is
/// one this range's own proposal ended, and stays. Skips are not read through the chain (Issue
/// 1179): a skip is the range's own, and a range that replaces it reads the Issue afresh. A lane
/// the setting `triage_lane` started after another's budget was spent (Issue 2151) replaces that
/// one, ended `budget_tasks` or `budget_hours`, and takes up its chain: what it took stays taken.
pub(super) const CHAIN: &str = "WITH RECURSIVE chain(id) AS (
    SELECT ?1
    UNION SELECT g.replaces FROM ranges g JOIN chain c ON g.id = c.id
          JOIN ranges o ON o.id = g.replaces
          WHERE o.status = 'ended'
            AND ((o.ended_reason = 'replaced'
                  AND NOT (o.approved_at IS NOT NULL AND EXISTS (SELECT 1 FROM events x
                    WHERE x.kind = 'range_approved' AND json_valid(x.payload_json)
                      AND json_extract(x.payload_json, '$.range_id') = +g.id
                      AND json_extract(x.payload_json, '$.replaces_ignored') = g.replaces)))
                 OR (o.ended_reason IN ('budget_tasks', 'budget_hours')
                     AND EXISTS (SELECT 1 FROM events sx WHERE sx.kind = 'range_proposed'
                       AND json_valid(sx.payload_json)
                       AND json_extract(sx.payload_json, '$.range_id') = +g.id
                       AND json_extract(sx.payload_json, '$.setting') IS NOT NULL)))
    UNION SELECT j.value FROM chain c
          JOIN events e ON e.kind IN ('range_approved', 'range_resumed')
                       AND json_valid(e.payload_json)
                       AND json_extract(e.payload_json, '$.range_id') = +c.id
          JOIN json_each(e.payload_json, '$.replaced') j)";

/// The SQL of `TAKES`, as a literal so that `NOT_TAKEN` can be one constant.
macro_rules! takes {
    () => {
        "(e.kind = 'belt_dispatched'
          AND json_valid(e.payload_json)
          AND json_extract(e.payload_json, '$.range_id') IN (SELECT id FROM chain)
          AND NOT (json_extract(e.payload_json, '$.range_id') != ?1
                   AND EXISTS (SELECT 1 FROM runs tr WHERE tr.id = e.run_id
                                 AND tr.status = 'abandoned')
                   AND NOT EXISTS (SELECT 1 FROM events tm WHERE tm.run_id = e.run_id
                                     AND tm.kind = 'pr_merged')))"
    };
}

/// After `CHAIN`, for range `?1`: the event `e` is a dispatch of the chain that takes its Issue.
/// One of a range `?1` replaced, whose run was closed abandoned with no pull request landed, takes
/// nothing (Issue 1411): `?1` reads the Issue afresh. A dispatch of `?1` itself always takes it:
/// its task id is used once.
const TAKES: &str = takes!();

/// After `CHAIN`, for a candidate `c` of range `?1`: no dispatch of the chain takes it (`TAKES`),
/// and the range `?1` itself did not skip it (Issue 1179: a skip is the range's own).
const NOT_TAKEN: &str = concat!(
    "NOT EXISTS (SELECT 1 FROM events e
    WHERE json_valid(e.payload_json) AND json_extract(e.payload_json, '$.issue') = c.issue
      AND (",
    takes!(),
    " OR e.kind = 'belt_skipped' AND json_valid(e.payload_json)
          AND json_extract(e.payload_json, '$.range_id') = ?1))"
);

/// Whether the range `g` is past its `budget_hours` by the clock, counted from its approval
/// (belt.md 2.1). `fill` records it once as `range_hours_past` and reads the record after that.
const HOURS_PAST_NOW: &str = "(g.budget_hours IS NOT NULL AND g.approved_at IS NOT NULL
    AND julianday('now') >= julianday(g.approved_at) + g.budget_hours / 24.0)";

/// Whether the range `g` has its `budget_hours` expiry recorded (Issue 772): a step back of the
/// wall clock does not bring it inside its hours again.
/// The runs of the range `g.id` that count toward its `budget_tasks` (Issue 927): every run with
/// its `range_id` but one dispatched as a follow-up taken inside (`belt_dispatched` marks it
/// `follow_up`) and one closed `abandoned` with no pull request landed (no `pr_merged`). A triage
/// lane (Issue 1430) counts its follow-ups too: every task it dispatches spends its budget.
const COUNTED: &str = "(SELECT count(*) FROM runs r WHERE r.range_id = g.id
    AND (NOT EXISTS (SELECT 1 FROM events d WHERE d.run_id = r.id AND d.kind = 'belt_dispatched'
                     AND json_extract(d.payload_json, '$.follow_up') = 1)
         OR EXISTS (SELECT 1 FROM events le WHERE le.kind = 'range_proposed'
                      AND json_valid(le.payload_json)
                      AND json_extract(le.payload_json, '$.range_id') = +g.id
                      AND json_extract(le.payload_json, '$.lane') = 'triage'))
    AND NOT (r.status = 'abandoned'
             AND NOT EXISTS (SELECT 1 FROM events m WHERE m.run_id = r.id AND m.kind = 'pr_merged')))";

mod admission;
mod fill;
mod idle;
mod lane;
pub(in crate::daemon) mod named;
mod propose;
mod read;
mod surface;
mod verb;

pub(crate) use self::admission::{DECISION, issue_model, local_refs_on_lines};
pub(super) use self::fill::{AWAITED, is_current_pr_sql, issue_text, named};
use self::fill::{
    built_waits, count, dispatch, fresh_read, global_free, held_checks, next_candidate, open_runs,
    open_runs_decided, pick, range_count,
};
pub(crate) use self::fill::{current_pr_sql, pr_ci, pr_closed_sql, pr_head_sql};
pub(super) use self::idle::project_asked;
pub use self::lane::{
    LANE_DESIGNS_MAX, LANE_TRIAGE, SETTING_LANE_BUDGET, end_setting_lanes, keep_setting_lanes,
    lanes_set, setting_held, setting_lane_head, sync_lane_limits,
};
use self::lane::{lane_count_in, setting_of};
pub(crate) use self::lane::{lane_run_sql, lane_sql};
use self::propose::{draft_successor, end_repeating_drafts};
use self::read::{
    Found, Job, NamingCache, Outcome, check_clone, clone_checks_due, design_waiting, due, read,
    record_closed,
};
pub use self::read::{LANDING_RETRY_ENV, Takes};
pub(super) use self::surface::{in_force_line, one_range, recorded_capacity};
pub use self::surface::{read_belt, read_ranges, read_ranges_with};
pub(super) use self::verb::{approve_check, closed_on_github, range, range_checked};
use self::verb::{closed_check, end_range, left_inside, slug_of, still_running};
// Paths belt.rs gave before the split that no caller names today; kept so
// that every path outside the module stays as it was.
#[allow(unused_imports)]
pub(super) use self::fill::ahead_of;
#[allow(unused_imports)]
pub(crate) use self::lane::is_lane;
#[allow(unused_imports)]
pub(super) use self::verb::{Answer, Closed, ClosedCheck};
#[cfg(test)]
use self::{admission::*, fill::*, read::*, surface::*, verb::*};

const HOURS_RECORDED: &str = "EXISTS (SELECT 1 FROM events e WHERE e.kind = 'range_hours_past'
    AND json_valid(e.payload_json) AND json_extract(e.payload_json, '$.range_id') = +g.id)";

/// The reference a run's `issue_refs` holds for an Issue of a project: `<slug>#<n>`.
pub fn issue_ref(slug: &str, issue: i64) -> String {
    format!("{slug}#{issue}")
}

fn event(
    w: &StateWriter,
    kind: &str,
    actor: &str,
    task: Option<&str>,
    payload: Value,
) -> Result<i64> {
    write_event(w, kind, actor, task, &payload)
}

/// End range `id` for `reason` (belt.md 2.4), in the caller's transaction, and tell the secretary
/// (Issue 665): one notice naming the range, the reason (with `words`: the person's reason, or the
/// read's error) and what of it is still running. An end that needs the person's act is that
/// notice's stop instead: a `scan_error` end (line `ended`), and a budget end with Issues left
/// inside (line `budget`, the key of the budget's stop). Not told: the secretary's own end, and
/// `replaced`, which the approval's own notice names. A pause's stop goes with the end.
fn end_told(
    w: &StateWriter,
    id: i64,
    reason: &str,
    actor: &str,
    words: Option<&str>,
) -> Result<()> {
    let changed = w.conn().execute(
        "UPDATE ranges SET status = 'ended', ended_reason = ?2,
           ended_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE id = ?1 AND status != 'ended'",
        params![id, reason],
    )?;
    if changed != 1 {
        return Ok(());
    }
    event(
        w,
        "range_ended",
        actor,
        None,
        json!({"range_id": id, "reason": reason}),
    )?;
    withdraw_pause(w, id)?;
    idle::settle(w, id)?;
    // Issue 1970: the report is made for every end; it is told only where an end is told.
    let report = super::range_words::write_report(w, id, "ended", Some(reason))?;
    if ["secretary", "replaced"].contains(&reason) {
        return Ok(());
    }
    let slug = slug_of(w, id)?;
    let running = still_running(w, id)?;
    let words = words
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| format!(": {t}"))
        .unwrap_or_default();
    let mut ended = format!("Range {id} of project {slug} ended ({reason}){words}.");
    // Issue 2151: a lane the setting started asks nothing at its budget's end: makibad starts the
    // next one. Any other end holds the setting until the person sets it on again.
    let by_setting = setting_of(w.conn(), id)?.is_some();
    let budget_end = ["budget_tasks", "budget_hours"].contains(&reason);
    if by_setting && !budget_end {
        ended.push_str(&format!(
            " The setting triage_lane starts no new lane of project {slug} until the person sets it on again."
        ));
    }
    if let Some(report) = report {
        ended = format!("{ended} {report}");
    }
    if reason == "scan_error" {
        stop(
            w,
            &Stop {
                range: id,
                task: None,
                line: "ended",
                key: format!("ended:{id}"),
                question: format!(
                    "{ended} {running} Should a new range be proposed once the project can be read?"
                ),
                background: "makibad could not read the range's project (it has no GitHub repository, or its read failed for good), so the range ended; work already running goes on.".into(),
                if_yes: "The secretary drafts a new range once the project reads again, for you to approve.".into(),
                if_no: "Nothing more goes in for this project until you say otherwise.".into(),
                recommend: "None: whether the work goes on is yours.",
                why: "Only you approve a range.",
                recommend_answer: "none",
                more: json!({}),
            },
        )?;
        return Ok(());
    }
    if budget_end
        && !by_setting
        && let Some(left) = left_inside(w, id)?
    {
        let (entry, new) = stop(
            w,
            &Stop {
                range: id,
                task: None,
                line: "budget",
                key: format!("{reason}:{id}"),
                question: format!(
                    "{ended} {left} {running} Should a new range be proposed for what is left?"
                ),
                background: format!(
                    "The range's {reason} is spent and its tasks are closed: makibad puts nothing new in."
                ),
                if_yes: "The secretary drafts a new range for what is left, for you to approve."
                    .into(),
                if_no: "The Issues left stay out until you say otherwise.".into(),
                recommend: "None: the budget was your bound.",
                why: "Only you widen a range.",
                recommend_answer: "none",
                more: json!({}),
            },
        )?;
        if new {
            return Ok(());
        }
        let escalated: bool = w.conn().query_row(
            "SELECT status = 'escalated' FROM pending WHERE id = ?1",
            [entry],
            |r| r.get(0),
        )?;
        if escalated {
            super::door::notice_untasked(
                w,
                crate::spec::AGENT_SECRETARY,
                &format!(
                    "{ended} {left} {running} Nothing new goes in. Its question to the person is pending entry {entry}."
                ),
            )?;
            return Ok(());
        }
    }
    super::door::notice_untasked(
        w,
        crate::spec::AGENT_SECRETARY,
        &format!("{ended} {running} Nothing new goes in."),
    )?;
    Ok(())
}

/// Withdraw the escalated stops of makibad's pauses of range `id` (Issue 665): a resume or an end
/// answers them.
fn withdraw_pause(w: &StateWriter, id: i64) -> Result<()> {
    w.conn().execute(
        "UPDATE pending SET status = 'withdrawn',
           context_json = json_set(context_json, '$.withdrawn_by', 'makibad')
         WHERE status = 'escalated' AND json_extract(context_json, '$.range_id') = ?1
           AND json_extract(context_json, '$.key') LIKE 'pause:%'",
        [id],
    )?;
    Ok(())
}

/// Withdraw the escalated `budget_tasks` stop of range `id` (Issue 927): its budget is no longer
/// spent.
fn withdraw_budget(w: &StateWriter, id: i64) -> Result<()> {
    const ASKED: &str = "status = 'escalated' AND json_extract(context_json, '$.range_id') = ?1
           AND json_extract(context_json, '$.key') = 'budget_tasks:' || ?1";
    // Read first (Issue 2970): a write statement takes the write lock even when it changes nothing,
    // and every fill of a range with budget left comes here.
    let ids: Vec<i64> = w
        .conn()
        .prepare(&format!("SELECT id FROM pending WHERE {ASKED}"))?
        .query_map([id], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    withdraw_own(w, &ids)
}

// ---- a spent budget that keeps out what a task waits for (Issue 2496) -------------------------

/// The key of the question about Issue `issue` of range `id`.
fn budget_waits_key(id: i64, issue: i64) -> String {
    format!("budget_waits:{id}:{issue}")
}

/// The Issues of the project `slug` the task `task` waits for, from records only: its standing
/// ordinary hold that waits for an Issue (`until`, as `door::lift_holds_landed` reads it), and
/// each merge order of the person on its current pull request after an Issue, while that Issue has
/// not landed (`gate::order_landed`). A wait that only a report's text names, or one after a pull
/// request, is not known here.
fn waits_of(c: &Connection, task: &str, slug: &str) -> Result<Vec<i64>> {
    let mut out = Vec::new();
    if let Some(hold) = super::auto_merge::ordinary_hold(c, task)? {
        let until: Option<String> = c.query_row(
            "SELECT json_extract(payload_json, '$.until') FROM events WHERE id = ?1",
            [hold],
            |r| r.get(0),
        )?;
        if let Some(until) = until.and_then(|u| serde_json::from_str::<Value>(&u).ok())
            && until["after"] == "issue"
            && until["project"] == slug
            && let (Some(number), Some(repo)) = (until["number"].as_i64(), until["repo"].as_str())
            && !super::gate::order_landed(c, repo, "issue", number, Some(slug))?
        {
            out.push(number);
        }
    }
    let pr: Option<(Option<String>, Option<i64>)> = c
        .query_row(
            &format!(
                "SELECT {}, {} FROM runs r WHERE r.task_id = ?1",
                current_pr_sql("r", "repo"),
                current_pr_sql("r", "pr")
            ),
            [task],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((Some(repo), Some(pr))) = pr {
        for o in super::gate::person_orders(c, &repo, pr)? {
            if o.after == "issue"
                && o.project.as_deref() == Some(slug)
                && !o.landed
                && !out.contains(&o.number)
            {
                out.push(o.number);
            }
        }
    }
    Ok(out)
}

/// Whether the candidate `n` waits, for its design only, for any of the tasks `tasks`, each of
/// which waits for it: they would wait for each other, and starting it unblocks nothing.
fn waits_for_any(n: &fill::Next, tasks: &[String]) -> bool {
    n.waits
        .as_ref()
        .is_some_and(|(_, waited)| waited.iter().any(|t| tasks.contains(t)))
}

/// The Issues the open tasks of range `id`'s chain wait for (`waits_of`), each with the tasks that
/// wait for it, in run order.
fn waiters(w: &StateWriter, id: i64, slug: &str) -> Result<BTreeMap<i64, Vec<String>>> {
    let tasks: Vec<String> = w
        .conn()
        .prepare(&format!(
            "{CHAIN} SELECT r.task_id FROM runs r WHERE r.range_id IN (SELECT id FROM chain)
               AND r.status NOT IN ('completed', 'abandoned') ORDER BY r.id"
        ))?
        .query_map([id], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    let mut out: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    for task in tasks {
        for issue in waits_of(w.conn(), &task, slug)? {
            out.entry(issue).or_default().push(task.clone());
        }
    }
    Ok(out)
}

/// Range `id` of `slug`, whose budget `spent` names when it is spent: for each Issue open tasks of
/// its chain wait for (`waiters`) that the range would take now but for its budget (`pick_only`),
/// and that does not wait for any of those tasks itself, one stop for the person naming the first
/// of them, once per range and Issue (`stop` keeps the newest entry of a key). An escalated one
/// whose wait is gone, or whose budget is no longer spent, is withdrawn as makibad's own, so that
/// it may ask again.
fn budget_waits(
    w: &StateWriter,
    id: i64,
    slug: &str,
    spent: Option<&str>,
    deps: &fill::Deps,
) -> Result<()> {
    let mut asked: BTreeMap<i64, String> = BTreeMap::new();
    if let Some(which) = spent {
        for (issue, tasks) in waiters(w, id, slug)? {
            let Some(next) = fill::pick_only(w, id, slug, Some(issue), deps)?.0 else {
                continue;
            };
            if waits_for_any(&next, &tasks) {
                continue;
            }
            let task = &tasks[0];
            stop(
                w,
                &Stop {
                    range: id,
                    task: None,
                    line: "budget",
                    key: budget_waits_key(id, issue),
                    question: format!(
                        "Range {id} of {slug} has spent its {which}, and its task {task} waits for #{issue}, which the range leaves out only for its budget. Should #{issue} start now as one more task of the range, outside the budget and on top of the worker count?"
                    ),
                    background: format!(
                        "Nothing moves: the task cannot land before #{issue} lands, makibad starts nothing new in a range whose budget is spent, and the range cannot end while the task is open."
                    ),
                    if_yes: format!(
                        "makibad starts #{issue} as a task of range {id} on the range's lines (brief head, model), outside its budget, at the next fill, and its worker starts even when the worker count is full."
                    ),
                    if_no: format!(
                        "Nothing changes: #{issue} stays out, and task {task} keeps waiting for it."
                    ),
                    recommend: "Yes: otherwise the range stands still.",
                    why: "Only you widen a range.",
                    recommend_answer: "yes",
                    more: json!({"waits_task": task, "waits_issue": issue}),
                },
            )?;
            asked.insert(issue, task.clone());
        }
    }
    let keys: Vec<String> = asked.keys().map(|i| budget_waits_key(id, *i)).collect();
    let gone: Vec<i64> = w
        .conn()
        .prepare(
            "SELECT id FROM pending
             WHERE status = 'escalated' AND json_valid(context_json)
               AND json_extract(context_json, '$.range_id') = ?1
               AND json_extract(context_json, '$.key') LIKE 'budget_waits:' || ?1 || ':%'
               AND json_extract(context_json, '$.key') NOT IN (SELECT value FROM json_each(?2))",
        )?
        .query_map(params![id, json!(keys).to_string()], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    withdraw_own(w, &gone)
}

/// Withdraw the entries `ids` as makibad's own. Nothing is written when there are none, so a fill
/// with nothing to withdraw takes no write lock (Issue 578, `transaction_read_first`).
fn withdraw_own(w: &StateWriter, ids: &[i64]) -> Result<()> {
    for id in ids {
        w.conn().execute(
            "UPDATE pending SET status = 'withdrawn',
               context_json = json_set(context_json, '$.withdrawn_by', 'makibad')
             WHERE id = ?1 AND status = 'escalated'",
            [id],
        )?;
    }
    Ok(())
}

/// Issue 2496: the person's yes to the question `pending` (a `budget_waits` stop), in the
/// answer's transaction: `belt_budget_extended`, which makes the range's read due and which the
/// fill takes up (`budget_extended`). Nothing for any other entry or answer.
pub(super) fn budget_waits_answered(
    w: &StateWriter,
    actor: &str,
    pending: i64,
    answer: &str,
) -> Result<()> {
    if actor != crate::spec::AGENT_PERSON || answer != "yes" {
        return Ok(());
    }
    let row: Option<(Option<i64>, Option<i64>)> = w
        .conn()
        .query_row(
            "SELECT json_extract(context_json, '$.range_id'),
                    json_extract(context_json, '$.waits_issue')
             FROM pending WHERE id = ?1 AND json_valid(context_json)
               AND json_extract(context_json, '$.by') = 'makibad'
               AND json_extract(context_json, '$.stop_line') = 'budget'
               AND json_extract(context_json, '$.key') LIKE 'budget_waits:%'",
            [pending],
            |r| r.try_into(),
        )
        .optional()?;
    let Some((Some(range), Some(issue))) = row else {
        return Ok(());
    };
    event(
        w,
        "belt_budget_extended",
        actor,
        None,
        json!({"range_id": range, "issue": issue, "pending_id": pending}),
    )?;
    Ok(())
}

/// Issue 2496: the Issues the person's yes (`belt_budget_extended`) started outside the budget of
/// range `id`, dispatched once a read begun after the yes still lets the range take them
/// (`pick_only`), and while they do not wait for a task that waits for them (any such task now,
/// and the one the question named); whatever the budget, the hours and the room. Returns the task
/// ids dispatched.
fn budget_extended(
    w: &StateWriter,
    agent: &str,
    id: i64,
    slug: &str,
    head: &str,
    deps: &fill::Deps,
) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let Some(read) = fresh_read(w, id)? else {
        return Ok(out);
    };
    let through: i64 = w.conn().query_row(
        "SELECT coalesce(json_extract(payload_json, '$.through'), 0) FROM events WHERE id = ?1",
        [read],
        |r| r.get(0),
    )?;
    let yeses: Vec<(i64, i64, Option<String>)> = w
        .conn()
        .prepare(
            "SELECT json_extract(e.payload_json, '$.issue'),
                    json_extract(e.payload_json, '$.pending_id'),
                    (SELECT json_extract(p.context_json, '$.waits_task') FROM pending p
                     WHERE p.id = json_extract(e.payload_json, '$.pending_id'))
             FROM events e WHERE e.kind = 'belt_budget_extended'
               AND json_valid(e.payload_json)
               AND json_extract(e.payload_json, '$.range_id') = ?1 AND e.id <= ?2
             ORDER BY e.id",
        )?
        .query_map(params![id, through], |r| r.try_into())?
        .collect::<std::result::Result<_, _>>()?;
    if yeses.is_empty() {
        return Ok(out);
    }
    let waiting = waiters(w, id, slug)?;
    for (issue, pending, task) in yeses {
        let Some(next) = fill::pick_only(w, id, slug, Some(issue), deps)?.0 else {
            continue;
        };
        // Every task that waits for it now, and the one the question named.
        let mut tasks = waiting.get(&issue).cloned().unwrap_or_default();
        tasks.extend(task);
        if waits_for_any(&next, &tasks) {
            continue;
        }
        out.push(fill::dispatch_with(
            w,
            agent,
            id,
            slug,
            head,
            &next,
            Some(pending),
        )?);
        deps.dispatched(slug, &next);
    }
    Ok(out)
}

// ---- the stop of a range task ----------------------------------------------------------------

/// The belt's fields of `pending add` (belt.md 5.2) as context keys: `stop_kind` as `kind`, and
/// `recommend_answer` (`yes`, `no` or `none`), so that whether the person took the recommendation
/// is computed from `answer`. Empty when neither is given.
pub(super) fn stop_fields(args: &Value) -> std::result::Result<Map<String, Value>, DoorError> {
    let mut m = Map::new();
    if let Some(k) = args.get("stop_kind").and_then(Value::as_str) {
        if !STOP_KINDS.contains(&k) {
            return Err(usage(format!(
                "stop_kind is one of {}, not {k:?}",
                STOP_KINDS.join(", ")
            )));
        }
        m.insert("kind".into(), json!(k));
    }
    if let Some(a) = args.get("recommend_answer").and_then(Value::as_str) {
        if !["yes", "no", "none"].contains(&a) {
            return Err(usage(format!(
                "recommend_answer is yes, no or none, not {a:?}"
            )));
        }
        m.insert("recommend_answer".into(), json!(a));
    }
    Ok(m)
}

/// The escalation of entry `id`, in its transaction: when its run is a range task, the entry
/// records the stop (`stop_line`, `range_id`, `to`, the range's approver) and `belt_stopped` is
/// written. The fill that follows in the same transaction puts the next task in.
pub(super) fn stopped(w: &StateWriter, actor: &str, id: i64) -> Result<()> {
    let row: Option<(i64, String, String, Option<String>)> = w
        .conn()
        .query_row(
            "SELECT r.range_id, r.task_id, p.question, g.approved_by FROM pending p
             JOIN runs r ON r.id = p.run_id JOIN ranges g ON g.id = r.range_id
             WHERE p.id = ?1",
            [id],
            |r| r.try_into(),
        )
        .optional()?;
    let Some((range, task, question, to)) = row else {
        return Ok(());
    };
    let to = to.unwrap_or_else(|| crate::spec::AGENT_PERSON.to_string());
    w.conn().execute(
        "UPDATE pending SET context_json = json_set(context_json,
           '$.stop_line', coalesce(json_extract(context_json, '$.stop_line'), 'decision'),
           '$.range_id', ?2, '$.to', ?3)
         WHERE id = ?1",
        params![id, range, to],
    )?;
    let line: String = w.conn().query_row(
        "SELECT json_extract(context_json, '$.stop_line') FROM pending WHERE id = ?1",
        [id],
        |r| r.get(0),
    )?;
    let reason = question.lines().next().unwrap_or_default();
    event(
        w,
        "belt_stopped",
        actor,
        Some(&task),
        json!({"range_id": range, "task_id": task, "line": line, "reason": reason,
               "pending_id": id}),
    )?;
    Ok(())
}

/// What a range task's entry made by `pending add` still lacks to be escalated (belt.md 5.2): the
/// stop's kind and the recommended answer, by the names `pending add` takes them. Empty for an
/// entry of no range task, and for one made from a screen.
pub(super) fn stop_parts_missing(c: &Connection, id: i64) -> rusqlite::Result<Vec<&'static str>> {
    let row: Option<(Option<String>, Option<String>)> = c
        .query_row(
            "SELECT json_extract(p.context_json, '$.kind'),
                    json_extract(p.context_json, '$.recommend_answer')
             FROM pending p JOIN runs r ON r.id = p.run_id
             WHERE p.id = ?1 AND r.range_id IS NOT NULL AND p.prompt_text IS NULL",
            [id],
            |r| r.try_into(),
        )
        .optional()?;
    let Some((kind, answer)) = row else {
        return Ok(Vec::new());
    };
    let mut missing = Vec::new();
    if kind.is_none() {
        missing.push("stop_kind");
    }
    if answer.is_none() {
        missing.push("recommend_answer");
    }
    Ok(missing)
}

// ---- the stops makibad writes itself (step 2, Issue 282) -------------------------------------

/// A stop `makibad` writes (belt.md section 5): the question for the person with its context
/// parts, as the secretary would have written them. `task` is `None` for a stop of the whole
/// range. `key` names what is stopped: a second stop with the same key in the range is not written.
pub(super) struct Stop<'a> {
    pub(super) range: i64,
    pub(super) task: Option<&'a str>,
    pub(super) line: &'a str,
    pub(super) key: String,
    pub(super) question: String,
    pub(super) background: String,
    pub(super) if_yes: String,
    pub(super) if_no: String,
    pub(super) recommend: &'a str,
    pub(super) why: &'a str,
    pub(super) recommend_answer: &'a str,
    /// More context keys (the pull request and head of a gate stop).
    pub(super) more: Value,
}

/// Write the stop inside the caller's transaction: a pending entry `escalated` at once (so its
/// run waits only for the person and counts in neither count), `belt_stopped`, and a notice to
/// the secretary, who puts it to the person. Returns the entry's id, and whether it is new.
pub(super) fn stop(w: &StateWriter, s: &Stop) -> Result<(i64, bool)> {
    // The newest entry of this subject stands, whatever its status, except one `makibad` itself
    // withdrew because the pull request had moved to another head (`head_recorded`): a pull
    // request that comes back to that head is stopped again, by a new entry.
    let known: Option<(i64, bool, bool)> = w
        .conn()
        .query_row(
            "SELECT id, status = 'withdrawn'
                        AND coalesce(json_extract(context_json, '$.withdrawn_by') = 'makibad', 0),
                    status = 'escalated' AND kind = 'question'
             FROM pending WHERE json_extract(context_json, '$.range_id') = ?1
               AND json_extract(context_json, '$.key') = ?2 ORDER BY id DESC LIMIT 1",
            params![s.range, s.key],
            |r| r.try_into(),
        )
        .optional()?;
    if let Some((id, false, open)) = known {
        // Issue 2865: a refusal with no case has the same key whatever its reason, so a question
        // the person has not answered takes this reading in place; its other marks stay.
        if open && s.key.starts_with("gate:") {
            let mut now = json!({
                "background": s.background, "if_yes": s.if_yes, "if_no": s.if_no,
                "recommend": s.recommend, "why": s.why, "recommend_answer": s.recommend_answer,
            });
            if let (Value::Object(c), Value::Object(m)) = (&mut now, &s.more) {
                c.extend(m.clone());
            }
            w.conn().execute(
                "UPDATE pending SET question = ?1, context_json = json_patch(context_json, ?2)
                 WHERE id = ?3",
                params![s.question, now.to_string(), id],
            )?;
        }
        return Ok((id, false));
    }
    let to: Option<String> = w.conn().query_row(
        "SELECT approved_by FROM ranges WHERE id = ?1",
        [s.range],
        |r| r.get(0),
    )?;
    let to = to.unwrap_or_else(|| crate::spec::AGENT_PERSON.to_string());
    let mut context = json!({
        "stop_line": s.line, "range_id": s.range, "to": to, "by": "makibad", "key": s.key,
        "background": s.background, "if_yes": s.if_yes, "if_no": s.if_no,
        "recommend": s.recommend, "why": s.why, "recommend_answer": s.recommend_answer,
    });
    if let (Value::Object(c), Value::Object(m)) = (&mut context, &s.more) {
        c.extend(m.clone());
    }
    w.conn().execute(
        "INSERT INTO pending (run_id, kind, question, context_json, status)
         VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'question', ?2, ?3, 'escalated')",
        params![s.task, s.question, context.to_string()],
    )?;
    let id = w.conn().last_insert_rowid();
    if let Some(task) = s.task {
        replaces_asked(w, task, [s.line, s.line], id)?;
    }
    let reason = s.question.lines().next().unwrap_or_default();
    event(
        w,
        "belt_stopped",
        "makibad",
        s.task,
        json!({"range_id": s.range, "task_id": s.task, "line": s.line, "reason": reason,
               "pending_id": id}),
    )?;
    let body = stop_notice(s.range, s.line, id, &s.question);
    match s.task {
        Some(t) => super::door::notice(w, crate::spec::AGENT_SECRETARY, t, &body)?,
        None => super::door::notice_untasked(w, crate::spec::AGENT_SECRETARY, &body)?,
    };
    Ok((id, true))
}

/// The secretary's notice of the entry `id` a stop of the belt wrote.
fn stop_notice(range: i64, line: &str, id: i64, question: &str) -> String {
    format!(
        "A stop on the belt (range {range}, line {line}), pending entry {id}: {question} Put it to the person with its link; the answer comes back to you."
    )
}

/// Issue 1447: a request that the person merge a pull request by hand in the GitHub web UI, because
/// makibad cannot land it: a pending entry of kind `merge`, `escalated` at once, whose context
/// holds `hand`. It has no yes or no; the merge closes it (`door::hand_merged`).
pub(super) struct HandMerge<'a> {
    pub(super) task: &'a str,
    pub(super) repo: &'a str,
    pub(super) pr: i64,
    pub(super) head: &'a str,
    /// `no_test`, `tests_edited`, `protected_path`, `approved_changed`, or `told` (the secretary's).
    pub(super) cause: &'a str,
    /// The gate's reason, or the secretary's one line.
    pub(super) reason: &'a str,
    pub(super) gate_event: Option<i64>,
    /// The pull requests the gate's merge order waits for (Issue 1574).
    pub(super) after_prs: &'a [i64],
    /// Issue 2410: what changed in the edited tests of a `tests_edited` request, each
    /// `<path>: <what>`, joined by `; `.
    pub(super) detail: Option<&'a str>,
}

impl HandMerge<'_> {
    /// The line every view of the entry shows; `more` is what the entry's context holds besides.
    fn question(&self, more: &Value) -> String {
        let mut why = if self.cause == "told" {
            sentence(self.reason)
        } else {
            let asks = more["approval_follows"] == json!(true);
            crate::screen::hand_cause(&crate::screen::Words::new("en"), self.cause, asks)
        };
        if let Some(d) = self.detail {
            why = format!("{why} What changed: {d}.");
        }
        format!(
            "Merge {repo}#{pr} at {} yourself on GitHub: {why} https://github.com/{repo}/pull/{pr}",
            &self.head[..self.head.len().min(12)],
            repo = self.repo,
            pr = self.pr,
        )
    }
}

/// Write the hand-merge request `h` in the caller's transaction, with the keys of `more` in its
/// context; one for each pull request and head. One still escalated takes this reading in place.
/// One the secretary or the person withdrew, one the pull request's merge closed and one whose
/// case (`key`) the person passed stand: makibad makes no other. Returns the entry's id, and
/// whether it is new.
pub(super) fn hand_merge(w: &StateWriter, h: &HandMerge, more: Value) -> Result<(i64, bool)> {
    let mut context = json!({
        "hand": true, "repo": h.repo, "pr": h.pr, "head": h.head, "cause": h.cause,
        "reason": h.reason, "gate_event": h.gate_event,
        // Only the case this reading names: `more` gives it, else a rewritten entry loses its own,
        // so that no `makiba pass` passes a case the text no longer shows.
        "key": null, "pass": null, "approval_follows": null,
        // As this reading says: a rewritten entry loses what it waited for before.
        "after_prs": Some(h.after_prs).filter(|p| !p.is_empty()),
    });
    if let (Value::Object(c), Value::Object(m)) = (&mut context, &more) {
        c.extend(m.clone());
    }
    type Newest = (i64, String, Option<String>, Option<String>, Option<String>);
    let newest: Option<Newest> = w
        .conn()
        .query_row(
            "SELECT id, status, json_extract(context_json, '$.withdrawn_by'),
                    json_extract(context_json, '$.key'), answer
             FROM pending WHERE kind = 'merge' AND json_extract(context_json, '$.hand') = 1
               AND lower(json_extract(context_json, '$.repo')) = lower(?1)
               AND json_extract(context_json, '$.pr') = ?2
               AND json_extract(context_json, '$.head') = ?3
             ORDER BY id DESC LIMIT 1",
            params![h.repo, h.pr, h.head],
            |r| r.try_into(),
        )
        .optional()?;
    if let Some((id, status, withdrawn_by, key, answer)) = newest {
        let own = h.cause != "told";
        let stands = match status.as_str() {
            "escalated" => {
                // A null in the patch takes the key away (a case the gate gives no more).
                w.conn().execute(
                    "UPDATE pending SET question = ?1, context_json = json_patch(context_json, ?2)
                     WHERE id = ?3",
                    params![h.question(&more), context.to_string(), id],
                )?;
                true
            }
            "withdrawn" => own && withdrawn_by.as_deref() != Some("makibad"),
            _ => {
                own && (answer.as_deref() == Some("merged")
                    || (key.is_some() && key.as_deref() == context["key"].as_str()))
            }
        };
        if stands {
            return Ok((id, false));
        }
    }
    w.conn().execute(
        "INSERT INTO pending (run_id, kind, question, context_json, status)
         VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'merge', ?2, json_patch('{}', ?3),
                 'escalated')",
        params![h.task, h.question(&more), context.to_string()],
    )?;
    let id = w.conn().last_insert_rowid();
    replaces_asked(w, h.task, ["gate", "tests"], id)?;
    Ok((id, true))
}

/// Issue 1859: `makibad`'s new entry `new` for a stop of `task`, of line `lines`, takes the place
/// of the question the secretary asked about that stop before (`pending add`'s `stop_line`): that
/// entry is withdrawn, its owner's mark goes over, and the secretary is told. A design question, a
/// hold's question and one that asks for review rounds stay: an answer to them does more.
fn replaces_asked(w: &StateWriter, task: &str, lines: [&str; 2], new: i64) -> Result<()> {
    let asked: Vec<(i64, bool)> = w
        .conn()
        .prepare(
            "SELECT p.id, coalesce(json_extract(p.context_json, '$.owner') = 1, 0)
             FROM pending p JOIN runs r ON r.id = p.run_id
             WHERE r.task_id = ?1 AND p.kind = 'question' AND p.status IN ('open', 'escalated')
               AND p.prompt_text IS NULL AND p.id != ?4 AND json_valid(p.context_json)
               AND json_extract(p.context_json, '$.asks_line') IN (?2, ?3)
               AND json_extract(p.context_json, '$.by') IS NULL
               AND json_extract(p.context_json, '$.hold') IS NULL
               AND json_extract(p.context_json, '$.review_rounds') IS NULL
               AND coalesce(json_extract(p.context_json, '$.kind'), '') != 'design'
             ORDER BY p.id",
        )?
        .query_map(params![task, lines[0], lines[1], new], |r| r.try_into())?
        .collect::<std::result::Result<_, _>>()?;
    for (id, owner) in asked {
        w.conn().execute(
            "UPDATE pending SET status = 'withdrawn',
               context_json = json_set(context_json, '$.withdrawn_by', 'makibad')
             WHERE id = ?1",
            [id],
        )?;
        if owner {
            w.conn().execute(
                "UPDATE pending SET context_json = json_set(context_json, '$.owner', json('true'))
                 WHERE id = ?1",
                [new],
            )?;
        }
        super::door::notice(
            w,
            crate::spec::AGENT_SECRETARY,
            task,
            &format!(
                "Your pending entry {id} asked about the same stop as pending entry {new} and is withdrawn: only entry {new} stays. Put only that one to the person."
            ),
        )?;
    }
    Ok(())
}

/// The hand-merge request `h` outside a range: the entry, and a notice to the secretary, which
/// also names what goes first: the pull requests waited for, and `ordered`, the person's orders.
pub(super) fn hand_alone(w: &StateWriter, h: &HandMerge, ordered: &[String]) -> Result<i64> {
    let (id, new) = hand_merge(w, h, json!({}))?;
    if new {
        let mut body = format!(
            "A hand-merge request, pending entry {id}: {} Put it to the person with its link; the merge closes it.",
            h.question(&Value::Null)
        );
        // One the person also ordered is said once, as the order: a close does not satisfy it.
        for pr in h.after_prs {
            let what = format!("pull request #{pr}");
            if !ordered.contains(&what) {
                body.push_str(&format!(" Not before {what} has landed or closed."));
            }
        }
        for what in ordered {
            body.push_str(&format!(" Not before {what} has landed."));
        }
        super::door::notice(w, crate::spec::AGENT_SECRETARY, h.task, &body)?;
    }
    Ok(id)
}

/// The hand-merge request `h` in the place of the stop `s` of line `gate` (Issue 1447): its entry
/// keeps the stop's range, key and case, and `belt_stopped` and the notice are the stop's.
fn hand_stop(w: &StateWriter, s: &Stop, h: &HandMerge) -> Result<i64> {
    let to: Option<String> = w.conn().query_row(
        "SELECT approved_by FROM ranges WHERE id = ?1",
        [s.range],
        |r| r.get(0),
    )?;
    let to = to.unwrap_or_else(|| crate::spec::AGENT_PERSON.to_string());
    let (id, new) = hand_merge(
        w,
        h,
        // `by` `makibad` marks a stop of the belt, as this is; one outside a range is none.
        json!({"by": "makibad", "range_id": s.range, "to": to, "stop_line": s.line, "key": s.key,
               "pass": s.more["pass"], "approval_follows": s.more["approval_follows"]}),
    )?;
    if new {
        event(
            w,
            "belt_stopped",
            "makibad",
            s.task,
            json!({"range_id": s.range, "task_id": s.task, "line": s.line,
                   "reason": h.question(&s.more), "pending_id": id}),
        )?;
        super::door::notice(
            w,
            crate::spec::AGENT_SECRETARY,
            h.task,
            &format!(
                "A stop on the belt (range {}, line {}), a hand-merge request, pending entry {id}: {} Put it to the person with its link; the merge closes it.",
                s.range,
                s.line,
                h.question(&s.more)
            ),
        )?;
    }
    Ok(id)
}

/// The range a run's range answers to now: itself while it has not ended, else the range that
/// replaced it (and so on). A run keeps the range it was dispatched under, and counts for the
/// one that replaced it; a pause for what that run did pauses that one.
fn acting(w: &StateWriter, range: i64) -> Result<Option<(i64, String)>> {
    let mut id = range;
    // A chain is as long as the ranges of a project; the bound only guards a loop in the records.
    for _ in 0..1000 {
        let status: Option<String> = w
            .conn()
            .query_row("SELECT status FROM ranges WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        match status {
            None => return Ok(None),
            Some(s) if s != "ended" => return Ok(Some((id, s))),
            Some(_) => {}
        }
        let next: Option<i64> = w
            .conn()
            .query_row(
                // Issue 764: or the range whose approval ended it beside the one it named, or
                // (Issue 794) whose resume ended it; not one whose approval ignored it (Issue
                // 798), or (Issue 2932) the lane the setting started after its budget was spent
                // (CHAIN).
                "SELECT n FROM (
                   SELECT n.id AS n FROM ranges n JOIN ranges o ON o.id = n.replaces
                    WHERE n.replaces = ?1 AND o.ended_reason = 'replaced'
                      AND n.approved_at IS NOT NULL
                      AND NOT (o.approved_at IS NOT NULL AND EXISTS (SELECT 1 FROM events x
                            WHERE x.kind = 'range_approved'
                              AND json_valid(x.payload_json)
                              AND json_extract(x.payload_json, '$.range_id') = +n.id
                              AND json_extract(x.payload_json, '$.replaces_ignored') = ?1))
                   UNION SELECT n.id FROM ranges n JOIN ranges o ON o.id = n.replaces
                    WHERE n.replaces = ?1 AND o.ended_reason IN ('budget_tasks', 'budget_hours')
                      AND EXISTS (SELECT 1 FROM events sx WHERE sx.kind = 'range_proposed'
                            AND json_valid(sx.payload_json)
                            AND json_extract(sx.payload_json, '$.range_id') = +n.id
                            AND json_extract(sx.payload_json, '$.setting') IS NOT NULL)
                   UNION SELECT json_extract(e.payload_json, '$.range_id') FROM events e
                     JOIN json_each(e.payload_json, '$.replaced') j
                    WHERE e.kind IN ('range_approved', 'range_resumed') AND j.value = ?1)
                 ORDER BY n DESC LIMIT 1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        match next {
            Some(n) => id = n,
            None => return Ok(None),
        }
    }
    Ok(None)
}

/// Pause an active range by `makibad` (belt.md 2.4): nothing new goes in until the person resumes
/// it. The secretary is told.
fn pause(w: &StateWriter, id: i64, reason: &str) -> Result<()> {
    let changed = w.conn().execute(
        "UPDATE ranges SET status = 'paused' WHERE id = ?1 AND status = 'active'",
        [id],
    )?;
    if changed == 1 {
        let paused = event(
            w,
            "range_paused",
            "makibad",
            None,
            json!({"range_id": id, "reason": reason}),
        )?;
        idle::settle(w, id)?;
        // Only the person resumes it, so the pause is a stop for the person (Issue 665); the
        // stop's notice is the pause's one notice.
        let slug = slug_of(w, id)?;
        let running = still_running(w, id)?;
        let report = super::range_words::write_report(w, id, "paused", Some(reason))?
            .map(|r| format!(" {r}"))
            .unwrap_or_default();
        stop(
            w,
            &Stop {
                range: id,
                task: None,
                line: "pause",
                key: format!("pause:{id}:{paused}"),
                question: format!(
                    "Range {id} of project {slug} is paused by makibad: {reason}.{report} {running} Nothing new goes in. Should it be resumed? Only you resume it: makiba range resume {id}."
                ),
                background: "makibad paused the range itself; work already running goes on.".into(),
                if_yes: format!(
                    "You resume it with your key (makiba range resume {id}); makibad reads it again and dispatches."
                ),
                if_no: "It stays paused until you resume or end it.".into(),
                recommend: "None: whether what paused it is mended is yours to judge.",
                why: "Only you resume a range.",
                recommend_answer: "none",
                more: json!({}),
            },
        )?;
    }
    Ok(())
}

/// The range of a task, when it is a range task.
fn range_of(w: &StateWriter, task: &str) -> Result<Option<i64>> {
    Ok(w.conn()
        .query_row(
            "SELECT range_id FROM runs WHERE task_id = ?1",
            [task],
            |r| r.get::<_, Option<i64>>(0),
        )
        .optional()?
        .flatten())
}

/// The range of a task and the merge approval mode it was approved under, for the gate: `None`
/// for a task of no range.
pub(super) fn approval_of(w: &StateWriter, task: &str) -> Result<Option<(i64, Option<String>)>> {
    Ok(w.conn()
        .query_row(
            "SELECT g.id, g.approval_mode FROM runs r JOIN ranges g ON g.id = r.range_id
             WHERE r.task_id = ?1",
            [task],
            |r| r.try_into(),
        )
        .optional()?)
}

/// The head recorded last for a pull request: that of its newest `pr opened` or `pr pushed`
/// (every registration writes its event, also one that returns to a head watched before, whose
/// watch row is then left as it was). Without any such event, the newest watch's head.
pub(super) fn recorded_head(w: &StateWriter, repo: &str, pr: i64) -> Result<Option<String>> {
    let by_event: Option<String> = w
        .conn()
        .query_row(
            "SELECT json_extract(payload_json, '$.head_oid') FROM events
             WHERE kind IN ('pr_opened', 'fix_pushed')
               AND json_valid(payload_json) AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
               AND json_extract(payload_json, '$.pr') = ?2
             ORDER BY id DESC LIMIT 1",
            params![repo, pr],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    if by_event.is_some() {
        return Ok(by_event);
    }
    Ok(w.conn()
        .query_row(
            "SELECT head_oid FROM pr_watches WHERE lower(repo) = lower(?1) AND pr = ?2
             ORDER BY id DESC LIMIT 1",
            params![repo, pr],
            |r| r.get(0),
        )
        .optional()?)
}

/// Issue 707: an `acceptance_gate` refusal `e` whose only cause is that the person merges in the
/// GitHub web UI, which does not count for the pause of two refusals in a row: a passed diff
/// review of the head, no merge order, no unapproved change to the language check, no acceptance
/// failure without the person's approval, and a verdict that is `tests_edited` on passed CI (or,
/// Issue 1103, on a test-only or refactor-only pull request the gate let through as
/// `no_manifest`), `no_manifest` (judged only on passed CI), or the owner's lift of a head whose CI passed, which
/// the gate records as `owner_lift` (Issue 730: the reason text is not read). A field the row
/// lacks makes it NULL, which the caller reads as not web-UI-only.
const WEB_UI_ONLY: &str = "json_extract(e.payload_json, '$.review.state') = 'passed'
    AND json_type(e.payload_json, '$.merge_order') IS NULL
    AND (json_type(e.payload_json, '$.language_check') IS NULL
         OR json_extract(e.payload_json, '$.language_check.approved') IS NOT NULL)
    AND (json_type(e.payload_json, '$.acceptance_failures') IS NULL
         OR json_type(e.payload_json, '$.approved_in') IS NOT NULL)
    AND ((json_extract(e.payload_json, '$.verdict') = 'tests_edited'
          AND json_extract(e.payload_json, '$.result') IN ('passed', 'no_manifest'))
         OR (json_extract(e.payload_json, '$.verdict') = 'no_manifest'
             AND json_extract(e.payload_json, '$.result') = 'no_manifest')
         OR (json_extract(e.payload_json, '$.verdict') = 'rejected'
             AND json_extract(e.payload_json, '$.owner_lift') = 1))";

/// What the gate found about a range task's pull request, to be written as a stop.
pub(super) struct GateStop<'a> {
    pub task: &'a str,
    pub repo: &'a str,
    pub pr: i64,
    pub head: &'a str,
    /// The gate's answer: a refusal counts for the pause of two in a row.
    pub allow: bool,
    /// The gate refused (line `gate`), or it reports only edited tests (line `tests`).
    pub refused: bool,
    /// The gate could not read GitHub after its tries (Issue 512): a stop of line `gate` that
    /// says so, and no refusal for the pause.
    pub unavailable: bool,
    pub reason: &'a str,
    pub edited_tests: &'a [String],
    /// Issue 2410: what changed in each edited test, `(path, "<path>: <what>")`; the question
    /// names the words of each of `edited_tests` that has some.
    pub edited_lines: &'a [(String, String)],
    /// The gate's Issue 513 warnings (helpers changed, declared tests merged from the base,
    /// helpers the base changed): a stop of line `tests` as edited tests are.
    pub helpers: &'a [String],
}

/// The gate's answer about a range task's pull request as a stop (belt.md section 5, lines 5 and
/// 6), in the gate's transaction: one per pull request and head, and only for the head recorded
/// last for that pull request (a refusal of an older head is no stop: its subject is gone). Then
/// the pause rule: two refusals in a row of different pull requests pause the range. The caller
/// fills after this, so the refusal that pauses puts nothing in. Returns the entry's id.
/// The door writes the gate's own answer with `refused_stop` since Issue 948; this form, with no
/// verdict and so no case, stays for the unit tests below.
#[cfg(test)]
pub(super) fn gate_stop(w: &StateWriter, s: &GateStop) -> Result<Option<i64>> {
    gate_stop_asking(w, s, None, None, None)
}

/// A refusal the person may pass (`door::judge` decides).
#[derive(Clone, Copy)]
pub(super) struct Passable<'a> {
    pub(super) verdict: &'a str,
    /// Issue 2865: the merge request after the pass waits for the person's approval, unless one
    /// they gave before covers it.
    pub(super) approval_follows: bool,
}

/// Issue 948 (docs/design/stop-pass.md sections 3 and 4): `gate_stop` for the gate's own answer.
/// With `case` (a refusal the person may pass), a refusal of line `gate` under the key `gate:`
/// carries the case the person's `makiba pass` lets past once (`pass`), and its key holds the
/// case's sum; without, it is the stop of before, which no pass lets past.
pub(super) fn refused_stop(
    w: &StateWriter,
    s: &GateStop,
    case: Option<Passable>,
) -> Result<Option<i64>> {
    gate_stop_asking(w, s, None, None, case)
}

/// Issue 1447: `refused_stop` of a refusal only the person's own merge passes: the hand-merge
/// request `hand` is written in the place of the question.
pub(super) fn hand_refused(
    w: &StateWriter,
    s: &GateStop,
    case: Option<Passable>,
    hand: &HandMerge,
) -> Result<Option<i64>> {
    gate_stop_with(w, s, None, None, case, Some(hand))
}

/// The newest person's `stop_passed` of the gate with `case_sum` that a `stop_pass_used` claimed,
/// in the caller's transaction (Issue 948).
fn claimed_pass(w: &StateWriter, case_sum: &str) -> Result<Option<i64>> {
    Ok(w.conn()
        .query_row(
            "SELECT max(p.id) FROM events p
             WHERE p.kind = 'stop_passed' AND p.actor = 'person'
               AND json_extract(p.payload_json, '$.holder') = 'gate'
               AND json_extract(p.payload_json, '$.case_sum') = ?1
               AND EXISTS (SELECT 1 FROM events u WHERE u.kind = 'stop_pass_used'
                             AND json_extract(u.payload_json, '$.pass_event') = p.id)",
            [case_sum],
            |r| r.get(0),
        )
        .optional()?
        .flatten())
}

/// Issue 663: the gate found that the person's yes to the `tests` stop `approved`, given at an
/// earlier head, holds for this one (`gate::tests_carry`). No stop is written and the answered
/// entry stands for this head; a `tests` stop still escalated for this pull request and head is
/// withdrawn as `makibad`'s own; then the pause rule, as at the approved head. Returns `approved`
/// when the head is the one recorded last.
pub(super) fn tests_carried(w: &StateWriter, s: &GateStop, approved: i64) -> Result<Option<i64>> {
    gate_stop_asking(w, s, None, Some(approved), None)
}

/// A refusal for a change to the language check (Issue 339) as a stop of line `gate` that asks
/// `question`, the gate's question word for word, under a key of its own (`language:`), so that
/// the person's yes to it, with their own key, is the approval the gate reads; then the pause
/// rule as for any refusal.
pub(super) fn language_stop(w: &StateWriter, s: &GateStop, question: &str) -> Result<Option<i64>> {
    gate_stop_asking(w, s, Some(question), None, None)
}

fn gate_stop_asking(
    w: &StateWriter,
    s: &GateStop,
    language: Option<&str>,
    carried: Option<i64>,
    case: Option<Passable>,
) -> Result<Option<i64>> {
    gate_stop_with(w, s, language, carried, case, None)
}

fn gate_stop_with(
    w: &StateWriter,
    s: &GateStop,
    language: Option<&str>,
    carried: Option<i64>,
    case: Option<Passable>,
    hand: Option<&HandMerge>,
) -> Result<Option<i64>> {
    let Some(range) = range_of(w, s.task)? else {
        return Ok(None);
    };
    if recorded_head(w, s.repo, s.pr)?.as_deref() != Some(s.head) {
        return Ok(None);
    }
    let subject = format!("{}#{}", s.repo.to_lowercase(), s.pr);
    let short = &s.head[..s.head.len().min(12)];
    // Issue 2410: each edited test with what changed in it, as the gate read it.
    let tests = s
        .edited_tests
        .iter()
        .map(|p| {
            let what = s
                .edited_lines
                .iter()
                .find(|(q, _)| q == p)
                .and_then(|(_, w)| w.strip_prefix(&format!("{p}: ")));
            match what {
                Some(w) => format!("{p} ({w})"),
                None => p.clone(),
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let more = json!({"pr": subject, "head": s.head});
    // Issue 663: a `tests` stop records what it asks (the edited tests and the Issue 513 lines),
    // so that the person's yes to it can be carried to a later head that asks the same.
    let tests_more = json!({"pr": subject, "head": s.head, "tests": s.edited_tests,
                            "helpers": s.helpers});
    // One question per head (Issue 512): a stop on the content (a refusal, line `gate`, also one
    // for the language check, or edited tests and Issue 513's test helpers, line `tests`) still
    // escalated stands over a read of GitHub that failed later, and a stop on the content
    // replaces the question a failed read asked, marked as makibad's own withdrawal.
    let read_key = format!("gate-read:{subject}@{}", s.head);
    if s.unavailable {
        let standing: Option<i64> = w
            .conn()
            .query_row(
                "SELECT id FROM pending WHERE status = 'escalated'
                   AND json_extract(context_json, '$.range_id') = ?1
                   AND (json_extract(context_json, '$.key') IN (?2, ?3, ?4)
                        OR substr(json_extract(context_json, '$.key'), 1, length(?5)) = ?5
                        OR substr(json_extract(context_json, '$.key'), 1, length(?6)) = ?6)
                 ORDER BY id DESC LIMIT 1",
                params![
                    range,
                    format!("gate:{subject}@{}", s.head),
                    format!("tests:{subject}@{}", s.head),
                    format!("language:{subject}@{}", s.head),
                    // A stop of Issue 513's warnings: its key carries their sum.
                    format!("tests:{subject}@{}#", s.head),
                    // A `gate` stop that carries a case (Issue 948): its key carries its sum.
                    format!("gate:{subject}@{}#", s.head)
                ],
                |r| r.get(0),
            )
            .optional()?;
        if standing.is_some() {
            return Ok(standing);
        }
    } else {
        w.conn().execute(
            "UPDATE pending SET status = 'withdrawn',
               context_json = json_set(context_json, '$.withdrawn_by', 'makibad')
             WHERE status = 'escalated'
               AND json_extract(context_json, '$.range_id') = ?1
               AND json_extract(context_json, '$.key') = ?2",
            params![range, read_key],
        )?;
    }
    let made = if s.unavailable {
        Stop {
            range,
            task: Some(s.task),
            line: "gate",
            key: read_key,
            question: format!(
                "The merge gate could not read GitHub for {}#{} at {short}: {} Should the secretary ask the merge again later?",
                s.repo,
                s.pr,
                sentence(s.reason)
            ),
            background: format!(
                "makibad's merge gate tried to read GitHub for the pull request of task {} and every try failed; this says nothing about the pull request: {}",
                s.task, s.reason
            ),
            if_yes: "The secretary asks merge again; an answer that allows withdraws this stop."
                .into(),
            if_no: "It waits; you merge it yourself in the GitHub web UI or close it.".into(),
            recommend: "Yes: ask again once GitHub answers.",
            why: "A failed read is not a judgement of the pull request.",
            recommend_answer: "yes",
            more: json!({"pr": subject, "head": s.head, "unavailable": true}),
        }
    } else if let Some(question) = language.filter(|_| s.refused) {
        Stop {
            range,
            task: Some(s.task),
            line: "gate",
            key: format!("language:{subject}@{}", s.head),
            question: question.to_string(),
            background: format!(
                "makibad's merge gate refused the pull request of task {}: {}",
                s.task, s.reason
            ),
            if_yes: "The gate lets this change to the language check land; the merge still follows the merge approval mode. Answer with your own makiba answer <id> yes: an answer the secretary relays does not count.".into(),
            if_no: "The secretary sends the worker back to take the change to the language check out.".into(),
            recommend: "No: the language check gets no new exception.",
            why: "On 2026-11-22 the person said the language check gets no new exception; only the person makes one.",
            recommend_answer: "no",
            more,
        }
    } else if s.refused
        && let Some(Passable {
            verdict,
            approval_follows,
        }) = case
    {
        // Issue 948: the case the person's `makiba pass` lets past once. Its sum is in the key, so
        // another reason at this head is another entry; after a pass of this case was claimed,
        // the case stopping again is a new entry too, which the spent pass never stands for.
        let pass = crate::stop_pass::gate_case(s.repo, s.pr, s.head, verdict, s.reason);
        let sum = pass["case_sum"].as_str().unwrap_or_default().to_string();
        let key = match claimed_pass(w, &sum)? {
            Some(spent) => format!("gate:{subject}@{}#{sum}#after-{spent}", s.head),
            None => format!("gate:{subject}@{}#{sum}", s.head),
        };
        let mut more = more;
        more["pass"] = pass;
        more["verdict"] = json!(verdict);
        // Issue 2865: what the pass leads to.
        let if_yes = if approval_follows {
            more["approval_follows"] = json!(true);
            "Pass it once with your own makiba pass <id> in your shell; the secretary then asks merge again at this head, and makiba asks you to approve that merge in an entry that lists any warnings of the gate, unless an approval you gave before covers it. An answer yes, relayed or your own, passes nothing."
        } else {
            "Pass it once with your own makiba pass <id> in your shell; the secretary then asks merge again at this head and the gate lets that one merge through. An answer yes, relayed or your own, passes nothing."
        };
        Stop {
            range,
            task: Some(s.task),
            line: "gate",
            key,
            question: format!(
                "The merge gate refused {}#{} at {short}: {} Should it land as it is?",
                s.repo,
                s.pr,
                sentence(s.reason)
            ),
            background: format!(
                "makibad's merge gate refused the pull request of task {}: {}",
                s.task, s.reason
            ),
            if_yes: if_yes.into(),
            if_no: "The secretary sends the worker back to fix what the gate named; the new head is judged again.".into(),
            recommend: "No: fix what the gate named.",
            why: "A refusal stands until its reason is gone.",
            recommend_answer: "no",
            more,
        }
    } else if s.refused {
        Stop {
            range,
            task: Some(s.task),
            line: "gate",
            key: format!("gate:{subject}@{}", s.head),
            question: format!(
                "The merge gate refused {}#{} at {short}: {} Should it land as it is?",
                s.repo,
                s.pr,
                sentence(s.reason)
            ),
            background: format!(
                "makibad's merge gate refused the pull request of task {}: {}",
                s.task, s.reason
            ),
            if_yes: "You merge it yourself in the GitHub web UI; the gate will not let the secretary.".into(),
            if_no: "The secretary sends the worker back to fix what the gate named; the new head is judged again.".into(),
            recommend: "No: fix what the gate named.",
            why: "A refusal stands until its reason is gone.",
            recommend_answer: "no",
            more,
        }
    } else if s.helpers.is_empty() {
        Stop {
            range,
            task: Some(s.task),
            line: "tests",
            key: format!("tests:{subject}@{}", s.head),
            question: format!(
                "{}#{} at {short} edits tests that were there before its test commit: {tests}. Should it land?",
                s.repo, s.pr
            ),
            background: format!(
                "The merge gate compared the tests at the head of task {}'s pull request with those before its test commit. {}",
                s.task,
                sentence(s.reason)
            ),
            if_yes: "It lands with those edits: under merge_approval_mode acceptance makibad lands it when nothing else stops it. Answer with your own makiba answer <id> yes: an answer the secretary relays does not count.".into(),
            if_no: "The secretary sends the worker back to leave those tests as they were.".into(),
            recommend: "None: read the diff of those tests.",
            why: "Only a reading tells a test repaired from a test weakened to pass.",
            recommend_answer: "none",
            more: tests_more,
        }
    } else {
        // Issue 513: the key holds the warning lines' sum, so other contents at the same head (a
        // second landing that changes the same helper) are a new stop; the older one is withdrawn.
        let sum: String = Sha256::digest(s.helpers.join("\n").as_bytes())
            .iter()
            .take(8)
            .map(|b| format!("{b:02x}"))
            .collect();
        let key = format!("tests:{subject}@{}#{sum}", s.head);
        let mut question = format!(
            "{}#{} at {short} changes test files after its test commit that only a reading can judge: {}.",
            s.repo,
            s.pr,
            s.helpers.join("; ")
        );
        if !s.edited_tests.is_empty() {
            question.push_str(&format!(
                " It also edits tests that were there before its test commit: {tests}."
            ));
        }
        question.push_str(" Should it land?");
        Stop {
            range,
            task: Some(s.task),
            line: "tests",
            key,
            question,
            background: format!(
                "The merge gate compared the test files at the head of task {}'s pull request and at the base with those of its test commit (Issue 513). {}",
                s.task,
                sentence(s.reason)
            ),
            if_yes: "Answer with your own makiba answer <id> yes (an answer the secretary relays does not count). Under merge_approval_mode acceptance that yes stands for the test files named here while they stay as they are, so makibad lands it when nothing else stops it; under human the secretary asks makibad to merge it (merge request), and you approve the pending merge entry with your key (makiba merge approve <id>), which shows the diff stat of those test files.".into(),
            if_no: "The secretary sends the worker back to leave those test files as the test commit had them, or to make a new test commit on the current base.".into(),
            recommend: "None: read the diff of those test files from the test commit to the head.",
            why: "No rule tells a helper repaired from a helper weakened to pass; only a reading does.",
            recommend_answer: "none",
            more: tests_more,
        }
    };
    // Issue 513: a `tests` stop is the one reading of its head; a stop of that line still
    // escalated for the same pull request and head under another key (other warning lines, or
    // edited tests only) asks about a reading the gate no longer makes, and is withdrawn. Issue
    // 663: with a carried approval every such stop is withdrawn (no key is kept).
    let keep = if carried.is_some() {
        String::new()
    } else {
        made.key.clone()
    };
    // Issue 948: a `gate` stop is the one refusal of its head (Issue 2865: with a case or without);
    // one still escalated for the same pull request and head under another `gate:` key asks about
    // a reason the gate no longer gives, and is withdrawn. Issue 1447: a hand-merge request stands
    // in the place of every question of its head (its own entry is none: its `pr` is a number).
    // Issue 2906: a `tests` stop is written only when the gate refuses for nothing else.
    if hand.is_some()
        || made.line == "tests"
        || (made.line == "gate" && made.key.starts_with("gate:"))
    {
        let keep = if hand.is_some() { "" } else { &made.key };
        w.conn().execute(
            "UPDATE pending SET status = 'withdrawn',
               context_json = json_set(context_json, '$.withdrawn_by', 'makibad')
             WHERE status = 'escalated'
               AND json_extract(context_json, '$.by') = 'makibad'
               AND json_extract(context_json, '$.stop_line') = 'gate'
               AND json_extract(context_json, '$.range_id') = ?1
               AND json_extract(context_json, '$.pr') = ?2
               AND json_extract(context_json, '$.head') = ?3
               AND substr(json_extract(context_json, '$.key'), 1, 5) = 'gate:'
               AND json_extract(context_json, '$.key') != ?4",
            params![range, subject, s.head, keep],
        )?;
    }
    if made.line == "tests" {
        w.conn().execute(
            "UPDATE pending SET status = 'withdrawn',
               context_json = json_set(context_json, '$.withdrawn_by', 'makibad')
             WHERE status = 'escalated'
               AND json_extract(context_json, '$.by') = 'makibad'
               AND json_extract(context_json, '$.stop_line') = 'tests'
               AND json_extract(context_json, '$.range_id') = ?1
               AND json_extract(context_json, '$.pr') = ?2
               AND json_extract(context_json, '$.head') = ?3
               AND json_extract(context_json, '$.key') != ?4",
            params![range, subject, s.head, keep],
        )?;
    }
    let id = match (carried, hand) {
        (Some(approved), _) => approved,
        (None, Some(h)) => hand_stop(w, &made, h)?,
        (None, None) => stop(w, &made)?.0,
    };
    // The pause is for refusals: an answer that allows (edited tests under human) pauses nothing,
    // and neither does a read of GitHub that failed (Issue 512).
    if !s.allow
        && !s.unavailable
        && let Some((acting, status)) = acting(w, range)?
        && status == "active"
    {
        // The refusals of the range's pull requests since the last one read merged, and since the
        // person last resumed the range (a resume starts the count again), newest first. A refusal
        // of a head that was not its pull request's recorded head then (as `recorded_head` reads
        // it at that event) made no stop, and does not count either. Nor does one that waits for
        // a diff round, whether its worker was sent back or is only held (Issue 2511), or for the
        // head's unfinished runs (Issue 2657), or that is only to be asked again (Issue 2865).
        let mut q = w.conn().prepare(&format!(
            "{CHAIN} SELECT e.kind, lower(json_extract(e.payload_json, '$.repo')) || '#'
                            || json_extract(e.payload_json, '$.pr')
             FROM events e WHERE e.run_id IN
                   (SELECT r.id FROM runs r WHERE r.range_id IN (SELECT id FROM chain))
               AND (e.kind = 'pr_merged' OR (e.kind = 'acceptance_gate'
                    AND json_extract(e.payload_json, '$.allow') = 0
                    AND coalesce(json_extract(e.payload_json, '$.verdict'),
                                 json_extract(e.payload_json, '$.result'), '') != 'unavailable'
                    AND NOT coalesce(({WEB_UI_ONLY}), 0)
                    AND NOT coalesce(json_extract(e.payload_json, '$.merge_order.waits'), 0)
                    AND NOT coalesce(json_extract(e.payload_json, '$.review_round_asked'), 0)
                    AND NOT coalesce(json_extract(e.payload_json, '$.waits_for_round'), 0)
                    AND NOT coalesce(json_extract(e.payload_json, '$.waits_for_ci'), 0)
                    AND NOT coalesce(json_extract(e.payload_json, '$.ask_again'), 0)
                    AND json_extract(e.payload_json, '$.head') = coalesce(
                      (SELECT json_extract(p.payload_json, '$.head_oid') FROM events p
                       WHERE p.kind IN ('pr_opened', 'fix_pushed') AND p.id < e.id
                         AND json_valid(p.payload_json)
                         AND lower(json_extract(p.payload_json, '$.repo'))
                             = lower(json_extract(e.payload_json, '$.repo'))
                         AND json_extract(p.payload_json, '$.pr') = json_extract(e.payload_json, '$.pr')
                       ORDER BY p.id DESC LIMIT 1),
                      (SELECT x.head_oid FROM pr_watches x
                       WHERE lower(x.repo) = lower(json_extract(e.payload_json, '$.repo'))
                         AND x.pr = json_extract(e.payload_json, '$.pr')
                       ORDER BY x.id DESC LIMIT 1))))
               AND e.id > coalesce((SELECT max(a.id) FROM events a WHERE a.kind = 'range_resumed'
                     AND json_valid(a.payload_json)
                     AND json_extract(a.payload_json, '$.range_id') = ?1), 0)
             ORDER BY e.id DESC LIMIT 100"
        ))?;
        let rows: Vec<(String, Option<String>)> = q
            .query_map([acting], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?;
        let refused: BTreeSet<String> = rows
            .into_iter()
            .take_while(|(kind, _)| kind != "pr_merged")
            .filter_map(|(_, pr)| pr)
            .collect();
        if refused.len() >= 2 {
            pause(w, acting, crate::pending::PAUSED_BY_REFUSALS)?;
        }
    }
    Ok(Some(id))
}

/// The gate allowed a range task's pull request at `head`, in the gate's transaction: the `gate`
/// stops still escalated for that pull request and head are withdrawn (what they were refused
/// for has arrived: a CI result, a review), so the run counts again. When the allowance reports
/// no edited test (`no_edited_tests`: the base has since taken those changes), the `tests` stops
/// of that head go too. Marked as `makibad`'s own withdrawal, so that a later refusal of the
/// same head is a stop again.
pub(super) fn gate_allowed(
    w: &StateWriter,
    repo: &str,
    pr: i64,
    head: &str,
    no_edited_tests: bool,
) -> Result<()> {
    w.conn().execute(
        "UPDATE pending SET status = 'withdrawn',
           context_json = json_set(context_json, '$.withdrawn_by', 'makibad')
         WHERE status = 'escalated'
           AND json_extract(context_json, '$.by') = 'makibad'
           AND (json_extract(context_json, '$.stop_line') = 'gate'
                OR (?3 AND json_extract(context_json, '$.stop_line') = 'tests'))
           AND json_extract(context_json, '$.pr') = ?1
           AND json_extract(context_json, '$.head') = ?2",
        params![
            format!("{}#{pr}", repo.to_lowercase()),
            head,
            no_edited_tests
        ],
    )?;
    // A parked run whose last stop went waits for nobody (Issue 283).
    super::park::settle(w)
}

/// `text` as one sentence: its first line, ended by a full stop.
fn sentence(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    if line.ends_with(['.', '!', '?']) {
        line.to_string()
    } else {
        format!("{line}.")
    }
}

/// A head recorded for a task's pull request (`pr opened` or `pushed`), in the verb's
/// transaction. The open stops `makibad` wrote for an older head of that pull request are
/// withdrawn: their subject is gone, and the run counts again. A `pushed` head that reaches
/// `budget_fixes` fixes (and each `budget_fixes` fixes after it) is a stop of the task, line
/// `budget`; a head recorded as a merge of the base is no fix (Issues 358, 1194). The push itself
/// is recorded as any other (belt.md 2.1).
pub(super) fn head_recorded(
    w: &StateWriter,
    task: &str,
    repo: &str,
    pr: i64,
    head: &str,
) -> Result<()> {
    let Some(range) = range_of(w, task)? else {
        return Ok(());
    };
    w.conn().execute(
        "UPDATE pending SET status = 'withdrawn',
           context_json = json_set(context_json, '$.withdrawn_by', 'makibad')
         WHERE status = 'escalated'
           AND json_extract(context_json, '$.by') = 'makibad'
           AND json_extract(context_json, '$.stop_line') IN ('gate', 'tests')
           AND json_extract(context_json, '$.pr') = ?1
           AND json_extract(context_json, '$.head') != ?2",
        params![format!("{}#{pr}", repo.to_lowercase()), head],
    )?;
    super::park::settle(w)?;
    let budget: i64 = w.conn().query_row(
        "SELECT budget_fixes FROM ranges WHERE id = ?1",
        [range],
        |r| r.get(0),
    )?;
    // A head ever recorded as a merge of the base is no fix (Issues 358, 1194), also when it is
    // recorded again (the head before it is then itself, and the new record is not marked).
    let merges = "SELECT json_extract(m.payload_json, '$.head_oid') FROM events m
         JOIN runs mr ON mr.id = m.run_id WHERE m.kind = 'fix_pushed' AND mr.task_id = ?1
           AND coalesce(json_extract(m.payload_json, '$.base_merge'), 0) = 1";
    let merge: bool = w.conn().query_row(
        &format!("SELECT ?2 IN ({merges})"),
        params![task, head],
        |r| r.get(0),
    )?;
    if merge {
        return Ok(());
    }
    let fixes = count(
        w,
        &format!(
            "SELECT count(DISTINCT json_extract(e.payload_json, '$.head_oid')) FROM events e
             JOIN runs r ON r.id = e.run_id WHERE e.kind = 'fix_pushed' AND r.task_id = ?1
               AND json_extract(e.payload_json, '$.head_oid') NOT IN ({merges})"
        ),
        [task],
    )?;
    if fixes == 0 || fixes % budget != 0 {
        return Ok(());
    }
    stop(
        w,
        &Stop {
            range,
            task: Some(task),
            line: "budget",
            key: format!("fixes:{task}:{fixes}"),
            question: format!(
                "Task {task} has {fixes} fix(es) on {repo}#{pr} after its first head (budget_fixes {budget}); merges of the base are not counted. Should it go on?"
            ),
            background: format!(
                "The range allows {budget} fix(es) of a task's pull request before it asks; makibad counted the heads recorded with pr pushed that change the pull request's own work, and not a head that is a merge commit of the base onto the head recorded before."
            ),
            if_yes: format!("The worker goes on; the next stop comes after {budget} more fix(es)."),
            if_no: "The secretary closes the task as abandoned, or you take the pull request over."
                .into(),
            recommend: "None: it depends on what the last fixes were.",
            why: "The count says the task is not converging, not why.",
            recommend_answer: "none",
            more: json!({"pr": format!("{}#{pr}", repo.to_lowercase()), "head": head}),
        },
    )?;
    Ok(())
}

/// A launch of `task` failed and its run is `failed`, in that transaction (belt.md 2.4): two
/// launches of a range failed in a row (a verified one between them, or the person's resume,
/// resets the count) pause the range. The failed run holds no slot, so the pause is what keeps a broken launch from spending
/// the budget.
pub(super) fn launch_failed(w: &StateWriter, task: &str) -> Result<()> {
    let Some(range) = range_of(w, task)? else {
        return Ok(());
    };
    let Some((acting, status)) = acting(w, range)? else {
        return Ok(());
    };
    if status != "active" {
        return Ok(());
    }
    let mut q = w.conn().prepare(&format!(
        "{CHAIN} SELECT e.kind FROM events e
         WHERE e.kind IN ('worker_spawn_failed', 'worker_spawn_verified') AND e.run_id IN
               (SELECT r.id FROM runs r WHERE r.range_id IN (SELECT id FROM chain))
               AND e.id > coalesce((SELECT max(a.id) FROM events a WHERE a.kind = 'range_resumed'
                     AND json_valid(a.payload_json)
                     AND json_extract(a.payload_json, '$.range_id') = ?1), 0)
         ORDER BY e.id DESC LIMIT 2"
    ))?;
    let last: Vec<String> = q
        .query_map([acting], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    if last.len() == 2 && last.iter().all(|k| k == "worker_spawn_failed") {
        pause(w, acting, crate::pending::PAUSED_BY_LAUNCHES)?;
    }
    Ok(())
}

/// What the brief of a new code task of `slug` says about everyday tests (Issue 1548,
/// docs/design/phase.md), or nothing: only where the gate could let such an edit go on, that is,
/// the mode is `acceptance` and the list of safety tests can be read at the clone's
/// `refs/remotes/origin/<default branch>`, the ref a run starts from. In phase early every edit of
/// an everyday test; otherwise (Issue 1694) one the diff review finds to check the same.
pub(super) fn early_line(c: &Connection, slug: &str) -> rusqlite::Result<String> {
    let phase = super::language::get(c, slug, super::door::PHASE_KEY)?;
    if super::gate::project_mode(c, Some(slug))? != "acceptance" {
        return Ok(String::new());
    }
    let branch: Option<String> = c
        .query_row(
            "SELECT default_branch FROM projects WHERE slug = ?1",
            [slug],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let clone = super::prepare::Places::from_env(Path::new(""))
        .repos
        .join(slug);
    let base = format!(
        "refs/remotes/origin/{}",
        branch.as_deref().unwrap_or("main")
    );
    let door = super::design_approval::Door::load(c, slug)?;
    Ok(
        match super::design_approval::trust_list_with(&clone, &base, &door) {
            Some(_) if phase.as_deref() == Some(super::door::PHASE_EARLY) => {
                format!("\n{}\n", super::gate::everyday_words())
            }
            Some(_) => format!("\n{}\n", super::gate::same_checks_words()),
            None => String::new(),
        },
    )
}

/// The line that ends a range's brief and a one-off dispatch's brief that names an Issue: the
/// curated index's absolute path (docs/design/lessons.md 5.2). The index may not exist yet.
pub(super) fn index_line() -> String {
    format!(
        "\nLessons index: {}. Select lessons from it as your rules say; a missing index means no lesson is curated yet.\n",
        super::curator::index_path().display()
    )
}

/// Put the next tasks of every active range in while there is room (belt.md 3.4), and end a range
/// whose budget is spent and whose tasks are all closed, or that has nothing left (`used_up`;
/// a candidate waiting for a dependency or that could not be read whole keeps it open).
/// Called inside the caller's transaction. Returns the task ids dispatched.
pub fn fill(w: &StateWriter, agent: &str) -> Result<Vec<String>> {
    // Issue 2403: a setting lane's count follows the settings before this fill dispatches.
    sync_lane_limits(w)?;
    let capacity = super::dispatch::capacity(w.conn())?;
    type Row = (
        i64,
        i64,
        i64,
        String,
        String,
        bool,
        bool,
        Option<String>,
        Option<f64>,
        i64,
        bool,
    );
    // Issue 1430: the lanes first, so that the one worker on top of `max_concurrent_workers` is
    // taken by the lane it is for.
    let ranges: Vec<Row> = {
        let mut q = w.conn().prepare(&format!(
            "SELECT g.id, g.at_once, g.budget_tasks, g.brief_head, p.slug, {HOURS_RECORDED},
                    {HOURS_PAST_NOW}, g.approved_at, g.budget_hours, g.project_id, {lane}
             FROM ranges g JOIN projects p ON p.id = g.project_id
             WHERE g.status = 'active' ORDER BY {lane} DESC, g.approved_at, g.id",
            lane = lane_sql("g.id")
        ))?;
        q.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
            ))
        })?
        .collect::<std::result::Result<_, _>>()?
    };
    end_repeating_drafts(w)?;
    // Issue 2496: the question of a range that has ended, by whatever path, could start nothing.
    let ended: Vec<i64> = w
        .conn()
        .prepare(
            "SELECT id FROM pending
             WHERE status = 'escalated' AND json_valid(context_json)
               AND json_extract(context_json, '$.key') LIKE 'budget_waits:%'
               AND EXISTS (SELECT 1 FROM ranges g
                           WHERE g.id = json_extract(context_json, '$.range_id')
                             AND g.status = 'ended')",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    withdraw_own(w, &ended)?;
    let mut out = Vec::new();
    // Issue 2970: what this fill reads of the history to judge dependencies, each at most once.
    let deps = fill::Deps::of(w);
    for (id, at_once, budget, head, slug, recorded, past_now, approved_at, hours, project, lane) in
        ranges
    {
        // A lane's worker is on top of `max_concurrent_workers`: it is counted by the project's
        // lane count, not by the range's own count and the free slots (Issue 1430).
        let room = |w: &StateWriter| -> Result<bool> {
            Ok(if lane {
                lane_count_in(w.conn(), project)? < at_once
            } else {
                range_count(w, id)? < at_once && global_free(w, capacity)? > 0
            })
        };
        // The expiry is recorded once, when first seen; later fills read the record (Issue 772).
        if !recorded && past_now {
            event(
                w,
                "range_hours_past",
                "makibad",
                None,
                json!({"range_id": id, "approved_at": approved_at, "budget_hours": hours}),
            )?;
        }
        let hours_past = recorded || past_now;
        // Issue 2151: a lane the setting started writes no budget stop; the setting restarts it.
        let by_setting = lane && setting_of(w.conn(), id)?.is_some();
        let taken = |w: &StateWriter| {
            count(
                w,
                &format!("SELECT {COUNTED} FROM ranges g WHERE g.id = ?1"),
                [id],
            )
        };
        // A run closed abandoned with no pull request landed gives its place back (Issue 927): a
        // `budget_tasks` stop still escalated then asks about a budget no longer spent, and is
        // withdrawn as makibad's own before the refill, so that a later spend asks again.
        if taken(w)? < budget {
            withdraw_budget(w, id)?;
        }
        if fresh_read(w, id)?.is_some() {
            while !hours_past && taken(w)? < budget && room(w)? {
                let Some(next) = next_candidate(w, id, &slug, &deps)? else {
                    break;
                };
                out.push(dispatch(w, agent, id, &slug, &head, &next)?);
                deps.dispatched(&slug, &next);
            }
            // Issue 2496: what the person's yes starts outside the budget.
            out.extend(budget_extended(w, agent, id, &slug, &head, &deps)?);
            // A spent budget is the person's to widen: its stop asks them, and no draft is made.
            if !lane && !hours_past && taken(w)? < budget {
                draft_successor(w, id, project, &slug)?;
            }
            // A budget reached while it keeps a candidate out is a stop of the range (belt.md
            // section 5, line 4): once per budget. A range that finishes what it planned asks nothing.
            let spent = if taken(w)? >= budget {
                Some("budget_tasks")
            } else if hours_past {
                Some("budget_hours")
            } else {
                None
            };
            // A range with no open run ends below in this fill: its end writes the stop, so that
            // the end is one notice (Issue 665).
            if let Some(which) = spent
                && !by_setting
                && open_runs(w, id)? > 0
                && let Some(next) = next_candidate(w, id, &slug, &deps)?
            {
                stop(
                    w,
                    &Stop {
                        range: id,
                        task: None,
                        line: "budget",
                        key: format!("{which}:{id}"),
                        question: format!(
                            "Range {id} of {slug} reached its {which}, and #{} (at least) is left inside it. Should a new range be proposed for what is left?",
                            next.issue
                        ),
                        background: format!(
                            "The range's {which} is spent: makibad puts nothing new in, and the range ends when its open tasks close."
                        ),
                        if_yes: "The secretary drafts a new range for what is left (one that replaces this one while it has not ended), for you to approve.".into(),
                        if_no: "The Issues left stay out until you say otherwise.".into(),
                        recommend: "None: the budget was your bound.",
                        why: "Only you widen a range.",
                        recommend_answer: "none",
                        more: json!({}),
                    },
                )?;
            }
            // Issue 2496: a spent budget that keeps out an Issue a task of the range waits for
            // asks the person at once, also in a lane the setting started; a wait gone, or a
            // budget no longer spent, withdraws the question.
            budget_waits(w, id, &slug, spent, &deps)?;
        }
        // Issue 2932: a spent lane of the setting does not wait for the person's yes to a design;
        // the next lane follows below, and the task goes on in the ended one.
        let open = if by_setting && taken(w)? >= budget {
            open_runs_decided(w, id)?
        } else {
            open_runs(w, id)?
        };
        if open > 0 {
            continue;
        }
        if taken(w)? >= budget {
            end_range(w, id, "budget_tasks", "makibad")?;
        } else if hours_past {
            end_range(w, id, "budget_hours", "makibad")?;
        } else if !lane
            && fresh_read(w, id)?.is_some()
            && matches!(pick(w, id, &slug, &deps)?, (None, false))
            && count(
                w,
                // A candidate its newest read left out as dispatched that nothing takes any more
                // (a run of a replaced range abandoned since, Issue 1411) waits for the read its
                // close makes due.
                &format!(
                    "{CHAIN} SELECT count(*) FROM range_candidates c WHERE c.range_id = ?1
                       AND (c.left_out_why LIKE 'waits_for%' OR c.left_out_why LIKE 'unreadable%'
                            OR c.left_out_why LIKE 'dependency_unreadable%'
                            OR c.left_out_why LIKE 'goal_clause_unreadable%'
                            OR c.left_out_why LIKE 'dispatched %' AND {NOT_TAKEN})"
                ),
                [id],
            )? == built_waits(w, id)?
        {
            end_range(w, id, "used_up", "makibad")?;
        }
    }
    // Issue 2151: a lane whose budget this fill spent is followed in the same transaction.
    keep_setting_lanes(w)?;
    Ok(out)
}

/// Fetch `branch` into the clone `clone` through its `origin` (what a worker's `git fetch origin`
/// then reads), and its head there when `merge` is in it; `None` when the fetch fails or the
/// merge is not there yet.
pub(super) fn in_clone(
    clone: &Path,
    branch: &str,
    merge: &str,
    cancel: &AtomicBool,
) -> Option<String> {
    let tracking = format!("refs/remotes/origin/{branch}");
    let git = |args: &[&str]| {
        let mut all = vec!["-c", super::run_repo::HOOKS_OFF];
        all.extend_from_slice(args);
        super::gh::run_git_in(clone, &all, cancel).ok()
    };
    git(&[
        "fetch",
        "--no-tags",
        "--quiet",
        "origin",
        &format!("+refs/heads/{branch}:{tracking}"),
    ])?;
    git(&["merge-base", "--is-ancestor", merge, &tracking])?;
    Some(
        git(&["rev-parse", "--verify", &tracking])?
            .trim()
            .to_string(),
    )
}

/// The belt's pass of `makibad`: the reads, the clone checks and the fill each tick.
pub struct Belt {
    gh: String,
    repos_dir: PathBuf,
    interval_ms: i64,
    agent: String,
    /// The reads under way, by range.
    reads: BTreeMap<i64, Job>,
    /// The ranges of `reads` that were fresh when their read started (`due`).
    fresh: BTreeSet<i64>,
    /// The clone checks under way.
    clones: Option<Job>,
    /// Issue 1971: the checks of proposed ranges' closed Issues under way, and when each range
    /// was last checked.
    checks: BTreeMap<i64, Job<Found>>,
    checked: BTreeMap<i64, Instant>,
    /// The answers of the reads' searches by an Issue's number, shared by the reads (Issue 1088).
    naming: Arc<Mutex<NamingCache>>,
    last_landing: Option<Instant>,
    landing_retry: Duration,
    /// Issue 2933: what the newest committed look at the idle ranges saw.
    idle: idle::Looked,
}

impl Belt {
    pub fn from_env(repos_dir: PathBuf) -> Belt {
        Belt {
            gh: super::gh::program(),
            repos_dir,
            interval_ms: std::env::var(READ_INTERVAL_ENV)
                .ok()
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(DEFAULT_INTERVAL_MS),
            agent: std::env::var(super::door::LAUNCH_AGENT_ENV)
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "claude_code".into()),
            reads: BTreeMap::new(),
            fresh: BTreeSet::new(),
            clones: None,
            checks: BTreeMap::new(),
            checked: BTreeMap::new(),
            naming: Arc::default(),
            last_landing: None,
            landing_retry: Duration::from_millis(
                std::env::var(LANDING_RETRY_ENV)
                    .ok()
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(RETRY_MS as u64),
            ),
            idle: idle::Looked::default(),
        }
    }

    pub fn pass(&mut self, w: &StateWriter) -> Result<()> {
        let ids: Vec<i64> = self.reads.keys().copied().collect();
        for id in ids {
            if let Some(job) = self.reads.get_mut(&id)
                && job.finish(w, &self.agent)?
            {
                self.reads.remove(&id);
            }
        }
        if let Some(job) = self.clones.as_mut()
            && job.finish(w, &self.agent)?
        {
            self.clones = None;
        }
        // The catch-all: a design-only wait settled by what changed elsewhere (a dependency
        // abandoned or failed), a slot freed where no fill ran (a restart, a launch settled).
        // Read first (Issue 578): a pass with nothing to settle or fill takes no write lock.
        // It may run twice, so what the idle look saw is kept only once it is committed.
        self.idle = w.transaction_read_first(|w| {
            super::ahead::settle(w)?;
            fill(w, &self.agent)?;
            idle::pass(w, &self.idle)
        })?;
        // Each range due and not read already is read in a job of its own, the fresh ones first;
        // while a fresh range is read, no other range's read starts (Issue 1139), but a fresh
        // range's read starts whatever else is under way (Issue 1157). A fresh range whose older
        // read is still under way holds the others too: its own read follows that one (Issue 1932).
        self.fresh.retain(|id| self.reads.contains_key(id));
        for (spec, through, activation, fresh) in due(w, self.interval_ms)? {
            if fresh {
                self.fresh.insert(spec.id);
            }
            if self.reads.contains_key(&spec.id) || (!fresh && !self.fresh.is_empty()) {
                continue;
            }
            let waiting = design_waiting(w.conn(), spec.id)?;
            let known = super::request_mark::Origins::load(w.conn())?;
            let (gh, repos_dir, id) = (self.gh.clone(), self.repos_dir.clone(), spec.id);
            let naming = Arc::clone(&self.naming);
            let job = Job::start(through, activation, move |cancel| {
                // Issue 2884: with no list and no account recorded, whose text is trusted is asked
                // of GitHub, and nothing else: the account is recorded at once, and the range,
                // still due, is read next by what is then recorded. A project with no repository
                // is not asked about: its range ends.
                let mut account = None;
                let repo = read::repository(&spec, &repos_dir).map_err(read::Unread::of);
                let f = repo.and_then(|repo| match &spec.authors {
                    Some(trusted) => {
                        read(&gh, &spec, repo, trusted, &known, &waiting, &naming, cancel).map(Some)
                    }
                    None => {
                        let id = super::issue_authors::account(&gh, cancel, None)
                            .map_err(|e| read::Unread::of((e, false)))?;
                        account = Some(id);
                        Ok(None)
                    }
                });
                Outcome {
                    range: f.transpose().map(|f| (spec, f)),
                    account,
                    clones: Vec::new(),
                }
            });
            self.reads.insert(id, job);
        }
        self.check_closed(w)?;
        if self.clones.is_some()
            || self
                .last_landing
                .is_some_and(|t| t.elapsed() < self.landing_retry)
        {
            return Ok(());
        }
        // Only a dependency whose merge is recorded (by the PR watch, Issue 388): the belt
        // reads no pull request's state, and reads one again only for the commit of a merge
        // recorded without it.
        let mut checks = clone_checks_due(w)?;
        // And the merges a held ready candidate's base must hold (Issue 490).
        for c in held_checks(w)? {
            if !checks
                .iter()
                .any(|k| k.task == c.task && k.merge == c.merge)
            {
                checks.push(c);
            }
        }
        if checks.is_empty() {
            return Ok(());
        }
        self.last_landing = Some(Instant::now());
        let (gh, repos_dir) = (self.gh.clone(), self.repos_dir.clone());
        // A dependency of a design-only run has landed for its worker only once its merge is in
        // the project's clone, the worker's `origin` (belt.md 4.3).
        self.clones = Some(Job::start(0, None, move |cancel| Outcome {
            range: None,
            account: None,
            clones: checks
                .iter()
                .filter_map(|c| check_clone(&gh, &repos_dir, c, cancel))
                .collect(),
        }));
        Ok(())
    }
}

impl Belt {
    /// Issue 1971: a `proposed` range is not read again, so which of its Issues have closed is
    /// asked every interval (at most `RETRY_MS`), for the preview and the screen to mark them.
    fn check_closed(&mut self, w: &StateWriter) -> Result<()> {
        let ids: Vec<i64> = self.checks.keys().copied().collect();
        for id in ids {
            if let Some(job) = self.checks.get_mut(&id)
                && job.settle(w, |w, _, _, found| record_closed(w, found))?
            {
                self.checks.remove(&id);
            }
        }
        let proposed: Vec<i64> = w
            .conn()
            .prepare("SELECT id FROM ranges WHERE status = 'proposed'")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        self.checked.retain(|id, _| proposed.contains(id));
        let every = Duration::from_millis(self.interval_ms.clamp(0, RETRY_MS) as u64);
        for id in proposed {
            if self.checks.contains_key(&id)
                || self.checked.get(&id).is_some_and(|t| t.elapsed() < every)
            {
                continue;
            }
            // Marked before the look, so that a range with no read yet is not looked up at
            // every tick.
            self.checked.insert(id, Instant::now());
            let Some((read, check)) = closed_check(w, id)? else {
                continue;
            };
            let gh = self.gh.clone();
            let job = Job::start(0, None, move |cancel| {
                let found = closed_on_github(&gh, &check, cancel, super::gh::GH_TIMEOUT);
                (id, read, found)
            });
            self.checks.insert(id, job);
        }
        Ok(())
    }
}

impl Drop for Belt {
    fn drop(&mut self) {
        self.checks.values_mut().for_each(Job::stop);
        for job in self.reads.values_mut().chain(self.clones.as_mut()) {
            job.stop();
        }
    }
}

/// The events of `kind` of range `id`: (id, occurred_at, payload).
fn events_of(c: &Connection, id: i64, kind: &str) -> rusqlite::Result<Vec<(i64, String, Value)>> {
    let mut q = c.prepare(
        "SELECT id, occurred_at, payload_json FROM events WHERE kind = ?2
           AND json_valid(payload_json)
           AND json_extract(payload_json, '$.range_id') = ?1 ORDER BY id",
    )?;
    q.query_map(params![id, kind], |r| {
        let p: String = r.get(2)?;
        Ok((
            r.get(0)?,
            r.get(1)?,
            serde_json::from_str(&p).unwrap_or_default(),
        ))
    })?
    .collect()
}

/// The time of the newest event of `kind` of run `run`.
fn newest_event_at(c: &Connection, run: i64, kind: &str) -> rusqlite::Result<Option<String>> {
    c.query_row(
        "SELECT occurred_at FROM events WHERE run_id = ?1 AND kind = ?2 ORDER BY id DESC LIMIT 1",
        params![run, kind],
        |r| r.get(0),
    )
    .optional()
}

#[cfg(test)]
pub(in crate::daemon) mod tests {
    use super::*;
    use crate::daemon::issue_authors::{self, TRUSTED_KEY};
    use crate::daemon::request_mark;

    #[test]
    fn the_condition_parses_its_four_words_and_refuses_others() {
        assert!(Takes::parse("label:bug no-label:wip milestone:M7 clause:<=G3").is_ok());
        assert!(Takes::parse("").unwrap().0.is_empty());
        for bad in ["size:small", "label:", "clause:G3", "bug"] {
            assert!(Takes::parse(bad).is_err(), "{bad}");
        }
        let t = Takes::parse("label:bug no-label:wip").unwrap();
        let issue = |labels: &[&str]| {
            json!({"labels": labels.iter().map(|l| json!({"name": l})).collect::<Vec<_>>(),
                   "body": ""})
        };
        assert!(t.matches(&issue(&["Bug"])));
        assert!(!t.matches(&issue(&["bug", "wip"])));
        assert!(!Takes::default().matches(&issue(&["bug"])));
    }

    pub(in crate::daemon) fn org() -> (tempfile::TempDir, StateWriter) {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        (dir, w)
    }

    /// A draft that replaced a draft (which ended at the proposal) is approved like any draft.
    #[test]
    fn a_draft_that_replaced_a_draft_can_be_approved() {
        let (_dir, w) = org();
        let draft = |replaces: Option<i64>| {
            range(
                &w,
                "secretary",
                Role::Secretary,
                &json!({"action": "propose", "project": "p", "issues": [1], "at_once": 1,
                        "budget_tasks": 1, "brief_head": "h", "replaces": replaces}),
            )
            .unwrap()["id"]
                .as_i64()
                .unwrap()
        };
        let first = draft(None);
        let second = draft(Some(first));
        let read = event(
            &w,
            "range_read",
            "makibad",
            None,
            json!({"range_id": second, "complete": true}),
        )
        .unwrap();
        let r = range(
            &w,
            "person",
            Role::Person,
            &json!({"action": "approve", "id": second, "read": read,
                    "approval_mode": super::super::gate::merge_approval_mode()}),
        );
        assert_eq!(r.unwrap()["status"], json!("active"));
    }

    /// Issue 764: an active range the approval ends without its `replaces` naming it (that names
    /// a draft its proposal ended, or a paused range) is in the approved range's chain: its runs
    /// still at work count against the approved range's `at_once`.
    #[test]
    fn an_active_range_replaced_beside_the_named_one_counts_in_the_chain() {
        let (_dir, w) = org();
        for named in ["draft", "paused"] {
            let project: i64 = w
                .conn()
                .query_row("SELECT id FROM projects WHERE slug = 'p'", [], |r| r.get(0))
                .unwrap();
            let insert = |status: &str| {
                w.conn()
                    .execute(
                        "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks,
                                             brief_head, proposed_by, status)
                         VALUES (?1, '[1]', 1, 1, 'h', 'secretary', ?2)",
                        params![project, status],
                    )
                    .unwrap();
                w.conn().last_insert_rowid()
            };
            let active = insert("active");
            let task = format!("t-{named}");
            w.upsert_run(&crate::db::writer::RunUpsert {
                task_id: &task,
                project_slug: "p",
                title: Some("A task"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
            w.conn()
                .execute(
                    "UPDATE runs SET range_id = ?2 WHERE task_id = ?1",
                    params![task, active],
                )
                .unwrap();
            let old = if named == "draft" {
                let draft = range(
                    &w,
                    "secretary",
                    Role::Secretary,
                    &json!({"action": "propose", "project": "p", "issues": [1], "at_once": 1,
                            "budget_tasks": 1, "brief_head": "h"}),
                )
                .unwrap()["id"]
                    .as_i64()
                    .unwrap();
                Some(draft)
            } else {
                Some(insert("paused"))
            };
            let new = range(
                &w,
                "secretary",
                Role::Secretary,
                &json!({"action": "propose", "project": "p", "issues": [1], "at_once": 1,
                        "budget_tasks": 1, "brief_head": "h", "replaces": old}),
            )
            .unwrap()["id"]
                .as_i64()
                .unwrap();
            let read = event(
                &w,
                "range_read",
                "makibad",
                None,
                json!({"range_id": new, "complete": true}),
            )
            .unwrap();
            let r = range(
                &w,
                "person",
                Role::Person,
                &json!({"action": "approve", "id": new, "read": read,
                        "approval_mode": super::super::gate::merge_approval_mode()}),
            )
            .unwrap();
            assert_eq!(
                r["replaced"].as_array().unwrap().len(),
                if named == "draft" { 1 } else { 2 },
                "{r}"
            );
            assert_eq!(range_count(&w, new).unwrap(), 1, "{named}: {r}");
            // A failure of the replaced range's run (a failed launch, a refused pull request)
            // acts on the range that replaced it.
            assert_eq!(
                acting(&w, active).unwrap(),
                Some((new, "active".to_string())),
                "{named}: {r}"
            );
            // The next case starts with no range of `p` active.
            w.conn()
                .execute(
                    "UPDATE ranges SET status = 'ended', ended_reason = 'person' WHERE id = ?1",
                    [new],
                )
                .unwrap();
            w.conn()
                .execute(
                    "UPDATE runs SET status = 'completed' WHERE task_id = ?1",
                    [task],
                )
                .unwrap();
        }
    }

    /// Issue 337: a range proposed `design_first` says so in its read, and each task the belt
    /// dispatches from it carries the mark in its `delegate_sent`; a range without it does not.
    #[test]
    fn a_design_first_range_marks_each_task_it_dispatches() {
        let (_dir, w) = org();
        let propose = |design_first: Option<bool>| {
            let mut args = json!({"action": "propose", "project": "p", "issues": [1],
                                  "at_once": 1, "budget_tasks": 1, "brief_head": "h"});
            if let Some(d) = design_first {
                args["design_first"] = json!(d);
            }
            range(&w, "secretary", Role::Secretary, &args).unwrap()["id"]
                .as_i64()
                .unwrap()
        };
        let marked = propose(Some(true));
        let plain = propose(None);
        assert!(
            range(
                &w,
                "secretary",
                Role::Secretary,
                &json!({"action": "propose", "project": "p", "issues": [1], "at_once": 1,
                        "budget_tasks": 1, "brief_head": "h", "design_first": "yes"}),
            )
            .is_err()
        );
        let next = |issue: i64| Next {
            issue,
            title: "t".into(),
            body: String::new(),
            comments: String::new(),
            waits: None,
            landed: Vec::new(),
            follow_up: false,
            named: String::new(),
        };
        let first = dispatch(&w, "fake", marked, "p", "h", &next(1)).unwrap();
        let second = dispatch(&w, "fake", plain, "p", "h", &next(2)).unwrap();
        let mark = |task: &str| -> Option<bool> {
            w.conn()
                .query_row(
                    "SELECT json_extract(e.payload_json, '$.design_first') FROM events e
                     JOIN runs r ON r.id = e.run_id
                     WHERE e.kind = 'delegate_sent' AND r.task_id = ?1",
                    [task],
                    |r| r.get(0),
                )
                .unwrap()
        };
        assert_eq!(mark(&first), Some(true));
        assert_eq!(mark(&second), None);
        assert_eq!(
            one_range(w.conn(), marked).unwrap()["design_first"],
            json!(true)
        );
        assert_eq!(
            one_range(w.conn(), plain).unwrap()["design_first"],
            json!(false)
        );
        // Not approved by the person, not dispatched for its design yet: the push holds it.
        assert!(
            super::super::push::design_wait(w.conn(), &first)
                .unwrap()
                .is_some()
        );
        assert!(
            super::super::push::design_wait(w.conn(), &second)
                .unwrap()
                .is_none()
        );
    }

    /// A candidate whose dependency is written in words is left out as `dependency_unreadable`,
    /// but once the range skipped it, it is `skipped`: the range is not held open by it.
    #[test]
    fn a_skipped_dependency_in_words_is_skipped_not_unreadable() {
        let (_dir, w) = org();
        let id = range(
            &w,
            "secretary",
            Role::Secretary,
            &json!({"action": "propose", "project": "p", "issues": [31, 32], "at_once": 1,
                    "budget_tasks": 1, "brief_head": "h"}),
        )
        .unwrap()["id"]
            .as_i64()
            .unwrap();
        let spec = Spec {
            id,
            slug: "p".into(),
            origin: None,
            listed: vec![31, 32],
            takes: Takes::default(),
            follow_inside: false,
            dispatched: BTreeSet::new(),
            authors: None,
        };
        let issue = |n: i64| {
            json!({"number": n, "title": "t", "body": "Depends on the belt's step 2.",
                   "labels": [], "comments": [], "createdAt": "2026-11-01T00:00:00Z",
                   (TRUSTED_KEY): true})
        };
        let f = Fetched {
            repo: "o/p".into(),
            open: vec![issue(31), issue(32)],
            prs: Vec::new(),
            views: BTreeMap::new(),
            parents: BTreeSet::new(),
            authors: BTreeSet::new(),
        };
        range(
            &w,
            "secretary",
            Role::Secretary,
            &json!({"action": "skip", "id": id, "issue": 31, "reason": "later"}),
        )
        .unwrap();
        let c = admit(&w, &spec, &f, None).unwrap();
        let why = |n: i64| c.iter().find(|c| c.issue == n).unwrap().why.clone();
        assert_eq!(why(31).as_deref(), Some("skipped"));
        assert_eq!(
            why(32).as_deref(),
            Some("dependency_unreadable (Depends on the belt's step 2.)")
        );
    }

    /// A new Issue the condition matches is left out as a follow-up when its parent is in the
    /// range by the condition too, not only by the list.
    #[test]
    fn a_follow_up_of_an_issue_the_condition_takes_is_asked_for() {
        let (_dir, w) = org();
        let spec = Spec {
            id: 1,
            slug: "p".into(),
            origin: None,
            listed: Vec::new(),
            takes: Takes::parse("label:bug").unwrap(),
            follow_inside: false,
            dispatched: BTreeSet::new(),
            authors: None,
        };
        let issue = |n: i64, body: &str, at: &str| {
            json!({"number": n, "title": "t", "body": body, "labels": [{"name": "bug"}],
                   "comments": [], "createdAt": at, (TRUSTED_KEY): true})
        };
        let f = Fetched {
            repo: "o/p".into(),
            open: vec![
                issue(5, "The parent.", "2026-11-01T00:00:00Z"),
                issue(6, "Follow-up of #5", "2026-11-23T00:00:00Z"),
            ],
            prs: Vec::new(),
            views: BTreeMap::new(),
            parents: BTreeSet::new(),
            authors: BTreeSet::new(),
        };
        let c = admit(&w, &spec, &f, Some("2026-11-22T00:00:00Z")).unwrap();
        let why = |n: i64| c.iter().find(|c| c.issue == n).unwrap().why.clone();
        assert_eq!(why(5), None);
        assert_eq!(why(6).as_deref(), Some("follow_up (ask)"));
    }

    /// With `inside`, a follow-up kept out (a host not listed, a stop line) is listed as asked
    /// for, and a follow-up of it alone is not taken through it; one of a kept follow-up is.
    #[test]
    fn a_follow_up_kept_out_does_not_take_its_own_follow_ups_in() {
        let (_dir, w) = org();
        w.conn()
            .execute(
                "INSERT INTO ranges (id, project_id, at_once, budget_tasks, brief_head,
                                     proposed_by, follow_ups)
                 VALUES (1, (SELECT id FROM projects WHERE slug = 'p'), 1, 9, 'h', 's', 'inside')",
                [],
            )
            .unwrap();
        let spec = Spec {
            id: 1,
            slug: "p".into(),
            origin: None,
            listed: vec![1],
            takes: Takes::default(),
            follow_inside: true,
            dispatched: BTreeSet::new(),
            authors: None,
        };
        let issue = |n: i64, body: &str| {
            json!({"number": n, "title": "t", "body": body, "labels": [], "comments": [],
                   "createdAt": "2026-11-23T00:00:00Z", (TRUSTED_KEY): true})
        };
        let f = Fetched {
            repo: "o/p".into(),
            open: vec![
                issue(1, "The first."),
                issue(2, "Follow-up of #1\nNeeds host: example.org"),
                issue(3, "Follow-up of #2"),
                issue(4, "Follow-up of #1"),
                issue(5, "Follow-up of #4\nStop line: irreversible"),
                issue(6, "Follow-up of #4"),
            ],
            prs: Vec::new(),
            views: BTreeMap::new(),
            parents: BTreeSet::new(),
            authors: BTreeSet::new(),
        };
        let c = admit(&w, &spec, &f, Some("2026-11-22T00:00:00Z")).unwrap();
        let why = |n: i64| {
            c.iter()
                .find(|c| c.issue == n)
                .map(|c| c.why.clone().unwrap_or_else(|| "admitted".into()))
        };
        assert_eq!(
            why(2).as_deref(),
            Some("follow_up (ask: needs host example.org)")
        );
        assert_eq!(why(3), None, "taken only through a follow-up kept out");
        assert_eq!(why(4).as_deref(), Some("admitted"));
        assert_eq!(
            why(5).as_deref(),
            Some("follow_up (ask: stop line irreversible)")
        );
        assert_eq!(why(6).as_deref(), Some("admitted"));
    }

    /// A follow-up names an Issue of this repository: `Follow-up of other/repo#1` is not a
    /// follow-up of #1, and a time with fewer fractions of a second is compared as a time.
    #[test]
    fn a_follow_up_of_another_repository_or_before_the_approval_is_not_taken() {
        let (_dir, w) = org();
        w.conn()
            .execute(
                "INSERT INTO ranges (id, project_id, at_once, budget_tasks, brief_head,
                                     proposed_by, follow_ups)
                 VALUES (1, (SELECT id FROM projects WHERE slug = 'p'), 1, 9, 'h', 's', 'inside')",
                [],
            )
            .unwrap();
        let spec = Spec {
            id: 1,
            slug: "p".into(),
            origin: None,
            listed: vec![1],
            takes: Takes::default(),
            follow_inside: true,
            dispatched: BTreeSet::new(),
            authors: None,
        };
        let issue = |n: i64, body: &str, at: &str| {
            json!({"number": n, "title": "t", "body": body, "labels": [], "comments": [],
                   "createdAt": at, (TRUSTED_KEY): true})
        };
        let f = Fetched {
            repo: "o/p".into(),
            open: vec![
                issue(1, "The first.", "2026-11-01T00:00:00Z"),
                issue(2, "Follow-up of other/repo#1", "2026-11-23T00:00:00Z"),
                issue(3, "Follow-up of o/p#1, seen in #1", "2026-11-23T00:00:00Z"),
                issue(4, "Follow-up of #1", "2026-11-22T00:00:00Z"),
                issue(5, "Follow-up of #1.", "2026-11-22T00:00:01Z"),
            ],
            prs: Vec::new(),
            views: BTreeMap::new(),
            parents: BTreeSet::new(),
            authors: BTreeSet::new(),
        };
        let c = admit(&w, &spec, &f, Some("2026-11-22T00:00:00.500Z")).unwrap();
        let has = |n: i64| c.iter().any(|c| c.issue == n);
        assert!(!has(2), "another repository's #1");
        assert!(has(3), "this repository named whole");
        assert!(!has(4), "created half a second before the approval");
        assert!(has(5));
    }

    /// A dependency's merge recorded before Issue 284 has no merge commit: the clone check reads
    /// its pull request again for it, then looks for it in the clone.
    #[test]
    fn a_merge_recorded_without_its_commit_is_read_again_for_the_clone_check() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |at: &Path, args: &[&str]| -> String {
            let out = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args([
                    "-c",
                    "init.defaultBranch=main",
                    "-c",
                    "core.hooksPath=/dev/null",
                ])
                .args(args)
                .current_dir(at)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let origin = root.join("origin.git");
        let clone = root.join("repos").join("p");
        git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        std::fs::create_dir_all(&clone).unwrap();
        git(&clone, &["init", "-q", "-b", "main"]);
        git(&clone, &["commit", "-q", "--allow-empty", "-m", "first"]);
        git(
            &clone,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(
            &clone,
            &["commit", "-q", "--allow-empty", "-m", "the merge"],
        );
        git(&clone, &["push", "-q", "origin", "main"]);
        let merge = git(&clone, &["rev-parse", "HEAD"]);
        let gh = root.join("gh");
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\necho '{}'\n",
                json!({"state": "MERGED", "mergeCommit": {"oid": merge}})
            ),
        )
        .unwrap();
        std::fs::set_permissions(&gh, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let check = CloneCheck {
            task: "r1-1".into(),
            slug: "p".into(),
            branch: "main".into(),
            merge: None,
            pr: Some(("o/p".into(), 11)),
        };
        let never = AtomicBool::new(false);
        let found = check_clone(&gh.to_string_lossy(), &root.join("repos"), &check, &never);
        assert_eq!(
            found,
            Some(InClone {
                task: "r1-1".into(),
                merge: merge.clone(),
                branch: "main".into(),
                head: merge.clone(),
                pr: Some(("o/p".into(), 11)),
            })
        );
        let none = CloneCheck { pr: None, ..check };
        assert_eq!(
            check_clone(&gh.to_string_lossy(), &root.join("repos"), &none, &never),
            None,
            "no pull request to read"
        );
    }

    /// A merge is seen in the project's clone only once its default branch, fetched from its
    /// origin, holds it (belt.md 4.3): a merge commit not there yet, or a clone whose fetch fails,
    /// is no landing.
    #[test]
    fn a_merge_is_in_the_clone_only_once_its_fetched_branch_holds_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |at: &Path, args: &[&str]| -> String {
            let out = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args([
                    "-c",
                    "init.defaultBranch=main",
                    "-c",
                    "core.hooksPath=/dev/null",
                ])
                .args(args)
                .current_dir(at)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let origin = root.join("origin.git");
        let clone = root.join("clone");
        let other = root.join("other");
        git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        std::fs::create_dir_all(&clone).unwrap();
        git(&clone, &["init", "-q", "-b", "main"]);
        git(&clone, &["commit", "-q", "--allow-empty", "-m", "first"]);
        git(
            &clone,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&clone, &["push", "-q", "origin", "main"]);
        git(
            root,
            &[
                "clone",
                "-q",
                &origin.to_string_lossy(),
                &other.to_string_lossy(),
            ],
        );
        git(
            &other,
            &["commit", "-q", "--allow-empty", "-m", "the merge"],
        );
        let merge = git(&other, &["rev-parse", "HEAD"]);
        let never = AtomicBool::new(false);
        assert_eq!(
            in_clone(&clone, "main", &merge, &never),
            None,
            "not pushed yet"
        );
        git(&other, &["push", "-q", "origin", "main"]);
        assert_eq!(
            in_clone(&clone, "main", &merge, &never),
            Some(merge.clone())
        );
        assert_eq!(
            git(&clone, &["rev-parse", "refs/remotes/origin/main"]),
            merge,
            "what a worker's fetch of the clone reads"
        );
        assert_eq!(
            in_clone(&root.join("missing"), "main", &merge, &never),
            None
        );
    }

    /// A range whose only candidate could not be read whole is not used up: it waits for a read.
    #[test]
    fn an_unreadable_candidate_keeps_the_range_open() {
        let (_dir, w) = org();
        let id = range(
            &w,
            "secretary",
            Role::Secretary,
            &json!({"action": "propose", "project": "p", "issues": [1], "at_once": 1,
                    "budget_tasks": 1, "brief_head": "h"}),
        )
        .unwrap()["id"]
            .as_i64()
            .unwrap();
        w.conn()
            .execute("UPDATE ranges SET status = 'active' WHERE id = ?1", [id])
            .unwrap();
        let activation = event(
            &w,
            "range_approved",
            "person",
            None,
            json!({"range_id": id}),
        )
        .unwrap();
        let read = event(
            &w,
            "range_read",
            "makibad",
            None,
            json!({"range_id": id, "complete": true, "activation": activation}),
        )
        .unwrap();
        w.conn()
            .execute(
                "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                   admitted, left_out_why)
                 VALUES (?1, ?2, 0, 1, 't', '', 0, 'unreadable (too large to read whole)')",
                params![id, read],
            )
            .unwrap();
        assert!(fill(&w, "fake").unwrap().is_empty());
        let status: String = w
            .conn()
            .query_row("SELECT status FROM ranges WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(status, "active");
    }

    /// A range of project `p`, made active as an approval would; its id.
    pub(in crate::daemon) fn active_range(w: &StateWriter, replaces: Option<i64>) -> i64 {
        let id = range(
            w,
            "secretary",
            Role::Secretary,
            &json!({"action": "propose", "project": "p", "issues": [1], "at_once": 1,
                    "budget_tasks": 9, "brief_head": "h", "replaces": replaces}),
        )
        .unwrap()["id"]
            .as_i64()
            .unwrap();
        if let Some(old) = replaces {
            end_range(w, old, "replaced", "person").unwrap();
        }
        w.conn()
            .execute(
                "UPDATE ranges SET status = 'active', approved_by = 'person',
                   approved_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?1",
                [id],
            )
            .unwrap();
        id
    }

    /// A run of `range`, at work.
    pub(in crate::daemon) fn run_of(w: &StateWriter, range: i64, task: &str) {
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "UPDATE runs SET range_id = ?2 WHERE task_id = ?1",
                params![task, range],
            )
            .unwrap();
    }

    /// Issue 654 (diff review): which runs in review `FIX_DUE` counts. A plain push of the test
    /// commit alone (`test_commit` true, no `head`) keeps the fix due; a `pr` record of the test
    /// commit's head after the fix's done does not make it due again; a document run, which
    /// pushes nothing, is never due.
    #[test]
    fn fix_due_follows_the_push_of_the_test_commit_on_a_code_run_only() {
        let (_dir, w) = org();
        let id = active_range(&w, None);
        let due = |task: &str| -> bool {
            w.conn()
                .query_row(
                    &format!("SELECT {FIX_DUE} FROM runs r WHERE r.task_id = ?1"),
                    [task],
                    |r| r.get(0),
                )
                .unwrap()
        };
        let launch = |task: &str, kind: &str| {
            w.conn()
                .execute(
                    "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                     VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?1, ?2, 'fake', 'b', 'w',
                             'verified')",
                    params![task, kind],
                )
                .unwrap();
        };
        let done = |task: &str| {
            let e = event(&w, "message_sent", "w", Some(task), json!({})).unwrap();
            w.conn()
                .execute(
                    "INSERT INTO messages (event_id, sender, recipient, kind, run_id, body)
                     VALUES (?1, 'w', 'secretary', 'report_done',
                             (SELECT id FROM runs WHERE task_id = ?2), 'done')",
                    params![e, task],
                )
                .unwrap();
            w.conn()
                .execute(
                    "UPDATE runs SET status = 'review' WHERE task_id = ?1",
                    [task],
                )
                .unwrap();
        };
        let pushed = |task: &str, head: &str, test_commit: bool| {
            event(
                &w,
                "branch_pushed",
                "makibad",
                Some(task),
                json!({"task_id": task, "branch": "b", "head": head, "test_commit": test_commit}),
            )
            .unwrap();
        };
        let (m, f) = ("1".repeat(40), "2".repeat(40));

        // A code run: done with its test commit, pushed alone by a plain push.
        run_of(&w, id, "c");
        launch("c", "code");
        done("c");
        assert!(due("c"), "nothing pushed yet");
        pushed("c", &m, true);
        assert!(due("c"), "its test commit pushed alone");
        // The fix's done: no longer due, and a late record of the test commit's head with `pr`
        // does not make it due again.
        done("c");
        assert!(!due("c"), "the fix is done");
        // Even with a `push` that named the test commit as its `head`.
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json, status)
                 VALUES ('secretary', 'push', json_object('task', 'c', 'head', ?1), 'done')",
                [&m],
            )
            .unwrap();
        event(
            &w,
            "pr_opened",
            "secretary",
            Some("c"),
            json!({"repo": "o/p", "pr": 1, "head_oid": m}),
        )
        .unwrap();
        assert!(!due("c"), "a pr record is no push");
        // The fix pushed: the whole branch, no test commit. A `push` that named the fix as its
        // `head` failed first (push.rs refuses a head that is not the test commit): it does not
        // make the fix a test commit.
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json, status)
                 VALUES ('secretary', 'push', json_object('task', 'c', 'head', ?1), 'failed')",
                [&f],
            )
            .unwrap();
        pushed("c", &f, false);
        assert!(
            !due("c"),
            "the fix pushed after a failed push with its head"
        );

        // A document run done: nothing to push, never due.
        run_of(&w, id, "d");
        launch("d", "document");
        done("d");
        assert!(!due("d"), "a document run");
    }

    fn status_of(w: &StateWriter, id: i64) -> String {
        w.conn()
            .query_row("SELECT status FROM ranges WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// A launch outcome of `task` as `verify` records it, then the belt's part of a failure.
    fn launch(w: &StateWriter, task: &str, failed: bool) {
        if failed {
            event(w, "worker_spawn_failed", "makibad", Some(task), json!({})).unwrap();
            launch_failed(w, task).unwrap();
            return;
        }
        // A verified launch names the turn of its terminal that proved it (migration v6).
        let turn = event(
            w,
            "terminal_turn",
            "makibad",
            Some(task),
            json!({"spawn_id": task}),
        )
        .unwrap();
        event(
            w,
            "worker_spawn_verified",
            "makibad",
            Some(task),
            json!({"spawn_id": task, "event_id": turn}),
        )
        .unwrap();
    }

    /// A range of `budget_tasks` 1 whose one task is closed, approved and read with candidate
    /// `issue` admitted (Issue 665).
    fn spent_with(w: &StateWriter, issue: i64) -> i64 {
        let id = active_range(w, None);
        w.conn()
            .execute("UPDATE ranges SET budget_tasks = 1 WHERE id = ?1", [id])
            .unwrap();
        run_of(w, id, &format!("r{id}-1"));
        w.conn()
            .execute(
                "UPDATE runs SET status = 'completed' WHERE task_id = ?1",
                [format!("r{id}-1")],
            )
            .unwrap();
        let approved = event(w, "range_approved", "person", None, json!({"range_id": id})).unwrap();
        let read = event(
            w,
            "range_read",
            "makibad",
            None,
            json!({"range_id": id, "complete": true, "through": approved,
                   "activation": approved, "candidate_refs": ""}),
        )
        .unwrap();
        w.conn()
            .execute(
                "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                                               admitted)
                 VALUES (?1, ?2, 1, ?3, 'T', 'b', 1)",
                params![id, read, issue],
            )
            .unwrap();
        id
    }

    fn secretary_notices(w: &StateWriter) -> Vec<String> {
        let mut q = w
            .conn()
            .prepare(
                "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = 'secretary'
                 ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap()
    }

    /// Issue 1970: a pause by makibad itself reports once, and the report is in the stop's one
    /// question; no message or entry is added.
    #[test]
    fn an_automatic_pause_reports_in_its_one_stop_question() {
        let (_dir, w) = org();
        let id = active_range(&w, None);
        run_of(&w, id, "t1");
        w.conn()
            .execute(
                "UPDATE runs SET status = 'completed' WHERE task_id = 't1'",
                [],
            )
            .unwrap();
        event(
            &w,
            "belt_dispatched",
            "makibad",
            None,
            json!({"range_id": id, "issue": 1, "task_id": "t1"}),
        )
        .unwrap();
        pause(&w, id, "two launches failed").unwrap();
        pause(&w, id, "two launches failed").unwrap();
        assert_eq!(status_of(&w, id), "paused");
        let reports = count(
            &w,
            "SELECT count(*) FROM events WHERE kind = 'range_reported'
               AND json_extract(payload_json, '$.trigger') = 'paused'",
            [],
        )
        .unwrap();
        assert_eq!(reports, 1);
        let questions: Vec<String> = w
            .conn()
            .prepare("SELECT question FROM pending")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(questions.len(), 1, "{questions:?}");
        assert!(questions[0].contains("Report of range"), "{questions:?}");
    }

    /// Issue 665 (diff review): a budget spent with a candidate left, in the same fill that ends
    /// the range, is one notice: the end's stop of line `budget`.
    #[test]
    fn a_budget_spent_and_ended_in_one_fill_is_one_notice() {
        let (_dir, w) = org();
        let id = spent_with(&w, 6);
        fill(&w, "fake").unwrap();
        assert_eq!(status_of(&w, id), "ended");
        let told = secretary_notices(&w);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains(&format!("Range {id} of project p ended (budget_tasks)")));
        assert!(told[0].contains("#6"), "{told:?}");
        let stops = count(
            &w,
            "SELECT count(*) FROM pending WHERE status = 'escalated'
               AND json_extract(context_json, '$.stop_line') = 'budget'",
            [],
        )
        .unwrap();
        assert_eq!(stops, 1);
    }

    /// Issue 665 (diff review): an Issue an open run of another task holds is not left inside the
    /// range: its budget end asks nothing.
    #[test]
    fn an_issue_held_by_another_open_run_is_not_left_inside() {
        let (_dir, w) = org();
        let id = spent_with(&w, 7);
        w.upsert_run(&RunUpsert {
            task_id: "one-off",
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            issue_refs: Some(&["p#7"]),
            ..Default::default()
        })
        .unwrap();
        fill(&w, "fake").unwrap();
        assert_eq!(status_of(&w, id), "ended");
        let told = secretary_notices(&w);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(
            told[0].contains("Nothing of it is still running."),
            "{told:?}"
        );
        assert!(!told[0].contains("#7"), "{told:?}");
        assert_eq!(
            count(&w, "SELECT count(*) FROM pending", []).unwrap(),
            0,
            "no entry"
        );
    }

    /// Two failed launches in a row pause the range; a verified one between them resets the count.
    #[test]
    fn two_failed_launches_in_a_row_pause_the_range() {
        let (_dir, w) = org();
        let id = active_range(&w, None);
        for t in ["a", "b", "c", "d"] {
            run_of(&w, id, t);
        }
        launch(&w, "a", true);
        assert_eq!(status_of(&w, id), "active", "one failure pauses nothing");
        launch(&w, "b", false);
        launch(&w, "c", true);
        assert_eq!(status_of(&w, id), "active", "a verified launch reset it");
        launch(&w, "d", true);
        assert_eq!(status_of(&w, id), "paused");
        let (actor, payload): (String, String) = w
            .conn()
            .query_row(
                "SELECT actor, payload_json FROM events WHERE kind = 'range_paused'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(actor, "makibad");
        let payload: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(payload["range_id"], json!(id));
        assert!(payload["reason"].as_str().unwrap().contains("launches"));
    }

    /// A run keeps the range it was dispatched under: its failures pause the range that replaced
    /// that one, which is the one dispatching now.
    #[test]
    fn failures_of_a_replaced_ranges_runs_pause_the_range_that_replaced_it() {
        let (_dir, w) = org();
        let old = active_range(&w, None);
        run_of(&w, old, "a");
        run_of(&w, old, "b");
        let new = active_range(&w, Some(old));
        assert_eq!(acting(&w, old).unwrap(), Some((new, "active".into())));
        launch(&w, "a", true);
        launch(&w, "b", true);
        assert_eq!(status_of(&w, old), "ended");
        assert_eq!(status_of(&w, new), "paused");
    }

    /// Issue 798: A replaced by B; C, naming A, approved after A ended (A `replaces_ignored`).
    /// acting(A) goes through B, not straight to C: to C when C's approval replaced B, and to no
    /// range when B ended otherwise, as CHAIN(C) then holds no A.
    #[test]
    fn acting_skips_a_replaces_the_approval_ignored() {
        for b_end in ["replaced", "person"] {
            let (_dir, w) = org();
            let a = active_range(&w, None);
            let b = active_range(&w, Some(a));
            let c = active_range(&w, None);
            w.conn()
                .execute("UPDATE ranges SET replaces = ?2 WHERE id = ?1", [c, a])
                .unwrap();
            end_range(&w, b, b_end, "person").unwrap();
            let replaced: Vec<i64> = if b_end == "replaced" {
                vec![b]
            } else {
                Vec::new()
            };
            event(
                &w,
                "range_approved",
                "person",
                None,
                json!({"range_id": c, "replaced": replaced, "replaces_ignored": a}),
            )
            .unwrap();
            let want = (b_end == "replaced").then(|| (c, "active".to_string()));
            assert_eq!(acting(&w, a).unwrap(), want, "B ended {b_end}");
        }
    }

    pub(in crate::daemon) fn watch(w: &StateWriter, task: &str, pr: i64, head: &str) {
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id)
                 VALUES ('o/p', ?2, ?3, (SELECT id FROM runs WHERE task_id = ?1))",
                params![task, pr, head],
            )
            .unwrap();
    }

    fn refused(w: &StateWriter, task: &str, pr: i64, head: &str) -> Option<i64> {
        event(
            w,
            "acceptance_gate",
            "merge-gate",
            Some(task),
            json!({"repo": "o/p", "pr": pr, "head": head, "allow": false}),
        )
        .unwrap();
        gate_stop(
            w,
            &GateStop {
                task,
                repo: "o/p",
                pr,
                head,
                allow: false,
                refused: true,
                unavailable: false,
                reason: "no passed CI",
                edited_tests: &[],
                edited_lines: &[],
                helpers: &[],
            },
        )
        .unwrap()
    }

    fn escalated(w: &StateWriter) -> i64 {
        count(
            w,
            "SELECT count(*) FROM pending WHERE status = 'escalated'",
            [],
        )
        .unwrap()
    }

    /// A refusal of a head that is no longer the pull request's recorded head is no stop; the stop
    /// of a head goes when a newer head is recorded, and the run counts again.
    #[test]
    fn a_gate_stop_is_for_the_head_recorded_last_and_goes_with_a_newer_head() {
        let (_dir, w) = org();
        let id = active_range(&w, None);
        run_of(&w, id, "a");
        let (h1, h2) = ("1".repeat(40), "2".repeat(40));
        watch(&w, "a", 7, &h1);
        watch(&w, "a", 7, &h2);
        assert_eq!(refused(&w, "a", 7, &h1), None, "an older head: no stop");
        assert_eq!(escalated(&w), 0);
        let stop = refused(&w, "a", 7, &h2).expect("the newest head: a stop");
        assert_eq!(refused(&w, "a", 7, &h2), Some(stop), "one per head");
        assert_eq!(escalated(&w), 1);
        assert_eq!(range_count(&w, id).unwrap(), 0, "it waits for the person");
        let h3 = "3".repeat(40);
        watch(&w, "a", 7, &h3);
        head_recorded(&w, "a", "o/p", 7, &h3).unwrap();
        assert_eq!(escalated(&w), 0, "the stop of the older head is withdrawn");
        assert_eq!(range_count(&w, id).unwrap(), 1, "the run counts again");
        assert_eq!(status_of(&w, id), "active", "one pull request: no pause");
    }

    /// A pull request that returns to a head recorded before (its watch row is left as it was):
    /// that head is the one recorded last again, and its refusal is a stop.
    #[test]
    fn a_head_recorded_again_is_the_head_recorded_last() {
        let (_dir, w) = org();
        let id = active_range(&w, None);
        run_of(&w, id, "a");
        let (h1, h2) = ("1".repeat(40), "2".repeat(40));
        for (kind, head) in [("pr_opened", &h1), ("fix_pushed", &h2)] {
            super::super::prwatch::register(&w, kind, "a", "o/p", 7, head).unwrap();
        }
        w.conn()
            .execute("UPDATE pr_watches SET status = 'completed'", [])
            .unwrap();
        super::super::prwatch::register(&w, "fix_pushed", "a", "O/p", 7, &h1).unwrap();
        assert_eq!(recorded_head(&w, "o/p", 7).unwrap(), Some(h1.clone()));
        assert_eq!(refused(&w, "a", 7, &h2), None, "the head it left: no stop");
        assert!(
            refused(&w, "a", 7, &h1).is_some(),
            "the head it returned to"
        );
    }

    /// H1 refused (a stop), H2 recorded (the stop goes), H1 recorded again and refused again: a
    /// new stop, escalated, so the refusal can be answered and the run waits for the person.
    #[test]
    fn a_stop_withdrawn_for_a_newer_head_is_written_again_when_the_head_comes_back() {
        let (_dir, w) = org();
        let id = active_range(&w, None);
        run_of(&w, id, "a");
        let (h1, h2) = ("1".repeat(40), "2".repeat(40));
        let record = |kind: &str, head: &str| {
            super::super::prwatch::register(&w, kind, "a", "o/p", 7, head).unwrap();
            head_recorded(&w, "a", "o/p", 7, head).unwrap();
        };
        // Fixes are not what this test is about.
        w.conn()
            .execute("UPDATE ranges SET budget_fixes = 99 WHERE id = ?1", [id])
            .unwrap();
        record("pr_opened", &h1);
        let first = refused(&w, "a", 7, &h1).unwrap();
        record("fix_pushed", &h2);
        assert_eq!(escalated(&w), 0);
        record("fix_pushed", &h1);
        let again = refused(&w, "a", 7, &h1).unwrap();
        assert_ne!(again, first, "a new entry, not the withdrawn one");
        assert_eq!(escalated(&w), 1);
        assert_eq!(range_count(&w, id).unwrap(), 0);
        assert_eq!(refused(&w, "a", 7, &h1), Some(again), "one per head still");
        // A stop the secretary withdrew is not written again.
        w.conn()
            .execute(
                "UPDATE pending SET status = 'withdrawn' WHERE id = ?1",
                [again],
            )
            .unwrap();
        assert_eq!(refused(&w, "a", 7, &h1), Some(again));
        assert_eq!(escalated(&w), 0);
    }

    /// Two refusals in a row of different pull requests pause the range that replaced the runs'
    /// range; a merged pull request between them resets the count.
    #[test]
    fn refusals_count_across_a_replacement_and_a_merge_resets_them() {
        let (_dir, w) = org();
        let old = active_range(&w, None);
        for t in ["a", "b", "c"] {
            run_of(&w, old, t);
        }
        let new = active_range(&w, Some(old));
        let h = "1".repeat(40);
        watch(&w, "a", 7, &h);
        watch(&w, "b", 8, &h);
        watch(&w, "c", 9, &h);
        refused(&w, "a", 7, &h).unwrap();
        event(
            &w,
            "pr_merged",
            "makibad",
            Some("a"),
            json!({"repo": "o/p", "pr": 7}),
        )
        .unwrap();
        refused(&w, "b", 8, &h).unwrap();
        assert_eq!(status_of(&w, new), "active", "the merge reset the count");
        refused(&w, "c", 9, &h).unwrap();
        assert_eq!(status_of(&w, new), "paused");
    }

    /// A refusal of a head its pull request has left (a stale verdict) makes no stop and does
    /// not count: with one current refusal of another pull request after it, the range goes on.
    #[test]
    fn a_stale_refusal_does_not_count_toward_the_pause() {
        let (_dir, w) = org();
        let id = active_range(&w, None);
        run_of(&w, id, "a");
        run_of(&w, id, "b");
        w.conn()
            .execute("UPDATE ranges SET budget_fixes = 99 WHERE id = ?1", [id])
            .unwrap();
        let (h1, h2) = ("1".repeat(40), "2".repeat(40));
        let record = |task: &str, pr: i64, kind: &str, head: &str| {
            super::super::prwatch::register(&w, kind, task, "o/p", pr, head).unwrap();
            head_recorded(&w, task, "o/p", pr, head).unwrap();
        };
        record("a", 7, "pr_opened", &h1);
        record("a", 7, "fix_pushed", &h2);
        record("b", 8, "pr_opened", &h1);
        assert_eq!(refused(&w, "a", 7, &h1), None, "a stale head makes no stop");
        refused(&w, "b", 8, &h1).expect("a stop of the current head");
        assert_eq!(
            status_of(&w, id),
            "active",
            "the stale refusal does not count"
        );
        refused(&w, "a", 7, &h2).expect("a stop of the current head");
        assert_eq!(status_of(&w, id), "paused", "two current refusals do");
    }

    /// The person's resume starts the counts again: after it, an answer that allows with edited
    /// tests pauses nothing, one more refusal pauses nothing, and one more failed launch neither.
    #[test]
    fn a_resume_starts_the_counts_again_and_an_allowance_pauses_nothing() {
        let (_dir, w) = org();
        let id = active_range(&w, None);
        for t in ["a", "b", "c", "d"] {
            run_of(&w, id, t);
        }
        let h = "1".repeat(40);
        for (t, pr) in [("a", 7), ("b", 8), ("c", 9), ("d", 10)] {
            watch(&w, t, pr, &h);
        }
        launch(&w, "a", true);
        launch(&w, "b", true);
        assert_eq!(status_of(&w, id), "paused");
        let resume = |w: &StateWriter| {
            range(
                w,
                "person",
                Role::Person,
                &json!({"action": "resume", "id": id}),
            )
            .unwrap();
        };
        resume(&w);
        launch(&w, "c", true);
        assert_eq!(status_of(&w, id), "active", "one failure since the resume");
        refused(&w, "a", 7, &h).unwrap();
        refused(&w, "b", 8, &h).unwrap();
        assert_eq!(status_of(&w, id), "paused");
        resume(&w);
        // Allowed, with edited tests (human): a stop of line tests, and no pause.
        let tests = ["tests/x.rs".to_string()];
        event(
            &w,
            "acceptance_gate",
            "merge-gate",
            Some("c"),
            json!({"repo": "o/p", "pr": 9, "head": h, "allow": true}),
        )
        .unwrap();
        gate_stop(
            &w,
            &GateStop {
                task: "c",
                repo: "o/p",
                pr: 9,
                head: &h,
                allow: true,
                refused: false,
                unavailable: false,
                reason: "passed",
                edited_tests: &tests,
                edited_lines: &[],
                helpers: &[],
            },
        )
        .unwrap()
        .expect("a stop of line tests");
        assert_eq!(status_of(&w, id), "active", "an allowance pauses nothing");
        refused(&w, "d", 10, &h).unwrap();
        assert_eq!(status_of(&w, id), "active", "one refusal since the resume");
        refused(&w, "c", 9, &h).unwrap();
        assert_eq!(status_of(&w, id), "paused", "two since the resume");
    }

    /// A refusal, then an allowance of the same head (the missing CI result or review arrived):
    /// the stop goes and the run counts again; a later refusal of that head is a stop again.
    #[test]
    fn an_allowance_of_the_same_head_withdraws_its_gate_stop() {
        let (_dir, w) = org();
        let id = active_range(&w, None);
        run_of(&w, id, "a");
        run_of(&w, id, "b");
        let h = "1".repeat(40);
        watch(&w, "a", 7, &h);
        watch(&w, "b", 8, &h);
        let first = refused(&w, "a", 7, &h).unwrap();
        refused(&w, "b", 8, &h).unwrap();
        move_status(
            &w,
            "person",
            &json!({"id": id}),
            "paused",
            "active",
            "range_resumed",
        )
        .unwrap();
        assert_eq!(range_count(&w, id).unwrap(), 0);
        gate_allowed(&w, "O/p", 7, &h, true).unwrap();
        assert_eq!(escalated(&w), 1, "only the stop of that pull request goes");
        assert_eq!(range_count(&w, id).unwrap(), 1, "its run counts again");
        let again = refused(&w, "a", 7, &h).unwrap();
        assert_ne!(again, first);
        assert_eq!(escalated(&w), 2);
    }

    /// A head stopped for edited tests, then allowed with none (the base took those changes):
    /// its `tests` stop goes; an allowance that still reports edited tests leaves it.
    #[test]
    fn an_allowance_without_edited_tests_withdraws_the_tests_stop_of_that_head() {
        let (_dir, w) = org();
        let id = active_range(&w, None);
        run_of(&w, id, "a");
        let h = "1".repeat(40);
        watch(&w, "a", 7, &h);
        let tests = ["tests/x.rs".to_string()];
        event(
            &w,
            "acceptance_gate",
            "merge-gate",
            Some("a"),
            json!({"repo": "o/p", "pr": 7, "head": h, "allow": false}),
        )
        .unwrap();
        let stopped = gate_stop(
            &w,
            &GateStop {
                task: "a",
                repo: "o/p",
                pr: 7,
                head: &h,
                allow: false,
                refused: false,
                unavailable: false,
                reason: "tests edited",
                edited_tests: &tests,
                edited_lines: &[],
                helpers: &[],
            },
        )
        .unwrap()
        .expect("a stop of line tests");
        gate_allowed(&w, "O/p", 7, &h, false).unwrap();
        assert_eq!(
            escalated(&w),
            1,
            "edited tests still reported: the stop stays"
        );
        gate_allowed(&w, "O/p", 7, &h, true).unwrap();
        assert_eq!(escalated(&w), 0, "no edited test: the stop goes");
        let status: String = w
            .conn()
            .query_row("SELECT status FROM pending WHERE id = ?1", [stopped], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(status, "withdrawn");
    }

    /// Issue 513 (diff review): a head stopped for helper warnings and edited tests, then read
    /// with the edited tests only (the base took the helper back): the new `tests` stop replaces
    /// the older one of that head, which is withdrawn; the same reading again is the same stop.
    #[test]
    fn a_new_reading_of_the_same_head_replaces_its_tests_stop() {
        let (_dir, w) = org();
        let id = active_range(&w, None);
        run_of(&w, id, "a");
        let h = "1".repeat(40);
        watch(&w, "a", 7, &h);
        let tests = ["tests/test_x.py".to_string()];
        let lines = ["test helpers the base changed: tests/common/h.py".to_string()];
        let stop_with = |helpers: &[String]| {
            gate_stop(
                &w,
                &GateStop {
                    task: "a",
                    repo: "o/p",
                    pr: 7,
                    head: &h,
                    allow: true,
                    refused: false,
                    unavailable: false,
                    reason: "passed",
                    edited_tests: &tests,
                    edited_lines: &[],
                    helpers,
                },
            )
            .unwrap()
            .expect("a stop of line tests")
        };
        let first = stop_with(&lines);
        assert_eq!(escalated(&w), 1);
        let second = stop_with(&[]);
        assert_ne!(second, first);
        assert_eq!(escalated(&w), 1, "only the new reading's stop stands");
        let status: String = w
            .conn()
            .query_row("SELECT status FROM pending WHERE id = ?1", [first], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(status, "withdrawn");
        assert_eq!(stop_with(&[]), second, "the same reading is the same stop");
        assert_eq!(escalated(&w), 1);
    }

    /// A range budget is a stop only while it keeps a candidate out, and once.
    #[test]
    fn a_spent_budget_is_a_stop_only_when_a_candidate_is_left() {
        let (_dir, w) = org();
        let id = active_range(&w, None);
        w.conn()
            .execute("UPDATE ranges SET budget_tasks = 1 WHERE id = ?1", [id])
            .unwrap();
        let activation = event(
            &w,
            "range_approved",
            "person",
            None,
            json!({"range_id": id}),
        )
        .unwrap();
        let read = event(
            &w,
            "range_read",
            "makibad",
            None,
            json!({"range_id": id, "complete": true, "activation": activation}),
        )
        .unwrap();
        run_of(&w, id, "r-taken");
        fill(&w, "fake").unwrap();
        assert_eq!(escalated(&w), 0, "nothing is left: no question");
        w.conn()
            .execute(
                "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                   admitted) VALUES (?1, ?2, 0, 5, 't', '', 1)",
                params![id, read],
            )
            .unwrap();
        fill(&w, "fake").unwrap();
        fill(&w, "fake").unwrap();
        assert_eq!(escalated(&w), 1);
        let (run, line): (Option<i64>, String) = w
            .conn()
            .query_row(
                "SELECT run_id, json_extract(context_json, '$.stop_line') FROM pending",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((run, line.as_str()), (None, "budget"));
    }

    /// Issue 927 (diff review): a run closed abandoned with no pull request gives its place back;
    /// the budget stop it left is withdrawn before the refill takes the place again, so it does not
    /// stand asking about a candidate no longer left.
    #[test]
    fn an_abandoned_run_withdraws_the_budget_stop_before_the_refill() {
        let (_dir, w) = org();
        let id = active_range(&w, None);
        w.conn()
            .execute("UPDATE ranges SET budget_tasks = 1 WHERE id = ?1", [id])
            .unwrap();
        let activation = event(
            &w,
            "range_approved",
            "person",
            None,
            json!({"range_id": id}),
        )
        .unwrap();
        let read = event(
            &w,
            "range_read",
            "makibad",
            None,
            json!({"range_id": id, "complete": true, "activation": activation}),
        )
        .unwrap();
        run_of(&w, id, "r-taken");
        w.conn()
            .execute(
                "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                   admitted) VALUES (?1, ?2, 0, 5, 't', '', 1)",
                params![id, read],
            )
            .unwrap();
        fill(&w, "fake").unwrap();
        assert_eq!(escalated(&w), 1, "the budget keeps #5 out");
        w.conn()
            .execute(
                "UPDATE runs SET status = 'abandoned' WHERE task_id = 'r-taken'",
                [],
            )
            .unwrap();
        let dispatched = fill(&w, "fake").unwrap();
        assert_eq!(dispatched, vec![format!("r{id}-5")]);
        assert_eq!(
            escalated(&w),
            0,
            "nothing is left: the old stop is withdrawn"
        );
    }

    #[test]
    fn only_the_lines_that_start_with_the_word_are_read() {
        let body = "Follow-up of #7\nThis is a follow-up of #8";
        assert_eq!(refs_on_lines(body, "follow-up of"), vec![7]);
    }

    /// The range reads dependencies through the one parser (Issue 356).
    #[test]
    fn dependencies_are_read_by_the_one_parser() {
        let body = "Depends on #3 and #4\n  depends on: #6\n- Blocked by o/R#9\n> **Requires** #10";
        assert_eq!(
            dependencies(body, "o/r"),
            Ok((vec![3, 4, 6, 9, 10], vec![]))
        );
        assert_eq!(
            admitted_dependencies(body, Some("o/r")),
            vec![3, 4, 6, 9, 10]
        );
        // An Issue of another repository is read apart, for its state to be looked up (Issue
        // 1160), and names no Issue of the project.
        assert_eq!(
            dependencies("Depends on other/x#5", "o/r"),
            Ok((vec![], vec![("other/x".to_string(), 5)]))
        );
        assert!(admitted_dependencies("Depends on other/x#5", Some("o/r")).is_empty());
        // Only the one form is read: a keyword inside prose with a ref, or a URL, is not.
        assert!(dependencies("This mentions depends on #5", "o/r").is_err());
        assert!(dependencies("Depends on https://github.com/o/r/issues/30", "o/r").is_err());
        assert_eq!(
            dependencies("- Depends on the previous step.", "o/r"),
            Err("- Depends on the previous step.".to_string())
        );
    }

    /// A completed run `dep` and a design-only run `wait` waiting for it (Issue 345 tests).
    pub(in crate::daemon) fn waited_for(w: &StateWriter) {
        let id = active_range(w, None);
        run_of(w, id, "dep");
        run_of(w, id, "wait");
        event(
            w,
            "belt_dispatched",
            "makibad",
            Some("dep"),
            json!({"range_id": id, "issue": 1, "task_id": "dep", "design_only": false}),
        )
        .unwrap();
        event(
            w,
            "belt_dispatched",
            "makibad",
            Some("wait"),
            json!({"range_id": id, "issue": 2, "task_id": "wait", "design_only": true,
                   "waits_for": [1], "waits_tasks": ["dep"]}),
        )
        .unwrap();
        w.conn()
            .execute(
                "UPDATE runs SET status = 'completed' WHERE task_id = 'dep'",
                [],
            )
            .unwrap();
    }

    pub(in crate::daemon) fn landing(w: &StateWriter, kind: &str, payload: Value) {
        event(w, kind, "makibad", Some("dep"), payload).unwrap();
    }

    /// The clone check is for the merge of the current pull request: not B's after A, B, A; a
    /// merge of A recorded without its commit is not seen in the clone by B's record; a pull
    /// request of another repository with the same number is not landed by the old one's merge
    /// (Issue 345).
    #[test]
    fn the_clone_check_is_for_the_merge_of_the_current_pull_request() {
        let (_dir, w) = org();
        waited_for(&w);
        let reg = |kind: &str, repo: &str, pr: i64, head: &str| {
            super::super::prwatch::register(&w, kind, "dep", repo, pr, head).unwrap();
        };
        let (h1, h2, h3) = ("1".repeat(40), "2".repeat(40), "3".repeat(40));
        reg("pr_opened", "o/p", 11, &h1);
        reg("pr_opened", "o/p", 12, &h2);
        reg("fix_pushed", "o/p", 11, &h1);
        type Check = (String, Option<String>, Option<(String, i64)>);
        let checks = |w: &StateWriter| -> Vec<Check> {
            clone_checks(w)
                .unwrap()
                .into_iter()
                .map(|c| (c.task, c.merge, c.pr))
                .collect()
        };
        let a: Check = ("dep".into(), None, Some(("o/p".into(), 11)));
        assert_eq!(checks(&w), std::slice::from_ref(&a));
        landing(
            &w,
            "pr_merged",
            json!({"repo": "o/p", "pr": 12, "merge_commit": "m12", "task_id": "dep"}),
        );
        landing(
            &w,
            "landed_in_clone",
            json!({"task_id": "dep", "merge_commit": "m12", "base": "main", "base_head": "m12",
                   "repo": "o/p", "pr": 12}),
        );
        assert_eq!(checks(&w), std::slice::from_ref(&a), "B's merge is not A's");
        // A merge of A recorded without its commit (before v11): B's clone record is not its.
        landing(
            &w,
            "pr_merged",
            json!({"repo": "o/p", "pr": 11, "task_id": "dep"}),
        );
        assert_eq!(
            checks(&w),
            std::slice::from_ref(&a),
            "read again for its commit"
        );
        landing(
            &w,
            "landed_in_clone",
            json!({"task_id": "dep", "merge_commit": "m11", "base": "main", "base_head": "m11",
                   "repo": "O/p", "pr": 11}),
        );
        assert!(checks(&w).is_empty(), "A is in the clone");
        // Replaced by new/p#11: the merge of o/p#11 is not its landing.
        reg("pr_opened", "new/p", 11, &h3);
        assert_eq!(
            checks(&w),
            [("dep".into(), None, Some(("new/p".into(), 11)))]
        );
        landing(
            &w,
            "pr_merged",
            json!({"repo": "new/p", "pr": 11, "merge_commit": "mn", "task_id": "dep"}),
        );
        assert_eq!(
            checks(&w),
            [("dep".into(), Some("mn".into()), Some(("new/p".into(), 11)))]
        );
    }

    /// A merge recorded without its commit and a clone record written before Issue 345 (no `repo`
    /// or `pr`): the clone check reads it again and its new record, of this pull request, is
    /// written though one of the same commit exists, so the wait settles (diff review round 1).
    #[test]
    fn a_merge_without_its_commit_and_an_older_clone_record_settle_after_the_check() {
        let (_dir, w) = org();
        waited_for(&w);
        super::super::prwatch::register(&w, "pr_opened", "dep", "o/p", 11, &"1".repeat(40))
            .unwrap();
        landing(
            &w,
            "pr_merged",
            json!({"repo": "o/p", "pr": 11, "task_id": "dep"}),
        );
        landing(
            &w,
            "landed_in_clone",
            json!({"task_id": "dep", "merge_commit": "m11", "base": "main", "base_head": "m11"}),
        );
        assert_eq!(
            clone_checks(&w).unwrap().len(),
            1,
            "the older record is not of it"
        );
        let o = Outcome {
            range: None,
            account: None,
            clones: vec![InClone {
                task: "dep".into(),
                merge: "m11".into(),
                branch: "main".into(),
                head: "m11".into(),
                pr: Some(("o/p".into(), 11)),
            }],
        };
        w.transaction(|w| record(w, 0, None, &o, "fake")).unwrap();
        assert!(clone_checks(&w).unwrap().is_empty(), "its own record");
        w.transaction(|w| record(w, 0, None, &o, "fake")).unwrap();
        assert_eq!(
            count(
                &w,
                "SELECT count(*) FROM events WHERE kind = 'landed_in_clone'",
                []
            )
            .unwrap(),
            2,
            "written once"
        );
        let settled = count(
            &w,
            "SELECT count(*) FROM events WHERE kind = 'ahead_settled'",
            [],
        )
        .unwrap();
        assert_eq!(settled, 1, "the wait settles");
    }

    /// A read that failed after it had seen Issue 1, a follow-up of 7, and 7 itself, both trusted
    /// by account 5, while account `in_force` is the recorded one: what is known of origins then.
    fn failed_read(in_force: i64) -> request_mark::Origins {
        let (_dir, w) = org();
        issue_authors::record_account(&w, in_force).unwrap();
        let id = range(
            &w,
            "secretary",
            Role::Secretary,
            &json!({"action": "propose", "project": "p", "issues": [1], "at_once": 1,
                    "budget_tasks": 1, "brief_head": "h"}),
        )
        .unwrap()["id"]
            .as_i64()
            .unwrap();
        let spec = Spec {
            id,
            slug: "p".into(),
            origin: None,
            listed: vec![1],
            takes: Takes::default(),
            follow_inside: false,
            dispatched: BTreeSet::new(),
            authors: None,
        };
        let issue = |n: i64, body: &str| {
            json!({"number": n, "title": "t", "body": body, "labels": [], "comments": [],
                   "createdAt": "2026-11-01T00:00:00Z", (TRUSTED_KEY): true})
        };
        let seen = Fetched {
            repo: "o/p".into(),
            open: vec![issue(1, "Follow-up of #7\n"), issue(7, "")],
            prs: Vec::new(),
            views: BTreeMap::new(),
            parents: BTreeSet::new(),
            authors: BTreeSet::from([5]),
        };
        let failed = read::Unread {
            why: "no answer".into(),
            fatal: false,
            seen: Some(Box::new(seen)),
        };
        let o = Outcome {
            range: Some((spec, Err(failed))),
            account: None,
            clones: Vec::new(),
        };
        w.transaction(|w| record(w, 0, None, &o, "fake")).unwrap();
        request_mark::recorded(w.conn()).unwrap()
    }

    /// Issue 2919: a read that failed keeps the origin a trusted text names, but no Issue it had
    /// seen counts as read by it, so the origin still holds its follow-up.
    #[test]
    fn a_failed_read_keeps_what_it_saw_named_and_counts_nothing_as_read() {
        let known = failed_read(5);
        assert_eq!(known.unread_in("o/p"), BTreeSet::from([7]));
    }

    /// Issue 2919: a failed read judged by accounts no longer in force records nothing.
    #[test]
    fn a_failed_read_judged_by_accounts_no_longer_in_force_records_nothing() {
        let known = failed_read(6);
        assert_eq!(known.unread_in("o/p"), BTreeSet::new());
        let named = request_mark::named("Follow-up of #7\n", "o/p");
        assert!(!known.knows("o/p", 1, &named));
    }

    /// Issue 2919: a request that does not exist yet is not taken for recorded, so an edit that
    /// names it asks who opened the Issue: it may be handed over before the edit is sent.
    #[test]
    fn a_request_that_does_not_exist_is_not_known() {
        let (_dir, w) = org();
        let known = request_mark::recorded(w.conn()).unwrap();
        let named = request_mark::named("Request: (makiba-request-1)\n", "o/p");
        assert!(!named.is_empty());
        assert!(!known.knows("o/p", 1, &named));
    }

    /// A run `task` of the project naming Issue 1, at work, with its pull request 7 registered.
    fn dependency(w: &StateWriter, task: &str) {
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            issue_refs: Some(&["p#1"]),
            ..Default::default()
        })
        .unwrap();
        event(
            w,
            "pr_opened",
            "secretary",
            Some(task),
            json!({"repo": "o/p", "pr": 7, "task_id": task}),
        )
        .unwrap();
    }

    fn landed_of(w: &StateWriter) -> Option<Vec<(i64, String, String)>> {
        landings(w.conn(), "p", Some("o/p"), "On top.\n\nDepends on #1\n")
            .unwrap()
            .map(|l| l.into_iter().map(|l| (l.issue, l.task, l.merge)).collect())
    }

    /// Issue 490, review round 1: a merge recorded without its commit (before Issue 284) holds
    /// the candidate, is checked in the clone by its pull request, and lands on the commit the
    /// clone check found.
    #[test]
    fn a_merge_recorded_without_its_commit_holds_until_the_clone_check_finds_it() {
        let (_dir, w) = org();
        dependency(&w, "d");
        event(
            &w,
            "pr_merged",
            "makibad",
            Some("d"),
            json!({"repo": "o/p", "pr": 7, "task_id": "d"}),
        )
        .unwrap();
        assert_eq!(
            landed_of(&w),
            None,
            "held while the clone check has not seen it"
        );
        let id = active_range(&w, None);
        let read = event(
            &w,
            "range_read",
            "makibad",
            None,
            json!({"range_id": id, "complete": true}),
        )
        .unwrap();
        w.conn()
            .execute(
                "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                   admitted) VALUES (?1, ?2, 0, 2, 'On top', 'On top.\n\nDepends on #1\n', 1)",
                params![id, read],
            )
            .unwrap();
        let checks = held_checks(&w).unwrap();
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].task, "d");
        assert_eq!(checks[0].merge, None);
        assert_eq!(checks[0].pr, Some(("o/p".to_string(), 7)));
        event(
            &w,
            "landed_in_clone",
            "makibad",
            Some("d"),
            json!({"task_id": "d", "merge_commit": "m1", "repo": "o/p", "pr": 7}),
        )
        .unwrap();
        assert_eq!(
            landed_of(&w),
            Some(vec![(1, "d".to_string(), "m1".to_string())])
        );
        assert!(held_checks(&w).unwrap().is_empty());
    }

    /// Issue 490, review round 1: a pull request read closed, then merged with no read of it
    /// open between, holds the candidate until its merge is in the clone.
    #[test]
    fn a_merge_read_after_a_closure_still_holds_until_it_is_in_the_clone() {
        let (_dir, w) = org();
        dependency(&w, "d");
        event(
            &w,
            "pr_closed",
            "makibad",
            Some("d"),
            json!({"repo": "o/p", "pr": 7, "task_id": "d"}),
        )
        .unwrap();
        assert_eq!(
            landed_of(&w),
            Some(vec![]),
            "a closed pull request holds nothing"
        );
        event(
            &w,
            "pr_merged",
            "makibad",
            Some("d"),
            json!({"repo": "o/p", "pr": 7, "task_id": "d", "merge_commit": "m2"}),
        )
        .unwrap();
        assert_eq!(landed_of(&w), None, "held while the clone does not hold m2");
        event(
            &w,
            "landed_in_clone",
            "makibad",
            Some("d"),
            json!({"task_id": "d", "merge_commit": "m2", "repo": "o/p", "pr": 7}),
        )
        .unwrap();
        assert_eq!(
            landed_of(&w),
            Some(vec![(1, "d".to_string(), "m2".to_string())])
        );
    }

    /// A run in review that returns to an older head of its current pull request takes the
    /// stage from that head's watch, not from a newer head's (Issue 357, diff review round 1).
    #[test]
    fn the_review_stage_is_that_of_the_current_head() {
        let (_dir, w) = org();
        w.conn()
            .execute(
                "INSERT INTO ranges (id, project_id, at_once, budget_tasks, brief_head, proposed_by)
                 VALUES (1, (SELECT id FROM projects WHERE slug = 'p'), 1, 9, 'h', 's')",
                [],
            )
            .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "r1-9",
            project_slug: "p",
            status: Some("review"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute("UPDATE runs SET range_id = 1 WHERE task_id = 'r1-9'", [])
            .unwrap();
        w.append_event(&NewEvent {
            kind: "belt_dispatched",
            actor: Some("makibad"),
            payload: Some(&json!({"range_id": 1, "issue": 9, "task_id": "r1-9"})),
            run_task_id: Some("r1-9"),
            ..Default::default()
        })
        .unwrap();
        let h1 = "1".repeat(40);
        let h2 = "2".repeat(40);
        let stage = || {
            let items = items(w.conn(), 1, &json!({}), &[]).unwrap();
            items[0]["stage"].clone()
        };
        super::super::prwatch::register(&w, "pr_opened", "r1-9", "o/p", 11, &h1).unwrap();
        super::super::prwatch::register(&w, "fix_pushed", "r1-9", "o/p", 11, &h2).unwrap();
        w.conn()
            .execute(
                "UPDATE pr_watches SET status = 'completed', conclusion = 'passed'
                 WHERE head_oid = ?1",
                [&h2],
            )
            .unwrap();
        assert_eq!(stage(), json!("to_land"));
        // Back to h1: its row is watched again, older than h2's passed one.
        super::super::prwatch::register(&w, "fix_pushed", "r1-9", "o/p", 11, &h1).unwrap();
        assert_eq!(stage(), json!("ci"));
        w.conn()
            .execute(
                "UPDATE pr_watches SET status = 'completed', conclusion = 'failed'
                 WHERE head_oid = ?1",
                [&h1],
            )
            .unwrap();
        assert_eq!(stage(), json!("ci"));
    }

    /// Two runs register one head of one pull request with the repository in another case, and
    /// the state holds two watch rows of it (written before `register` kept one row of a head
    /// whatever the case, Issue 584): while either still watches, both items are at `ci`, as
    /// `pull_requests[].ci` reads `running`, and once both finished the stage follows the result
    /// `ci` reads, the newest `ci_completed` (Issue 569, diff review rounds 1 to 3).
    #[test]
    fn a_watch_still_running_at_the_head_keeps_the_stage_at_ci() {
        let (_dir, w) = org();
        w.conn()
            .execute(
                "INSERT INTO ranges (id, project_id, at_once, budget_tasks, brief_head, proposed_by)
                 VALUES (1, (SELECT id FROM projects WHERE slug = 'p'), 2, 9, 'h', 's')",
                [],
            )
            .unwrap();
        for (task, issue) in [("r1-1", 1), ("r1-2", 2)] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                status: Some("review"),
                ..Default::default()
            })
            .unwrap();
            w.conn()
                .execute("UPDATE runs SET range_id = 1 WHERE task_id = ?1", [task])
                .unwrap();
            w.append_event(&NewEvent {
                kind: "belt_dispatched",
                actor: Some("makibad"),
                payload: Some(&json!({"range_id": 1, "issue": issue, "task_id": task})),
                run_task_id: Some(task),
                ..Default::default()
            })
            .unwrap();
        }
        let h = "6".repeat(40);
        super::super::prwatch::register(&w, "pr_opened", "r1-1", "o/p", 7, &h).unwrap();
        super::super::prwatch::register(&w, "pr_opened", "r1-2", "O/P", 7, &h).unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id)
                 VALUES ('O/P', 7, ?1, (SELECT id FROM runs WHERE task_id = 'r1-2'))",
                [&h],
            )
            .unwrap();
        let rows: i64 = w
            .conn()
            .query_row("SELECT count(*) FROM pr_watches WHERE pr = 7", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(rows, 2);
        let stages = || -> Vec<Value> {
            items(w.conn(), 1, &json!({}), &[])
                .unwrap()
                .iter()
                .map(|i| i["stage"].clone())
                .collect()
        };
        // A row finishes as the PR watch finishes it: its conclusion and `finished_at`, and the
        // `ci_completed` that `pull_requests[].ci` reads, in one go. Every finish here has the
        // same `finished_at` (diff review round 3: two finishes in one millisecond), so only
        // the order of the results can decide.
        let finish = |repo: &str, conclusion: &str| {
            w.conn()
                .execute(
                    "UPDATE pr_watches SET status = 'completed', conclusion = ?2,
                       finished_at = '2026-11-24T09:00:00.000Z' WHERE repo = ?1",
                    params![repo, conclusion],
                )
                .unwrap();
            w.append_event(&NewEvent {
                kind: "ci_completed",
                actor: Some("makibad"),
                payload: Some(&json!({"repo": repo, "pr": 7, "head_oid": h,
                                      "status": conclusion})),
                ..Default::default()
            })
            .unwrap();
        };
        // The newer row concludes passed while the older one still watches.
        finish("O/P", "passed");
        assert_eq!(stages(), vec![json!("ci"), json!("ci")]);
        // Then the older row fails: the result written last is the one shown.
        finish("o/p", "failed");
        assert_eq!(stages(), vec![json!("ci"), json!("ci")]);
        finish("o/p", "passed");
        assert_eq!(stages(), vec![json!("to_land"), json!("to_land")]);
        // The newer row fails last.
        finish("O/P", "failed");
        assert_eq!(stages(), vec![json!("ci"), json!("ci")]);
    }
}
