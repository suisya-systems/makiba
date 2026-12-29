//! The read surface of ranges and the belt: candidates, items, ending, kept-out work and stops.

use crate::db::Result;
use crate::db::writer::StateWriter;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

use crate::daemon::belt::admission::{issue_model, starts_design_first};
use crate::daemon::belt::fill::{
    Deps, ahead_of, busy_in, counts_sql, current_pr_sql, design_first, fresh_read_in,
    is_current_pr_sql, landings_or_held, model, pr_ci, pr_head_sql, range_count_in,
};
use crate::daemon::belt::lane::{
    LANE_DESIGNS_MAX, LANE_TRIAGE, designs_open, is_lane, lane_count_in,
};
use crate::daemon::belt::read::read_repo;
use crate::daemon::belt::verb::closed_since;
use crate::daemon::belt::{
    COUNTED, HOURS_RECORDED, LANDING_WAIT, events_of, issue_ref, newest_event_at,
};

// ---- the read surface ------------------------------------------------------------------------

/// The read of the candidates of range `id`, for the approval and the read surface.
pub(super) fn candidates(c: &Connection, id: i64) -> rusqlite::Result<Vec<Value>> {
    // In the order a free slot follows (`pick`): ready ones before those admitted for their
    // design only, each in the read's order.
    let mut q = c.prepare(
        "SELECT issue, title, admitted, left_out_why, waits_json, body FROM range_candidates
         WHERE range_id = ?1 ORDER BY waits_json IS NOT NULL, position",
    )?;
    // Issue 2932: an Issue a lane starts with its design (`starts_design_first`).
    let lane = is_lane(c, id)?;
    let mut out: Vec<Value> = q
        .query_map([id], |r| {
            let waits: Option<String> = r.get(4)?;
            let body: String = r.get(5)?;
            let admitted = r.get::<_, i64>(2)? == 1;
            Ok(
                json!({"issue": r.get::<_, i64>(0)?, "title": r.get::<_, String>(1)?,
                      "admitted": admitted,
                      "left_out_why": r.get::<_, Option<String>>(3)?,
                      "model": issue_model(&body),
                      "design_first": lane && admitted && starts_design_first(&body),
                      "design_only_waits": waits.and_then(|w| serde_json::from_str::<Value>(&w).ok())}),
            )
        })?
        .collect::<rusqlite::Result<_>>()?;
    // Issue 1971: one found closed since the read is marked as the read marks a closed one.
    let closed = closed_since(c, id)?.unwrap_or_default();
    // Issue 2884: where the read found it to come from, as an approval of the read fixes it.
    let marks = crate::daemon::request_mark::shown_of(c, id)?;
    for k in &mut out {
        let mark = k["issue"].as_i64().and_then(|n| marks.get(&n));
        k["from_requests"] = mark.map_or(json!([]), |m| m["requests"].clone());
        k["origin_unread"] = mark.map_or(json!([]), |m| m["unread"].clone());
        if k["issue"].as_i64().is_some_and(|n| closed.contains(&n)) {
            k["admitted"] = json!(false);
            k["left_out_why"] = json!("closed");
            k["design_only_waits"] = Value::Null;
            k["design_first"] = json!(false);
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
pub(super) fn held_for(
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
        let Some((_, id)) = crate::daemon::auto_merge::person_hold(c, &task).map_err(sqlite)?
        else {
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

pub(super) const PLACES: [&str; 7] = [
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
            v["statement"] = crate::daemon::range_words::statement(c, id, &status, words)?;
            // Issue 2832: a report that cannot be read is said, so that it is not taken for none.
            match crate::daemon::range_words::report(c, id, &status) {
                Ok(report) => v["report"] = report,
                Err(_) => {
                    v["report"] = Value::Null;
                    v["report_unread"] = json!(true);
                }
            }
            Ok(v)
        })
        .collect()
}

pub(in crate::daemon) fn one_range(c: &Connection, id: i64) -> rusqlite::Result<Value> {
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

pub(super) fn item(issue: &Value, title: Value, place: &str) -> Value {
    json!({"issue": issue, "title": title, "place": place, "why": null, "stage": null,
           "since": null, "task_id": null, "pr": null, "pr_title": null, "current_repo": null,
           "current_pr": null, "held": null, "ended": null, "design_first": false})
}

/// The item of the run of `task`, dispatched for `issue` (belt.md 7.1): its place, stage, why and
/// since as `ranges[].items[]` and `belt[]` show them. None when the task has no run.
pub(super) fn run_item(c: &Connection, issue: i64, task: &str) -> rusqlite::Result<Option<Value>> {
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
    // Issue 2932: until the person's yes to its design, or its close.
    it["design_first"] = json!(c.query_row(
        &format!(
            "SELECT {} FROM runs r WHERE r.id = ?1",
            crate::daemon::design_approval::undecided_sql("r")
        ),
        [run],
        |r| r.get::<_, bool>(0),
    )?);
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
    let held = json!(crate::daemon::door::with_github(c)?).to_string();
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
    let open_wait = crate::daemon::ahead::open_wait(c, task)?;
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
        && let Some(pr) = crate::daemon::serial::waits_for_pr(c, task)?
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
                // Issue 2340: a run closed while its pull request's landing is not read yet (the
                // PR watch follows a completed run of a range for that) has the landing its merge
                // act recorded: `merge_done`, or `merge_unknown` that observed `merged`.
                let merged = match merged {
                    Some(m) => Some(m),
                    None => c
                        .query_row(
                            &format!(
                                "SELECT a.payload_json FROM events a JOIN runs r ON r.id = ?1
                                 WHERE a.kind = 'merge_attempted' AND {}
                                   AND EXISTS (SELECT 1 FROM events o
                                     WHERE json_extract(o.payload_json, '$.attempt') = a.id
                                       AND (o.kind = 'merge_done'
                                            OR (o.kind = 'merge_unknown'
                                                AND json_extract(o.payload_json, '$.observed')
                                                    = 'merged')))
                                 ORDER BY a.id DESC LIMIT 1",
                                is_current_pr_sql(
                                    "r",
                                    "json_extract(a.payload_json, '$.repo')",
                                    "json_extract(a.payload_json, '$.pr')"
                                )
                            ),
                            [run],
                            |r| r.get(0),
                        )
                        .optional()?,
                };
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
pub(super) const SCANS_AFTER_CLOSE: i64 = 8;

/// Issue 1831: how the closed run `run` of `issue` ended, from its records, when it never had a
/// pull request; None when none of them tells, or it had one. `completed` is a plain close: a
/// done report was made and nothing was left unsaved.
pub(super) fn ending(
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
        None => repo_url.and_then(|u| crate::daemon::triage::owner_repo_from_url(&u)),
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
pub(super) fn items(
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
    // Issue 2970: the dependencies of the range's candidates are read once, not for each.
    let deps = Deps::surface(c, Some(id));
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
        it["design_first"] =
            json!(admitted && range["lane"].is_string() && starts_design_first(&body));
        it["why"] = json!(match (admitted, why) {
            (false, Some(w)) => w,
            (false, None) => "left out".into(),
            (true, _) if range["status"] != json!("active") =>
                format!("range {}", range["status"].as_str().unwrap_or("")),
            (true, _) if budget_spent => "budget".into(),
            (true, _) => kept_out(c, id, range, issue, &body, waits.as_deref(), &deps)?,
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
/// design whose waited task may not be waited for (`waits_for #<n>`); one a lane starts with its
/// design while as many designs as it may have wait (`designs_open <n>`, Issue 2932); the range's count at its
/// `at_once`; `makibad`'s count at `max_concurrent_workers` (`ranges[].slots`). `no_slot` when both
/// counts have room by this read (the next fill takes it) or `makibad`'s capacity is not recorded.
pub(super) fn kept_out(
    c: &Connection,
    id: i64,
    range: &Value,
    issue: i64,
    body: &str,
    waits: Option<&str>,
    deps: &Deps,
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
            if let Err(d) = landings_or_held(deps, slug, repo.as_deref(), body).map_err(sqlite)? {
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
    // Issue 2932: the lane's limit of designs without the person's yes (`pick_only`).
    if range["lane"].is_string() && starts_design_first(body) {
        let open = designs_open(c, id)?;
        if open >= LANE_DESIGNS_MAX {
            return Ok(format!("designs_open {open}"));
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
pub(in crate::daemon) fn recorded_capacity(c: &Connection) -> rusqlite::Result<Option<i64>> {
    if let Some(n) = crate::daemon::dispatch::stored_capacity(c)? {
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
        let held = json!(crate::daemon::door::with_github(c)?).to_string();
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
            "waits_for": crate::daemon::ahead::still_waits_for(c, &task)?,
        }));
    }
    Ok(out)
}

/// The stops of line 1 of the range (belt.md 5.2), any status, and per kind how many were
/// answered as recommended.
pub(super) fn stops(c: &Connection, id: i64) -> rusqlite::Result<(Vec<Value>, Value)> {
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
pub(in crate::daemon) fn in_force_line(w: &StateWriter) -> Result<Option<String>> {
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
