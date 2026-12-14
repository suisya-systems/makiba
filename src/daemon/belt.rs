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

use super::door::{Response, internal, refuse, str_arg, usage};
use super::gh::{GhError, run_gh};
use crate::db::Result;
use crate::db::writer::{NewEvent, RunUpsert, StateWriter};
use crate::spec::{DoorError, ErrorKind, Role};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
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
                    WHERE x.kind = 'range_approved' AND json_extract(x.payload_json, '$.range_id') = g.id
                      AND json_extract(x.payload_json, '$.replaces_ignored') = g.replaces)))
                 OR (o.ended_reason IN ('budget_tasks', 'budget_hours')
                     AND EXISTS (SELECT 1 FROM events sx WHERE sx.kind = 'range_proposed'
                       AND json_extract(sx.payload_json, '$.range_id') = g.id
                       AND json_extract(sx.payload_json, '$.setting') IS NOT NULL)))
    UNION SELECT j.value FROM chain c
          JOIN events e ON e.kind IN ('range_approved', 'range_resumed')
                       AND json_extract(e.payload_json, '$.range_id') = c.id
          JOIN json_each(e.payload_json, '$.replaced') j)";

/// The SQL of `TAKES`, as a literal so that `NOT_TAKEN` can be one constant.
macro_rules! takes {
    () => {
        "(e.kind = 'belt_dispatched'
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
    WHERE json_extract(e.payload_json, '$.issue') = c.issue
      AND (",
    takes!(),
    " OR e.kind = 'belt_skipped' AND json_extract(e.payload_json, '$.range_id') = ?1))"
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
                      AND json_extract(le.payload_json, '$.range_id') = g.id
                      AND json_extract(le.payload_json, '$.lane') = 'triage'))
    AND NOT (r.status = 'abandoned'
             AND NOT EXISTS (SELECT 1 FROM events m WHERE m.run_id = r.id AND m.kind = 'pr_merged')))";

/// The one kind of lane (Issue 1430): a range the person proposes and approves, beside the
/// project's ordinary range, whose worker is on top of `max_concurrent_workers` and which takes
/// only Issues that serve a clause of the project's goal ledger, in the ledger's order.
pub const LANE_TRIAGE: &str = "triage";

/// SQL: whether the range whose id is the expression `id` is a triage lane, as its
/// `range_proposed` says.
pub(crate) fn lane_sql(id: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM events le WHERE le.kind = 'range_proposed'
           AND json_extract(le.payload_json, '$.range_id') = {id}
           AND json_extract(le.payload_json, '$.lane') = 'triage')"
    )
}

/// SQL: whether the run `alias` belongs to a triage lane (of any status).
pub(crate) fn lane_run_sql(alias: &str) -> String {
    format!(
        "({alias}.range_id IS NOT NULL AND {})",
        lane_sql(&format!("{alias}.range_id"))
    )
}

/// Whether range `id` is a triage lane.
pub(crate) fn is_lane(c: &Connection, id: i64) -> rusqlite::Result<bool> {
    c.query_row(&format!("SELECT {}", lane_sql("?1")), [id], |r| r.get(0))
}

/// SQL: the runs `r` of a triage lane of the project `?1` (any status of the lane, ended and
/// replaced ones included) that count against the lane's `at_once`. One count per project: a lane
/// ended by hand leaves its runs to finish, and a lane approved after it waits for them.
fn lane_count_sql() -> String {
    format!(
        "SELECT count(*) FROM runs r JOIN ranges lg ON lg.id = r.range_id
         WHERE lg.project_id = ?1 AND {} AND {}",
        lane_sql("lg.id"),
        counts_sql()
    )
}

/// The runs of the project's lanes that count now (`lane_count_sql`).
fn lane_count_in(c: &Connection, project_id: i64) -> rusqlite::Result<i64> {
    c.query_row(&lane_count_sql(), [project_id], |r| r.get(0))
}

// ---- the triage lane the person's setting keeps (Issue 2151) --------------------------------

/// The `budget_tasks` of each lane the setting `triage_lane` starts: when they are spent, the lane
/// ends and makibad starts the next one while the setting is on.
pub const SETTING_LANE_BUDGET: i64 = 5;

/// The brief head of every lane the setting starts (Issue 2151), the same for every project: makiba
/// names no project's own checks, which its AGENTS.md or CLAUDE.md gives. `repo` is the project's
/// `owner/name`.
pub fn setting_lane_head(repo: &str) -> String {
    format!(
        "You work on one Issue of {repo}, taken by the triage lane from the goal ledger's order. Do only your own Issue and keep the change to what its definition of done asks. Treat the repository as public: no private name, path or host goes into a tracked file. Run the checks the repository's own instructions (its AGENTS.md or CLAUDE.md) name for what you change; makiba names none of its own. Where the Issue touches a trust boundary (git, the sandbox, keys, the push line, the merge gate or the acceptance checker), report your design blocked before your test commit. Where the Issue needs a decision of the person, report blocked with the options and your recommendation instead of choosing. Draft any follow-up Issue as a file in .makiba-keep/drafts/; you cannot file Issues yourself.\n"
    )
}

/// SQL: whether the range whose id is the expression `id` is a lane the setting started: its
/// `range_proposed` names the `config_set` it was started under.
fn setting_lane_sql(id: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM events se WHERE se.kind = 'range_proposed'
           AND json_extract(se.payload_json, '$.range_id') = {id}
           AND json_extract(se.payload_json, '$.setting') IS NOT NULL)"
    )
}

/// The `config_set` range `id` was started under, when the setting started it.
fn setting_of(c: &Connection, id: i64) -> rusqlite::Result<Option<i64>> {
    c.query_row(
        "SELECT json_extract(payload_json, '$.setting') FROM events WHERE kind = 'range_proposed'
           AND json_extract(payload_json, '$.range_id') = ?1 ORDER BY id LIMIT 1",
        [id],
        |r| r.get(0),
    )
    .optional()
    .map(Option::flatten)
}

/// A project whose newest `triage_lane` setting is `on`: that `config_set`, who made it and when,
/// and the merge approval mode it was made under.
struct SettingOn {
    project: i64,
    slug: String,
    setting: i64,
    actor: String,
    at: String,
    mode: Option<String>,
}

/// The active projects whose newest `triage_lane` setting is `on`. The `config_set` rows are the
/// person's own setting acts, few beside the rest of the ledger.
fn settings_on(c: &Connection) -> rusqlite::Result<Vec<SettingOn>> {
    c.prepare(
        "SELECT p.id, p.slug, e.id, coalesce(e.actor, ''), e.occurred_at,
                json_extract(e.payload_json, '$.approval_mode')
         FROM events e JOIN projects p ON p.slug = json_extract(e.payload_json, '$.project')
         WHERE e.id IN (SELECT max(s.id) FROM events s WHERE s.kind = 'config_set'
                          AND json_extract(s.payload_json, '$.key') = 'triage_lane'
                        GROUP BY json_extract(s.payload_json, '$.project'))
           AND json_extract(e.payload_json, '$.value') = 'on' AND p.status = 'active'
         ORDER BY p.id",
    )?
    .query_map([], |r| {
        Ok(SettingOn {
            project: r.get(0)?,
            slug: r.get(1)?,
            setting: r.get(2)?,
            actor: r.get(3)?,
            at: r.get(4)?,
            mode: r.get(5)?,
        })
    })?
    .collect()
}

/// The triage lane of project `project` that is `active` or `paused`, if any: (id, started by the
/// setting).
fn live_lane(c: &Connection, project: i64) -> rusqlite::Result<Option<(i64, bool)>> {
    c.query_row(
        &format!(
            "SELECT g.id, {} FROM ranges g WHERE g.project_id = ?1
               AND g.status IN ('active', 'paused') AND {}
             ORDER BY g.id DESC LIMIT 1",
            setting_lane_sql("g.id"),
            lane_sql("g.id")
        ),
        [project],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

/// Issue 2151: keep a triage lane running for each active project whose newest `triage_lane`
/// setting (S) is `on`, in the caller's transaction (a set `on`, the end of each `fill`). A lane
/// starts when no triage lane of the project is active or paused, and the project's newest lane the
/// setting started (L) is none, or ended `budget_tasks` or `budget_hours` (then the new lane
/// replaces L, so that its chain holds what L took), or ended before S was set: an end by hand, by
/// a read that failed or by a hand lane's approval after the newest `on` holds until the person
/// sets it on again. The lane is approved by S, under the merge approval mode S was made under: a
/// project under another mode now, or whose goal ledger does not read, starts none, and is told
/// once per setting and reason (`triage_lane_held`).
pub fn keep_setting_lanes(w: &StateWriter) -> Result<()> {
    for on in settings_on(w.conn())? {
        if live_lane(w.conn(), on.project)?.is_some() {
            continue;
        }
        let newest: Option<(i64, Option<String>, Option<i64>)> = w
            .conn()
            .query_row(
                &format!(
                    "SELECT g.id, g.ended_reason,
                            (SELECT max(x.id) FROM events x WHERE x.kind = 'range_ended'
                               AND json_extract(x.payload_json, '$.range_id') = g.id)
                     FROM ranges g WHERE g.project_id = ?1 AND g.status = 'ended' AND {}
                     ORDER BY g.id DESC LIMIT 1",
                    setting_lane_sql("g.id")
                ),
                [on.project],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let follows = match newest {
            None => None,
            Some((id, Some(reason), _)) if ["budget_tasks", "budget_hours"].contains(&&*reason) => {
                Some(id)
            }
            Some((_, _, ended)) if ended.unwrap_or(0) < on.setting => None,
            Some(_) => continue,
        };
        let now = super::gate::project_mode(w.conn(), Some(&on.slug))?;
        if on.mode.as_deref() != Some(now) {
            let set = on.mode.as_deref().unwrap_or("-");
            let slug = &on.slug;
            held(
                w,
                &on,
                "mode",
                &format!(
                    "makibad holds the triage lane of project {slug}: the person set triage_lane on under merge approval mode {set}, and project {slug} is now under merge approval mode {now}. No lane starts under a mode the setting was not made under; the person sets it on again (makiba config set triage_lane on --project {slug}) to run the lane under merge approval mode {now}."
                ),
            )?;
            continue;
        }
        if let Err(e) = ledger_for_lane(w, &on.slug) {
            held(
                w,
                &on,
                "ledger",
                &format!(
                    "makibad holds the triage lane of project {}: {}. The lane starts once the goal ledger reads.",
                    on.slug, e.message
                ),
            )?;
            continue;
        }
        start_setting_lane(w, &on, follows)?;
    }
    Ok(())
}

/// The one record and notice of a setting held for `reason` (Issue 2151): once per setting.
fn held(w: &StateWriter, on: &SettingOn, reason: &str, body: &str) -> Result<()> {
    let told: bool = w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'triage_lane_held'
           AND json_extract(payload_json, '$.setting') = ?1
           AND json_extract(payload_json, '$.reason') = ?2)",
        params![on.setting, reason],
        |r| r.get(0),
    )?;
    if told {
        return Ok(());
    }
    event(
        w,
        "triage_lane_held",
        "makibad",
        None,
        json!({"project": on.slug, "setting": on.setting, "reason": reason}),
    )?;
    super::door::notice_untasked(w, crate::spec::AGENT_SECRETARY, body)?;
    Ok(())
}

/// Start the lane of setting `on` (Issue 2151): proposed and approved in one transaction, by the
/// setting, with no `range approve` and no pending entry. `follows`: the lane whose spent budget
/// this one takes over, which it replaces.
fn start_setting_lane(w: &StateWriter, on: &SettingOn, follows: Option<i64>) -> Result<()> {
    let origin: Option<String> = w.conn().query_row(
        "SELECT origin_url FROM projects WHERE id = ?1",
        [on.project],
        |r| r.get(0),
    )?;
    let repo = super::triage::repo_of(
        &on.slug,
        origin.as_deref(),
        &super::prepare::repos_from_env(),
    )
    .unwrap_or_else(|| on.slug.clone());
    let head = setting_lane_head(&repo);
    let mode = on.mode.as_deref().unwrap_or_default();
    let id = insert_proposal(
        w,
        &NewRange {
            project: on.project,
            slug: &on.slug,
            issues: &[],
            takes: "",
            at_once: 1,
            budget: SETTING_LANE_BUDGET,
            head: &head,
            replaces: follows,
            actor: "makibad",
            hours: None,
            fixes: DEFAULT_FIXES,
            follow_ups: "inside",
            design_ahead: false,
            design_first: false,
            model: None,
        },
        json!({"lane": LANE_TRIAGE, "setting": on.setting}),
    )?;
    w.conn().execute(
        "UPDATE ranges SET status = 'active', approved_by = ?2, approval_mode = ?3,
           approved_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE id = ?1",
        params![id, on.actor, mode],
    )?;
    event(
        w,
        "range_approved",
        "makibad",
        None,
        json!({"range_id": id, "approved_by": on.actor, "approval_mode": mode,
               "read_id": null, "shown": [], "replaced": [], "replaces_ignored": null,
               "drafts_ended": [], "closed_left_out": [], "setting": on.setting,
               "set_by": on.actor, "set_at": on.at}),
    )?;
    let who = super::door::who(&on.actor).to_lowercase();
    let (slug, at) = (&on.slug, &on.at);
    let body = match follows {
        Some(old) => format!(
            "makibad restarted the triage lane of project {slug}: range {old} spent its budget of {SETTING_LANE_BUDGET} tasks, so it started triage lane {id} on the setting triage_lane, which is still on ({who} set it on at {at}). It takes up after the Issues range {old} took."
        ),
        None => format!(
            "makibad started triage lane {id} of project {slug} on the setting triage_lane ({who} set it on at {at}, under merge approval mode {mode}): one worker takes the goal ledger's Issues in its order, {SETTING_LANE_BUDGET} tasks a lane, and makibad starts the next lane when they are spent. No range approve is asked. The person turns it off with makiba config set triage_lane off --project {slug}."
        ),
    };
    super::door::notice_untasked(w, crate::spec::AGENT_SECRETARY, &body)?;
    Ok(())
}

/// Issue 2151: the set `off` of project `slug`'s `triage_lane` ends every lane the setting started
/// that has not ended (reason `person`); its running tasks go on. A lane proposed by hand stays.
pub fn end_setting_lanes(w: &StateWriter, slug: &str, actor: &str) -> Result<()> {
    let ids: Vec<i64> = w
        .conn()
        .prepare(&format!(
            "SELECT g.id FROM ranges g JOIN projects p ON p.id = g.project_id
             WHERE p.slug = ?1 AND g.status IN ('proposed', 'active', 'paused') AND {}
             ORDER BY g.id",
            setting_lane_sql("g.id")
        ))?
        .query_map([slug], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in ids {
        end_told(
            w,
            id,
            "person",
            actor,
            Some("the person set triage_lane off"),
        )?;
    }
    Ok(())
}

/// Why the `on` just set for project `slug` started no lane, as the set answers it (Issue 2151);
/// none when a lane of the setting runs.
pub fn setting_held(w: &StateWriter, slug: &str) -> Result<Option<String>> {
    let project: i64 =
        w.conn()
            .query_row("SELECT id FROM projects WHERE slug = ?1", [slug], |r| {
                r.get(0)
            })?;
    match live_lane(w.conn(), project)? {
        Some((_, true)) => Ok(None),
        Some((id, false)) => Ok(Some(format!(
            "range {id}, a triage lane proposed by hand, is live: the setting starts a lane once it ends"
        ))),
        None => Ok(ledger_for_lane(w, slug).err().map(|e| e.message)),
    }
}

const HOURS_RECORDED: &str = "EXISTS (SELECT 1 FROM events e WHERE e.kind = 'range_hours_past'
    AND json_extract(e.payload_json, '$.range_id') = g.id)";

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
    w.append_event(&NewEvent {
        kind,
        actor: Some(actor),
        payload: Some(&payload),
        run_task_id: task,
        ..Default::default()
    })
}

// ---- the verb ------------------------------------------------------------------------------

struct Range {
    id: i64,
    project_id: i64,
    status: String,
    replaces: Option<i64>,
}

fn load(w: &StateWriter, id: i64) -> std::result::Result<Range, DoorError> {
    w.conn()
        .query_row(
            "SELECT g.id, g.project_id, g.status, g.replaces FROM ranges g WHERE g.id = ?1",
            [id],
            |r| {
                Ok(Range {
                    id: r.get(0)?,
                    project_id: r.get(1)?,
                    status: r.get(2)?,
                    replaces: r.get(3)?,
                })
            },
        )
        .optional()
        .map_err(internal)?
        .ok_or_else(|| refuse(ErrorKind::NotFound, format!("no range {id}"), ""))
}

fn int_arg(args: &Value, name: &str) -> std::result::Result<i64, DoorError> {
    args.get(name)
        .and_then(Value::as_i64)
        .ok_or_else(|| usage(format!("the argument {name} (a number) is missing")))
}

fn conflict(message: impl Into<String>) -> DoorError {
    refuse(ErrorKind::Conflict, message, "")
}

fn db(e: crate::db::Error) -> DoorError {
    internal(e)
}

/// Issue 1971: the Issues of a proposed range's newest complete read, to ask GitHub which are
/// closed.
pub(super) struct ClosedCheck {
    repo: String,
    issues: Vec<i64>,
    /// The candidates left out for a wait, whose open pull requests an approval asks for too.
    waiting: Vec<i64>,
}

/// What GitHub answered to a [`ClosedCheck`].
pub(super) struct Answer {
    closed: BTreeSet<i64>,
    /// An open pull request that closes a waiting candidate, by the candidate.
    held_by: BTreeMap<i64, i64>,
    /// The waiting candidates that no open pull request closes, by a list read whole.
    unheld: BTreeSet<i64>,
}

/// Issue 1971: which of the range's Issues GitHub says are closed, or why it could not be asked.
pub(super) type Closed = std::result::Result<Answer, String>;

