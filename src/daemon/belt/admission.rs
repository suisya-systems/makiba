//! The admission of a range's Issues: the line readers, admit and the record of what was read.

use crate::db::Result;
use crate::db::writer::StateWriter;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use crate::daemon::belt::fill::{ahead_of, count};
use crate::daemon::belt::lane::is_lane;
use crate::daemon::belt::read::{
    BUILT_KEY, Fetched, InClone, OTHERS_KEY, Outcome, Spec, Unread, dependencies, design_waiting,
    design_waits,
};
use crate::daemon::belt::{CHAIN, NESTED_LIMIT, TAKES, end_told, event, fill, issue_ref};
use crate::daemon::issue_authors;
use crate::daemon::request_mark::{self, Origins, Terms};

/// One candidate as stored.
pub(super) struct Candidate {
    pub(super) issue: i64,
    title: String,
    body: String,
    comments: Vec<Value>,
    pub(super) why: Option<String>,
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
pub(super) fn as_time(at: &str) -> String {
    let at = at.trim().trim_end_matches('Z');
    let (whole, frac) = at.split_once('.').unwrap_or((at, ""));
    let digits: String = frac.chars().filter(char::is_ascii_digit).take(9).collect();
    format!("{whole}.{digits:0<9}")
}

/// The values of the body's lines that start with `prefix` (any case): what follows it, split
/// at commas and spaces, lowercased.
pub(super) fn values_on_lines(body: &str, prefix: &str) -> Vec<String> {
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

/// Issue 2932: whether a triage lane starts the Issue with this body with its design first: the one
/// value on its `Stop line:` lines is `decision`. Beside any other value the Issue stays out.
pub(crate) fn starts_design_first(body: &str) -> bool {
    let values = values_on_lines(body, "stop line:");
    !values.is_empty() && values.iter().all(|v| v == DECISION)
}

/// The stop line a triage lane starts by itself (Issue 2932), as `delegate_sent` records it.
pub(crate) const DECISION: &str = "decision";

/// Whether a worker of the project may reach `host`: it is listed, or a listed `*.name` covers
/// it (project.rs, Issue 244).
pub(super) fn host_listed(listed: &[String], host: &str) -> bool {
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
pub(super) fn admit(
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
    // Issue of `set` or one the range dispatched (belt.md 2.1). One whose own text is not trusted
    // is found too, so that it is listed as left out.
    let follow_of = |i: &Value, set: &BTreeSet<i64>, through: &dyn Fn(i64) -> bool| -> bool {
        let after = approved_at.is_some_and(|at| {
            i["createdAt"]
                .as_str()
                .is_some_and(|c| as_time(c) > as_time(at))
        });
        after
            && local_refs_on_lines(issue_authors::body_to_match(i), "follow-up of", &f.repo)
                .iter()
                .any(|f| {
                    through(*f) && (set.contains(f) || dispatched_in(w, s.id, *f).unwrap_or(false))
                })
    };
    // With `inside`, an Issue is taken only through one whose text is trusted (Issue 2884).
    let trusted = |n: i64| -> bool {
        match open.get(&n) {
            Some(i) => issue_authors::is_trusted(i),
            None => {
                f.parents.contains(&n)
                    || f.views
                        .get(&n)
                        .and_then(Option::as_ref)
                        .is_some_and(issue_authors::is_trusted)
            }
        }
    };
    // With `inside`, a follow-up the range takes only as one stays out when it is triaged
    // `backlog` (the label, or a line `Triage: backlog`: it waits for its `Taken up when:`
    // condition, Issue 803), and is asked for when it needs a host the project does not list, or
    // names the stop line it would hit.
    let hosts = crate::daemon::project::hosts_of(w.conn(), &s.slug)?;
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
    // triaged backlog, names a stop line or a host the project does not list. Issue 2932: but for
    // the stop line `decision` alone, which starts with its design (`starts_design_first`).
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
        let lines = values_on_lines(body, "stop line:");
        if !lines.is_empty() && !starts_design_first(body) {
            return Some(format!("lane (ask: stop line {})", lines.join(", ")));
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
            .filter(|(n, i)| !numbers.contains(n) && follow_of(i, &seeds, &trusted))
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
    // What came from a request waits for an approval that lists it (`request_mark`).
    let origins = Origins::load(w.conn())?;
    let terms = Terms::of(w.conn(), s.id)?;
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
        // Issue 2884: before every check that quotes a line of the body; the range's own records
        // come first. Neither its title nor its text is kept.
        if !issue_authors::is_trusted(i) {
            out.push(Candidate {
                issue: n,
                title: String::new(),
                body: String::new(),
                comments: Vec::new(),
                why: Some(records_why(w, s, n)?.unwrap_or_else(|| issue_authors::WHY.into())),
                clause: u32::MAX,
                waits: None,
                follow_up: followed.contains(&n),
            });
            continue;
        }
        let body = i["body"].as_str().unwrap_or("").to_string();
        let labels = i["labels"].as_array().map_or(0, Vec::len);
        let comments: Vec<Value> = i["comments"].as_array().cloned().unwrap_or_default();
        let mut why: Option<String> = None;
        let mark = origins.mark(&f.repo, n);
        if !terms.take(n, &mark) {
            why = Some(match records_why(w, s, n)? {
                Some(r) => r,
                None => origins.why(&mark, &f.repo, n),
            });
        }
        if why.is_none()
            && (labels >= NESTED_LIMIT || comments.len() >= NESTED_LIMIT || too_many_refs)
        {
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
        if why.is_none() && !listed && !inside && follow_of(i, &members, &|_| true) {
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
            && let Some(what) = crate::work_discovery::needs_person_line(&body)
        {
            // Its work waits on an input only the person can give (Issue 2397): no lane or range
            // takes it while the line stands.
            why = Some(match records_why(w, s, n)? {
                Some(r) => r,
                None => format!("needs the person: {what}"),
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
            // out (Issue 835): the range leaves it out as `built_by_merged_pr` above. Issue 2932: not
            // for an Issue a lane starts with its design, which waits until each one is closed.
            let decision = lane && starts_design_first(&body);
            let waiting: Vec<i64> = deps
                .into_iter()
                .filter(|d| match open.get(d) {
                    Some(i) => decision || i[BUILT_KEY].as_i64().is_none(),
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
            let mut ahead =
                design_ahead && !decision && !waiting.is_empty() && others_open.is_empty();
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
            comments: super::named::gh_comments(i),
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

pub(super) fn dispatched_in(w: &StateWriter, id: i64, issue: i64) -> Result<bool> {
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
pub(super) fn records_why(w: &StateWriter, s: &Spec, n: i64) -> Result<Option<String>> {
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
pub(super) fn skipped_in(w: &StateWriter, id: i64, issue: i64) -> Result<bool> {
    Ok(count(
        w,
        "SELECT count(*) FROM events WHERE kind = 'belt_skipped'
           AND json_extract(payload_json, '$.range_id') = ?1
           AND json_extract(payload_json, '$.issue') = ?2",
        params![id, issue],
    )? > 0)
}

/// The text each admitted candidate's brief carries for the Issues it names (Issue 2454), kept in
/// the read's record by the candidate's number; a candidate with none is left out.
fn named_text(cands: &[Candidate], open: &[Value]) -> Value {
    let mut out = serde_json::Map::new();
    for c in cands.iter().filter(|c| c.why.is_none()) {
        let text = open
            .iter()
            .find(|i| i["number"].as_i64() == Some(c.issue))
            .and_then(|i| i[super::read::NAMED_KEY].as_str());
        if let Some(t) = text {
            out.insert(c.issue.to_string(), Value::String(t.to_string()));
        }
    }
    Value::Object(out)
}

/// The loop's side of a read: the candidates and `range_read` (or a failed `range_read`), the
/// merges found in the clone, then the fill, in the caller's transaction.
pub(super) fn record(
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
        let row = row.filter(|(st, _)| st != "ended");
        let in_force = issue_authors::in_force(w.conn(), &s.slug)?;
        // Issue 2919: what the trusted texts name is kept also from a read that is not used.
        let unused = match fetched {
            Ok(f) => row.is_none().then_some(f),
            Err(e) => e.seen.as_deref(),
        };
        if let Some(f) = unused
            && in_force.as_ref() == Some(&f.authors)
        {
            request_mark::names_seen(w, &f.repo, f.issues())?;
        }
        // A range that ended meanwhile is not read any more.
        if let Some((status, approved_at)) = row {
            // Issue 2884: a read judged by accounts no longer in force is not used.
            let changed;
            let fetched = match fetched {
                Ok(f) if in_force.as_ref() != Some(&f.authors) => {
                    changed = Unread::of((issue_authors::CHANGED.to_string(), false));
                    Err(&changed)
                }
                other => other.as_ref(),
            };
            match fetched {
                Err(Unread {
                    why: error, fatal, ..
                }) => {
                    eprintln!("makibad: range {}: the read failed: {error}", s.id);
                    issue_authors::tell_unread(w, s.id, &s.slug, error)?;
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
                    // Issue 2884: where the Issues came from is recorded before any is judged.
                    let origins = request_mark::see(w, &f.repo, f.issues())?;
                    let cands = admit(w, s, f, approved_at.as_deref())?;
                    // What an approval of this read is made on, of each candidate whose text it had.
                    let from_requests: Vec<Value> = f
                        .open
                        .iter()
                        .filter(|i| issue_authors::is_trusted(i))
                        .filter_map(|i| i["number"].as_i64())
                        .filter(|n| cands.iter().any(|c| c.issue == *n))
                        .map(|n| (n, origins.mark(&f.repo, n)))
                        .filter(|(_, mark)| !mark.is_empty())
                        .map(|(n, mark)| origins.evidence(&mark, n))
                        .collect();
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
                                .or_else(|| f.views.get(&n)?.as_ref())
                                .and_then(issue_authors::body)
                        });
                    let read = event(
                        w,
                        "range_read",
                        "makibad",
                        None,
                        json!({"range_id": s.id, "complete": true, "through": through,
                               "authors": true, "activation": activation, "repo": f.repo,
                               "candidate_refs": refs.join(","), "follow_ups": follow_ups,
                               "design_waits": waits, "follow_up_of": links,
                               "from_requests": from_requests,
                               "named_text": named_text(&cands, &f.open)}),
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
    crate::daemon::ahead::settle(w)?;
    fill(w, agent)?;
    Ok(())
}
