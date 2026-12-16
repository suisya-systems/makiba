//! The proposal of a range and the drafts and triage lanes that follow it.

use crate::daemon::door::{Response, internal, refuse, str_arg, usage};
use crate::db::Result;
use crate::db::writer::StateWriter;
use crate::spec::{DoorError, ErrorKind};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeSet;

use crate::daemon::belt::fill::{design_first, model, named};
use crate::daemon::belt::lane::{LANE_TRIAGE, is_lane, lane_sql};
use crate::daemon::belt::read::{Takes, read_repo};
use crate::daemon::belt::verb::{conflict, db, end_range, int_arg, load, newest_complete_read};
use crate::daemon::belt::{CHAIN, DEFAULT_FIXES, NOT_TAKEN, TAKES, event};

pub(super) fn propose(w: &StateWriter, actor: &str, args: &Value) -> Response {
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
    let capacity = crate::daemon::dispatch::capacity(w.conn()).map_err(internal)? as i64;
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
            crate::daemon::door::plain_name("model", m)?;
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
pub(super) struct NewRange<'a> {
    pub(super) project: i64,
    pub(super) slug: &'a str,
    pub(super) issues: &'a [i64],
    pub(super) takes: &'a str,
    pub(super) at_once: i64,
    pub(super) budget: i64,
    pub(super) head: &'a str,
    pub(super) replaces: Option<i64>,
    pub(super) actor: &'a str,
    pub(super) hours: Option<f64>,
    pub(super) fixes: i64,
    pub(super) follow_ups: &'a str,
    pub(super) design_ahead: bool,
    pub(super) design_first: bool,
    pub(super) model: Option<&'a str>,
}

/// The `ranges` row of a proposal and its `range_proposed`, whose payload also holds `extra`'s
/// fields; the new range's id. The one writer of a proposal, for `propose` and `draft_successor`.
pub(super) fn insert_proposal(w: &StateWriter, r: &NewRange, extra: Value) -> Result<i64> {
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
pub(super) const HELD_CANDIDATE: &str = "(c.admitted = 1 OR c.left_out_why LIKE 'waits_for%'
    OR c.left_out_why LIKE 'unreadable%' OR c.left_out_why LIKE 'dependency_unreadable%'
    OR c.left_out_why LIKE 'goal_clause_unreadable%')";

/// The Issues range `id` lists.
pub(super) fn listed_by(c: &Connection, id: i64) -> Result<BTreeSet<i64>> {
    let issues: String =
        c.query_row("SELECT issues_json FROM ranges WHERE id = ?1", [id], |r| {
            r.get(0)
        })?;
    Ok(serde_json::from_str(&issues).unwrap_or_default())
}

/// The Issues range `id` holds (Issue 1858): listed, a candidate admitted or left out only for
/// now (or as dispatched), dispatched in its chain or skipped by it.
pub(super) fn held_by(w: &StateWriter, id: i64) -> Result<BTreeSet<i64>> {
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
pub(super) fn triage_others(
    w: &StateWriter,
    id: i64,
    project: i64,
    slug: &str,
) -> Result<Vec<i64>> {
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
            .and_then(|u| crate::daemon::triage::owner_repo_from_url(&u)),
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
pub(super) fn end_repeating_drafts(w: &StateWriter) -> Result<()> {
    let drafts: Vec<(i64, i64, String)> = w
        .conn()
        .prepare(
            "SELECT g.id, g.replaces, p.slug FROM ranges g JOIN projects p ON p.id = g.project_id
             WHERE g.status = 'proposed' AND g.proposed_by = 'makibad'
               AND g.replaces IS NOT NULL",
        )?
        .query_map([], |r| r.try_into())?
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
        crate::daemon::door::notice_untasked(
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
pub(super) fn draft_successor(w: &StateWriter, id: i64, project: i64, slug: &str) -> Result<()> {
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
            |r| r.try_into(),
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
    crate::daemon::door::notice_untasked(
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
pub(super) fn lane_arg(args: &Value) -> std::result::Result<bool, DoorError> {
    match args.get("lane") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::String(l)) if l == LANE_TRIAGE => Ok(true),
        Some(_) => Err(usage("lane is triage")),
    }
}

/// The goal ledger a triage lane of project `slug` works toward (Issue 1430), read as the triage
/// scan reads it: none, or one that cannot be read, refuses the lane.
pub(super) fn ledger_for_lane(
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
    let repo = crate::daemon::triage::repo_of(
        slug,
        origin.as_deref(),
        &crate::daemon::prepare::repos_from_env(),
    )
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
