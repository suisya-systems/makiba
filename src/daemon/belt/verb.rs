//! The `range` door verb: load, the closed-on-GitHub checks, approve, skip and end.

use crate::daemon::door::{Response, internal, refuse, str_arg, usage};
use crate::daemon::gh::GhError;
use crate::db::Result;
use crate::db::writer::StateWriter;
use crate::spec::{DoorError, ErrorKind, Role};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use crate::daemon::belt::lane::{is_lane, lane_sql};
use crate::daemon::belt::propose::{lane_arg, propose};
use crate::daemon::belt::read::outdated;
use crate::daemon::belt::surface::candidates;
use crate::daemon::belt::{
    CHAIN, ISSUE_LIMIT, NESTED_LIMIT, NOT_TAKEN, PR_LIMIT, TAKES, end_told, event, withdraw_pause,
};
use crate::daemon::request_mark::Origins;

// ---- the verb ------------------------------------------------------------------------------

pub(super) struct Range {
    pub(super) id: i64,
    pub(super) project_id: i64,
    pub(super) status: String,
    replaces: Option<i64>,
}

pub(super) fn load(w: &StateWriter, id: i64) -> std::result::Result<Range, DoorError> {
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

pub(super) fn int_arg(args: &Value, name: &str) -> std::result::Result<i64, DoorError> {
    args.get(name)
        .and_then(Value::as_i64)
        .ok_or_else(|| usage(format!("the argument {name} (a number) is missing")))
}

pub(super) fn conflict(message: impl Into<String>) -> DoorError {
    refuse(ErrorKind::Conflict, message, "")
}

pub(super) fn db(e: crate::db::Error) -> DoorError {
    internal(e)
}

/// Issue 1971: the Issues of a proposed range's newest complete read, to ask GitHub which are
/// closed.
pub(in crate::daemon) struct ClosedCheck {
    repo: String,
    issues: Vec<i64>,
    /// The candidates left out for a wait, whose open pull requests an approval asks for too.
    waiting: Vec<i64>,
}

/// What GitHub answered to a [`ClosedCheck`].
pub(in crate::daemon) struct Answer {
    pub(super) closed: BTreeSet<i64>,
    /// An open pull request that closes a waiting candidate, by the candidate.
    held_by: BTreeMap<i64, i64>,
    /// The waiting candidates that no open pull request closes, by a list read whole.
    unheld: BTreeSet<i64>,
}

/// Issue 1971: which of the range's Issues GitHub says are closed, or why it could not be asked.
pub(in crate::daemon) type Closed = std::result::Result<Answer, String>;

/// The check of range `id`, `None` unless it is `proposed` with a complete read that names its
/// repository and holds an Issue.
pub(super) fn closed_check(w: &StateWriter, id: i64) -> Result<Option<(i64, ClosedCheck)>> {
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
pub(in crate::daemon) fn approve_check(
    w: &StateWriter,
    role: Role,
    args: &Value,
) -> Option<ClosedCheck> {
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
        .and_then(|mut q| q.query_map(params![id, read], |r| r.try_into())?.collect())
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
pub(super) fn wait_refs(why: &str) -> Option<Vec<Option<i64>>> {
    let refs = why.strip_prefix("waits_for ")?;
    Some(
        refs.split_whitespace()
            .map(|r| r.strip_prefix('#').and_then(|n| n.parse().ok()))
            .collect(),
    )
}

/// Ask GitHub which of the check's Issues are closed, within `timeout` in all: the list of open
/// Issues once, then each Issue it does not name by itself, so that a list cut short closes none.
pub(in crate::daemon) fn closed_on_github(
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
        let text = crate::daemon::gh::run_gh_for(gh, args, cancel, left).map_err(|e| match e {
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
pub(super) fn closed_since(c: &Connection, id: i64) -> rusqlite::Result<Option<BTreeSet<i64>>> {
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
pub(super) fn read_closed(c: &Connection, id: i64) -> rusqlite::Result<BTreeSet<i64>> {
    c.prepare("SELECT issue FROM range_candidates WHERE range_id = ?1 AND left_out_why = 'closed'")?
        .query_map([id], |r| r.get(0))?
        .collect()
}

/// `range` (spec section 12). The door has checked the verb against the role; `approve` and
/// `resume` are the person's alone, whatever else the role may do.
pub(in crate::daemon) fn range(w: &StateWriter, actor: &str, role: Role, args: &Value) -> Response {
    range_checked(w, actor, role, args, None)
}

/// `range`, with what GitHub answered before an `approve` (`approve_check`).
pub(in crate::daemon) fn range_checked(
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
        return crate::daemon::language::set_issue_words(w, actor, args);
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
pub(super) fn person_told(
    w: &StateWriter,
    actor: &str,
    action: &str,
    args: &Value,
    r: &Value,
) -> Result<()> {
    let who = crate::daemon::door::who(actor);
    let id = r["id"].as_i64().unwrap_or_default();
    let (slug, at_once): (String, i64) = w.conn().query_row(
        "SELECT p.slug, g.at_once FROM ranges g JOIN projects p ON p.id = g.project_id
         WHERE g.id = ?1",
        [id],
        |q| q.try_into(),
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
    crate::daemon::door::person_act(w, None, &body)?;
    Ok(())
}

/// The newest complete read of a range: its event id.
pub(super) fn newest_complete_read(w: &StateWriter, id: i64) -> Result<Option<i64>> {
    Ok(w.conn()
        .query_row(
            "SELECT id FROM events WHERE kind = 'range_read'
               AND json_valid(payload_json) AND json_extract(payload_json, '$.range_id') = ?1
               AND json_extract(payload_json, '$.complete') = 1
             ORDER BY id DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?)
}

/// The other ranges of the project that are `active` or `paused`, other than `but`: the active
/// one first, then by id (Issue 798: an approval replaces them all; Issue 1081: so does a resume).
pub(super) fn others_live(w: &StateWriter, g: &Range, but: Option<i64>) -> Result<Vec<i64>> {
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
pub(super) type ReadRow = (i64, bool, Option<String>);

/// Whether the reason is a wait for nothing but Issues now closed, which the next read admits.
pub(super) fn waits_only_for(why: Option<&str>, closed: &BTreeSet<i64>) -> bool {
    why.and_then(wait_refs)
        .is_some_and(|refs| refs.iter().all(|r| r.is_some_and(|n| closed.contains(&n))))
}

pub(super) fn approve(
    w: &StateWriter,
    actor: &str,
    args: &Value,
    checked: Option<&Closed>,
) -> Response {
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
    // Issue 2884: the approval is given on what is known now of where each Issue came from.
    let origins = Origins::load(w.conn()).map_err(|e| db(e.into()))?;
    if let Some(n) = outdated(w, &origins, g.id).map_err(db)? {
        return Err(refuse(
            ErrorKind::Stale,
            format!(
                "range {} was read before makibad knew where #{n} came from; it is read again by itself",
                g.id
            ),
            "look at the range again (makiba range approve shows it) and approve that",
        ));
    }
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
    let set = crate::daemon::gate::set_mode(w.conn(), &slug).map_err(|e| db(e.into()))?;
    let mode = set.unwrap_or_else(crate::daemon::gate::merge_approval_mode);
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

pub(super) fn move_status(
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
        crate::daemon::belt::idle::settle(w, g.id)?;
        if to == "paused" {
            // Issue 1970: told in the one notice of the pause (`person_told`).
            report_text = crate::daemon::range_words::write_report(w, g.id, "paused", reason)?;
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

pub(super) fn skip(w: &StateWriter, actor: &str, args: &Value) -> Response {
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

pub(super) fn end_range(w: &StateWriter, id: i64, reason: &str, actor: &str) -> Result<()> {
    end_told(w, id, reason, actor, None)
}

pub(super) fn slug_of(w: &StateWriter, id: i64) -> Result<String> {
    Ok(w.conn().query_row(
        "SELECT p.slug FROM ranges g JOIN projects p ON p.id = g.project_id WHERE g.id = ?1",
        [id],
        |r| r.get(0),
    )?)
}

/// What of range `id` and its chain is still running, as a sentence: the runs not closed (those
/// `open_runs` counts) with their status.
pub(super) fn still_running(w: &StateWriter, id: i64) -> Result<String> {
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
pub(super) fn left_inside(w: &StateWriter, id: i64) -> Result<Option<String>> {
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