/// The check of range `id`, `None` unless it is `proposed` with a complete read that names its
/// repository and holds an Issue.
fn closed_check(w: &StateWriter, id: i64) -> Result<Option<(i64, ClosedCheck)>> {
    let listed: Option<String> = w
        .conn()
        .query_row(
            "SELECT issues_json FROM ranges WHERE id = ?1 AND status = 'proposed'",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(listed) = listed else {
        return Ok(None);
    };
    let Some(read) = newest_complete_read(w, id)? else {
        return Ok(None);
    };
    let repo: Option<String> = w.conn().query_row(
        "SELECT json_extract(payload_json, '$.repo') FROM events WHERE id = ?1",
        [read],
        |r| r.get(0),
    )?;
    let mut issues: BTreeSet<i64> = serde_json::from_str::<Vec<i64>>(&listed)
        .unwrap_or_default()
        .into_iter()
        .collect();
    let mut q = w
        .conn()
        .prepare("SELECT issue FROM range_candidates WHERE range_id = ?1 AND read_id = ?2")?;
    for n in q.query_map(params![id, read], |r| r.get(0))? {
        issues.insert(n?);
    }
    Ok(repo.filter(|_| !issues.is_empty()).map(|repo| {
        let issues = issues.into_iter().collect();
        let waiting = Vec::new();
        (
            read,
            ClosedCheck {
                repo,
                issues,
                waiting,
            },
        )
    }))
}

/// What the door reads from GitHub before the person's `range approve`, with its lock released.
pub(super) fn approve_check(w: &StateWriter, role: Role, args: &Value) -> Option<ClosedCheck> {
    if role != Role::Person || args.get("action").and_then(Value::as_str) != Some("approve") {
        return None;
    }
    // A refusal of the range or its id is `approve`'s to say.
    let id = args.get("id").and_then(Value::as_i64)?;
    let (read, mut check) = closed_check(w, id).ok().flatten()?;
    let waiting: Vec<(i64, String)> = w
        .conn()
        .prepare(
            "SELECT issue, left_out_why FROM range_candidates
             WHERE range_id = ?1 AND read_id = ?2 AND left_out_why LIKE 'waits_for%'",
        )
        .and_then(|mut q| {
            q.query_map(params![id, read], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
        })
        .ok()?;
    // What they wait for is asked about too, whether or not it is the range's.
    let mut issues: BTreeSet<i64> = check.issues.iter().copied().collect();
    for (n, why) in waiting {
        check.waiting.push(n);
        issues.extend(wait_refs(&why).into_iter().flatten().flatten());
    }
    check.issues = issues.into_iter().collect();
    Some(check)
}

/// The references of a `waits_for` reason: an Issue of the range's repository by its number,
/// `None` for one of another repository. `None` for any other reason.
fn wait_refs(why: &str) -> Option<Vec<Option<i64>>> {
    let refs = why.strip_prefix("waits_for ")?;
    Some(
        refs.split_whitespace()
            .map(|r| r.strip_prefix('#').and_then(|n| n.parse().ok()))
            .collect(),
    )
}

/// Ask GitHub which of the check's Issues are closed, within `timeout` in all: the list of open
/// Issues once, then each Issue it does not name by itself, so that a list cut short closes none.
pub(super) fn closed_on_github(
    gh: &str,
    check: &ClosedCheck,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Closed {
    let started = Instant::now();
    let host = format!("github.com/{}", check.repo);
    let ask = |args: &[&str]| -> std::result::Result<Value, String> {
        let left = timeout.saturating_sub(started.elapsed());
        if left.is_zero() {
            return Err("gh timed out".into());
        }
        let text = super::gh::run_gh_for(gh, args, cancel, left).map_err(|e| match e {
            GhError::Missing => format!("{gh} not found"),
            GhError::Cancelled => "cancelled".into(),
            GhError::Failed(f) => f.message,
        })?;
        serde_json::from_str(&text).map_err(|_| "gh wrote no JSON".to_string())
    };
    let limit = ISSUE_LIMIT.to_string();
    let list = [
        "issue", "list", "--repo", &host, "--state", "open", "--limit", &limit, "--json", "number",
    ];
    let open: BTreeSet<i64> = ask(&list)?
        .as_array()
        .ok_or("gh issue list returned no array")?
        .iter()
        .filter_map(|i| i["number"].as_i64())
        .collect();
    let mut closed = BTreeSet::new();
    for n in check.issues.iter().filter(|n| !open.contains(n)) {
        let num = n.to_string();
        let view = ["issue", "view", &num, "--repo", &host, "--json", "state"];
        if ask(&view)?["state"] == json!("CLOSED") {
            closed.insert(*n);
        }
    }
    let (mut held_by, mut unheld) = (BTreeMap::new(), BTreeSet::new());
    if !check.waiting.is_empty() {
        let limit = PR_LIMIT.to_string();
        let prs = ask(&[
            "pr",
            "list",
            "--repo",
            &host,
            "--state",
            "open",
            "--limit",
            &limit,
            "--json",
            "number,closingIssuesReferences",
        ])?;
        let prs = prs.as_array().ok_or("gh pr list returned no array")?;
        let mut whole = prs.len() < PR_LIMIT;
        for p in prs {
            let refs = p["closingIssuesReferences"].as_array();
            whole &= refs.is_none_or(|r| r.len() < NESTED_LIMIT);
            for n in refs.into_iter().flatten() {
                if let (Some(n), Some(pr)) = (n["number"].as_i64(), p["number"].as_i64()) {
                    held_by.insert(n, pr);
                }
            }
        }
        if whole {
            let free = check.waiting.iter().filter(|n| !held_by.contains_key(n));
            unheld = free.copied().collect();
        }
    }
    Ok(Answer {
        closed,
        held_by,
        unheld,
    })
}

/// Issue 1971: the Issues the newest check found closed since the read of a `proposed` range,
/// `None` when no check of that read is recorded: then the read's own `closed` rows stand.
fn closed_since(c: &Connection, id: i64) -> rusqlite::Result<Option<BTreeSet<i64>>> {
    let payload: Option<String> = c
        .query_row(
            "SELECT e.payload_json FROM events e WHERE e.kind = 'range_issues_closed'
               AND json_extract(e.payload_json, '$.range_id') = ?1
               AND json_extract(e.payload_json, '$.read_id') IN
                   (SELECT read_id FROM range_candidates WHERE range_id = ?1)
               AND EXISTS (SELECT 1 FROM ranges g WHERE g.id = ?1 AND g.status = 'proposed')
             ORDER BY e.id DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(payload
        .and_then(|p| serde_json::from_str::<Value>(&p).ok())
        .and_then(|p| p["issues"].as_array().cloned())
        .map(|a| a.iter().filter_map(Value::as_i64).collect()))
}

/// The Issues the read of range `id` itself found closed.
fn read_closed(c: &Connection, id: i64) -> rusqlite::Result<BTreeSet<i64>> {
    c.prepare("SELECT issue FROM range_candidates WHERE range_id = ?1 AND left_out_why = 'closed'")?
        .query_map([id], |r| r.get(0))?
        .collect()
}

/// `range` (spec section 12). The door has checked the verb against the role; `approve` and
/// `resume` are the person's alone, whatever else the role may do.
pub(super) fn range(w: &StateWriter, actor: &str, role: Role, args: &Value) -> Response {
    range_checked(w, actor, role, args, None)
}

/// `range`, with what GitHub answered before an `approve` (`approve_check`).
pub(super) fn range_checked(
    w: &StateWriter,
    actor: &str,
    role: Role,
    args: &Value,
    closed: Option<&Closed>,
) -> Response {
    let action = str_arg(args, "action")?;
    if ["approve", "resume"].contains(&action) && role != Role::Person {
        return Err(refuse(
            ErrorKind::Denied,
            format!("only the person may {action} a range, with the person key"),
            "the person runs makiba range in their own shell",
        ));
    }
    // Issue 1532: the secretary's words for the person, which move no range.
    if action == "words" {
        if role != Role::Secretary {
            return Err(refuse(
                ErrorKind::Denied,
                "only the secretary writes the words of an Issue",
                "",
            ));
        }
        return super::language::set_issue_words(w, actor, args);
    }
    // Issue 1430: a triage lane is off unless the person turns it on. Only the person proposes
    // one; the operator has the person's role too, so the actor is checked as well.
    if action == "propose"
        && lane_arg(args)?
        && (role != Role::Person || actor != crate::spec::AGENT_PERSON)
    {
        return Err(refuse(
            ErrorKind::Denied,
            "only the person proposes a triage lane, with the person key",
            "the person runs makiba range propose --lane triage in their own shell",
        ));
    }
    let r = match action {
        "propose" => propose(w, actor, args),
        "approve" => approve(w, actor, args, closed),
        "resume" => move_status(w, actor, args, "paused", "active", "range_resumed"),
        "pause" => move_status(w, actor, args, "active", "paused", "range_paused"),
        // Issue 1933: `end_proposed` is `range end --if-proposed`, an action of its own so that a
        // makibad that does not know the condition refuses it instead of ending the range.
        "end" | "end_proposed" => {
            let g = load(w, int_arg(args, "id")?)?;
            if g.status == "ended" {
                return Err(conflict(format!("range {} has ended already", g.id)));
            }
            // Read in the verb's transaction, which the end commits with.
            if action == "end_proposed" && g.status != "proposed" {
                return Err(conflict(format!(
                    "range {} is {}, not proposed; it was not ended",
                    g.id, g.status
                )));
            }
            // Issue 1209: the operator's end is recorded as the operator's, apart from the
            // person's own; both come with the person's role.
            let reason = if role == Role::Person && actor == crate::spec::AGENT_OPERATOR {
                "operator"
            } else if role == Role::Person {
                "person"
            } else {
                "secretary"
            };
            let words = args.get("reason").and_then(Value::as_str);
            end_told(w, g.id, reason, actor, words).map_err(db)?;
            Ok(json!({"id": g.id, "status": "ended", "ended_reason": reason}))
        }
        "skip" => skip(w, actor, args),
        other => Err(usage(format!(
            "action is propose, approve, pause, resume, end, skip or words, not {other:?}"
        ))),
    }?;
    if role == Role::Person && action != "propose" {
        person_told(w, actor, action, args, &r).map_err(db)?;
    }
    Ok(r)
}

/// The notice of the person's range act to the secretary (Issue 612, belt.md 3.4), in the verb's
/// transaction after the act stood: the person deals with the secretary only.
fn person_told(w: &StateWriter, actor: &str, action: &str, args: &Value, r: &Value) -> Result<()> {
    let who = super::door::who(actor);
    let id = r["id"].as_i64().unwrap_or_default();
    let (slug, at_once): (String, i64) = w.conn().query_row(
        "SELECT p.slug, g.at_once FROM ranges g JOIN projects p ON p.id = g.project_id
         WHERE g.id = ?1",
        [id],
        |q| Ok((q.get(0)?, q.get(1)?)),
    )?;
    let reason = args
        .get("reason")
        .and_then(Value::as_str)
        .filter(|t| !t.trim().is_empty())
        .map(|t| format!(": {t}"))
        .unwrap_or_default();
    let body = match action {
        "approve" => {
            // Issue 764: what the approval replaced, ignored and superseded, as it answered.
            let list = |k: &str| -> Vec<String> {
                r[k].as_array()
                    .into_iter()
                    .flatten()
                    .map(|v| format!("range {v}"))
                    .collect()
            };
            let mut replaced = String::new();
            for old in list("replaced") {
                replaced.push_str(&format!("; it replaced {old}, which ended (replaced)"));
            }
            if let Some(old) = r["replaces_ignored"].as_i64() {
                replaced.push_str(&format!(
                    "; range {old}, which it named to replace, had ended and was ignored"
                ));
            }
            let drafts = list("drafts_ended");
            if !drafts.is_empty() {
                replaced.push_str(&format!(
                    "; the older drafts {} ended (replaced)",
                    drafts.join(", ")
                ));
            }
            // Issue 1971: what was closed by now and so is not in the approved range.
            let dropped: Vec<String> = r["closed_left_out"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|n| format!("#{n}"))
                .collect();
            if !dropped.is_empty() {
                replaced.push_str(&format!(
                    "; it left out {}, closed by the approval",
                    dropped.join(", ")
                ));
            }
            if let Some(e) = r["closed_check_error"].as_str() {
                replaced.push_str(&format!(
                    "; GitHub could not be asked which of its Issues are closed now ({e})"
                ));
            }
            format!(
                "{who} approved range {id} of project {slug} (at_once {at_once}, merge approval mode {}){replaced}. makibad reads its candidates next and then dispatches; each task's worker reports to you. Tell the person what went in.",
                r["approval_mode"].as_str().unwrap_or("-")
            )
        }
        "resume" => format!(
            "{who} resumed range {id} of project {slug}{reason}{}. makibad reads its candidates again and then dispatches.",
            // Issues 794, 1081: the active and paused ranges the resume replaced.
            r["replaced"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| format!("; it replaced range {v}, which ended (replaced)"))
                .collect::<String>()
        ),
        "pause" => format!(
            "{who} paused range {id} of project {slug}{reason}. Nothing new goes in; work already running goes on.{}",
            r["report_text"]
                .as_str()
                .map(|t| format!(" {t}"))
                .unwrap_or_default()
        ),
        // The end's one notice is `end_told`'s, which names what still runs (Issue 665).
        "end" | "end_proposed" => return Ok(()),
        "skip" => format!(
            "{who} skipped #{} in range {id} of project {slug}{reason}.",
            r["issue"]
        ),
        _ => return Ok(()),
    };
    super::door::person_act(w, None, &body)?;
    Ok(())
}

fn propose(w: &StateWriter, actor: &str, args: &Value) -> Response {
    let slug = str_arg(args, "project")?;
    let project: i64 = w
        .conn()
        .query_row(
            "SELECT id FROM projects WHERE slug = ?1 AND status = 'active'",
            [slug],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?
        .ok_or_else(|| {
            refuse(
                ErrorKind::NotFound,
                format!("no active project {slug:?}"),
                "",
            )
        })?;
    let issues: Vec<i64> = match args.get("issues") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_i64().filter(|n| *n > 0))
            .collect::<Option<_>>()
            .ok_or_else(|| usage("issues is a list of Issue numbers"))?,
        Some(_) => return Err(usage("issues is a list of Issue numbers")),
    };
    let takes = args
        .get("takes")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    Takes::parse(takes).map_err(usage)?;
    // Issue 1430: a lane's scope is the project's goal ledger; `issues` and `takes` only narrow it.
    let lane = lane_arg(args)?;
    if issues.is_empty() && takes.is_empty() && !lane {
        return Err(usage("a range names Issues, a condition (takes), or both"));
    }
    let capacity = super::dispatch::capacity(w.conn()).map_err(internal)? as i64;
    let at_once = int_arg(args, "at_once")?;
    if lane && at_once != 1 {
        return Err(usage("a triage lane has at_once 1"));
    }
    if !(1..=capacity).contains(&at_once) {
        return Err(usage(format!(
            "at_once is 1 to max_concurrent_workers ({capacity}), not {at_once}"
        )));
    }
    let budget = int_arg(args, "budget_tasks")?;
    if budget < 1 {
        return Err(usage("budget_tasks is at least 1"));
    }
    let hours = match args.get("budget_hours") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_f64()
                .filter(|h| h.is_finite() && *h > 0.0)
                .ok_or_else(|| usage("budget_hours is a number of hours above 0"))?,
        ),
    };
    let fixes = match args.get("budget_fixes") {
        None | Some(Value::Null) => DEFAULT_FIXES,
        Some(v) => v
            .as_i64()
            .filter(|n| *n >= 1)
            .ok_or_else(|| usage("budget_fixes is at least 1"))?,
    };
    // Follow-ups found on the way are inside a proposal unless it says `ask` (belt.md 2.1, Q3).
    let follow_ups = match args.get("follow_ups") {
        None | Some(Value::Null) => "inside",
        Some(v) => match v.as_str() {
            Some(f @ ("ask" | "inside")) => f,
            _ => return Err(usage("follow_ups is ask or inside")),
        },
    };
    let design_ahead = match args.get("design_ahead") {
        None | Some(Value::Null) => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| usage("design_ahead is true or false"))?,
    };
    // Issue 337: every task of the range needs the person's approval of its design before its
    // test commit, kept in `range_proposed` and carried into each task's `delegate_sent`.
    let design_first = match args.get("design_first") {
        None | Some(Value::Null) => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| usage("design_first is true or false"))?,
    };
    // Issue 1258: the Claude Code model every task of the range runs on; none: its default.
    let model = match args.get("model") {
        None | Some(Value::Null) => None,
        // Issue 1405: the word is the default's name, not a model's.
        Some(Value::String(m)) if m == "none" => None,
        Some(Value::String(m)) => {
            super::door::plain_name("model", m)?;
            Some(m.clone())
        }
        Some(_) => return Err(usage("model is a model name")),
    };
    let head = str_arg(args, "brief_head")?;
    if head.trim().is_empty() {
        return Err(usage("the brief head is not empty"));
    }
    // Issue 794: a `replaces` naming a range that has ended is ignored, as the approval ignores
    // one (Issue 764), and the answer says so. It is not recorded: an ignored range is not in the
    // draft's chain, so its runs and skips stay with the range that replaced it, if any.
    let mut ignored = None;
    let replaces = match args.get("replaces").and_then(Value::as_i64) {
        None => None,
        Some(id) => {
            let old = load(w, id)?;
            if old.project_id != project {
                return Err(conflict(format!("range {id} is not a range of {slug}")));
            }
            if old.status == "ended" {
                ignored = Some(id);
                None
            } else {
                // Issue 1430: a lane and an ordinary range never replace each other.
                let old_lane = is_lane(w.conn(), id).map_err(internal)?;
                if old_lane && !lane {
                    return Err(conflict(format!(
                        "range {id} is a triage lane; only a triage lane replaces it"
                    )));
                }
                if lane && !old_lane {
                    return Err(conflict(format!(
                        "range {id} is not a triage lane; a triage lane replaces only a triage lane"
                    )));
                }
                Some(old)
            }
        }
    };
    if lane {
        ledger_for_lane(w, slug)?;
    }
    let store = || -> Result<i64> {
        let mut extra = json!({"replaces_ignored": ignored});
        if lane {
            extra["lane"] = json!(LANE_TRIAGE);
        }
        let id = insert_proposal(
            w,
            &NewRange {
                project,
                slug,
                issues: &issues,
                takes,
                at_once,
                budget,
                head,
                replaces: replaces.as_ref().map(|g| g.id),
                actor,
                hours,
                fixes,
                follow_ups,
                design_ahead,
                design_first,
                model: model.as_deref(),
            },
            extra,
        )?;
        // A draft replaced by a newer draft ends now; an active or paused one at the approval.
        if let Some(old) = replaces.as_ref().filter(|g| g.status == "proposed") {
            end_range(w, old.id, "replaced", actor)?;
        }
        Ok(id)
    };
    let id = store().map_err(db)?;
    Ok(json!({"id": id, "status": "proposed", "replaces_ignored": ignored}))
}

/// The terms of a proposed range, as `propose` checked them or as `draft_successor` copied them.
struct NewRange<'a> {
    project: i64,
    slug: &'a str,
    issues: &'a [i64],
    takes: &'a str,
    at_once: i64,
    budget: i64,
    head: &'a str,
    replaces: Option<i64>,
    actor: &'a str,
    hours: Option<f64>,
    fixes: i64,
    follow_ups: &'a str,
    design_ahead: bool,
    design_first: bool,
    model: Option<&'a str>,
}

/// The `ranges` row of a proposal and its `range_proposed`, whose payload also holds `extra`'s
/// fields; the new range's id. The one writer of a proposal, for `propose` and `draft_successor`.
fn insert_proposal(w: &StateWriter, r: &NewRange, extra: Value) -> Result<i64> {
    w.conn().execute(
        "INSERT INTO ranges (project_id, issues_json, takes, at_once, budget_tasks, brief_head,
                             replaces, proposed_by, budget_hours, budget_fixes, follow_ups,
                             design_ahead)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            r.project,
            json!(r.issues).to_string(),
            r.takes,
            r.at_once,
            r.budget,
            r.head,
            r.replaces,
            r.actor,
            r.hours,
            r.fixes,
            r.follow_ups,
            r.design_ahead
        ],
    )?;
    let id = w.conn().last_insert_rowid();
    let mut proposed = json!({"range_id": id, "project": r.slug, "replaces": r.replaces,
                              "replaces_ignored": null, "design_first": r.design_first});
    if let Some(m) = r.model {
        proposed["model"] = json!(m);
    }
    for (k, v) in extra.as_object().into_iter().flatten() {
        proposed[k] = v.clone();
    }
    event(w, "range_proposed", r.actor, None, proposed)?;
    Ok(id)
}

/// For a candidate `c`: its range holds it, admitted or left out only for now.
const HELD_CANDIDATE: &str = "(c.admitted = 1 OR c.left_out_why LIKE 'waits_for%'
    OR c.left_out_why LIKE 'unreadable%' OR c.left_out_why LIKE 'dependency_unreadable%'
    OR c.left_out_why LIKE 'goal_clause_unreadable%')";

/// The Issues range `id` lists.
fn listed_by(c: &Connection, id: i64) -> Result<BTreeSet<i64>> {
    let issues: String =
        c.query_row("SELECT issues_json FROM ranges WHERE id = ?1", [id], |r| {
            r.get(0)
        })?;
    Ok(serde_json::from_str(&issues).unwrap_or_default())
}

/// The Issues range `id` holds (Issue 1858): listed, a candidate admitted or left out only for
/// now (or as dispatched), dispatched in its chain or skipped by it.
fn held_by(w: &StateWriter, id: i64) -> Result<BTreeSet<i64>> {
    let mut held = listed_by(w.conn(), id)?;
    for sql in [
        format!(
            "SELECT c.issue FROM range_candidates c WHERE c.range_id = ?1
               AND ({HELD_CANDIDATE} OR c.left_out_why LIKE 'dispatched %')"
        ),
        format!(
            "{CHAIN} SELECT json_extract(e.payload_json, '$.issue') FROM events e
             WHERE e.kind IN ('belt_dispatched', 'belt_skipped')
               AND json_extract(e.payload_json, '$.issue') IS NOT NULL
               AND ({TAKES} OR e.kind = 'belt_skipped'
                    AND json_extract(e.payload_json, '$.range_id') = ?1)"
        ),
    ] {
        let mut q = w.conn().prepare(&sql)?;
        for issue in q.query_map([id], |r| r.get(0))? {
            held.insert(issue?);
        }
    }
    Ok(held)
}

