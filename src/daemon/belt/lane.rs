//! The triage lane SQL and the triage lane the person's setting keeps.

use crate::db::Result;
use crate::db::writer::StateWriter;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;

use crate::daemon::belt::fill::counts_sql;
use crate::daemon::belt::propose::{NewRange, insert_proposal, ledger_for_lane};
use crate::daemon::belt::{DEFAULT_FIXES, end_told, event};

/// The one kind of lane (Issue 1430): a range the person proposes and approves, beside the
/// project's ordinary range, whose worker is on top of `max_concurrent_workers` and which takes
/// only Issues that serve a clause of the project's goal ledger, in the ledger's order.
pub const LANE_TRIAGE: &str = "triage";

/// SQL: whether the range whose id is the expression `id` is a triage lane, as its
/// `range_proposed` says.
pub(crate) fn lane_sql(id: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM events le WHERE le.kind = 'range_proposed'
           AND json_valid(le.payload_json) AND json_extract(le.payload_json, '$.range_id') = +{id}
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
pub(super) fn lane_count_sql() -> String {
    format!(
        "SELECT count(*) FROM runs r JOIN ranges lg ON lg.id = r.range_id
         WHERE lg.project_id = ?1 AND {} AND {}",
        lane_sql("lg.id"),
        counts_sql()
    )
}

/// The runs of the project's lanes that count now (`lane_count_sql`).
pub(super) fn lane_count_in(c: &Connection, project_id: i64) -> rusqlite::Result<i64> {
    c.query_row(&lane_count_sql(), [project_id], |r| r.get(0))
}

/// Issue 2932: how many tasks that a project's lanes started from an Issue with the stop line
/// `decision` may be without the person's yes to their design at a time.
pub const LANE_DESIGNS_MAX: i64 = 3;

/// The tasks `LANE_DESIGNS_MAX` limits, of the project of range `id`: of every lane of it, ended
/// ones included, being written or waiting for the answer. A failed launch keeps its place, since
/// it may be launched again.
pub(super) fn designs_open(c: &Connection, id: i64) -> rusqlite::Result<i64> {
    c.query_row(
        &format!(
            "SELECT count(*) FROM runs r JOIN ranges lg ON lg.id = r.range_id
             WHERE lg.project_id = (SELECT project_id FROM ranges WHERE id = ?1) AND {}",
            crate::daemon::design_approval::undecided_sql("r")
        ),
        [id],
        |r| r.get(0),
    )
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
pub(super) fn setting_lane_sql(id: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM events se WHERE se.kind = 'range_proposed'
           AND json_valid(se.payload_json) AND json_extract(se.payload_json, '$.range_id') = +{id}
           AND json_extract(se.payload_json, '$.setting') IS NOT NULL)"
    )
}

/// The `config_set` range `id` was started under, when the setting started it.
pub(super) fn setting_of(c: &Connection, id: i64) -> rusqlite::Result<Option<i64>> {
    c.query_row(
        "SELECT json_extract(payload_json, '$.setting') FROM events WHERE kind = 'range_proposed'
           AND json_valid(payload_json)
           AND json_extract(payload_json, '$.range_id') = ?1 ORDER BY id LIMIT 1",
        [id],
        |r| r.get(0),
    )
    .optional()
    .map(Option::flatten)
}

/// A project whose newest `triage_lane` setting is `on`: that `config_set`, who made it and when,
/// and the merge approval mode it was made under.
pub(super) struct SettingOn {
    project: i64,
    slug: String,
    setting: i64,
    actor: String,
    at: String,
    mode: Option<String>,
}