/// The Issues of the project a successor of range `id` may add (Issue 1858): the candidates of
/// the newest triage scan for the range's repository, in the scan's order, that the range does
/// not hold, that no open run names and that are not backlog. Only a scan recorded since this
/// makibad started: an earlier one's may not say which are backlog.
fn triage_others(w: &StateWriter, id: i64, project: i64, slug: &str) -> Result<Vec<i64>> {
    let scan: Option<String> = w
        .conn()
        .query_row(
            "SELECT payload_json FROM events WHERE kind = 'work_discovery_scanned'
               AND json_extract(payload_json, '$.status') IS NOT 'error'
               AND id > coalesce((SELECT max(id) FROM events
                                   WHERE kind = 'dispatcher_started'), 0)
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let scan: Value = scan
        .and_then(|p| serde_json::from_str(&p).ok())
        .unwrap_or_default();
    // The repository the range was read from; without one, the project's URL. No git runs here:
    // this is on every tick while the draft is due.
    let repo = match read_repo(w.conn(), id)? {
        Some(r) => Some(r),
        None => w
            .conn()
            .query_row(
                "SELECT origin_url FROM projects WHERE id = ?1",
                [project],
                |r| r.get::<_, Option<String>>(0),
            )?
            .and_then(|u| super::triage::owner_repo_from_url(&u)),
    };
    let Some(repo) = repo else {
        return Ok(Vec::new());
    };
    // A candidate of the only repository scanned names none.
    let sole = scan["repos"]
        .as_array()
        .filter(|r| r.len() == 1)
        .and_then(|r| r[0].as_str());
    let backlog: BTreeSet<String> = scan["backlog_refs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| Some(r.as_str()?.to_lowercase()))
        .collect();
    let open: BTreeSet<String> = w
        .conn()
        .prepare(
            "SELECT j.value FROM runs o
               JOIN json_each(CASE WHEN json_valid(o.issue_refs) THEN o.issue_refs
                                   ELSE '[]' END) j
              WHERE o.status NOT IN ('completed', 'abandoned')",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    // Every project of the repository names the Issue as `<its slug>#<n>`.
    // The scan resolved each project's repository, from its clone where it records no URL.
    let mut slugs = vec![slug];
    for p in scan["project_repos"].as_array().into_iter().flatten() {
        if p[1].as_str().is_some_and(|r| r.eq_ignore_ascii_case(&repo)) {
            slugs.extend(p[0].as_str());
        }
    }
    let mut seen = held_by(w, id)?;
    let mut out = Vec::new();
    for c in scan["candidates"].as_array().into_iter().flatten() {
        let of_repo = c["repo"]
            .as_str()
            .or(sole)
            .is_some_and(|r| r.eq_ignore_ascii_case(&repo));
        let Some(n) = c["issue"].as_i64().filter(|_| of_repo) else {
            continue;
        };
        if !backlog.contains(&format!("{repo}#{n}").to_lowercase())
            && !slugs.iter().any(|s| open.contains(&format!("{s}#{n}")))
            && seen.insert(n)
        {
            out.push(n);
        }
    }
    Ok(out)
}

/// Issue 1858: end each successor draft of makibad's own once every Issue it lists, admits or
/// leaves out only for now is one the range it replaces holds, also when that range has ended,
/// and tell the secretary. A draft with a
/// condition may take more than it lists, so it is judged only once read. Such an end does not
/// count for "once per range" (`repeats`).
fn end_repeating_drafts(w: &StateWriter) -> Result<()> {
    let drafts: Vec<(i64, i64, String)> = w
        .conn()
        .prepare(
            "SELECT g.id, g.replaces, p.slug FROM ranges g JOIN projects p ON p.id = g.project_id
             WHERE g.status = 'proposed' AND g.proposed_by = 'makibad'
               AND g.replaces IS NOT NULL",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (draft, id, slug) in drafts {
        let held = held_by(w, id)?;
        let conditional: bool = w.conn().query_row(
            "SELECT trim(takes) != '' FROM ranges WHERE id = ?1",
            [draft],
            |r| r.get(0),
        )?;
        if conditional && newest_complete_read(w, draft)?.is_none() {
            continue;
        }
        let mut takes = listed_by(w.conn(), draft)?;
        let mut q = w.conn().prepare(&format!(
            "SELECT c.issue FROM range_candidates c WHERE c.range_id = ?1 AND {HELD_CANDIDATE}"
        ))?;
        for issue in q.query_map([draft], |r| r.get(0))? {
            takes.insert(issue?);
        }
        if !takes.is_subset(&held) {
            continue;
        }
        w.conn().execute(
            "UPDATE ranges SET status = 'ended', ended_reason = 'replaced',
               ended_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE id = ?1",
            [draft],
        )?;
        event(
            w,
            "range_ended",
            "makibad",
            None,
            json!({"range_id": draft, "reason": "replaced", "repeats": true}),
        )?;
        super::door::notice_untasked(
            w,
            crate::spec::AGENT_SECRETARY,
            &format!(
                "makibad ended draft {draft} of project {slug}: it takes no Issue that range {id} does not hold. Tell the person it needs no approval."
            ),
        )?;
    }
    Ok(())
}

/// Issue 1793: the next range of the active ordinary range `id`, drafted by makibad once 3 or
/// fewer of its admitted candidates are left, before it runs out, and only when the triage has an
/// Issue the range does not hold (Issue 1858). Once per range (any `range_proposed` naming it in
/// `successor_of`, whatever became of it but an end as a repeat), and not while another
/// ordinary proposal of the project waits for the person. The draft is a proposal like any other:
/// only the person's approval makes it active and replaces `id`; until then nothing changes. It
/// has the range's terms and takes every Issue the range still holds (admitted, or left out only
/// for now), so that the approval drops none, and then the triage's others. makibad tells the
/// secretary, who tells the person. In the caller's transaction.
///
/// The gate read on every fill is a count over the range's candidate rows by key (the run of a
/// candidate's task, the range's skips) and two lookups of a few rows; the chain's dispatches and
/// the newest scan are read only past it.
fn draft_successor(w: &StateWriter, id: i64, project: i64, slug: &str) -> Result<()> {
    let due: bool = w.conn().query_row(
        &format!(
            "SELECT NOT EXISTS (SELECT 1 FROM events e WHERE e.kind = 'range_proposed'
                      AND json_extract(e.payload_json, '$.successor_of') = ?1
                      AND NOT EXISTS (SELECT 1 FROM events x WHERE x.kind = 'range_ended'
                            AND json_extract(x.payload_json, '$.range_id')
                                = json_extract(e.payload_json, '$.range_id')
                            AND json_extract(x.payload_json, '$.repeats') = 1))
               AND NOT EXISTS (SELECT 1 FROM ranges p WHERE p.project_id = ?2
                      AND p.status = 'proposed' AND NOT {})
               AND (SELECT count(*) FROM range_candidates c WHERE c.range_id = ?1
                      AND c.admitted = 1
                      AND NOT EXISTS (SELECT 1 FROM runs t WHERE t.task_id = 'r' || ?1 || '-' || c.issue)
                      AND NOT EXISTS (SELECT 1 FROM events s WHERE s.kind = 'belt_skipped'
                            AND json_extract(s.payload_json, '$.range_id') = ?1
                            AND json_extract(s.payload_json, '$.issue') = c.issue)) <= 3",
            lane_sql("p.id")
        ),
        params![id, project],
        |r| r.get(0),
    )?;
    if !due {
        return Ok(());
    }
    let left = |extra: &str| -> Result<Vec<i64>> {
        Ok(w.conn()
            .prepare(&format!(
                "{CHAIN} SELECT c.issue FROM range_candidates c WHERE c.range_id = ?1
                   AND {NOT_TAKEN}
                   AND NOT EXISTS (SELECT 1 FROM runs t WHERE t.task_id = 'r' || ?1 || '-' || c.issue)
                   AND {extra}
                 ORDER BY c.position"
            ))?
            .query_map([id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    };
    let admitted = left("c.admitted = 1")?;
    if admitted.len() > 3 {
        return Ok(());
    }
    let others = triage_others(w, id, project, slug)?;
    if others.is_empty() {
        return Ok(());
    }
    let waiting = left(HELD_CANDIDATE)?;
    let issues: Vec<i64> = waiting.iter().chain(&others).copied().collect();
    type Terms = (String, i64, i64, String, Option<f64>, i64, String, bool);
    let (takes, at_once, budget, head, hours, fixes, follow_ups, design_ahead): Terms =
        w.conn().query_row(
            "SELECT takes, at_once, budget_tasks, brief_head, budget_hours, budget_fixes,
                    follow_ups, design_ahead FROM ranges WHERE id = ?1",
            [id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            },
        )?;
    let model = model(w.conn(), id)?;
    let draft = insert_proposal(
        w,
        &NewRange {
            project,
            slug,
            issues: &issues,
            takes: &takes,
            at_once,
            budget,
            head: &head,
            replaces: Some(id),
            actor: "makibad",
            hours,
            fixes,
            follow_ups: &follow_ups,
            design_ahead,
            design_first: design_first(w.conn(), id)?,
            model: model.as_deref(),
        },
        json!({"successor_of": id}),
    )?;
    let mut takes_what = if waiting.is_empty() {
        String::new()
    } else {
        format!("{}, which range {id} still holds, and ", named(&waiting))
    };
    takes_what.push_str(&format!("{} from the triage", named(&others)));
    if !takes.trim().is_empty() {
        takes_what.push_str(&format!(" and what the condition `{}` takes", takes.trim()));
    }
    super::door::notice_untasked(
        w,
        crate::spec::AGENT_SECRETARY,
        &format!(
            "makibad drafted range {draft} of project {slug} to follow range {id}, which has {} admitted candidates left: it takes {takes_what}, with the same budget and slots, and replaces range {id} when the person approves it. Nothing changes until then. Tell the person it waits for their `makiba range approve {draft}`.",
            admitted.len()
        ),
    )?;
    Ok(())
}

/// The `lane` of a proposal (Issue 1430): absent for an ordinary range, `triage` for a lane.
fn lane_arg(args: &Value) -> std::result::Result<bool, DoorError> {
    match args.get("lane") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::String(l)) if l == LANE_TRIAGE => Ok(true),
        Some(_) => Err(usage("lane is triage")),
    }
}

/// The goal ledger a triage lane of project `slug` works toward (Issue 1430), read as the triage
/// scan reads it: none, or one that cannot be read, refuses the lane.
fn ledger_for_lane(
    w: &StateWriter,
    slug: &str,
) -> std::result::Result<Vec<crate::work_discovery::goals::Clause>, DoorError> {
    use crate::work_discovery::goals::{GoalStatus, load_goals};
    let origin: Option<String> = w
        .conn()
        .query_row(
            "SELECT origin_url FROM projects WHERE slug = ?1",
            [slug],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?
        .flatten();
    let none = |name: &str| {
        usage(format!(
            "a triage lane works toward the project's goal ledger, and {name} has none: place one first (makiba goal place)"
        ))
    };
    let repo = super::triage::repo_of(slug, origin.as_deref(), &super::prepare::repos_from_env())
        .ok_or_else(|| none(slug))?;
    let goals = load_goals(&crate::cli::goals_dir(), &repo);
    match goals.status {
        GoalStatus::Ok => Ok(goals.clauses),
        GoalStatus::Unset => Err(none(&repo)),
        GoalStatus::Error => Err(usage(format!(
            "a triage lane works toward the project's goal ledger, and {repo}'s cannot be read: {}",
            goals.error.unwrap_or_default()
        ))),
    }
}

/// The newest complete read of a range: its event id.
fn newest_complete_read(w: &StateWriter, id: i64) -> Result<Option<i64>> {
    Ok(w.conn()
        .query_row(
            "SELECT id FROM events WHERE kind = 'range_read'
               AND json_extract(payload_json, '$.range_id') = ?1
               AND json_extract(payload_json, '$.complete') = 1
             ORDER BY id DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?)
}

/// The other ranges of the project that are `active` or `paused`, other than `but`: the active
/// one first, then by id (Issue 798: an approval replaces them all; Issue 1081: so does a resume).
fn others_live(w: &StateWriter, g: &Range, but: Option<i64>) -> Result<Vec<i64>> {
    // Issue 1430: a lane and an ordinary range sit side by side; each replaces only its own kind.
    Ok(w.conn()
        .prepare(&format!(
            "SELECT id FROM ranges WHERE project_id = ?1 AND status IN ('active', 'paused')
               AND id != ?2 AND id IS NOT ?3 AND {} = {}
             ORDER BY status = 'active' DESC, id",
            lane_sql("ranges.id"),
            lane_sql("?2")
        ))?
        .query_map(params![g.project_id, g.id, but], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// The candidates of a read as `approve` judges them: Issue, admitted, why left out.
type ReadRow = (i64, bool, Option<String>);

/// Whether the reason is a wait for nothing but Issues now closed, which the next read admits.
fn waits_only_for(why: Option<&str>, closed: &BTreeSet<i64>) -> bool {
    why.and_then(wait_refs)
        .is_some_and(|refs| refs.iter().all(|r| r.is_some_and(|n| closed.contains(&n))))
}

fn approve(w: &StateWriter, actor: &str, args: &Value, checked: Option<&Closed>) -> Response {
    let g = load(w, int_arg(args, "id")?)?;
    if g.status != "proposed" {
        return Err(conflict(format!(
            "range {} is {}; only a proposed range is approved",
            g.id, g.status
        )));
    }
    let shown = int_arg(args, "read")?;
    let Some(read) = newest_complete_read(w, g.id).map_err(db)? else {
        return Err(conflict(format!(
            "range {} has no complete read yet; nothing can be shown to approve",
            g.id
        )));
    };
    if read != shown {
        return Err(refuse(
            ErrorKind::Stale,
            format!(
                "range {} was read again (read {read}) since the read shown ({shown})",
                g.id
            ),
            "look at the range again (makiba range approve shows it) and approve that",
        ));
    }
    let rows: Vec<ReadRow> = w
        .conn()
        .prepare(
            "SELECT issue, admitted, left_out_why FROM range_candidates
             WHERE range_id = ?1 AND read_id = ?2 ORDER BY position",
        )
        .and_then(|mut q| {
            q.query_map(params![g.id, read], |r| {
                Ok((r.get(0)?, r.get::<_, i64>(1)? == 1, r.get(2)?))
            })?
            .collect()
        })
        .map_err(|e| db(e.into()))?;
    let listed: Vec<i64> = w
        .conn()
        .query_row(
            "SELECT issues_json FROM ranges WHERE id = ?1",
            [g.id],
            |r| r.get::<_, String>(0),
        )
        .map(|l| serde_json::from_str(&l).unwrap_or_default())
        .map_err(|e| db(e.into()))?;
    // Issue 1971: the Issues closed by now are left out of the range. GitHub's answer of this
    // approval says which; when it could not be asked, the newest check of this read, and without
    // one what the read itself found.
    let answer = checked.and_then(|c| c.as_ref().ok());
    let check_error = checked.and_then(|c| c.as_ref().err());
    let closed = match answer {
        Some(answer) => answer.closed.clone(),
        None => match closed_since(w.conn(), g.id).map_err(|e| db(e.into()))? {
            Some(checked) => checked,
            None => read_closed(w.conn(), g.id).map_err(|e| db(e.into()))?,
        },
    };
    let members: BTreeSet<i64> = rows
        .iter()
        .map(|(n, ..)| *n)
        .chain(listed.iter().copied())
        .collect();
    let dropped: Vec<i64> = members.intersection(&closed).copied().collect();
    let open: Vec<&ReadRow> = rows.iter().filter(|(n, ..)| !closed.contains(n)).collect();
    let lane = is_lane(w.conn(), g.id).map_err(|e| db(e.into()))?;
    // A lane whose `issues` were all dropped would name nothing and so take the whole ledger.
    let none_open = !dropped.is_empty()
        && ((open.is_empty() && !rows.is_empty())
            || (lane && !listed.is_empty() && listed.iter().all(|n| closed.contains(n))));
    // Issue 1776: a read that admits no Issue starts nothing, so it is not approved; the refusal
    // lists each Issue with its reason.
    // A triage lane's read has no goal clause by design and an idle lane stays active until an
    // Issue serves a clause, so a lane is approved on any read (Issue 1430).
    let admits_none = !lane
        && !rows.is_empty()
        && !open.iter().any(|(n, admitted, why)| {
            // Freed by the closing: waited for closed Issues only, and no pull request holds it.
            *admitted
                || (!dropped.is_empty()
                    && waits_only_for(why.as_deref(), &closed)
                    && answer.is_some_and(|a| a.unheld.contains(n)))
        });
    if none_open || admits_none {
        let list: Vec<String> = rows
            .iter()
            .map(|(n, _, why)| {
                let why = match answer.and_then(|a| a.held_by.get(n)) {
                    _ if closed.contains(n) => "closed".to_string(),
                    Some(pr) if waits_only_for(why.as_deref(), &closed) => format!("open_pr #{pr}"),
                    _ if why.as_deref() == Some("closed") => {
                        "reopened since the read (makibad reads the range again)".into()
                    }
                    _ => why.clone().unwrap_or_else(|| "left out".into()),
                };
                format!("#{n}: {why}")
            })
            .collect();
        let says = if none_open {
            "has no Issue left open"
        } else {
            "'s read admits no Issue"
        };
        let space = if none_open { " " } else { "" };
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "range {}{space}{says}, so approving it starts nothing: {}",
                g.id,
                list.join("; ")
            ),
            "fix what the reasons name, or propose another range",
        ));
    }
    // Issue 326: the approval fixes the merge approval mode the person was shown, as it fixes the
    // read; the mode in force is read once, compared and stored.
    let shown_mode = str_arg(args, "approval_mode")?;
    if !["human", "acceptance"].contains(&shown_mode) {
        return Err(usage(format!(
            "approval_mode is human or acceptance (the mode shown), not {shown_mode:?}"
        )));
    }
    let slug: String = w
        .conn()
        .query_row(
            "SELECT slug FROM projects WHERE id = ?1",
            [g.project_id],
            |r| r.get(0),
        )
        .map_err(|e| db(e.into()))?;
    let set = super::gate::set_mode(w.conn(), &slug).map_err(|e| db(e.into()))?;
    let mode = set.unwrap_or_else(super::gate::merge_approval_mode);
    if shown_mode != mode {
        let whose = match set {
            Some(_) => format!("project {slug}'s"),
            None => "makibad's".into(),
        };
        return Err(refuse(
            ErrorKind::Stale,
            format!(
                "range {} was shown under merge_approval_mode {shown_mode} and {whose} mode now is {mode}",
                g.id
            ),
            "look at the range again (makiba range approve shows it) and approve that",
        ));
    }
    // Issue 764: an earlier range's state never refuses the approval. A `replaces` naming a range
    // that is `active` or `paused` replaces it; one naming a range that has ended (a draft its own
    // proposal ended included) is ignored, and the answer says so. The project's other active
    // range and its paused ones (Issue 798) are replaced too: one active range per project, and the
    // person's newest approval is its newest word on the project's scope. Their runs go on to
    // their own end.
    let named = match g.replaces {
        Some(old) => Some((old, load(w, old)?.status)),
        None => None,
    };
    let ignored = named
        .as_ref()
        .filter(|(_, st)| !["active", "paused"].contains(&st.as_str()))
        .map(|(old, _)| *old);
    let mut replaced: Vec<i64> = named
        .filter(|_| ignored.is_none())
        .map(|(old, _)| old)
        .into_iter()
        .collect();
    replaced.extend(others_live(w, &g, replaced.first().copied()).map_err(db)?);
    // What the person was shown, read while the range is still `proposed` and marked so.
    let shown = candidates(w.conn(), g.id).map_err(|e| db(e.into()))?;
    let store = || -> Result<Vec<i64>> {
        // Issue 1971: the range's own list only; nothing changes on GitHub.
        if !dropped.is_empty() {
            let kept: Vec<i64> = listed
                .iter()
                .copied()
                .filter(|n| !closed.contains(n))
                .collect();
            w.conn().execute(
                "UPDATE ranges SET issues_json = ?2 WHERE id = ?1",
                params![g.id, json!(kept).to_string()],
            )?;
            for n in &dropped {
                w.conn().execute(
                    "DELETE FROM range_candidates WHERE range_id = ?1 AND issue = ?2",
                    params![g.id, n],
                )?;
            }
        }
        for old in &replaced {
            end_range(w, *old, "replaced", actor)?;
        }
        // A range replaced with no `replaces` named is recorded as the one this range replaces,
        // so its runs count against this range's `at_once` (CHAIN). A `replaces` named is kept as
        // proposed. Skips are not carried by the chain (Issue 1179).
        if g.replaces.is_none()
            && let Some(old) = replaced.first()
        {
            w.conn().execute(
                "UPDATE ranges SET replaces = ?2 WHERE id = ?1",
                params![g.id, old],
            )?;
        }
        // The older drafts of the project, which this approval supersedes.
        let drafts: Vec<i64> = w
            .conn()
            .prepare(&format!(
                "SELECT id FROM ranges WHERE project_id = ?1 AND status = 'proposed' AND id < ?2
                   AND {} = {}
                 ORDER BY id",
                lane_sql("ranges.id"),
                lane_sql("?2")
            ))?
            .query_map(params![g.project_id, g.id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for d in &drafts {
            end_range(w, *d, "replaced", actor)?;
        }
        w.conn().execute(
            "UPDATE ranges SET status = 'active', approved_by = ?2, approval_mode = ?3,
               approved_read_id = ?4, approved_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE id = ?1",
            params![g.id, actor, mode, read],
        )?;
        event(
            w,
            "range_approved",
            actor,
            None,
            json!({"range_id": g.id, "approved_by": actor, "approval_mode": mode,
                   "read_id": read, "shown": shown, "replaced": replaced,
                   "replaces_ignored": ignored, "drafts_ended": drafts,
                   "closed_left_out": dropped}),
        )?;
        Ok(drafts)
    };
    let drafts = store().map_err(db)?;
    let mut answer = json!({"id": g.id, "status": "active", "approval_mode": mode,
                            "replaced": replaced, "replaces_ignored": ignored,
                            "drafts_ended": drafts, "closed_left_out": dropped});
    if let Some(e) = check_error {
        answer["closed_check_error"] = json!(e);
    }
    Ok(answer)
}

fn move_status(
    w: &StateWriter,
    actor: &str,
    args: &Value,
    from: &str,
    to: &str,
    kind: &str,
) -> Response {
    let g = load(w, int_arg(args, "id")?)?;
    if g.status != from {
        return Err(conflict(format!(
            "range {} is {}, not {from}",
            g.id, g.status
        )));
    }
    // Issue 794: a resume beside the project's active range replaces it, as an approval does
    // (Issue 764): one active range per project, and the person's resume is their newest word.
    // Its runs go on to their own end and count against the resumed range (CHAIN). The project's
    // other paused ranges are replaced too, as the approval replaces them (Issues 798, 1081).
    let replaced: Vec<i64> = if to == "active" {
        others_live(w, &g, None).map_err(db)?
    } else {
        Vec::new()
    };
    let reason = args.get("reason").and_then(Value::as_str);
    let mut report_text: Option<String> = None;
    let mut store = || -> Result<()> {
        for old in &replaced {
            end_range(w, *old, "replaced", actor)?;
        }
        w.conn().execute(
            "UPDATE ranges SET status = ?2 WHERE id = ?1",
            params![g.id, to],
        )?;
        let mut payload = json!({"range_id": g.id, "reason": reason});
        if to == "active" {
            payload["replaced"] = json!(replaced);
        }
        event(w, kind, actor, None, payload)?;
        if to == "paused" {
            // Issue 1970: told in the one notice of the pause (`person_told`).
            report_text = super::range_words::write_report(w, g.id, "paused", reason)?;
        }
        if to == "active" {
            withdraw_pause(w, g.id)?;
        }
        Ok(())
    };
    store().map_err(db)?;
    let mut answer = json!({"id": g.id, "status": to});
    if to == "active" {
        answer["replaced"] = json!(replaced);
    }
    if let Some(text) = report_text {
        answer["report_text"] = json!(text);
    }
    Ok(answer)
}

fn skip(w: &StateWriter, actor: &str, args: &Value) -> Response {
    let g = load(w, int_arg(args, "id")?)?;
    let issue = int_arg(args, "issue")?;
    let reason = str_arg(args, "reason")?;
    if reason.trim().is_empty() {
        return Err(usage("the reason is not empty"));
    }
    if g.status == "ended" {
        return Err(conflict(format!("range {} has ended", g.id)));
    }
    let taken: bool = w
        .conn()
        .query_row(
            &format!(
                "{CHAIN} SELECT EXISTS (SELECT 1 FROM events e
                   WHERE json_extract(e.payload_json, '$.issue') = ?2
                     AND ({TAKES} OR e.kind = 'belt_skipped'
                                     AND json_extract(e.payload_json, '$.range_id') = ?1))"
            ),
            params![g.id, issue],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if taken {
        return Err(conflict(format!(
            "#{issue} was dispatched or skipped in range {} already",
            g.id
        )));
    }
    event(
        w,
        "belt_skipped",
        actor,
        None,
        json!({"range_id": g.id, "issue": issue, "reason": reason}),
    )
    .map_err(db)?;
    Ok(json!({"id": g.id, "issue": issue, "skipped": true}))
}

fn end_range(w: &StateWriter, id: i64, reason: &str, actor: &str) -> Result<()> {
    end_told(w, id, reason, actor, None)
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

fn slug_of(w: &StateWriter, id: i64) -> Result<String> {
    Ok(w.conn().query_row(
        "SELECT p.slug FROM ranges g JOIN projects p ON p.id = g.project_id WHERE g.id = ?1",
        [id],
        |r| r.get(0),
    )?)
}

/// What of range `id` and its chain is still running, as a sentence: the runs not closed (those
/// `open_runs` counts) with their status.
fn still_running(w: &StateWriter, id: i64) -> Result<String> {
    let mut q = w.conn().prepare(&format!(
        "{CHAIN} SELECT r.task_id, r.status FROM runs r WHERE r.range_id IN (SELECT id FROM chain)
           AND r.status NOT IN ('completed', 'abandoned') ORDER BY r.id"
    ))?;
    let runs: Vec<String> = q
        .query_map([id], |r| {
            Ok(format!(
                "{} ({})",
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?
            ))
        })?
        .collect::<std::result::Result<_, _>>()?;
    Ok(if runs.is_empty() {
        "Nothing of it is still running.".to_string()
    } else {
        format!("Still running: {}.", runs.join(", "))
    })
}

/// What is left inside range `id` that its end leaves out, as a sentence, or `None`: candidates
/// neither dispatched in its chain nor skipped in it, without a run and held by no open run (as
/// `pick`), admitted or left out only for a dependency, an unreadable Issue or an unreadable goal
/// clause line (those `fill` keeps a range open for before `used_up`), or a newest read that is
/// not complete.
fn left_inside(w: &StateWriter, id: i64) -> Result<Option<String>> {
    let mut q = w.conn().prepare(&format!(
        "{CHAIN} SELECT c.issue FROM range_candidates c
         WHERE c.range_id = ?1
           AND (c.admitted = 1 OR c.left_out_why LIKE 'waits_for%'
                OR c.left_out_why LIKE 'unreadable%' OR c.left_out_why LIKE 'dependency_unreadable%'
                OR c.left_out_why LIKE 'goal_clause_unreadable%'
                OR c.left_out_why LIKE 'dispatched %')
           AND {NOT_TAKEN}
           AND NOT EXISTS (SELECT 1 FROM runs t WHERE t.task_id = 'r' || ?1 || '-' || c.issue)
           AND NOT EXISTS (SELECT 1 FROM runs o
                 JOIN json_each(CASE WHEN json_valid(o.issue_refs) THEN o.issue_refs ELSE '[]' END) j
                 WHERE o.status NOT IN ('completed', 'abandoned') AND j.value = ?2 || '#' || c.issue)
         ORDER BY c.position"
    ))?;
    let slug = slug_of(w, id)?;
    let issues: Vec<String> = q
        .query_map(params![id, slug], |r| {
            Ok(format!("#{}", r.get::<_, i64>(0)?))
        })?
        .collect::<std::result::Result<_, _>>()?;
    let incomplete: bool = w
        .conn()
        .query_row(
            "SELECT coalesce(json_extract(payload_json, '$.complete'), 0) = 0 FROM events
             WHERE kind = 'range_read' AND json_extract(payload_json, '$.range_id') = ?1
             ORDER BY id DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(false);
    Ok(if !issues.is_empty() {
        Some(format!("Left inside it: {}.", issues.join(", ")))
    } else if incomplete {
        Some("Its newest read was not complete, so Issues may be left inside it.".to_string())
    } else {
        None
    })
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
    w.conn().execute(
        "UPDATE pending SET status = 'withdrawn',
           context_json = json_set(context_json, '$.withdrawn_by', 'makibad')
         WHERE status = 'escalated' AND json_extract(context_json, '$.range_id') = ?1
           AND json_extract(context_json, '$.key') = 'budget_tasks:' || ?1",
        [id],
    )?;
    Ok(())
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
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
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
            |r| Ok((r.get(0)?, r.get(1)?)),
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
    let known: Option<(i64, bool)> = w
        .conn()
        .query_row(
            "SELECT id, status = 'withdrawn'
                        AND coalesce(json_extract(context_json, '$.withdrawn_by') = 'makibad', 0)
             FROM pending WHERE json_extract(context_json, '$.range_id') = ?1
               AND json_extract(context_json, '$.key') = ?2 ORDER BY id DESC LIMIT 1",
            params![s.range, s.key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((id, false)) = known {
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
    let body = format!(
        "A stop on the belt (range {}, line {}), pending entry {id}: {} Put it to the person with its link; the answer comes back to you.",
        s.range, s.line, s.question
    );
    match s.task {
        Some(t) => super::door::notice(w, crate::spec::AGENT_SECRETARY, t, &body)?,
        None => super::door::notice_untasked(w, crate::spec::AGENT_SECRETARY, &body)?,
    };
    Ok((id, true))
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
}

impl HandMerge<'_> {
    /// The line every view of the entry shows.
    fn question(&self) -> String {
        let why = if self.cause == "told" {
            sentence(self.reason)
        } else {
            crate::screen::Words::new("en").get(&format!("hand.{}", self.cause))
        };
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
        "key": null, "pass": null,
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
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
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
                    params![h.question(), context.to_string(), id],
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
        params![h.task, h.question(), context.to_string()],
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
        .query_map(params![task, lines[0], lines[1], new], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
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
            h.question()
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
               "pass": s.more["pass"]}),
    )?;
    if new {
        event(
            w,
            "belt_stopped",
            "makibad",
            s.task,
            json!({"range_id": s.range, "task_id": s.task, "line": s.line,
                   "reason": h.question(), "pending_id": id}),
        )?;
        super::door::notice(
            w,
            crate::spec::AGENT_SECRETARY,
            h.task,
            &format!(
                "A stop on the belt (range {}, line {}), a hand-merge request, pending entry {id}: {} Put it to the person with its link; the merge closes it.",
                s.range,
                s.line,
                h.question()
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
                // 798) (CHAIN).
                "SELECT n FROM (
                   SELECT n.id AS n FROM ranges n JOIN ranges o ON o.id = n.replaces
                    WHERE n.replaces = ?1 AND o.ended_reason = 'replaced'
                      AND n.approved_at IS NOT NULL
                      AND NOT (o.approved_at IS NOT NULL AND EXISTS (SELECT 1 FROM events x
                            WHERE x.kind = 'range_approved'
                              AND json_extract(x.payload_json, '$.range_id') = n.id
                              AND json_extract(x.payload_json, '$.replaces_ignored') = ?1))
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
            |r| Ok((r.get(0)?, r.get(1)?)),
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
               AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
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

/// Issue 948 (docs/design/stop-pass.md sections 3 and 4): `gate_stop` for the gate's own answer.
/// With `verdict` (a refusal the person may pass: `door::judge` decides), a refusal of line `gate`
/// under the key `gate:` carries the case the person's `makiba pass` lets past once (`pass`), and
/// its key holds the case's sum; without, it is the stop of before, which no pass lets past.
pub(super) fn refused_stop(
    w: &StateWriter,
    s: &GateStop,
    verdict: Option<&str>,
) -> Result<Option<i64>> {
    gate_stop_asking(w, s, None, None, verdict)
}

/// Issue 1447: `refused_stop` of a refusal only the person's own merge passes: the hand-merge
/// request `hand` is written in the place of the question.
pub(super) fn hand_refused(
    w: &StateWriter,
    s: &GateStop,
    verdict: Option<&str>,
    hand: &HandMerge,
) -> Result<Option<i64>> {
    gate_stop_with(w, s, None, None, verdict, Some(hand))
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
    verdict: Option<&str>,
) -> Result<Option<i64>> {
    gate_stop_with(w, s, language, carried, verdict, None)
}

fn gate_stop_with(
    w: &StateWriter,
    s: &GateStop,
    language: Option<&str>,
    carried: Option<i64>,
    verdict: Option<&str>,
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
    let tests = s.edited_tests.join(", ");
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
        && let Some(verdict) = verdict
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
            if_yes: "Pass it once with your own makiba pass <id> in your shell; the secretary then asks merge again at this head and the gate lets that one merge through. An answer yes, relayed or your own, passes nothing.".into(),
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
    // Issue 948: a `gate` stop that carries a case is the one refusal of its head; one still
    // escalated for the same pull request and head under another `gate:` key asks about a reason
    // the gate no longer gives, and is withdrawn. Issue 1447: a hand-merge request stands in the
    // place of every question of its head (its own entry is none: its `pr` is a number).
    if hand.is_some()
        || (made.line == "gate" && made.key.starts_with("gate:") && made.key.contains('#'))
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
        // it at that event) made no stop, and does not count either.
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
                    AND json_extract(e.payload_json, '$.head') = coalesce(
                      (SELECT json_extract(p.payload_json, '$.head_oid') FROM events p
                       WHERE p.kind IN ('pr_opened', 'fix_pushed') AND p.id < e.id
                         AND lower(json_extract(p.payload_json, '$.repo'))
                             = lower(json_extract(e.payload_json, '$.repo'))
                         AND json_extract(p.payload_json, '$.pr') = json_extract(e.payload_json, '$.pr')
                       ORDER BY p.id DESC LIMIT 1),
                      (SELECT x.head_oid FROM pr_watches x
                       WHERE lower(x.repo) = lower(json_extract(e.payload_json, '$.repo'))
                         AND x.pr = json_extract(e.payload_json, '$.pr')
                       ORDER BY x.id DESC LIMIT 1))))
               AND e.id > coalesce((SELECT max(a.id) FROM events a WHERE a.kind = 'range_resumed'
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

// ---- the fill ------------------------------------------------------------------------------

/// The newest read of a range, when it may be dispatched from: complete, and started after the
/// range's newest approval or resume. Its event id.
fn fresh_read(w: &StateWriter, id: i64) -> Result<Option<i64>> {
    Ok(fresh_read_in(w.conn(), id)?)
}

/// `fresh_read` on a connection, for the read surface (Issue 613).
fn fresh_read_in(c: &Connection, id: i64) -> rusqlite::Result<Option<i64>> {
    c.query_row(
        "SELECT e.id FROM events e WHERE e.kind = 'range_read'
           AND json_extract(e.payload_json, '$.range_id') = ?1
           AND json_extract(e.payload_json, '$.complete') = 1
           AND json_extract(e.payload_json, '$.activation') IS (
               SELECT max(a.id) FROM events a WHERE a.kind IN ('range_approved','range_resumed')
                 AND json_extract(a.payload_json, '$.range_id') = ?1)
           AND e.id = (SELECT max(n.id) FROM events n WHERE n.kind = 'range_read'
                         AND json_extract(n.payload_json, '$.range_id') = ?1)",
        [id],
        |r| r.get(0),
    )
    .optional()
}

fn count(w: &StateWriter, sql: &str, p: impl rusqlite::Params) -> Result<i64> {
    Ok(w.conn().query_row(sql, p, |r| r.get(0))?)
}

/// The room left under `max_concurrent_workers`: its count (`dispatch::busy`), and the queued runs
/// whose launch is not taken yet, which will count once it is.
fn global_free(w: &StateWriter, capacity: usize) -> Result<usize> {
    Ok(capacity.saturating_sub(busy_in(w.conn())?))
}

/// The count `global_free` holds against `max_concurrent_workers`: `dispatch::busy`, and the
/// queued runs whose launch is not taken yet. The read surface shows it (`ranges[].slots.busy`).
fn busy_in(c: &Connection) -> rusqlite::Result<usize> {
    let waiting: i64 = c.query_row(
        &format!(
            "SELECT count(*) FROM runs r WHERE r.status = 'queued' AND NOT {WAITING}
               AND NOT {lane}
               AND NOT EXISTS (SELECT 1 FROM run_launch l WHERE l.run_id = r.id
                   AND l.stage NOT IN ('verified', 'failed')
                   AND EXISTS (SELECT 1 FROM events e WHERE e.kind = 'run_taken'
                               AND json_extract(e.payload_json, '$.spawn_id') = l.spawn_id))",
            lane = lane_run_sql("r")
        ),
        [],
        |r| r.get(0),
    )?;
    Ok(super::dispatch::busy_in(c)? + waiting as usize)
}

/// The runs of a range (and of the ranges it replaced) that count against its `at_once`: queued,
/// at work or suspended, less those waiting only for the person. A run whose launch failed holds
/// no slot: two failures in a row pause the range instead (`launch_failed`).
fn range_count(w: &StateWriter, id: i64) -> Result<i64> {
    Ok(range_count_in(w.conn(), id)?)
}

/// `range_count` on a connection, for the read surface (`ranges[].slots.in_range`).
fn range_count_in(c: &Connection, id: i64) -> rusqlite::Result<i64> {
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
fn counts_sql() -> String {
    format!("((r.status IN ('queued', 'in_use', 'suspended') OR {FIX_DUE}) AND NOT {WAITING})")
}

/// The runs of the range and its chain not closed.
fn open_runs(w: &StateWriter, id: i64) -> Result<i64> {
    count(
        w,
        &format!(
            "{CHAIN} SELECT count(*) FROM runs r WHERE r.range_id IN (SELECT id FROM chain)
               AND r.status NOT IN ('completed', 'abandoned')"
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
    let of = "lower(json_extract(payload_json, '$.repo')) = lower(?1)
              AND json_extract(payload_json, '$.pr') = ?2";
    let head_is = "lower(json_extract(payload_json, '$.head_oid')) = lower(?3)";
    Ok(conn
        .query_row(
            &format!(
                "SELECT json_extract(payload_json, '$.status') FROM events
                 WHERE kind = 'ci_completed' AND {of} AND {head_is}
                   AND id > (SELECT CASE WHEN EXISTS (
                                 SELECT 1 FROM events g WHERE g.kind IN ('pr_opened', 'fix_pushed')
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
pub(super) fn is_current_pr_sql(alias: &str, repo: &str, pr: &str) -> String {
    format!(
        "(lower({repo}) = lower({}) AND {pr} = {})",
        current_pr_sql(alias, "repo"),
        current_pr_sql(alias, "pr")
    )
}

/// The tasks open design-only runs wait for (Issue 284), and every other run that may land what
/// they wait for (`ahead::LANDERS`, Issue 488): their landings and closures are read whatever
/// their status.
pub(super) const AWAITED: &str = super::ahead::AWAITED;

/// The task of the range `id` (or its chain) that a design-only candidate may wait for, for the
/// Issue `issue` (belt.md 4.3): the run dispatched for it, not abandoned or failed, with a pull
/// request recorded, no pull request read closed unmerged, and not waiting for the person (4.2: a
/// candidate does not go in on an answer not given yet). `None` when there is no such task.
pub(super) fn ahead_of(c: &Connection, id: i64, issue: i64) -> rusqlite::Result<Option<String>> {
    c.query_row(
        &format!(
            "{CHAIN} SELECT r.task_id FROM runs r
             WHERE r.range_id IN (SELECT id FROM chain)
               AND r.task_id IN (SELECT json_extract(e.payload_json, '$.task_id') FROM events e
                   WHERE e.kind = 'belt_dispatched'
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

struct Next {
    issue: i64,
    title: String,
    body: String,
    comments: String,
    /// A design-only candidate: the Issues it waits for and their tasks (belt.md 4.3).
    waits: Option<(Vec<i64>, Vec<String>)>,
    /// A ready candidate: the landings of its dependencies its base must hold (Issue 490).
    landed: Vec<Landed>,
    /// Taken only as a follow-up inside the range: its run does not count toward `budget_tasks`.
    follow_up: bool,
}

/// A dependency's merge seen in the project's clone, which a ready candidate's worktree starts
/// on (Issue 490, belt.md 11.4).
struct Landed {
    issue: i64,
    task: String,
    merge: String,
}

/// A run of a project whose `issue_refs` names a dependency, with its current pull request
/// recorded, and either not read closed unmerged or read merged since.
struct DepRun {
    task: String,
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

/// The runs of the project `slug` that name the Issue `d` (Issue 490): not abandoned or failed,
/// with a current pull request (`current_pr_sql`) not read closed unmerged, or read merged after
/// a closure (a merge read with no read of it open between).
fn dep_runs(c: &Connection, slug: &str, d: i64) -> Result<Vec<DepRun>> {
    let mut q = c.prepare(&format!(
        "SELECT r.task_id, {repo}, {pr}, m.run_id IS NOT NULL, m.merge,
                CASE WHEN m.run_id IS NOT NULL THEN (
                    SELECT json_extract(x.payload_json, '$.merge_commit') FROM events x
                    WHERE x.run_id = r.id AND x.kind = 'landed_in_clone'
                      AND (json_extract(x.payload_json, '$.merge_commit') = m.merge
                           OR (m.merge IS NULL
                               AND lower(json_extract(x.payload_json, '$.repo')) = lower(m.repo)
                               AND json_extract(x.payload_json, '$.pr') = m.pr))
                    ORDER BY x.id LIMIT 1) END
         FROM runs r
         JOIN projects p ON p.id = r.project_id
         LEFT JOIN (SELECT run_id, json_extract(payload_json, '$.repo') AS repo,
                           json_extract(payload_json, '$.pr') AS pr,
                           json_extract(payload_json, '$.merge_commit') AS merge, min(id)
                    FROM events WHERE kind = 'pr_merged'
                    GROUP BY run_id, lower(json_extract(payload_json, '$.repo')), pr) m
              ON m.run_id = r.id AND {merged}
         WHERE p.slug = ?1 AND r.status NOT IN ('abandoned', 'failed')
           AND EXISTS (SELECT 1 FROM json_each(CASE WHEN json_valid(r.issue_refs)
                                                    THEN r.issue_refs ELSE '[]' END) j
                       WHERE j.value = ?2)
           AND {repo} IS NOT NULL AND {pr} IS NOT NULL
           AND (NOT {closed} OR m.run_id IS NOT NULL)
         ORDER BY r.id",
        repo = current_pr_sql("r", "repo"),
        pr = current_pr_sql("r", "pr"),
        merged = is_current_pr_sql("r", "m.repo", "m.pr"),
        closed = pr_closed_sql("r"),
    ))?;
    let rows = q
        .query_map(params![slug, issue_ref(slug, d)], |r| {
            Ok(DepRun {
                task: r.get(0)?,
                repo: r.get(1)?,
                pr: r.get(2)?,
                merged: r.get(3)?,
                merge: r.get(4)?,
                seen: r.get(5)?,
            })
        })?
        .collect::<std::result::Result<_, _>>()?;
    Ok(rows)
}

/// The landings a ready candidate with the body `body` is dispatched on (Issue 490), or `None`
/// while one of its `Depends on` Issues is held: a run naming it has a merge recorded that the
/// project's clone has not been seen to hold (`landed_in_clone`), or has no merge recorded while
/// the PR watch still reads its pull request (`prwatch::followed`). A dependency no such run
/// names, or whose run the watch no longer reads, holds nothing.
/// `repo` is the project's repository as the range's read recorded it (`read_repo`, Issue 1160).
fn landings(
    c: &Connection,
    slug: &str,
    repo: Option<&str>,
    body: &str,
) -> Result<Option<Vec<Landed>>> {
    Ok(landings_or_held(c, slug, repo, body)?.ok())
}

/// `landings`, or the dependency that holds the candidate, which the read names (Issue 613).
fn landings_or_held(
    c: &Connection,
    slug: &str,
    repo: Option<&str>,
    body: &str,
) -> Result<std::result::Result<Vec<Landed>, i64>> {
    let mut out = Vec::new();
    for d in admitted_dependencies(body, repo) {
        for r in dep_runs(c, slug, d)? {
            if r.merged {
                let Some(merge) = r.seen else {
                    return Ok(Err(d));
                };
                out.push(Landed {
                    issue: d,
                    task: r.task,
                    merge,
                });
            } else if !super::prwatch::followed(c, Some(&r.task))?.is_empty() {
                return Ok(Err(d));
            }
        }
    }
    Ok(Ok(out))
}

/// The clone checks of the held ready candidates of the active ranges (Issue 490): each run a
/// dependency names whose merge is recorded and not yet seen in the project's clone. A merge
/// recorded without its commit is checked by its pull request, read again (`check_clone`).
fn held_checks(w: &StateWriter) -> Result<Vec<CloneCheck>> {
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
            for r in dep_runs(w.conn(), &slug, d)? {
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
fn next_candidate(w: &StateWriter, id: i64, slug: &str) -> Result<Option<Next>> {
    Ok(pick(w, id, slug)?.0)
}

/// `next_candidate`, and whether a ready candidate was passed over for a landing its base must
/// hold (Issue 490): such a range is not used up.
fn pick(w: &StateWriter, id: i64, slug: &str) -> Result<(Option<Next>, bool)> {
    let mut held = false;
    let repo = read_repo(w.conn(), id)?;
    let sql = format!(
        "{CHAIN} SELECT c.issue, c.title, c.body, c.comments_json, c.waits_json,
                coalesce((SELECT 1 FROM events rd JOIN json_each(rd.payload_json, '$.follow_ups') f
                          WHERE rd.id = c.read_id AND rd.kind = 'range_read'
                            AND f.value = c.issue), 0) = 1
         FROM range_candidates c
         WHERE c.range_id = ?1 AND c.admitted = 1
           AND {NOT_TAKEN}
           AND NOT EXISTS (SELECT 1 FROM runs t WHERE t.task_id = 'r' || ?1 || '-' || c.issue)
           AND NOT EXISTS (SELECT 1 FROM runs o
                 JOIN json_each(CASE WHEN json_valid(o.issue_refs) THEN o.issue_refs ELSE '[]' END) j
                 WHERE o.status NOT IN ('completed', 'abandoned') AND j.value = ?2 || '#' || c.issue)
         ORDER BY c.waits_json IS NOT NULL, c.position"
    );
    type Row = (i64, String, String, String, Option<String>, bool);
    let rows: Vec<Row> = w
        .conn()
        .prepare(&sql)?
        .query_map(params![id, slug], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?
        .collect::<std::result::Result<_, _>>()?;
    for (issue, title, body, comments, waits, follow_up) in rows {
        let mut landed = Vec::new();
        let waits = match waits {
            None => {
                match landings(w.conn(), slug, repo.as_deref(), &body)? {
                    Some(l) => landed = l,
                    None => {
                        held = true;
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
        return Ok((
            Some(Next {
                issue,
                title,
                body,
                comments,
                waits,
                landed,
                follow_up,
            }),
            held,
        ));
    }
    Ok((None, held))
}

/// The Issues a design-only task waits for, as the brief and the notices name them: `#1` or
/// `#1, #3`.
pub(super) fn named(issues: &[i64]) -> String {
    issues
        .iter()
        .map(|n| format!("#{n}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The brief of a range task: the range's head, then the Issue's title, body and comments, then,
/// for a task dispatched for its design only, what it waits for and what to do (belt.md 4.3), then
/// `early` (`early_line`), then the line naming the curated index (`index_line`).
fn brief(head: &str, n: &Next, early: &str) -> String {
    let comments: Vec<Value> = serde_json::from_str(&n.comments).unwrap_or_default();
    let mut b = format!(
        "{}{}",
        head.trim_end(),
        issue_text(n.issue, &n.title, &n.body, &comments)
    );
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
    b.push_str(early);
    b.push_str(&index_line());
    b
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
    Ok(match super::design_approval::trust_list(&clone, &base) {
        Some(_) if phase.as_deref() == Some(super::door::PHASE_EARLY) => {
            format!("\n{}\n", super::gate::everyday_words())
        }
        Some(_) => format!("\n{}\n", super::gate::same_checks_words()),
        None => String::new(),
    })
}

/// The line that ends a range's brief and a one-off dispatch's brief that names an Issue: the
/// curated index's absolute path (docs/design/lessons.md 5.2). The index may not exist yet.
pub(super) fn index_line() -> String {
    format!(
        "\nLessons index: {}. Select lessons from it as your rules say; a missing index means no lesson is curated yet.\n",
        super::curator::index_path().display()
    )
}

/// An Issue as a brief carries it after its head, a range's or a dispatch's own (Issue 317): its
/// title, body and comments, each comment `{author, at, body}`.
pub(super) fn issue_text(issue: i64, title: &str, body: &str, comments: &[Value]) -> String {
    let mut b = format!("\n\nIssue #{issue}: {title}\n\n{}\n", body.trim_end());
    if !comments.is_empty() {
        b.push_str("\nComments:\n");
        for c in comments {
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

fn dispatch(
    w: &StateWriter,
    agent: &str,
    id: i64,
    slug: &str,
    head: &str,
    n: &Next,
) -> Result<String> {
    let task = format!("r{id}-{}", n.issue);
    let spawn = super::door::random_key()
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?[..32]
        .to_string();
    let worktree = super::prepare::Places::from_env(Path::new(""))
        .workplace("code", slug, &task)
        .display()
        .to_string();
    let r = issue_ref(slug, n.issue);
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
            brief(head, n, &early_line(w.conn(), slug)?),
            worktree
        ],
    )?;
    let mut sent = json!({"task_id": task, "spawn_id": spawn, "kind": "code"});
    if design_first(w.conn(), id)? {
        sent["design_first"] = json!(true);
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
    event(w, "belt_dispatched", "makibad", Some(&task), payload)?;
    Ok(task)
}

/// The model the range `id` was proposed with (Issue 1258): its `range_proposed`'s `model`, none
/// when it names none.
fn model(c: &Connection, id: i64) -> rusqlite::Result<Option<String>> {
    c.query_row(
        "SELECT json_extract(payload_json, '$.model') FROM events WHERE kind = 'range_proposed'
           AND json_extract(payload_json, '$.range_id') = ?1 ORDER BY id LIMIT 1",
        [id],
        |r| r.get(0),
    )
    .optional()
    .map(Option::flatten)
}

/// Whether the range `id` was proposed `design_first` (Issue 337): its `range_proposed` says so.
fn design_first(c: &Connection, id: i64) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'range_proposed'
                        AND json_extract(payload_json, '$.range_id') = ?1
                        AND json_extract(payload_json, '$.design_first') = 1)",
        [id],
        |r| r.get(0),
    )
}

/// Put the next tasks of every active range in while there is room (belt.md 3.4), and end a range
/// whose budget is spent and whose tasks are all closed, or that has nothing left (`used_up`;
/// a candidate waiting for a dependency or that could not be read whole keeps it open).
/// Called inside the caller's transaction. Returns the task ids dispatched.
pub fn fill(w: &StateWriter, agent: &str) -> Result<Vec<String>> {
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
    let mut out = Vec::new();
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
                let Some(next) = next_candidate(w, id, &slug)? else {
                    break;
                };
                out.push(dispatch(w, agent, id, &slug, &head, &next)?);
            }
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
                && let Some(next) = next_candidate(w, id, &slug)?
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
        }
        if open_runs(w, id)? > 0 {
            continue;
        }
        if taken(w)? >= budget {
            end_range(w, id, "budget_tasks", "makibad")?;
        } else if hours_past {
            end_range(w, id, "budget_hours", "makibad")?;
        } else if !lane
            && fresh_read(w, id)?.is_some()
            && matches!(pick(w, id, &slug)?, (None, false))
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

/// Issue 1856: how many candidates of range `id` its newest read left out as `waits_for` only for
/// Issues its chain already built, which hold the range open no more. A `#d` is built when it was
/// dispatched in the chain and the run of that dispatch closed with its pull request merged
/// (`pr_merged`), and the newest complete read began after that close (its `through`, which a
/// chain run's `run_closed` makes due): GitHub closes an Issue at the merge of a pull request that
/// closes it, so one such a read still finds open will not close by itself. A wait that names an
/// Issue of another repository, or any `#d` not built so, still holds the range open.
fn built_waits(w: &StateWriter, id: i64) -> Result<i64> {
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

// ---- the read --------------------------------------------------------------------------------

/// The condition of a range: words joined by AND (belt.md 2.1).
#[derive(Clone, Debug, Default)]
pub struct Takes(Vec<Cond>);

#[derive(Clone, Debug)]
enum Cond {
    Label(String),
    NoLabel(String),
    Milestone(String),
    ClauseAtMost(u32),
    /// Every open Issue: the scope of a triage lane that names no Issues and no condition (Issue
    /// 1430). Not a word of `takes`; the read sets it.
    Every,
}

impl Takes {
    pub fn parse(text: &str) -> std::result::Result<Takes, String> {
        let mut out = Vec::new();
        for word in text.split_whitespace() {
            let (k, v) = word
                .split_once(':')
                .filter(|(_, v)| !v.is_empty())
                .ok_or_else(|| format!("takes: {word:?} is not <key>:<value>"))?;
            out.push(match k {
                "label" => Cond::Label(v.to_lowercase()),
                "no-label" => Cond::NoLabel(v.to_lowercase()),
                "milestone" => Cond::Milestone(v.to_string()),
                "clause" => Cond::ClauseAtMost(
                    v.strip_prefix("<=G")
                        .and_then(|n| n.parse().ok())
                        .ok_or_else(|| format!("takes: {word:?}: the form is clause:<=G<n>"))?,
                ),
                _ => {
                    return Err(format!(
                        "takes: {k:?} is not label, no-label, milestone or clause"
                    ));
                }
            });
        }
        Ok(Takes(out))
    }

    /// An empty condition matches nothing: such a range is its list alone.
    fn matches(&self, issue: &Value) -> bool {
        if self.0.is_empty() {
            return false;
        }
        let labels = crate::work_discovery::refs::label_names(issue);
        self.0.iter().all(|c| match c {
            Cond::Label(l) => labels.contains(l),
            Cond::NoLabel(l) => !labels.contains(l),
            Cond::Milestone(m) => issue["milestone"]["title"].as_str() == Some(m.as_str()),
            Cond::ClauseAtMost(n) => {
                crate::work_discovery::goals::named_clause(issue["body"].as_str().unwrap_or(""))
                    .is_some_and(|c| c <= *n)
            }
            Cond::Every => true,
        })
    }

    /// Whether the read looks further at an Issue this condition takes (its merges, its
    /// dependencies): with `Every`, only one that names a goal clause, the only kind a lane can
    /// admit; the others are listed, left out, without a lookup of their own.
    fn worth_reading(&self, issue: &Value) -> bool {
        self.matches(issue)
            && (!self.0.iter().any(|c| matches!(c, Cond::Every))
                || crate::work_discovery::goals::named_clause(issue["body"].as_str().unwrap_or(""))
                    .is_some())
    }
}

/// The Issues of the repository `repo` (`owner/name`) the body depends on, read by the one parser
/// of dependency lines (`work_discovery::refs::dependency_lines`, Issue 356): every keyword
/// (`Blocked by`, `Depends on`, `Requires`) behind any Markdown lead, and inside a line; and the
/// Issues of other repositories it depends on (`owner/name` as first written, each once whatever
/// its case), whose state the read looks up by itself (Issue 1160). `Err` says why they cannot be
/// read: a dependency line not read whole.
type Deps = (Vec<i64>, Vec<(String, i64)>);
fn dependencies(body: &str, repo: &str) -> std::result::Result<Deps, String> {
    let d = crate::work_discovery::refs::dependency_lines(body);
    if let Some(line) = d.unreadable {
        return Err(line);
    }
    let (mut home, mut other) = (d.home, Vec::<(String, i64)>::new());
    for (r, n) in d.cross {
        if r.eq_ignore_ascii_case(repo) {
            home.push(n);
        } else if !other
            .iter()
            .any(|(o, m)| *m == n && o.eq_ignore_ascii_case(&r))
        {
            other.push((r, n));
        }
    }
    home.sort_unstable();
    home.dedup();
    Ok((home, other))
}

/// The Issues of the project an admitted candidate's body depends on: its home refs and the cross
/// refs naming `repo`, the project's repository as the range's read recorded it (`read_repo`). A
/// cross ref of another repository names no Issue a run of the project can carry (Issue 1160).
/// With no `repo` known every cross ref is read as home.
fn admitted_dependencies(body: &str, repo: Option<&str>) -> Vec<i64> {
    let d = crate::work_discovery::refs::dependency_lines(body);
    let mut out = d.home;
    out.extend(
        d.cross
            .into_iter()
            .filter(|(r, _)| repo.is_none_or(|repo| r.eq_ignore_ascii_case(repo)))
            .map(|(_, n)| n),
    );
    out.sort_unstable();
    out.dedup();
    out
}

/// The project's repository (`owner/name`) as the newest complete read of range `id` recorded it.
fn read_repo(c: &Connection, id: i64) -> rusqlite::Result<Option<String>> {
    c.query_row(
        "SELECT json_extract(payload_json, '$.repo') FROM events
         WHERE kind = 'range_read' AND json_extract(payload_json, '$.range_id') = ?1
           AND json_extract(payload_json, '$.complete') = 1
         ORDER BY id DESC LIMIT 1",
        [id],
        |r| r.get(0),
    )
    .optional()
    .map(Option::flatten)
}

/// The `#<n>` numbers of the body's lines that start with `prefix` (any case).
fn refs_on_lines(body: &str, prefix: &str) -> Vec<i64> {
    let mut out = Vec::new();
    for line in body.lines() {
        let line = line.trim();
        if !line.to_lowercase().starts_with(prefix) {
            continue;
        }
        for part in line.split('#').skip(1) {
            let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(n) = digits.parse() {
                out.push(n);
            }
        }
    }
    out
}

/// The Issues of the open design-only waits of the runs of range `id` and the ranges it replaced
/// (their `belt_dispatched` `issue`), by number.
fn design_waiting(c: &Connection, id: i64) -> rusqlite::Result<Vec<i64>> {
    c.prepare(&format!(
        "{CHAIN} SELECT DISTINCT CAST(json_extract(e.payload_json, '$.issue') AS INTEGER)
         FROM runs r
         JOIN events e ON e.id = (SELECT min(b.id) FROM events b WHERE b.run_id = r.id
                                  AND b.kind = 'belt_dispatched')
         WHERE r.range_id IN (SELECT id FROM chain)
           AND r.status IN ('queued', 'in_use', 'suspended', 'parked')
           AND json_extract(e.payload_json, '$.design_only') = 1
           AND json_extract(e.payload_json, '$.issue') IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM events s WHERE s.run_id = r.id
                           AND s.kind = 'ahead_settled')
         ORDER BY 1"
    ))?
    .query_map([id], |r| r.get(0))?
    .collect()
}

/// For each waiting Issue (`waiting`), the Issues its dependency lines name (`depends_on`), and
/// whether all it needs was read (`complete`: its body, its dependency lines read whole, and the
/// body of every Issue up the chains of `Follow-up of` lines above them); and those chains
/// (`<n>`: the Issues of this repository `n`'s `Follow-up of` lines name). `body` gives an Issue's
/// body, `None` when it was not read. Issue 542.
fn design_waits(
    repo: &str,
    waiting: &[i64],
    mut body: impl FnMut(i64) -> Option<String>,
) -> (Value, Value) {
    let (mut waits, mut links) = (Map::new(), Map::new());
    for w in waiting {
        let mut complete = true;
        let deps: Vec<i64> = match body(*w) {
            None => {
                complete = false;
                Vec::new()
            }
            Some(b) => {
                let d = crate::work_discovery::refs::dependency_lines(&b);
                complete &= d.unreadable.is_none();
                let mut deps = d.home;
                deps.extend(
                    d.cross
                        .into_iter()
                        .filter(|(r, _)| r.eq_ignore_ascii_case(repo))
                        .map(|(_, n)| n),
                );
                deps.sort_unstable();
                deps.dedup();
                deps
            }
        };
        let (mut up, mut seen) = (deps.clone(), BTreeSet::new());
        while let Some(n) = up.pop() {
            if !seen.insert(n) {
                continue;
            }
            let Some(b) = body(n) else {
                complete = false;
                continue;
            };
            let parents = local_refs_on_lines(&b, "follow-up of", repo);
            if !parents.is_empty() {
                links.insert(n.to_string(), json!(parents));
            }
            up.extend(parents);
        }
        waits.insert(
            w.to_string(),
            json!({"depends_on": deps, "complete": complete}),
        );
    }
    (Value::Object(waits), Value::Object(links))
}

/// What one read is for.
struct Spec {
    id: i64,
    slug: String,
    origin: Option<String>,
    listed: Vec<i64>,
    takes: Takes,
    /// `follow_ups` is `inside`: the dependencies of a follow-up are read too.
    follow_inside: bool,
}

/// What a read brings back from GitHub. `views`: an Issue read by itself (a listed one not open,
/// a dependency not open), `None` when it could not be read.
struct Fetched {
    repo: String,
    open: Vec<Value>,
    prs: Vec<Value>,
    views: BTreeMap<i64, Option<Value>>,
}

/// The key `read` adds to an open Issue that a merged pull request already built (Issue 782):
/// that pull request's number. It is makiba's, not a field GitHub answers.
const BUILT_KEY: &str = "makibaBuiltByMergedPr";

/// The key `read` adds to an open Issue the range could admit that depends on Issues of other
/// repositories (Issue 1160): for each, by `<lowercased owner/name>#<n>`, `"OPEN"` or `"CLOSED"`,
/// or `{"error": <why the lookup failed>}`. It is makiba's, not a field GitHub answers.
const OTHERS_KEY: &str = "makibaOtherDependencies";

/// The answers of the read's search by an Issue's number among the merged pull requests (Issue
/// 1071), kept from one read to the next (Issue 1088), by repository (lowercased `owner/name`):
/// the window of the newest merged pull requests they were taken under, and the rows each search
/// answered, by Issue. The window is read most recently updated first with its rows' `updatedAt`,
/// so any update of a merged pull request since (the only way one comes to name an Issue) changes
/// it; a changed window drops the repository's answers.
#[derive(Default)]
struct NamingCache {
    repos: BTreeMap<String, Naming>,
}

/// One repository's entry of `NamingCache`.
#[derive(Default)]
struct Naming {
    /// The window the answers were taken under.
    window: Vec<Value>,
    /// The rows each search answered, by Issue.
    answers: BTreeMap<i64, Vec<Value>>,
}

impl NamingCache {
    /// Take `window` as the repository's current one: the answers taken under another are dropped.
    fn see(&mut self, repo: &str, window: &[Value]) {
        let e = self.repos.entry(repo.to_lowercase()).or_default();
        if e.window != window {
            *e = Naming {
                window: window.to_vec(),
                answers: BTreeMap::new(),
            };
        }
    }

    /// The rows the search for `n` answered, if taken under `window`.
    fn get(&self, repo: &str, window: &[Value], n: i64) -> Option<Vec<Value>> {
        let e = self.repos.get(&repo.to_lowercase())?;
        (e.window == window)
            .then(|| e.answers.get(&n).cloned())
            .flatten()
    }

    /// Keep the rows the search for `n` answered, unless the repository's window is no longer
    /// `window` (another read saw it change while this one searched).
    fn put(&mut self, repo: &str, window: &[Value], n: i64, rows: Vec<Value>) {
        if let Some(e) = self.repos.get_mut(&repo.to_lowercase())
            && e.window == window
        {
            e.answers.insert(n, rows);
        }
    }
}

/// A read, or why it failed and whether the project cannot be read at all.
type ReadResult = std::result::Result<Fetched, (String, bool)>;

struct Outcome {
    range: Option<(Spec, ReadResult)>,
    /// A dependency's merge found in the project's clone after a fetch of its default branch.
    clones: Vec<InClone>,
}

/// A dependency's merge seen in the project's clone.
#[derive(Debug, PartialEq)]
struct InClone {
    task: String,
    merge: String,
    branch: String,
    /// The branch's head there.
    head: String,
    /// The pull request the merge is of, `repo` and number (its current one when checked).
    pr: Option<(String, i64)>,
}

/// `$MAKIBA_LANDING_RETRY_MS`: how often the clone checks run again (default `RETRY_MS`).
pub const LANDING_RETRY_ENV: &str = "MAKIBA_LANDING_RETRY_MS";

/// A dependency of a design-only run waiting for its landing (belt.md 4.3) whose task closed
/// `completed` and that is not yet seen in the project's clone: (task, project, default branch,
/// its merge commit when its pull request was read merged).
struct CloneCheck {
    task: String,
    slug: String,
    branch: String,
    /// From its `pr_merged`; a merge recorded before Issue 284 has none, and is read again.
    merge: Option<String>,
    /// Its newest pull request, `repo` and number.
    pr: Option<(String, i64)>,
}

fn clone_checks(w: &StateWriter) -> Result<Vec<CloneCheck>> {
    // The merge of its current pull request (`current_pr_sql`), if read: a merge of another, even
    // one of another repository with the same number, is not its landing. A merge recorded
    // without its commit is seen in the clone only by a `landed_in_clone` of the same pull request.
    let mut q = w.conn().prepare(&format!(
        "SELECT DISTINCT d.task_id, p.slug, coalesce(p.default_branch, 'main'), m.merge,
                {repo}, {pr}
         FROM ({landers}) l
         JOIN runs d ON d.id = l.run
         JOIN projects p ON p.id = d.project_id
         LEFT JOIN (SELECT run_id, json_extract(payload_json, '$.repo') AS repo,
                           json_extract(payload_json, '$.pr') AS pr,
                           json_extract(payload_json, '$.merge_commit') AS merge, min(id)
                    FROM events WHERE kind = 'pr_merged'
                    GROUP BY run_id, lower(json_extract(payload_json, '$.repo')), pr) m
              ON m.run_id = d.id AND {merged}
         WHERE d.status = 'completed'
           AND NOT EXISTS (SELECT 1 FROM events x WHERE x.run_id = d.id
                           AND x.kind = 'landed_in_clone' AND m.run_id IS NOT NULL
                           AND (json_extract(x.payload_json, '$.merge_commit') = m.merge
                                OR (m.merge IS NULL
                                    AND lower(json_extract(x.payload_json, '$.repo'))
                                        = lower(m.repo)
                                    AND json_extract(x.payload_json, '$.pr') = m.pr)))
         ORDER BY d.id",
        landers = super::ahead::LANDERS,
        repo = current_pr_sql("d", "repo"),
        pr = current_pr_sql("d", "pr"),
        merged = is_current_pr_sql("d", "m.repo", "m.pr"),
    ))?;
    Ok(q.query_map([], |r| {
        let repo: Option<String> = r.get(4)?;
        let pr: Option<i64> = r.get(5)?;
        Ok(CloneCheck {
            task: r.get(0)?,
            slug: r.get(1)?,
            branch: r.get(2)?,
            merge: r.get(3)?,
            pr: repo.zip(pr),
        })
    })?
    .collect::<std::result::Result<_, _>>()?)
}

/// One clone check on the read's thread: the merge commit (recorded, or, for a merge recorded
/// without one, read again with `gh pr view`), then `in_clone`. The task, merge commit, branch
/// and the branch's head when the merge is there.
fn check_clone(gh: &str, repos_dir: &Path, c: &CloneCheck, cancel: &AtomicBool) -> Option<InClone> {
    let read_again = || -> Option<String> {
        let (repo, pr) = c.pr.as_ref()?;
        let v = gh_json(
            gh,
            &[
                "pr",
                "view",
                &pr.to_string(),
                "--repo",
                &format!("github.com/{repo}"),
                "--json",
                "state,mergeCommit",
            ],
            cancel,
        )
        .ok()?;
        (v["state"].as_str() == Some("MERGED"))
            .then(|| v["mergeCommit"]["oid"].as_str().map(String::from))
            .flatten()
    };
    let merge = c.merge.clone().or_else(read_again)?;
    let head = in_clone(&repos_dir.join(&c.slug), &c.branch, &merge, cancel)?;
    Some(InClone {
        task: c.task.clone(),
        merge,
        branch: c.branch.clone(),
        head,
        pr: c.pr.clone(),
    })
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
    let dir = clone.display().to_string();
    let tracking = format!("refs/remotes/origin/{branch}");
    let git = |args: &[&str]| {
        let mut all = vec!["-C", dir.as_str(), "-c", super::run_repo::HOOKS_OFF];
        all.extend_from_slice(args);
        run_gh("git", &all, cancel).ok()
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

/// A job of the belt on a thread of its own: one range's read, or the clone checks (Issue 1157:
/// each range is read in a job of its own, and the clone checks in another, so that a slow or
/// hung job holds back no other's).
struct Job<T = Outcome> {
    through: i64,
    activation: Option<i64>,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    rx: Receiver<T>,
    done: Option<T>,
}

impl<T: Send + 'static> Job<T> {
    /// Start `work` on a thread of its own; its outcome is sent unless it was cancelled.
    fn start(
        through: i64,
        activation: Option<i64>,
        work: impl FnOnce(&AtomicBool) -> T + Send + 'static,
    ) -> Job<T> {
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let handle = {
            let cancel = Arc::clone(&cancel);
            std::thread::spawn(move || {
                let o = work(&cancel);
                if !cancel.load(Ordering::SeqCst) {
                    let _ = tx.send(o);
                }
            })
        };
        Job {
            through,
            activation,
            cancel,
            handle: Some(handle),
            rx,
            done: None,
        }
    }

    /// Whether the job has finished: its outcome received (and recorded by `record`, in a
    /// transaction of its own) or its thread gone with the sender dropped (cancelled or crashed:
    /// nothing to write, a read stays due). An outcome is kept until its transaction commits.
    fn settle(
        &mut self,
        w: &StateWriter,
        record: impl FnOnce(&StateWriter, i64, Option<i64>, &T) -> Result<()>,
    ) -> Result<bool> {
        let mut finished = self.done.is_some();
        if !finished {
            match self.rx.try_recv() {
                Ok(o) => {
                    self.done = Some(o);
                    finished = true;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => finished = true,
            }
        }
        if finished {
            if let Some(o) = &self.done {
                let (through, activation) = (self.through, self.activation);
                w.transaction(|w| record(w, through, activation, o))?;
            }
            self.stop();
        }
        Ok(finished)
    }

    fn stop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Job {
    fn finish(&mut self, w: &StateWriter, agent: &str) -> Result<bool> {
        self.settle(w, |w, through, activation, o| {
            record(w, through, activation, o, agent)
        })
    }
}

/// Issue 1971: a proposed range's Issues found closed: the range, the read checked and GitHub's
/// answer.
type Found = (i64, i64, Closed);

/// Record a check, when what is closed changed, for the read still shown.
fn record_closed(w: &StateWriter, (id, read, found): &Found) -> Result<()> {
    match found {
        Err(e) => eprintln!("makibad: range {id}: asking which Issues are closed failed: {e}"),
        Ok(Answer { closed, .. }) => {
            if newest_complete_read(w, *id)? != Some(*read) {
                return Ok(());
            }
            // Written when it differs from what stands: the last check, else the read.
            let known = match closed_since(w.conn(), *id)? {
                Some(known) => known,
                None => read_closed(w.conn(), *id)?,
            };
            if known != *closed {
                // One the read left out as closed is open again: only a new read says
                // whether it is admitted, so the range is due (`due`).
                let reopened = !read_closed(w.conn(), *id)?.is_subset(closed);
                event(
                    w,
                    "range_issues_closed",
                    "makibad",
                    None,
                    json!({"range_id": id, "read_id": read, "issues": closed,
                           "reopened": reopened}),
                )?;
            }
        }
    }
    Ok(())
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
        w.transaction_read_first(|w| {
            super::ahead::settle(w)?;
            fill(w, &self.agent)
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
            let (gh, repos_dir, id) = (self.gh.clone(), self.repos_dir.clone(), spec.id);
            let naming = Arc::clone(&self.naming);
            let job = Job::start(through, activation, move |cancel| {
                let f = read(&gh, &spec, &waiting, &repos_dir, &naming, cancel);
                Outcome {
                    range: Some((spec, f)),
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
        let mut checks = Vec::new();
        for c in clone_checks(w)? {
            if c.merge.is_some() || merge_recorded(w, &c.task)? {
                checks.push(c);
            }
        }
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

/// A range whose read is due (`due`): what to read, the newest trigger event id, the range's
/// activation and whether it is fresh.
type DueRead = (Spec, i64, Option<i64>, bool);

/// The ranges whose read is due, each with the newest trigger event id, the range's activation
/// and whether it is fresh. Due: no read since its proposal, approval, resume or the close of one
/// of its tasks; a newest read that failed, after `RETRY_MS`; an active range's newest read older
/// than the interval. Fresh: no complete read since its proposal, approval or resume. First the
/// fresh ones, oldest first, then the others, oldest first: an active range due again at every
/// turn does not keep a fresh one unread (Issue 1139), and each is read in a job of its own
/// (Issue 1157).
fn due(w: &StateWriter, interval_ms: i64) -> Result<Vec<DueRead>> {
    type Due = (i64, String, String, Option<String>, String, String, String);
    let ranges: Vec<Due> = {
        let mut q = w.conn().prepare(
            "SELECT g.id, g.status, p.slug, p.origin_url, g.issues_json, g.takes, g.follow_ups
             FROM ranges g
             JOIN projects p ON p.id = g.project_id
             WHERE g.status IN ('proposed', 'active') ORDER BY g.id",
        )?;
        q.query_map([], |r| {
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
        .collect::<std::result::Result<_, _>>()?
    };
    let (mut fresh_ones, mut others) = (Vec::new(), Vec::new());
    for (id, status, slug, origin, issues, takes, follow_ups) in ranges {
        let trigger: i64 = count(
            w,
            &format!(
                "{CHAIN} SELECT coalesce(max(e.id), 0) FROM events e WHERE
                   (e.kind IN ('range_proposed', 'range_approved', 'range_resumed')
                    AND json_extract(e.payload_json, '$.range_id') = ?1)
                   OR (e.kind = 'range_issues_closed'
                    AND json_extract(e.payload_json, '$.range_id') = ?1
                    AND json_extract(e.payload_json, '$.reopened') = 1)
                   OR (e.kind IN ('run_closed', 'pr_opened') AND e.run_id IN
                       (SELECT r.id FROM runs r WHERE r.range_id IN (SELECT id FROM chain)))
                   OR (e.kind = 'landed_in_clone' AND e.run_id IN
                       (SELECT l.run FROM ({landers}) l JOIN runs o ON o.task_id = l.waiting
                        WHERE o.range_id IN (SELECT id FROM chain)))",
                landers = super::ahead::LANDERS
            ),
            [id],
        )?;
        let activation: Option<i64> = w.conn().query_row(
            "SELECT max(id) FROM events WHERE kind IN ('range_approved', 'range_resumed')
               AND json_extract(payload_json, '$.range_id') = ?1",
            [id],
            |r| r.get(0),
        )?;
        let last: Option<(i64, bool, f64)> = w
            .conn()
            .query_row(
                "SELECT coalesce(json_extract(payload_json, '$.through'), 0),
                        coalesce(json_extract(payload_json, '$.complete'), 0),
                        (julianday('now') - julianday(occurred_at)) * 86400000.0
                 FROM events WHERE kind = 'range_read'
                   AND json_extract(payload_json, '$.range_id') = ?1
                 ORDER BY id DESC LIMIT 1",
                [id],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? == 1, r.get(2)?)),
            )
            .optional()?;
        let is_due = match last {
            None => true,
            Some((through, complete, age)) => {
                trigger > through
                    || (!complete && age >= RETRY_MS as f64)
                    || (status == "active" && age >= interval_ms as f64)
            }
        };
        if !is_due {
            continue;
        }
        // Fresh: no complete read since its newest proposal, approval or resume.
        let fresh = count(
            w,
            "SELECT NOT EXISTS (SELECT 1 FROM events r WHERE r.kind = 'range_read'
               AND json_extract(r.payload_json, '$.range_id') = ?1
               AND json_extract(r.payload_json, '$.complete') = 1
               AND json_extract(r.payload_json, '$.through') >= (SELECT coalesce(max(e.id), 0)
                 FROM events e WHERE e.kind IN ('range_proposed', 'range_approved', 'range_resumed')
                   AND json_extract(e.payload_json, '$.range_id') = ?1))",
            [id],
        )? == 1;
        let listed: Vec<i64> = serde_json::from_str(&issues).unwrap_or_default();
        let mut takes = Takes::parse(&takes).unwrap_or_default();
        // Issue 1430: a lane that names nothing is the whole goal ledger's.
        if listed.is_empty() && takes.0.is_empty() && is_lane(w.conn(), id)? {
            takes = Takes(vec![Cond::Every]);
        }
        let spec = Spec {
            id,
            slug,
            origin,
            listed,
            takes,
            follow_inside: follow_ups == "inside",
        };
        if fresh {
            fresh_ones.push((spec, trigger, activation, true));
        } else {
            others.push((spec, trigger, activation, false));
        }
    }
    fresh_ones.extend(others);
    Ok(fresh_ones)
}

/// Whether the run of `task` has a `pr_merged` of its current pull request (`current_pr_sql`).
fn merge_recorded(w: &StateWriter, task: &str) -> Result<bool> {
    Ok(w.conn().query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM runs r JOIN events e ON e.run_id = r.id
               WHERE r.task_id = ?1 AND e.kind = 'pr_merged' AND {})",
            is_current_pr_sql(
                "r",
                "json_extract(e.payload_json, '$.repo')",
                "json_extract(e.payload_json, '$.pr')"
            )
        ),
        [task],
        |r| r.get(0),
    )?)
}

fn gh_json(gh: &str, args: &[&str], cancel: &AtomicBool) -> std::result::Result<Value, String> {
    let text = run_gh(gh, args, cancel).map_err(|e| match e {
        GhError::Missing => format!("{gh} not found"),
        GhError::Cancelled => "cancelled".into(),
        GhError::Failed(f) => f.message,
    })?;
    serde_json::from_str(&text).map_err(|_| format!("gh {} {} wrote no JSON", args[0], args[1]))
}

/// One read, on the job's thread. The error's flag: the project has no GitHub repository (the
/// range cannot be read at all, `scan_error`). `naming`: the searches' answers kept between reads.
fn read(
    gh: &str,
    s: &Spec,
    waiting: &[i64],
    repos_dir: &Path,
    naming: &Mutex<NamingCache>,
    cancel: &AtomicBool,
) -> ReadResult {
    let repo = super::triage::repo_of(&s.slug, s.origin.as_deref(), repos_dir)
        .ok_or_else(|| (format!("project {} has no GitHub repository", s.slug), true))?;
    let host = format!("github.com/{repo}");
    let list = |what: &str,
                limit: usize,
                fields: &str|
     -> std::result::Result<Vec<Value>, (String, bool)> {
        let limit_s = limit.to_string();
        let v = gh_json(
            gh,
            &[
                what, "list", "--repo", &host, "--state", "open", "--limit", &limit_s, "--json",
                fields,
            ],
            cancel,
        )
        .map_err(|e| (e, false))?;
        let rows = v
            .as_array()
            .cloned()
            .ok_or_else(|| (format!("gh {what} list returned no array"), false))?;
        if rows.len() >= limit {
            return Err((
                format!("{limit} or more open {what}s: the read is not known to be whole"),
                false,
            ));
        }
        Ok(rows)
    };
    let mut open = list(
        "issue",
        ISSUE_LIMIT,
        "number,title,body,labels,milestone,comments,createdAt",
    )?;
    let prs = list("pr", PR_LIMIT, "number,closingIssuesReferences")?;
    // Merged pull requests, most recently updated first, with the search `search` (Issue 782),
    // at most `limit` of them.
    let merged = |search: &str, limit: usize| -> std::result::Result<Vec<Value>, (String, bool)> {
        let limit = limit.to_string();
        gh_json(
            gh,
            &[
                "pr",
                "list",
                "--repo",
                &host,
                "--state",
                "merged",
                "--search",
                search,
                "--limit",
                &limit,
                "--json",
                "number,title,body,mergedAt,updatedAt",
            ],
            cancel,
        )
        .map_err(|e| (e, false))?
        .as_array()
        .cloned()
        .ok_or_else(|| ("gh pr list returned no array".to_string(), false))
    };
    // An open Issue the range could admit: listed, taken by `takes`, or a follow-up with `inside`.
    let admissible = |i: &Value| -> bool {
        let n = i["number"].as_i64().unwrap_or(0);
        let follow_up = s.follow_inside
            && !refs_on_lines(i["body"].as_str().unwrap_or(""), "follow-up of").is_empty();
        s.listed.contains(&n) || s.takes.worth_reading(i) || follow_up
    };
    // The last merged pull requests, as the triage scan reads them for its built check (Issue
    // 782): a window, not a read known to be whole. Each Issue the range could admit that the
    // window does not name as built is then searched for by its number among all merged pull
    // requests (Issue 1071, as the triage scan after Issue 783). A search's answer is kept until
    // the window changes (Issue 1088, `NamingCache`).
    let merges = merged(super::triage::RECENT[1], super::triage::BUILT_MERGES)?;
    let lock = || naming.lock().unwrap_or_else(|e| e.into_inner());
    lock().see(&repo, &merges);
    for i in &mut open {
        if let Some((pr, _)) = super::triage::built_by(i, &repo, &merges) {
            i[BUILT_KEY] = json!(pr);
        } else if admissible(i)
            && let Some(n) = i["number"].as_i64()
        {
            let kept = lock().get(&repo, &merges, n);
            let found = match kept {
                Some(rows) => rows,
                None => {
                    let rows = merged(
                        &super::triage::naming_search(n),
                        super::triage::NAMING_MERGES,
                    )?;
                    if cancel.load(Ordering::SeqCst) {
                        return Err(("cancelled".into(), false));
                    }
                    // A search that may have been cut short (Issue 1072) is not kept.
                    if rows.len() < super::triage::NAMING_MERGES {
                        lock().put(&repo, &merges, n, rows.clone());
                    }
                    rows
                }
            };
            // A search cut short cannot tell the Issue built: the read is not whole (Issue 1072).
            let by = super::triage::built_by_search(i, &repo, &found).map_err(|()| {
                (
                    format!(
                        "{} or more merged pull requests name #{n}: the read is not known to be whole",
                        super::triage::NAMING_MERGES
                    ),
                    false,
                )
            })?;
            if let Some((pr, _)) = by {
                i[BUILT_KEY] = json!(pr);
            }
        }
    }
    let open_numbers: BTreeSet<i64> = open.iter().filter_map(|i| i["number"].as_i64()).collect();
    let mut need: BTreeSet<i64> = s
        .listed
        .iter()
        .copied()
        .filter(|n| !open_numbers.contains(n))
        .collect();
    let mut others = crate::work_discovery::OtherStates::new();
    for i in &mut open {
        if !admissible(i) {
            continue;
        }
        let (home, other) =
            dependencies(i["body"].as_str().unwrap_or(""), &repo).unwrap_or_default();
        need.extend(home.into_iter().filter(|d| !open_numbers.contains(d)));
        // A dependency of another repository is looked up by itself, once (Issue 1160).
        let mut states = Map::new();
        for (r, n) in other {
            let key = (r.to_lowercase(), n);
            if !others.contains_key(&key) {
                let state = super::triage::issue_state(gh, cancel, &r, n);
                if cancel.load(Ordering::SeqCst) {
                    return Err(("cancelled".into(), false));
                }
                others.insert(key.clone(), state);
            }
            let state = match &others[&key] {
                Ok(true) => json!("OPEN"),
                Ok(false) => json!("CLOSED"),
                Err(e) => json!({ "error": e }),
            };
            states.insert(format!("{}#{n}", key.0), state);
        }
        if !states.is_empty() {
            i[OTHERS_KEY] = Value::Object(states);
        }
    }
    let view = |n: i64| -> Option<Value> {
        gh_json(
            gh,
            &[
                "issue",
                "view",
                &n.to_string(),
                "--repo",
                &host,
                "--json",
                "number,title,state,body",
            ],
            cancel,
        )
        .ok()
    };
    let mut views = BTreeMap::new();
    for n in need {
        let v = view(n);
        if cancel.load(Ordering::SeqCst) {
            return Err(("cancelled".into(), false));
        }
        views.insert(n, v);
    }
    // The Issues of the range's open design-only waits and the `Follow-up of` chains above what
    // they depend on (Issue 542): each such Issue not open is read by itself, once.
    design_waits(&repo, waiting, |n| {
        if let Some(i) = open.iter().find(|i| i["number"].as_i64() == Some(n)) {
            return Some(i["body"].as_str().unwrap_or("").to_string());
        }
        if !cancel.load(Ordering::SeqCst) && !views.contains_key(&n) {
            views.insert(n, view(n));
        }
        views
            .get(&n)
            .cloned()
            .flatten()
            .map(|v| v["body"].as_str().unwrap_or("").to_string())
    });
    if cancel.load(Ordering::SeqCst) {
        return Err(("cancelled".into(), false));
    }
    Ok(Fetched {
        repo,
        open,
        prs,
        views,
    })
}

/// One candidate as stored.
struct Candidate {
    issue: i64,
    title: String,
    body: String,
    comments: Vec<Value>,
    why: Option<String>,
    clause: u32,
    /// Admitted for its design only: the Issues it waits for (belt.md 4.3).
    waits: Option<Vec<i64>>,
    /// In the range only as a follow-up taken inside (Issue 927).
    follow_up: bool,
}

/// The Issues of the repository `repo` (`owner/name`) named on the body's lines that start with
/// `prefix` (any case): each word `#<n>` or `<repo>#<n>` (any case), a trailing `.,;:)` aside.
/// An Issue of another repository (`other/name#<n>`) is not one of them.
pub(crate) fn local_refs_on_lines(body: &str, prefix: &str, repo: &str) -> Vec<i64> {
    let repo = repo.to_ascii_lowercase();
    body.lines()
        .map(str::trim)
        .filter(|l| l.to_lowercase().starts_with(prefix))
        .flat_map(|l| {
            l[prefix.len()..]
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter_map(|word| {
                    let word = word.trim_end_matches(['.', ',', ';', ':', ')']);
                    let (owner, n) = word.split_once('#')?;
                    let local = owner.is_empty() || owner.to_ascii_lowercase() == repo;
                    if !local || n.is_empty() || !n.chars().all(|c| c.is_ascii_digit()) {
                        return None;
                    }
                    n.parse().ok()
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// A time as GitHub and `makibad` write it (`...:SS[.fff]Z`), with its fractions of a second
/// made nine digits, so that two such times compare as times.
fn as_time(at: &str) -> String {
    let at = at.trim().trim_end_matches('Z');
    let (whole, frac) = at.split_once('.').unwrap_or((at, ""));
    let digits: String = frac.chars().filter(char::is_ascii_digit).take(9).collect();
    format!("{whole}.{digits:0<9}")
}

/// The values of the body's lines that start with `prefix` (any case): what follows it, split
/// at commas and spaces, lowercased.
fn values_on_lines(body: &str, prefix: &str) -> Vec<String> {
    body.lines()
        .map(str::trim)
        .filter(|l| l.to_lowercase().starts_with(prefix))
        .flat_map(|l| {
            l[prefix.len()..]
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|v| !v.is_empty())
                .map(|v| v.to_ascii_lowercase())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The model an Issue's body chooses for its task (Issues 1513 and 1698): `opus` or `sonnet`,
/// when that is the one value on its `Model:` lines. Anything else is no choice: the text comes
/// from GitHub, so no other name reaches `--model`.
pub(crate) fn issue_model(body: &str) -> Option<&'static str> {
    let values = values_on_lines(body, "model:");
    ["opus", "sonnet"].into_iter().find(|m| values == [*m])
}

/// Whether a worker of the project may reach `host`: it is listed, or a listed `*.name` covers
/// it (project.rs, Issue 244).
fn host_listed(listed: &[String], host: &str) -> bool {
    listed.iter().any(|h| {
        h == host
            || h.strip_prefix("*.")
                .is_some_and(|name| host.ends_with(&format!(".{name}")))
    })
}

/// Apply the range to a read: every Issue the list names or the condition matches, and with
/// `follow_ups` `inside` every follow-up of these, admitted or left out with why (belt.md 2.1), in
/// the read's order: the Issues the range's `issues` names, in the order named, then the others
/// by goal clause, then number (Issue 754).
fn admit(
    w: &StateWriter,
    s: &Spec,
    f: &Fetched,
    approved_at: Option<&str>,
) -> Result<Vec<Candidate>> {
    let open: BTreeMap<i64, &Value> = f
        .open
        .iter()
        .filter_map(|i| Some((i["number"].as_i64()?, i)))
        .collect();
    let closing: BTreeMap<i64, i64> = f
        .prs
        .iter()
        .flat_map(|p| {
            let pr = p["number"].as_i64().unwrap_or(0);
            p["closingIssuesReferences"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter_map(move |i| Some((i["number"].as_i64()?, pr)))
        })
        .collect();
    let too_many_refs = f.prs.iter().any(|p| {
        p["closingIssuesReferences"]
            .as_array()
            .is_some_and(|a| a.len() >= NESTED_LIMIT)
    });
    // A range with no row (none in practice) is read as a range of `ask` and no design ahead.
    let (inside, design_ahead): (bool, bool) = w
        .conn()
        .query_row(
            "SELECT follow_ups = 'inside', design_ahead = 1 FROM ranges WHERE id = ?1",
            [s.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .unwrap_or((false, false));
    let mut out = Vec::new();
    let mut numbers: BTreeSet<i64> = s.listed.iter().copied().collect();
    numbers.extend(
        open.iter()
            .filter(|(_, i)| s.takes.matches(i))
            .map(|(n, _)| *n),
    );
    // A follow-up of `set`: created after the approval, with a line `Follow-up of #<n>` naming an
    // Issue of `set` or one the range dispatched (belt.md 2.1).
    let follow_of = |i: &Value, set: &BTreeSet<i64>| -> bool {
        let after = approved_at.is_some_and(|at| {
            i["createdAt"]
                .as_str()
                .is_some_and(|c| as_time(c) > as_time(at))
        });
        after
            && local_refs_on_lines(i["body"].as_str().unwrap_or(""), "follow-up of", &f.repo)
                .iter()
                .any(|f| set.contains(f) || dispatched_in(w, s.id, *f).unwrap_or(false))
    };
    // With `inside`, a follow-up the range takes only as one stays out when it is triaged
    // `backlog` (the label, or a line `Triage: backlog`: it waits for its `Taken up when:`
    // condition, Issue 803), and is asked for when it needs a host the project does not list, or
    // names the stop line it would hit.
    let hosts = super::project::hosts_of(w.conn(), &s.slug)?;
    let kept_out = |i: &Value| -> Option<String> {
        let body = i["body"].as_str().unwrap_or("");
        if crate::work_discovery::refs::label_names(i)
            .iter()
            .any(|l| l == "backlog")
            || values_on_lines(body, "triage:")
                .iter()
                .any(|v| v == "backlog")
        {
            return Some("follow_up (backlog)".into());
        }
        if let Some(h) = values_on_lines(body, "needs host:")
            .into_iter()
            .find(|h| !host_listed(&hosts, h))
        {
            return Some(format!("follow_up (ask: needs host {h})"));
        }
        values_on_lines(body, "stop line:")
            .first()
            .map(|line| format!("follow_up (ask: stop line {line})"))
    };
    // Issue 1430: a triage lane takes, unseen, only what serves a clause of the project's goal
    // ledger, read here once per read; the choosing is makibad's own, no model reads anything.
    // Each of its candidates also stays out when it waits for the owner (`Test only:`), is
    // triaged backlog, names a stop line or a host the project does not list.
    let lane = is_lane(w.conn(), s.id)?;
    let ledger: std::result::Result<Vec<u32>, String> = if lane {
        use crate::work_discovery::goals::{GoalStatus, load_goals};
        let goals = load_goals(&crate::cli::goals_dir(), &f.repo);
        match goals.status {
            GoalStatus::Ok => Ok(goals.clauses.iter().map(|c| c.index).collect()),
            GoalStatus::Unset => Err("lane (goal ledger: none)".into()),
            GoalStatus::Error => Err(format!(
                "lane (goal ledger: {})",
                goals.error.unwrap_or_default()
            )),
        }
    } else {
        Ok(Vec::new())
    };
    let lane_out = |i: &Value| -> Option<String> {
        let body = i["body"].as_str().unwrap_or("");
        if crate::work_discovery::test_only_line(body).is_some() {
            return Some("lane (test only)".into());
        }
        if crate::work_discovery::refs::label_names(i)
            .iter()
            .any(|l| l == "backlog")
            || values_on_lines(body, "triage:")
                .iter()
                .any(|v| v == "backlog")
        {
            return Some("lane (backlog)".into());
        }
        if let Some(line) = values_on_lines(body, "stop line:").first() {
            return Some(format!("lane (ask: stop line {line})"));
        }
        if let Some(h) = values_on_lines(body, "needs host:")
            .into_iter()
            .find(|h| !host_listed(&hosts, h))
        {
            return Some(format!("lane (ask: needs host {h})"));
        }
        let clauses = match &ledger {
            Ok(c) => c,
            Err(e) => return Some(e.clone()),
        };
        match crate::work_discovery::goals::named_clause(body) {
            None => Some("lane (no goal clause)".into()),
            Some(n) if !clauses.contains(&n) => Some(format!("lane (G{n} not in the goal ledger)")),
            Some(_) => None,
        }
    };
    // With `inside`, the follow-ups of the range's Issues are its Issues too, and theirs in turn;
    // one kept out is listed, and its own follow-ups are not taken through it.
    let mut followed = BTreeSet::new();
    let mut seeds = numbers.clone();
    let mut more_to_find = inside;
    while more_to_find {
        let more: Vec<(i64, &Value)> = open
            .iter()
            .filter(|(n, i)| !numbers.contains(n) && follow_of(i, &seeds))
            .map(|(n, i)| (*n, *i))
            .collect();
        more_to_find = !more.is_empty();
        for (n, i) in more {
            numbers.insert(n);
            followed.insert(n);
            if kept_out(i).is_none() {
                seeds.insert(n);
            }
        }
    }
    // The range's Issues in this read: with `ask`, a follow-up of any of them is asked for.
    let members = numbers.clone();
    for n in numbers {
        let listed = s.listed.contains(&n);
        let Some(i) = open.get(&n) else {
            let view = f.views.get(&n).cloned().flatten();
            let why = match view.as_ref().and_then(|v| v["state"].as_str()) {
                Some("CLOSED") => "closed",
                Some("OPEN") => "unreadable (open, but not in the list of open Issues)",
                _ => "unreadable",
            };
            out.push(Candidate {
                issue: n,
                title: view
                    .as_ref()
                    .and_then(|v| v["title"].as_str())
                    .unwrap_or("")
                    .to_string(),
                body: String::new(),
                comments: Vec::new(),
                why: Some(why.into()),
                clause: u32::MAX,
                waits: None,
                follow_up: followed.contains(&n),
            });
            continue;
        };
        let body = i["body"].as_str().unwrap_or("").to_string();
        let labels = i["labels"].as_array().map_or(0, Vec::len);
        let comments: Vec<Value> = i["comments"].as_array().cloned().unwrap_or_default();
        let mut why: Option<String> = None;
        if labels >= NESTED_LIMIT || comments.len() >= NESTED_LIMIT || too_many_refs {
            why = Some("unreadable (too large to read whole)".into());
        }
        if why.is_none()
            && let Some(pr) = i[BUILT_KEY].as_i64()
        {
            // A merged pull request already built it (`read`, by the triage's check of Issue 745;
            // Issue 782): the secretary closes it instead. The range's own records come first.
            why = Some(match records_why(w, s, n)? {
                Some(r) => r,
                None => format!("built_by_merged_pr #{pr}"),
            });
        }
        if why.is_none() && !listed && !inside && follow_of(i, &members) {
            // With `ask`, a follow-up found on the way is not in the range (belt.md Q3).
            why = Some("follow_up (ask)".into());
        }
        if why.is_none() && followed.contains(&n) {
            why = kept_out(i);
        }
        let deps = dependencies(&body, &f.repo);
        if why.is_none()
            && let Err(line) = &deps
        {
            // A dependency line not read whole is not read as none (Issues 299, 356). The range's
            // own records come first, so a skipped one does not hold the range open.
            why = Some(match records_why(w, s, n)? {
                Some(r) => r,
                None => format!("dependency_unreadable ({line})"),
            });
        }
        // The Issues of other repositories it depends on, as `read` looked them up (Issue 1160):
        // `None` the state was not read, `Some(true)` open.
        let others: Vec<(String, Option<bool>)> = deps
            .as_ref()
            .map(|(_, o)| o.clone())
            .unwrap_or_default()
            .into_iter()
            .map(|(r, d)| {
                let state = &i[OTHERS_KEY][format!("{}#{d}", r.to_lowercase())];
                let open = match state.as_str() {
                    Some("OPEN") => Some(true),
                    Some("CLOSED") => Some(false),
                    _ => None,
                };
                (format!("{r}#{d}"), open)
            })
            .collect();
        if why.is_none()
            && let Some((r, _)) = others.iter().find(|(_, open)| open.is_none())
        {
            // A dependency of another repository whose lookup failed is not read as met; like a
            // line not read whole, it holds the range open, unless the range's records come first.
            let key = r.to_lowercase();
            let error = i[OTHERS_KEY][&key]["error"]
                .as_str()
                .unwrap_or("not looked up")
                .to_string();
            why = Some(match records_why(w, s, n)? {
                Some(rw) => rw,
                None => format!("dependency_unreadable ({r} could not be read: {error})"),
            });
        }
        if why.is_none()
            && let Some(line) = crate::work_discovery::goals::goal_clause_unreadable(&body)
        {
            // A `Goal clause` section that names no clause it can read is not read as naming none
            // (Issue 711, as the triage after Issue 684); like a dependency in words, it holds the
            // range open until its line is fixed, unless the range's own records come first.
            why = Some(match records_why(w, s, n)? {
                Some(r) => r,
                None => format!("goal_clause_unreadable ({line})"),
            });
        }
        if why.is_none()
            && lane
            && let Some(l) = lane_out(i)
        {
            why = Some(match records_why(w, s, n)? {
                Some(r) => r,
                None => l,
            });
        }
        let mut waits = None;
        if why.is_none() {
            let deps: Vec<i64> = deps.map(|(home, _)| home).unwrap_or_default();
            let others_open: Vec<&str> = others
                .iter()
                .filter(|(_, open)| *open == Some(true))
                .map(|(r, _)| r.as_str())
                .collect();
            // An open dependency a merged pull request built is met, as the triage scan takes it
            // out (Issue 835): the range leaves it out as `built_by_merged_pr` above.
            let waiting: Vec<i64> = deps
                .into_iter()
                .filter(|d| match open.get(d) {
                    Some(i) => i[BUILT_KEY].as_i64().is_none(),
                    None => f
                        .views
                        .get(d)
                        .cloned()
                        .flatten()
                        .is_none_or(|v| v["state"].as_str() != Some("CLOSED")),
                })
                .collect();
            // With `design_ahead`, a candidate whose every open dependency is a task of the range
            // it may wait for goes in for its design only (belt.md 4.3).
            // An Issue of another repository is no task of the range: it is not waited for by
            // design only.
            let mut ahead = design_ahead && !waiting.is_empty() && others_open.is_empty();
            for d in &waiting {
                if ahead && ahead_of(w.conn(), s.id, *d)?.is_none() {
                    ahead = false;
                }
            }
            if ahead {
                waits = Some(waiting);
            } else if !waiting.is_empty() || !others_open.is_empty() {
                // The range's own records come first here too (Issue 356): a skipped candidate
                // does not hold the range open while its dependency is open.
                why = Some(match records_why(w, s, n)? {
                    Some(r) => r,
                    None => format!(
                        "waits_for {}",
                        waiting
                            .iter()
                            .map(|d| format!("#{d}"))
                            .chain(others_open.iter().map(|r| r.to_string()))
                            .collect::<Vec<_>>()
                            .join(" ")
                    ),
                });
            }
        }
        if why.is_none()
            && let Some(pr) = closing.get(&n)
        {
            why = Some(format!("open_pr #{pr}"));
        }
        if why.is_none() {
            why = records_why(w, s, n)?;
        }
        out.push(Candidate {
            issue: n,
            title: i["title"].as_str().unwrap_or("").to_string(),
            body,
            comments: comments
                .iter()
                .map(|c| {
                    json!({"author": c["author"]["login"].as_str().unwrap_or("-"),
                           "at": c["createdAt"], "body": c["body"]})
                })
                .collect(),
            waits: waits.filter(|_| why.is_none()),
            follow_up: followed.contains(&n),
            why,
            clause: crate::work_discovery::goals::named_clause(i["body"].as_str().unwrap_or(""))
                .unwrap_or(u32::MAX),
        });
    }
    // The person's order rules over the clause (Issues 613, 754): the range's `issues` in the
    // order named, whatever their clause, then the Issues taken by its condition or as
    // follow-ups, by goal clause (none last), then number.
    // A triage lane (Issue 1430) goes by the ledger's order alone: the clause's place in the
    // ledger, then the Issue number; its `issues` only narrow it.
    if lane {
        let place = |clause: u32| {
            ledger
                .as_ref()
                .ok()
                .and_then(|l| l.iter().position(|c| *c == clause))
                .unwrap_or(usize::MAX)
        };
        out.sort_by_key(|c| (place(c.clause), c.issue));
        return Ok(out);
    }
    let named = |n: i64| s.listed.iter().position(|l| *l == n).unwrap_or(usize::MAX);
    out.sort_by_key(|c| (named(c.issue), c.clause, c.issue));
    Ok(out)
}

fn dispatched_in(w: &StateWriter, id: i64, issue: i64) -> Result<bool> {
    Ok(count(
        w,
        &format!(
            "{CHAIN} SELECT count(*) FROM events WHERE kind = 'belt_dispatched'
               AND json_extract(payload_json, '$.range_id') IN (SELECT id FROM chain)
               AND json_extract(payload_json, '$.issue') = ?2"
        ),
        params![id, issue],
    )? > 0)
}

/// Why the records leave an Issue out: a task of the range, a skip, an open run naming it.
fn records_why(w: &StateWriter, s: &Spec, n: i64) -> Result<Option<String>> {
    let c = w.conn();
    let mine: Option<String> = c
        .query_row(
            &format!(
                "{CHAIN} SELECT json_extract(e.payload_json, '$.task_id') FROM events e
                 WHERE {TAKES} AND json_extract(e.payload_json, '$.issue') = ?2
                 ORDER BY e.id LIMIT 1"
            ),
            params![s.id, n],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(t) = mine {
        return Ok(Some(format!("dispatched {t}")));
    }
    if skipped_in(w, s.id, n)? {
        return Ok(Some("skipped".into()));
    }
    let other: Option<String> = c
        .query_row(
            "SELECT o.task_id FROM runs o
             JOIN json_each(CASE WHEN json_valid(o.issue_refs) THEN o.issue_refs ELSE '[]' END) j
             WHERE o.status NOT IN ('completed', 'abandoned') AND j.value = ?1 LIMIT 1",
            [issue_ref(&s.slug, n)],
            |r| r.get(0),
        )
        .optional()?;
    Ok(other.map(|t| format!("run {t}")))
}

/// Whether range `id` itself skipped `issue`: a skip of a range it replaced is not its own
/// (Issue 1179).
fn skipped_in(w: &StateWriter, id: i64, issue: i64) -> Result<bool> {
    Ok(count(
        w,
        "SELECT count(*) FROM events WHERE kind = 'belt_skipped'
           AND json_extract(payload_json, '$.range_id') = ?1
           AND json_extract(payload_json, '$.issue') = ?2",
        params![id, issue],
    )? > 0)
}

/// The loop's side of a read: the candidates and `range_read` (or a failed `range_read`), the
/// merges found in the clone, then the fill, in the caller's transaction.
fn record(
    w: &StateWriter,
    through: i64,
    activation: Option<i64>,
    o: &Outcome,
    agent: &str,
) -> Result<()> {
    if let Some((s, fetched)) = &o.range {
        let row: Option<(String, Option<String>)> = w
            .conn()
            .query_row(
                "SELECT status, approved_at FROM ranges WHERE id = ?1",
                [s.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        // A range that ended meanwhile is not read any more.
        if let Some((status, approved_at)) = row.filter(|(st, _)| st != "ended") {
            match fetched {
                Err((error, fatal)) => {
                    eprintln!("makibad: range {}: the read failed: {error}", s.id);
                    event(
                        w,
                        "range_read",
                        "makibad",
                        None,
                        json!({"range_id": s.id, "complete": false, "error": error,
                               "through": through, "activation": activation,
                               "candidate_refs": ""}),
                    )?;
                    if *fatal && status == "active" {
                        end_told(w, s.id, "scan_error", "makibad", Some(error))?;
                    }
                }
                Ok(f) => {
                    let cands = admit(w, s, f, approved_at.as_deref())?;
                    let refs: Vec<String> = cands
                        .iter()
                        .filter(|c| c.why.is_none())
                        .map(|c| format!("{}#{}", f.repo, c.issue))
                        .collect();
                    let follow_ups: Vec<i64> = cands
                        .iter()
                        .filter(|c| c.follow_up)
                        .map(|c| c.issue)
                        .collect();
                    // The dependency lines of the range's open design-only waits and the chains of
                    // `Follow-up of` above them, from what the read brought (Issue 542).
                    let (waits, links) =
                        design_waits(&f.repo, &design_waiting(w.conn(), s.id)?, |n| {
                            f.open
                                .iter()
                                .find(|i| i["number"].as_i64() == Some(n))
                                .cloned()
                                .or_else(|| f.views.get(&n).cloned().flatten())
                                .map(|v| v["body"].as_str().unwrap_or("").to_string())
                        });
                    let read = event(
                        w,
                        "range_read",
                        "makibad",
                        None,
                        json!({"range_id": s.id, "complete": true, "through": through,
                               "activation": activation, "repo": f.repo,
                               "candidate_refs": refs.join(","), "follow_ups": follow_ups,
                               "design_waits": waits, "follow_up_of": links}),
                    )?;
                    w.conn()
                        .execute("DELETE FROM range_candidates WHERE range_id = ?1", [s.id])?;
                    for (pos, c) in cands.iter().enumerate() {
                        w.conn().execute(
                            "INSERT INTO range_candidates (range_id, read_id, position, issue, title,
                               body, comments_json, admitted, left_out_why, waits_json)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                            params![
                                s.id,
                                read,
                                pos as i64,
                                c.issue,
                                c.title,
                                c.body,
                                Value::Array(c.comments.clone()).to_string(),
                                c.why.is_none(),
                                c.why,
                                c.waits.as_ref().map(|d| json!(d).to_string())
                            ],
                        )?;
                    }
                }
            }
        }
    }
    for InClone {
        task,
        merge,
        branch,
        head,
        pr,
    } in &o.clones
    {
        let (repo, pr) = (pr.as_ref().map(|p| &p.0), pr.as_ref().map(|p| p.1));
        // Once per merge commit and pull request: a record of the same commit written before
        // Issue 345 names no pull request, and does not count for a merge recorded without its
        // commit (`ahead::dep`, `clone_checks`), so this one is written.
        let known = count(
            w,
            "SELECT count(*) FROM events e JOIN runs r ON r.id = e.run_id
             WHERE e.kind = 'landed_in_clone' AND r.task_id = ?1
               AND json_extract(e.payload_json, '$.merge_commit') = ?2
               AND lower(json_extract(e.payload_json, '$.repo')) IS lower(?3)
               AND json_extract(e.payload_json, '$.pr') IS ?4",
            params![task, merge, repo, pr],
        )?;
        if known == 0 {
            event(
                w,
                "landed_in_clone",
                "makibad",
                Some(task),
                json!({"task_id": task, "merge_commit": merge, "base": branch,
                       "base_head": head, "repo": repo, "pr": pr}),
            )?;
        }
    }
    super::ahead::settle(w)?;
    fill(w, agent)?;
    Ok(())
}

// ---- the read surface ------------------------------------------------------------------------

/// The read of the candidates of range `id`, for the approval and the read surface.
fn candidates(c: &Connection, id: i64) -> rusqlite::Result<Vec<Value>> {
    // In the order a free slot follows (`pick`): ready ones before those admitted for their
    // design only, each in the read's order.
    let mut q = c.prepare(
        "SELECT issue, title, admitted, left_out_why, waits_json, body FROM range_candidates
         WHERE range_id = ?1 ORDER BY waits_json IS NOT NULL, position",
    )?;
    let mut out: Vec<Value> = q
        .query_map([id], |r| {
            let waits: Option<String> = r.get(4)?;
            let body: String = r.get(5)?;
            Ok(
                json!({"issue": r.get::<_, i64>(0)?, "title": r.get::<_, String>(1)?,
                      "admitted": r.get::<_, i64>(2)? == 1,
                      "left_out_why": r.get::<_, Option<String>>(3)?,
                      "model": issue_model(&body),
                      "design_only_waits": waits.and_then(|w| serde_json::from_str::<Value>(&w).ok())}),
            )
        })?
        .collect::<rusqlite::Result<_>>()?;
    // Issue 1971: one found closed since the read is marked as the read marks a closed one.
    let closed = closed_since(c, id)?.unwrap_or_default();
    for k in &mut out {
        if k["issue"].as_i64().is_some_and(|n| closed.contains(&n)) {
            k["admitted"] = json!(false);
            k["left_out_why"] = json!("closed");
            k["design_only_waits"] = Value::Null;
        }
        let waits: Vec<i64> = k["design_only_waits"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_i64)
            .collect();
        k["held"] = held_for(c, id, &waits, &[])?;
    }
    Ok(out)
}

/// Issue 1754: of the Issues `issues` an item of range `range` waits for, each whose pull request
/// is held for the person's answer, as `{issue, pending_id, question}`, in that order; null when
/// none is. The task of an Issue is the one `tasks` names beside it (a design-only dispatch's
/// `waits_tasks`), else the open run whose `issue_refs` names it.
fn held_for(
    c: &Connection,
    range: i64,
    issues: &[i64],
    tasks: &[String],
) -> rusqlite::Result<Value> {
    let sqlite = |e: crate::db::Error| match e {
        crate::db::Error::Sqlite(e) => e,
        other => rusqlite::Error::InvalidParameterName(other.to_string()),
    };
    if issues.is_empty() {
        return Ok(Value::Null);
    }
    let slug: String = c.query_row(
        "SELECT p.slug FROM ranges g JOIN projects p ON p.id = g.project_id WHERE g.id = ?1",
        [range],
        |r| r.get(0),
    )?;
    let mut out = Vec::new();
    for (i, issue) in issues.iter().enumerate() {
        let task = match tasks.get(i) {
            Some(t) => Some(t.clone()),
            None => c
                .query_row(
                    "SELECT o.task_id FROM runs o
                     JOIN json_each(CASE WHEN json_valid(o.issue_refs) THEN o.issue_refs
                                         ELSE '[]' END) j
                     WHERE o.status NOT IN ('completed', 'abandoned') AND j.value = ?1
                     ORDER BY o.id LIMIT 1",
                    [issue_ref(&slug, *issue)],
                    |r| r.get(0),
                )
                .optional()?,
        };
        let Some(task) = task else { continue };
        let Some((_, id)) = super::auto_merge::person_hold(c, &task).map_err(sqlite)? else {
            continue;
        };
        let question: String =
            c.query_row("SELECT question FROM pending WHERE id = ?1", [id], |r| {
                r.get(0)
            })?;
        out.push(json!({"issue": issue, "pending_id": id, "question": question}));
    }
    Ok(if out.is_empty() {
        Value::Null
    } else {
        json!(out)
    })
}

const PLACES: [&str; 7] = [
    "not_in",
    "in_work",
    "waiting_person",
    "review",
    "landed",
    "closed",
    "skipped",
];

/// `ranges[]` of `status --json` (spec section 12, table "Range field"): every range not ended,
/// every ended one with a run not closed, and the newest ended range of each project.
pub fn read_ranges(c: &Connection) -> rusqlite::Result<Vec<Value>> {
    let words = crate::daemon::language::all_issue_words(c)?;
    read_ranges_with(c, &words)
}

/// `read_ranges` with the words snapshot the caller already read (Issue 1970).
pub fn read_ranges_with(c: &Connection, words: &[Value]) -> rusqlite::Result<Vec<Value>> {
    let exists: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'ranges')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(Vec::new());
    }
    let ids: Vec<i64> = {
        let mut q = c.prepare(
            "SELECT g.id FROM ranges g WHERE g.status != 'ended'
               OR EXISTS (SELECT 1 FROM runs r WHERE r.range_id = g.id
                          AND r.status NOT IN ('completed', 'abandoned'))
               OR g.id = (SELECT max(e.id) FROM ranges e
                          WHERE e.project_id = g.project_id AND e.status = 'ended')
             ORDER BY g.id",
        )?;
        q.query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    ids.into_iter()
        .map(|id| {
            let mut v = one_range(c, id)?;
            let status = v["status"].as_str().unwrap_or_default().to_string();
            // Issue 1970: what a proposed range will change; what a stopped one changed.
            v["statement"] = super::range_words::statement(c, id, &status, words)?;
            v["report"] = super::range_words::report(c, id, &status)?;
            Ok(v)
        })
        .collect()
}

pub(super) fn one_range(c: &Connection, id: i64) -> rusqlite::Result<Value> {
    let mut v = c.query_row(
        &format!(
            "SELECT g.id, p.slug, g.status, g.ended_reason, g.issues_json, g.takes, g.brief_head,
                g.at_once, g.approval_mode, g.budget_tasks, g.approved_by, g.approved_at,
                g.approved_read_id,
                (SELECT occurred_at FROM events WHERE id = g.approved_read_id),
                (SELECT count(*) FROM runs WHERE range_id = g.id),
                g.budget_hours, g.budget_fixes,
                round((julianday(coalesce(g.ended_at, 'now')) - julianday(g.approved_at)) * 24.0, 3),
                g.follow_ups, g.design_ahead = 1, g.replaces, {COUNTED}
         FROM ranges g JOIN projects p ON p.id = g.project_id WHERE g.id = ?1"
        ),
        [id],
        |r| {
            let issues: String = r.get(4)?;
            Ok(json!({
                "id": r.get::<_, i64>(0)?, "project": r.get::<_, String>(1)?,
                "status": r.get::<_, String>(2)?, "ended_reason": r.get::<_, Option<String>>(3)?,
                "issues": serde_json::from_str::<Value>(&issues).unwrap_or(json!([])),
                "takes": r.get::<_, String>(5)?, "brief_head": r.get::<_, String>(6)?,
                "at_once": r.get::<_, i64>(7)?, "approval_mode": r.get::<_, Option<String>>(8)?,
                "budget": {"tasks": r.get::<_, i64>(9)?, "hours": r.get::<_, Option<f64>>(15)?,
                           "fixes": r.get::<_, i64>(16)?},
                "approved_by": r.get::<_, Option<String>>(10)?,
                "approved_at": r.get::<_, Option<String>>(11)?,
                "approved_read_at": r.get::<_, Option<String>>(13)?,
                // `tasks`: every run of the range; `counted`: the runs that count toward
                // `budget_tasks`, as the fill counts them (Issues 927, 941).
                "used": {"tasks": r.get::<_, i64>(14)?, "hours": r.get::<_, Option<f64>>(17)?,
                         "counted": r.get::<_, i64>(21)?},
                "follow_ups": r.get::<_, String>(18)?,
                "design_ahead": r.get::<_, bool>(19)?,
                "replaces": r.get::<_, Option<i64>>(20)?,
            }))
        },
    )?;
    v["design_first"] = json!(design_first(c, id)?);
    v["model"] = json!(model(c, id)?);
    let lane = is_lane(c, id)?;
    v["lane"] = if lane {
        json!(LANE_TRIAGE)
    } else {
        Value::Null
    };
    let read: Option<(i64, String, bool)> = c
        .query_row(
            "SELECT id, occurred_at, coalesce(json_extract(payload_json, '$.complete'), 0) = 1
             FROM events WHERE kind = 'range_read' AND json_extract(payload_json, '$.range_id') = ?1
             ORDER BY id DESC LIMIT 1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    // The read an approval is made on: the newest complete one.
    let complete: Option<i64> = c
        .query_row(
            "SELECT id FROM events WHERE kind = 'range_read'
               AND json_extract(payload_json, '$.range_id') = ?1
               AND json_extract(payload_json, '$.complete') = 1 ORDER BY id DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    v["read_id"] = json!(complete);
    v["read_at"] = json!(read.as_ref().map(|r| r.1.clone()));
    v["read_complete"] = json!(read.as_ref().map(|r| r.2));
    let skipped = events_of(c, id, "belt_skipped")?;
    v["skipped"] = Value::Array(
        skipped
            .iter()
            .map(|(_, _, p)| json!({"issue": p["issue"], "reason": p["reason"]}))
            .collect(),
    );
    v["candidates"] = Value::Array(candidates(c, id)?);
    // The two counts a free slot needs below their limits (belt.md 3.2), as the read compared
    // them (Issue 613).
    // A lane's count is its project's lane count (Issue 1430); `busy` stays the ordinary count.
    let in_range = if lane {
        let project: i64 =
            c.query_row("SELECT project_id FROM ranges WHERE id = ?1", [id], |r| {
                r.get(0)
            })?;
        lane_count_in(c, project)?
    } else {
        range_count_in(c, id)?
    };
    v["slots"] = json!({
        "in_range": in_range,
        "at_once": v["at_once"],
        "busy": busy_in(c)?,
        "max_concurrent_workers": recorded_capacity(c)?,
    });
    let items = items(c, id, &v, &skipped)?;
    let mut places = Map::new();
    for p in PLACES {
        let n = items.iter().filter(|i| i["place"] == json!(p)).count();
        places.insert(p.into(), json!(n));
    }
    v["items"] = Value::Array(items);
    v["places"] = Value::Object(places);
    let (stops, taken) = stops(c, id)?;
    v["stops"] = Value::Array(stops);
    v["stops_taken"] = taken;
    Ok(v)
}

/// The events of `kind` of range `id`: (id, occurred_at, payload).
fn events_of(c: &Connection, id: i64, kind: &str) -> rusqlite::Result<Vec<(i64, String, Value)>> {
    let mut q = c.prepare(
        "SELECT id, occurred_at, payload_json FROM events WHERE kind = ?2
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

fn item(issue: &Value, title: Value, place: &str) -> Value {
    json!({"issue": issue, "title": title, "place": place, "why": null, "stage": null,
           "since": null, "task_id": null, "pr": null, "pr_title": null, "current_repo": null,
           "current_pr": null, "held": null, "ended": null})
}

/// The item of the run of `task`, dispatched for `issue` (belt.md 7.1): its place, stage, why and
/// since as `ranges[].items[]` and `belt[]` show them. None when the task has no run.
fn run_item(c: &Connection, issue: i64, task: &str) -> rusqlite::Result<Option<Value>> {
    let run: Option<(i64, String, String, Option<String>, String)> = c
        .query_row(
            "SELECT r.id, r.status, r.title, r.completed_at, r.dispatched_at FROM runs r
             WHERE r.task_id = ?1",
            [&task],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((run, status, title, completed, dispatched)) = run else {
        return Ok(None);
    };
    let mut it = item(&json!(issue), json!(title), "in_work");
    it["task_id"] = json!(task);
    it["since"] = json!(dispatched);
    // Issue 569: the current pull request of a run not closed, so that a reader finds the row of
    // a pull request another run is listed with. A closed run's landing is `pr`.
    if !matches!(status.as_str(), "completed" | "abandoned") {
        let (repo, pr): (Option<String>, Option<i64>) = c.query_row(
            &format!(
                "SELECT {}, {} FROM runs r WHERE r.id = ?1",
                current_pr_sql("r", "repo"),
                current_pr_sql("r", "pr")
            ),
            [run],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if let (Some(repo), Some(pr)) = (repo, pr) {
            it["current_repo"] = json!(repo);
            it["current_pr"] = json!(pr);
        }
    }
    // Issue 1585: not a hand-merge request whose pull request is with GitHub.
    let held = json!(super::door::with_github(c)?).to_string();
    let stop: Option<(String, String)> = c
        .query_row(
            "SELECT coalesce(json_extract(context_json, '$.stop_line'), 'decision') || ': '
                    || p.question, p.created_at
             FROM pending p WHERE p.run_id = ?1 AND p.status = 'escalated'
               AND p.id NOT IN (SELECT value FROM json_each(?2))
             ORDER BY p.id LIMIT 1",
            params![run, held],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    // A design-only run (belt.md 4.3, 7.1): `design_only` at work, `waits_landing #<n>` in
    // review once its design is reported, until what it waits for has landed.
    // Only a run still open waits: an abandoned or closed one is placed by its status.
    let landing: bool = c.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM runs r WHERE r.id = ?1
               AND r.status IN ('queued', 'in_use', 'suspended', 'parked') AND {LANDING_WAIT})"
        ),
        [run],
        |r| r.get(0),
    )?;
    let open_wait = super::ahead::open_wait(c, task)?;
    // Issue 1754: what it waits for that is held for the person's answer.
    if let Some(wait) = &open_wait {
        let range: Option<i64> =
            c.query_row("SELECT range_id FROM runs WHERE id = ?1", [run], |r| {
                r.get(0)
            })?;
        if let Some(range) = range {
            it["held"] = held_for(c, range, &wait.issues, &wait.tasks)?;
        }
    }
    if let Some((why, since)) = stop {
        it["place"] = json!("waiting_person");
        it["why"] = json!(why.lines().next().unwrap_or_default());
        it["since"] = json!(since);
        // Its terminal let go while it waits (Issue 283).
        if status == "parked" {
            it["stage"] = json!("parked");
        }
    } else if status == "review"
        && let Some(pr) = super::serial::waits_for_pr(c, task)?
    {
        // Issue 1845: its push waits for the other task's pull request.
        it["place"] = json!("review");
        if let Some(at) = newest_event_at(c, run, "run_in_review")? {
            it["since"] = json!(at);
        }
        it["stage"] = json!(format!("waits_landing #{pr}"));
    } else if landing && let Some(wait) = &open_wait {
        it["place"] = json!("review");
        // In review since its newest design report (spec 5.8: it waits from there).
        if let Some(at) = newest_event_at(c, run, "design_reported")? {
            it["since"] = json!(at);
        }
        it["stage"] = json!(format!(
            "waits_landing {}",
            wait.issues
                .iter()
                .map(|n| format!("#{n}"))
                .collect::<Vec<_>>()
                .join(" ")
        ));
    } else {
        match status.as_str() {
            "review" => {
                it["place"] = json!("review");
                // In review since the done report that moved it there (Issue 414); a run
                // moved before `run_in_review` was written keeps its dispatch.
                if let Some(at) = newest_event_at(c, run, "run_in_review")? {
                    it["since"] = json!(at);
                }
                // The watch of its current pull request (Issue 357), of any run (Issue 569: a
                // run that shares the pull request, or registered a head another run's row
                // watches), of the pull request's newest registered head first: a pull request
                // registered again keeps its older row, behind another's newer one, and so does
                // a head it returns to. Its result at the pull request's newest registered head
                // is the one `pull_requests[].ci` reads (`pr_ci`), so that two watch rows of one
                // head (a repository registered in another case) cannot make the two disagree;
                // the row's own conclusion only where that read has none.
                let watch: Option<(String, Option<String>, String, i64, String)> = c
                    .query_row(
                        &format!(
                            "SELECT w.status, w.conclusion, w.repo, w.pr,
                                    coalesce({head}, w.head_oid)
                             FROM pr_watches w
                             JOIN runs r ON r.id = ?1
                             WHERE {}
                             ORDER BY coalesce(lower(w.head_oid) = lower({head}), 0) DESC,
                                      w.id DESC
                             LIMIT 1",
                            is_current_pr_sql("r", "w.repo", "w.pr"),
                            head = pr_head_sql("w.repo", "w.pr")
                        ),
                        [run],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                    )
                    .optional()?;
                it["stage"] = json!(match watch {
                    None => "no_pr",
                    Some((s, conclusion, repo, pr, head)) => {
                        match pr_ci(c, &repo, pr, &head)?.as_deref() {
                            Some("passed") => "to_land",
                            Some(_) => "ci",
                            None if s == "completed" && conclusion.as_deref() == Some("passed") => {
                                "to_land"
                            }
                            None => "ci",
                        }
                    }
                });
            }
            "completed" => {
                // A merge of its current pull request only (Issue 357): one of a pull request
                // it replaced is not its landing.
                let merged: Option<String> = c
                    .query_row(
                        &format!(
                            "SELECT m.payload_json FROM events m JOIN runs r ON r.id = m.run_id
                             WHERE m.kind = 'pr_merged' AND m.run_id = ?1 AND {}
                             ORDER BY m.id DESC LIMIT 1",
                            is_current_pr_sql(
                                "r",
                                "json_extract(m.payload_json, '$.repo')",
                                "json_extract(m.payload_json, '$.pr')"
                            )
                        ),
                        [run],
                        |r| r.get(0),
                    )
                    .optional()?;
                it["since"] = json!(completed);
                match merged.and_then(|p| serde_json::from_str::<Value>(&p).ok()) {
                    Some(m) => {
                        it["place"] = json!("landed");
                        it["pr"] = m["pr"].clone();
                        it["pr_title"] = m["title"].clone();
                    }
                    None => {
                        it["place"] = json!("closed");
                        it["why"] = json!("no merge recorded");
                        it["ended"] = json!(ending(c, run, issue, &title, true)?);
                    }
                }
            }
            "abandoned" => {
                it["place"] = json!("skipped");
                it["why"] = json!("abandoned");
                it["since"] = json!(completed);
                it["ended"] = json!(ending(c, run, issue, &title, false)?);
            }
            _ => {
                let stage: Option<String> = c
                    .query_row(
                        "SELECT stage FROM run_launch WHERE run_id = ?1 ORDER BY id DESC LIMIT 1",
                        [run],
                        |r| r.get(0),
                    )
                    .optional()?;
                it["stage"] = json!(if status == "failed" {
                    "launch_failed"
                } else if open_wait.is_some() {
                    "design_only"
                } else if status == "in_use" && stage.as_deref() == Some("verified") {
                    "at_work"
                } else {
                    "launching"
                });
            }
        }
    }
    Ok(Some(it))
}

/// Issue 1831: how many scans after a run's close are read for its Issue in the backlog.
const SCANS_AFTER_CLOSE: i64 = 8;

/// Issue 1831: how the closed run `run` of `issue` ended, from its records, when it never had a
/// pull request; None when none of them tells, or it had one. `completed` is a plain close: a
/// done report was made and nothing was left unsaved.
fn ending(
    c: &Connection,
    run: i64,
    issue: i64,
    title: &str,
    completed: bool,
) -> rusqlite::Result<Option<&'static str>> {
    let had_pr: bool = c.query_row(
        &format!(
            "SELECT {} IS NOT NULL FROM runs r WHERE r.id = ?1",
            current_pr_sql("r", "pr")
        ),
        [run],
        |r| r.get(0),
    )?;
    if had_pr {
        return Ok(None);
    }
    let of_range: Option<(i64, Option<String>)> = c
        .query_row(
            "SELECT r.range_id, p.origin_url FROM runs r JOIN ranges g ON g.id = r.range_id
             JOIN projects p ON p.id = g.project_id WHERE r.id = ?1",
            [run],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((range, repo_url)) = of_range else {
        return Ok(None);
    };
    // A decide Issue says so in its title, as the run recorded it at dispatch: a rename since
    // does not change what the row says.
    if completed && title.starts_with("Decide:") {
        return Ok(Some("decided"));
    }
    // The newest answer of a question of the run that the person decided, when it is a "no" to
    // the design or to a plain question: a "no" about a name, the scope, the order, a stop line,
    // review rounds or a hold does not end a run. `kind` is `pending add`'s `stop_kind`,
    // `asks_line` its `stop_line`.
    let declined: Option<bool> = c
        .query_row(
            "SELECT coalesce(answer = 'no'
                    AND coalesce(json_extract(context_json, '$.kind'), 'design') = 'design'
                    AND coalesce(json_extract(context_json, '$.stop_line'), 'decision')
                        = 'decision'
                    AND coalesce(json_extract(context_json, '$.asks_line'), 'own') = 'own'
                    AND json_extract(context_json, '$.review_rounds') IS NULL
                    AND json_extract(context_json, '$.hold') IS NULL
                    AND json_extract(context_json, '$.by') IS NULL, 0)
             FROM pending
             WHERE run_id = ?1 AND kind = 'question' AND status = 'answered'
               AND coalesce(json_extract(context_json, '$.decided_by'), answered_by) = ?2
             ORDER BY answered_at DESC, id DESC LIMIT 1",
            params![run, crate::spec::AGENT_PERSON],
            |r| r.get(0),
        )
        .optional()?;
    if declined == Some(true) {
        return Ok(Some("declined"));
    }
    if !completed {
        return Ok(Some("not_landed"));
    }
    let repo = match read_repo(c, range)? {
        Some(r) => Some(r),
        None => repo_url.and_then(|u| super::triage::owner_repo_from_url(&u)),
    };
    let Some(repo) = repo else {
        return Ok(None);
    };
    // The first scans since the close, not the newest, so that the row keeps its words once the
    // Issue is taken up; and only those, since the status read pays this for each such row. A
    // failed scan listed nothing, and one under way at the close (`through_close_id` before it)
    // read the labels of before: neither counts.
    let backlog: bool = c.query_row(
        "SELECT EXISTS (SELECT 1
           FROM (SELECT e.payload_json
                   FROM events e,
                        (SELECT max(id) AS id FROM events
                          WHERE run_id = ?1 AND kind = 'run_closed') closed
                  WHERE e.kind = 'work_discovery_scanned' AND e.id > closed.id
                    AND json_extract(e.payload_json, '$.status') IS NOT 'error'
                    AND (json_type(e.payload_json, '$.through_close_id') IS NULL
                         OR json_extract(e.payload_json, '$.through_close_id') >= closed.id)
                  ORDER BY e.id LIMIT ?3) s,
                json_each(s.payload_json, '$.backlog_refs') j
          WHERE lower(j.value) = ?2)",
        params![
            run,
            format!("{repo}#{issue}").to_lowercase(),
            SCANS_AFTER_CLOSE
        ],
        |r| r.get(0),
    )?;
    Ok(backlog.then_some("backlog"))
}

/// The whole range as a list (belt.md 7.1): items with a run by their `belt_dispatched`, skipped
/// ones by their `belt_skipped`, then the rest of the newest read in its order.
fn items(
    c: &Connection,
    id: i64,
    range: &Value,
    skipped: &[(i64, String, Value)],
) -> rusqlite::Result<Vec<Value>> {
    let title_of = |issue: i64| -> rusqlite::Result<Value> {
        Ok(json!(
            c.query_row(
                "SELECT title FROM range_candidates WHERE range_id = ?1 AND issue = ?2",
                params![id, issue],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        ))
    };
    let mut placed: Vec<(i64, Value)> = Vec::new();
    let mut seen = BTreeSet::new();
    for (eid, _, p) in events_of(c, id, "belt_dispatched")? {
        let issue = p["issue"].as_i64().unwrap_or(0);
        let task = p["task_id"].as_str().unwrap_or("").to_string();
        seen.insert(issue);
        if let Some(it) = run_item(c, issue, &task)? {
            placed.push((eid, it));
        }
    }
    for (eid, at, p) in skipped {
        let issue = p["issue"].as_i64().unwrap_or(0);
        if !seen.insert(issue) {
            continue;
        }
        let mut it = item(&json!(issue), title_of(issue)?, "skipped");
        it["why"] = p["reason"].clone();
        it["since"] = json!(at);
        placed.push((*eid, it));
    }
    placed.sort_by_key(|(e, _)| *e);
    let mut out: Vec<Value> = placed.into_iter().map(|(_, i)| i).collect();
    // The runs that count toward `budget_tasks`, as the fill counts them (Issue 927).
    let budget_spent = range["used"]["counted"].as_i64() >= range["budget"]["tasks"].as_i64()
        || matches!(
            (range["used"]["hours"].as_f64(), range["budget"]["hours"].as_f64()),
            (Some(used), Some(budget)) if used >= budget
        )
        || c.query_row(
            &format!("SELECT {HOURS_RECORDED} FROM ranges g WHERE g.id = ?1"),
            [id],
            |r| r.get::<_, bool>(0),
        )?;
    let mut q = c.prepare(
        "SELECT issue, title, admitted, left_out_why, body, waits_json FROM range_candidates
         WHERE range_id = ?1 ORDER BY waits_json IS NOT NULL, position",
    )?;
    type Row = (i64, String, bool, Option<String>, String, Option<String>);
    let rest: Vec<Row> = q
        .query_map([id], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get::<_, i64>(2)? == 1,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let closed = closed_since(c, id)?.unwrap_or_default();
    for (issue, title, admitted, why, body, waits) in rest {
        if seen.contains(&issue) {
            continue;
        }
        let (admitted, why, waits) = if closed.contains(&issue) {
            (false, Some("closed".to_string()), None)
        } else {
            (admitted, why, waits)
        };
        let mut it = item(&json!(issue), json!(title), "not_in");
        it["why"] = json!(match (admitted, why) {
            (false, Some(w)) => w,
            (false, None) => "left out".into(),
            (true, _) if range["status"] != json!("active") =>
                format!("range {}", range["status"].as_str().unwrap_or("")),
            (true, _) if budget_spent => "budget".into(),
            (true, _) => kept_out(c, id, range, issue, &body, waits.as_deref())?,
        });
        // Issue 1754: what it waits for that is held for the person's answer.
        let waited: Vec<i64> = waits
            .as_deref()
            .and_then(|w| serde_json::from_str(w).ok())
            .unwrap_or_default();
        it["held"] = held_for(c, id, &waited, &[])?;
        out.push(it);
    }
    Ok(out)
}

/// Why an admitted candidate of an active range with budget left is not in yet (Issue 613, belt.md
/// 7.1): the first of these that holds. No complete read since the approval or resume
/// (`not read since approval`, or `read failed: <error>` when the newest read was made since and
/// failed, Issue 756); an open run that names the Issue, opened since the read admitted
/// it (`run <task>`, the words the read writes when it leaves such a candidate out; Issue 755); a
/// ready candidate held for a dependency's landing (`waits_landing #<n>`); one admitted for its
/// design whose waited task may not be waited for (`waits_for #<n>`); the range's count at its
/// `at_once`; `makibad`'s count at `max_concurrent_workers` (`ranges[].slots`). `no_slot` when both
/// counts have room by this read (the next fill takes it) or `makibad`'s capacity is not recorded.
fn kept_out(
    c: &Connection,
    id: i64,
    range: &Value,
    issue: i64,
    body: &str,
    waits: Option<&str>,
) -> rusqlite::Result<String> {
    let sqlite = |e: crate::db::Error| match e {
        crate::db::Error::Sqlite(e) => e,
        // Not reached: the read runs no writer call.
        other => rusqlite::Error::InvalidParameterName(other.to_string()),
    };
    if fresh_read_in(c, id)?.is_none() {
        // The newest read, when it was made since the approval or resume and failed (Issue 756).
        let failed: Option<Option<String>> = c
            .query_row(
                "SELECT json_extract(e.payload_json, '$.error') FROM events e
                 WHERE e.kind = 'range_read'
                   AND json_extract(e.payload_json, '$.range_id') = ?1
                   AND coalesce(json_extract(e.payload_json, '$.complete'), 0) != 1
                   AND json_extract(e.payload_json, '$.activation') IS (
                       SELECT max(a.id) FROM events a
                       WHERE a.kind IN ('range_approved','range_resumed')
                         AND json_extract(a.payload_json, '$.range_id') = ?1)
                   AND e.id = (SELECT max(n.id) FROM events n WHERE n.kind = 'range_read'
                                 AND json_extract(n.payload_json, '$.range_id') = ?1)",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        return Ok(match failed {
            Some(Some(error)) => format!("read failed: {error}"),
            Some(None) => "read failed".into(),
            None => "not read since approval".into(),
        });
    }
    let slug = range["project"].as_str().unwrap_or("");
    let other: Option<String> = c
        .query_row(
            "SELECT o.task_id FROM runs o
             JOIN json_each(CASE WHEN json_valid(o.issue_refs) THEN o.issue_refs ELSE '[]' END) j
             WHERE o.status NOT IN ('completed', 'abandoned') AND j.value = ?1
             ORDER BY o.id LIMIT 1",
            [issue_ref(slug, issue)],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(t) = other {
        return Ok(format!("run {t}"));
    }
    match waits {
        None => {
            let repo = read_repo(c, id)?;
            if let Err(d) = landings_or_held(c, slug, repo.as_deref(), body).map_err(sqlite)? {
                return Ok(format!("waits_landing #{d}"));
            }
        }
        Some(j) => {
            for d in serde_json::from_str::<Vec<i64>>(j).unwrap_or_default() {
                if ahead_of(c, id, d)?.is_none() {
                    return Ok(format!("waits_for #{d}"));
                }
            }
        }
    }
    let slots = &range["slots"];
    if slots["in_range"].as_i64() >= slots["at_once"].as_i64() {
        return Ok("at_once".into());
    }
    // A lane's worker is on top of `max_concurrent_workers` (Issue 1430): never held by it.
    if range["lane"].is_string() {
        return Ok("no_slot".into());
    }
    if let (Some(busy), Some(cap)) = (
        slots["busy"].as_i64(),
        slots["max_concurrent_workers"].as_i64(),
    ) && busy >= cap
    {
        return Ok("max_concurrent_workers".into());
    }
    Ok("no_slot".into())
}

/// The capacity the fill holds runs against: the person's number (Issue 1740), otherwise the
/// `max_concurrent_workers` the running `makibad` recorded in its `dispatcher_started` (the
/// newest of the pid in `dispatcher`, at or after its `started_at`, as the person's `status` reads
/// its mode and session). None when neither is recorded.
pub(super) fn recorded_capacity(c: &Connection) -> rusqlite::Result<Option<i64>> {
    if let Some(n) = super::dispatch::stored_capacity(c)? {
        return Ok(Some(n as i64));
    }
    Ok(c.query_row(
        "SELECT json_extract(e.payload_json, '$.max_concurrent_workers')
         FROM events e JOIN dispatcher d ON d.id = 1
         WHERE e.kind = 'dispatcher_started'
           AND json_extract(e.payload_json, '$.pid') = d.pid
           AND e.occurred_at >= d.started_at
         ORDER BY e.id DESC LIMIT 1",
        [],
        |r| r.get::<_, Option<i64>>(0),
    )
    .optional()?
    .flatten())
}

/// `belt[]` of `status --json` (belt.md 7, step 5; spec section 12, table "Belt field"): every run
/// of a range not `completed` or `abandoned`, by run id, with the place and stage of its item in
/// `ranges[].items[]`, whether it counts against its range's `at_once`, the stop it waits on and
/// the Issues a design-only run still waits for.
pub fn read_belt(c: &Connection) -> rusqlite::Result<Vec<Value>> {
    let exists: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'ranges')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(Vec::new());
    }
    let runs: Vec<(i64, i64, String, bool)> = c
        .prepare(&format!(
            "SELECT r.id, r.range_id, r.task_id, {} FROM runs r
             WHERE r.range_id IS NOT NULL AND r.status NOT IN ('completed', 'abandoned')
             ORDER BY r.id",
            counts_sql()
        ))?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::new();
    for (run, range, task, counts) in runs {
        let issue: Option<i64> = c
            .query_row(
                "SELECT json_extract(payload_json, '$.issue') FROM events
                 WHERE run_id = ?1 AND kind = 'belt_dispatched' ORDER BY id LIMIT 1",
                [run],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let it = match issue {
            Some(n) => run_item(c, n, &task)?,
            None => None,
        };
        let field = |name: &str| it.as_ref().map_or(Value::Null, |i| i[name].clone());
        // The stop it waits on: the newest `belt_stopped` of the run whose entry is still escalated
        // and is not a hand-merge request whose pull request is with GitHub (Issue 1585).
        let held = json!(super::door::with_github(c)?).to_string();
        let stop: Option<(String, String, i64)> = c
            .query_row(
                "SELECT json_extract(e.payload_json, '$.line'),
                        json_extract(e.payload_json, '$.reason'),
                        json_extract(e.payload_json, '$.pending_id')
                 FROM events e JOIN pending p
                      ON p.id = json_extract(e.payload_json, '$.pending_id')
                 WHERE e.run_id = ?1 AND e.kind = 'belt_stopped' AND p.status = 'escalated'
                   AND p.id NOT IN (SELECT value FROM json_each(?2))
                 ORDER BY e.id DESC LIMIT 1",
                params![run, held],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (line, reason, pending) = match stop {
            Some((l, r, p)) => (json!(l), json!(r), json!(p)),
            None => (Value::Null, Value::Null, Value::Null),
        };
        out.push(json!({
            "range_id": range, "task_id": task, "issue": issue,
            "place": field("place"), "stage": field("stage"), "since": field("since"),
            "counts": counts, "stop_line": line, "stop_reason": reason, "pending_id": pending,
            "waits_for": super::ahead::still_waits_for(c, &task)?,
        }));
    }
    Ok(out)
}

/// The stops of line 1 of the range (belt.md 5.2), any status, and per kind how many were
/// answered as recommended.
fn stops(c: &Connection, id: i64) -> rusqlite::Result<(Vec<Value>, Value)> {
    let mut q = c.prepare(
        "SELECT p.id, r.task_id, p.question, json_extract(p.context_json, '$.kind'),
                json_extract(p.context_json, '$.recommend_answer'), p.answer, p.status
         FROM pending p LEFT JOIN runs r ON r.id = p.run_id
         WHERE json_extract(p.context_json, '$.range_id') = ?1
           AND json_extract(p.context_json, '$.stop_line') = 'decision'
         ORDER BY p.id",
    )?;
    let rows: Vec<Value> = q
        .query_map([id], |r| {
            let question: String = r.get(2)?;
            Ok(
                json!({"id": r.get::<_, i64>(0)?, "task_id": r.get::<_, Option<String>>(1)?,
                      "question": question.lines().next().unwrap_or_default(),
                      "kind": r.get::<_, Option<String>>(3)?.unwrap_or_else(|| "other".into()),
                      "recommend_answer": r.get::<_, Option<String>>(4)?,
                      "answer": r.get::<_, Option<String>>(5)?,
                      "status": r.get::<_, String>(6)?}),
            )
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut taken = Map::new();
    for s in &rows {
        let kind = s["kind"].as_str().unwrap_or("other").to_string();
        let e = taken
            .entry(kind)
            .or_insert_with(|| json!({"stops": 0, "as_recommended": 0}));
        e["stops"] = json!(e["stops"].as_i64().unwrap_or(0) + 1);
        if s["answer"].is_string() && s["answer"] == s["recommend_answer"] {
            e["as_recommended"] = json!(e["as_recommended"].as_i64().unwrap_or(0) + 1);
        }
    }
    Ok((rows, Value::Object(taken)))
}

/// One line for a renewed secretary, first in its resume brief (belt.md 3.4): the ranges in force.
pub(super) fn in_force_line(w: &StateWriter) -> Result<Option<String>> {
    let mut q = w.conn().prepare(
        "SELECT printf('#%d %s %s', g.id, p.slug, g.status) FROM ranges g
         JOIN projects p ON p.id = g.project_id WHERE g.status != 'ended' ORDER BY g.id",
    )?;
    let rows: Vec<String> = q
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    Ok((!rows.is_empty()).then(|| {
        format!(
            "Ranges in force: {}. Read them with the status tool before anything else: makibad dispatches their tasks itself.",
            rows.join(", ")
        )
    }))
}

#[cfg(test)]
pub(in crate::daemon) mod tests {
    use super::*;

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
        };
        let issue = |n: i64| {
            json!({"number": n, "title": "t", "body": "Depends on the belt's step 2.",
                   "labels": [], "comments": [], "createdAt": "2026-11-01T00:00:00Z"})
        };
        let f = Fetched {
            repo: "o/p".into(),
            open: vec![issue(31), issue(32)],
            prs: Vec::new(),
            views: BTreeMap::new(),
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
        };
        let issue = |n: i64, body: &str, at: &str| {
            json!({"number": n, "title": "t", "body": body, "labels": [{"name": "bug"}],
                   "comments": [], "createdAt": at})
        };
        let f = Fetched {
            repo: "o/p".into(),
            open: vec![
                issue(5, "The parent.", "2026-11-01T00:00:00Z"),
                issue(6, "Follow-up of #5", "2026-11-23T00:00:00Z"),
            ],
            prs: Vec::new(),
            views: BTreeMap::new(),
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
        };
        let issue = |n: i64, body: &str| {
            json!({"number": n, "title": "t", "body": body, "labels": [], "comments": [],
                   "createdAt": "2026-11-23T00:00:00Z"})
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
        };
        let issue = |n: i64, body: &str, at: &str| {
            json!({"number": n, "title": "t", "body": body, "labels": [], "comments": [],
                   "createdAt": at})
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