/// The active projects whose newest `triage_lane` setting is `on`. The `config_set` rows are the
/// person's own setting acts, few beside the rest of the ledger.
pub(super) fn settings_on(c: &Connection) -> rusqlite::Result<Vec<SettingOn>> {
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

/// The `triage_lanes` the person set for project `slug` (Issue 2403), 1 when never set.
pub fn lanes_set(c: &Connection, slug: &str) -> rusqlite::Result<i64> {
    Ok(
        crate::daemon::language::get(c, slug, crate::daemon::settings::TRIAGE_LANES_KEY)?
            .and_then(|v| v.parse::<i64>().ok())
            .filter(|n| *n >= 1)
            .unwrap_or(crate::daemon::settings::TRIAGE_LANES_DEFAULT),
    )
}

/// The `at_once` of project `slug`'s setting lane now: `lanes_set`, and at most
/// `max_concurrent_workers`, which stays the organization's cap over all lanes.
fn lanes_wanted(c: &Connection, slug: &str) -> rusqlite::Result<i64> {
    let capacity = crate::daemon::dispatch::capacity(c)? as i64;
    Ok(lanes_set(c, slug)?.min(capacity).max(1))
}

/// The triage lane of project `project` that is `active` or `paused`, if any: (id, started by the
/// setting).
pub(super) fn live_lane(c: &Connection, project: i64) -> rusqlite::Result<Option<(i64, bool)>> {
    c.query_row(
        &format!(
            "SELECT g.id, {} FROM ranges g WHERE g.project_id = ?1
               AND g.status IN ('active', 'paused') AND {}
             ORDER BY g.id DESC LIMIT 1",
            setting_lane_sql("g.id"),
            lane_sql("g.id")
        ),
        [project],
        |r| r.try_into(),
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
        if let Some((_, true)) = live_lane(w.conn(), on.project)? {
            sync_lane_limit(w, &on)?;
            continue;
        }
        if live_lane(w.conn(), on.project)?.is_some() {
            continue;
        }
        let newest: Option<(i64, Option<String>, Option<i64>)> = w
            .conn()
            .query_row(
                &format!(
                    "SELECT g.id, g.ended_reason,
                            (SELECT max(x.id) FROM events x WHERE x.kind = 'range_ended'
                               AND json_valid(x.payload_json)
                               AND json_extract(x.payload_json, '$.range_id') = +g.id)
                     FROM ranges g WHERE g.project_id = ?1 AND g.status = 'ended' AND {}
                     ORDER BY g.id DESC LIMIT 1",
                    setting_lane_sql("g.id")
                ),
                [on.project],
                |r| r.try_into(),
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
        let now = crate::daemon::gate::project_mode(w.conn(), Some(&on.slug))?;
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

/// Issue 2403: the live lane the setting `on` started takes the number the person set, within
/// `max_concurrent_workers`; runs above a lowered number finish and are not replaced.
fn sync_lane_limit(w: &StateWriter, on: &SettingOn) -> Result<()> {
    if let Some((id, true)) = live_lane(w.conn(), on.project)? {
        let wanted = lanes_wanted(w.conn(), &on.slug)?;
        // Read first (Issue 2970): a write statement takes the write lock even when it changes
        // nothing.
        let off: bool = w.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM ranges WHERE id = ?1 AND at_once != ?2)",
            params![id, wanted],
            |r| r.get(0),
        )?;
        if off {
            w.conn().execute(
                "UPDATE ranges SET at_once = ?2 WHERE id = ?1",
                params![id, wanted],
            )?;
        }
    }
    Ok(())
}

/// `sync_lane_limit` for each project the setting is on for: the start of every fill, so that a
/// number or a capacity changed since the last fill holds before this one dispatches.
pub fn sync_lane_limits(w: &StateWriter) -> Result<()> {
    for on in settings_on(w.conn())? {
        sync_lane_limit(w, &on)?;
    }
    Ok(())
}

/// The one record and notice of a setting held for `reason` (Issue 2151): once per setting.
pub(super) fn held(w: &StateWriter, on: &SettingOn, reason: &str, body: &str) -> Result<()> {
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
    crate::daemon::door::notice_untasked(w, crate::spec::AGENT_SECRETARY, body)?;
    Ok(())
}

/// Start the lane of setting `on` (Issue 2151): proposed and approved in one transaction, by the
/// setting, with no `range approve` and no pending entry. `follows`: the lane whose spent budget
/// this one takes over, which it replaces.
pub(super) fn start_setting_lane(
    w: &StateWriter,
    on: &SettingOn,
    follows: Option<i64>,
) -> Result<()> {
    let origin: Option<String> = w.conn().query_row(
        "SELECT origin_url FROM projects WHERE id = ?1",
        [on.project],
        |r| r.get(0),
    )?;
    let repo = crate::daemon::triage::repo_of(
        &on.slug,
        origin.as_deref(),
        &crate::daemon::prepare::repos_from_env(),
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
            at_once: lanes_wanted(w.conn(), &on.slug)?,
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
    let who = crate::daemon::door::who(&on.actor).to_lowercase();
    let (slug, at) = (&on.slug, &on.at);
    let body = match follows {
        Some(old) => format!(
            "makibad restarted the triage lane of project {slug}: range {old} spent its budget of {SETTING_LANE_BUDGET} tasks, so it started triage lane {id} on the setting triage_lane, which is still on ({who} set it on at {at}). It takes up after the Issues range {old} took."
        ),
        None => format!(
            "makibad started triage lane {id} of project {slug} on the setting triage_lane ({who} set it on at {at}, under merge approval mode {mode}): one worker takes the goal ledger's Issues in its order, {SETTING_LANE_BUDGET} tasks a lane, and makibad starts the next lane when they are spent. No range approve is asked. The person turns it off with makiba config set triage_lane off --project {slug}."
        ),
    };
    crate::daemon::door::notice_untasked(w, crate::spec::AGENT_SECRETARY, &body)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue 2975: a `range_id` of the other JSON type names no range, though its digits are the
    /// range's. makibad writes the number.
    #[test]
    fn a_range_is_named_by_a_number_not_by_a_text_of_the_same_digits() {
        let c = crate::db::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE ranges (id INTEGER PRIMARY KEY);
             CREATE TABLE events (id INTEGER PRIMARY KEY, kind TEXT, payload_json TEXT);
             INSERT INTO ranges VALUES (5);",
        )
        .unwrap();
        let lane = format!("SELECT {} FROM ranges g", lane_sql("g.id"));
        for (id, is) in [(json!("5"), false), (json!(5), true)] {
            let proposed = json!({"range_id": id, "lane": "triage"}).to_string();
            c.execute(
                "INSERT INTO events (kind, payload_json) VALUES ('range_proposed', ?1)",
                [proposed],
            )
            .unwrap();
            let named: bool = c.query_row(&lane, [], |r| r.get(0)).unwrap();
            assert_eq!(named, is, "{id}");
        }
    }
}
