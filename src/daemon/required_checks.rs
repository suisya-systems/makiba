//! The default branch's required checks (Issue 621).
//!
//! On 2026-11-28 main's required checks were found to be `tests`, `lint` and `real-base` only:
//! `acceptance` had been lifted for a landing and never put back, and nothing noticed. This pass
//! reads what each project's default branch requires and compares it with the set the person
//! expects; the merge verb refuses while a check of that set is not required.
//!
//! - The expected set is the project's setting `required_checks` (`config`, the person's verb, so
//!   no pull request can shrink it): check names, comma separated. Unset: nothing is compared,
//!   told or refused; the read set is still recorded and shown.
//! - The read, on a thread of its own (one at a time, its result written by the loop's thread),
//!   of each active project whose origin is `https://github.com/OWNER/NAME`, on its current
//!   default branch: the branch protection's `required_status_checks` (`contexts` and
//!   `checks[].context`; a 404, no protection or no required checks, is none) and every page of
//!   the rules that apply to the branch (`rules/branches`, rulesets included: each rule of type
//!   `required_status_checks`). The read set is the union.
//! - When: at start and whenever the project's repository or default branch is not the one read
//!   last by this start; after each `pr_merged` of the project newer than the one its last read
//!   began after (a hand merge too); and every `MAKIBA_REQUIRED_CHECKS_INTERVAL_MS` (default ten
//!   minutes) while a pull request of the project is followed (`prwatch::followed`) or the newest
//!   read of its rules lacks a history rule (Issue 1460); not for that rule under the project's
//!   `repository_mode` `limits` (Issue 2354: its loss is told once, and a change of mode reads
//!   again). A result for a repository or branch that
//!   is no longer the project's is dropped.
//! - Each read writes `required_checks_read`. A failed one is written with `ok` false and its
//!   error, and logged; it tells nothing, and the last good read stays in force.
//! - One notice to the secretary when the difference (missing, extra) of a good read is not empty
//!   and is not the one of the newest earlier good read of the same repository and branch; one
//!   when it is empty again after one that was not. Compared with the ledger, so a restart tells
//!   nothing again.
//! - The merge verb (`refusal`): the expected set minus the newest good read's set, read in the
//!   transaction that records the request; with something left the request is refused. No good
//!   read yet, or no expected set: not refused here. The merge act judges it again just before it
//!   runs an attempt (Issue 900), so an attempt accepted before such a read is not sent.

use super::gh::{GhError, run_gh};
use crate::db::Result;
use crate::db::writer::{NewEvent, StateWriter};
use crate::spec::AGENT_SECRETARY;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The project's setting that holds the expected set.
pub const KEY: &str = "required_checks";
/// Test seam: the least time between two reads of a project with a followed pull request, or
/// whose rules lack a history rule.
pub const INTERVAL_ENV: &str = "MAKIBA_REQUIRED_CHECKS_INTERVAL_MS";
/// The rule name of the notices (`notify_gate`).
pub const KIND: &str = "required_checks";
/// The event of each read.
pub const EVENT: &str = "required_checks_read";
/// The rule types of a ruleset that hold line L-K3 on the server (Issue 242), sorted: "Restrict
/// deletions" and "Block force pushes".
const HISTORY_RULES: [&str; 2] = ["deletion", "non_fast_forward"];
/// The ruleset rule that gives a branch a merge queue; `read_rules` lists it among the rules it
/// found, and the watch's read leaves it out.
const MERGE_QUEUE_RULE: &str = "merge_queue";
/// The rule types of a ruleset that require no check, or whose checks `read_rules` names. Any
/// other type (`workflows`, `code_scanning`, one GitHub adds later) may require a check that the
/// read does not name (Issue 2566).
const NAMED_RULES: [&str; 19] = [
    "branch_name_pattern",
    "commit_author_email_pattern",
    "commit_message_pattern",
    "committer_email_pattern",
    "copilot_code_review",
    "creation",
    "deletion",
    "file_extension_restriction",
    "file_path_restriction",
    "max_file_path_length",
    "max_file_size",
    MERGE_QUEUE_RULE,
    "non_fast_forward",
    "pull_request",
    "required_linear_history",
    "required_signatures",
    "required_status_checks",
    "tag_name_pattern",
    "update",
];

/// The history rules not among `found`.
fn history_missing(found: &[String]) -> Vec<String> {
    HISTORY_RULES
        .iter()
        .filter(|k| !found.iter().any(|f| f == *k))
        .map(|k| k.to_string())
        .collect()
}

/// The names the ruleset form gives the rules of `types`, in their order, joined with "and".
pub(super) fn rule_names(types: &[String]) -> String {
    types
        .iter()
        .map(|k| match k.as_str() {
            "deletion" => "\"Restrict deletions\"",
            _ => "\"Block force pushes\"",
        })
        .collect::<Vec<_>>()
        .join(" and ")
}

/// Issue 2354: whether the person set the project's `repository_mode` to `limits`, read now.
/// Unset, `adapt` and a failed read are all "not limits": today's behaviour.
fn limits(c: &Connection, slug: &str) -> bool {
    super::language::get(c, slug, super::settings::REPOSITORY_MODE_KEY)
        .ok()
        .flatten()
        .as_deref()
        == Some("limits")
}

/// The newest read of `t` whose rules read succeeded (it has `history_missing`): its payload and
/// when it was made.
fn newest_history(c: &Connection, t: &Target) -> rusqlite::Result<Option<(Value, String)>> {
    let mut st = c.prepare(
        "SELECT payload_json, occurred_at FROM events
         WHERE kind = ?1 AND json_extract(payload_json, '$.project') = ?2
           AND json_extract(payload_json, '$.repo') = ?3
           AND json_extract(payload_json, '$.branch') = ?4
         ORDER BY id DESC",
    )?;
    let rows = st.query_map(rusqlite::params![EVENT, t.slug, t.repo, t.branch], |r| {
        <(String, String)>::try_from(r)
    })?;
    for row in rows {
        let (p, at) = row?;
        let v: Value = serde_json::from_str(&p).unwrap_or(Value::Null);
        if v["history_missing"].is_array() {
            return Ok(Some((v, at)));
        }
    }
    Ok(None)
}

/// The line of `makiba status` under project `slug` while its default branch lacks a history
/// rule (Issue 242), from the newest read that read the rules.
pub fn history_line(c: &Connection, slug: &str) -> Option<String> {
    if limits(c, slug) {
        return None;
    }
    let t = targets(c).ok()?.into_iter().find(|t| t.slug == slug)?;
    let (v, at) = newest_history(c, &t).ok()??;
    let missing = names(&v["history_missing"]);
    (!missing.is_empty()).then(|| {
        let rules = rule_names(&missing);
        format!(
            "history rules of {}: no active ruleset rule {rules} (read at {at}); the person adds a ruleset with {rules}",
            t.branch
        )
    })
}

/// The stored value of `required_checks`: names trimmed, empty ones and duplicates dropped, in
/// the order given, comma-joined; an error when no name is left or one holds a control character.
pub fn value(v: &str) -> std::result::Result<String, String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for n in v.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        if n.chars().any(char::is_control) {
            return Err(format!("{KEY}: {n:?} holds a control character"));
        }
        if seen.insert(n.to_string()) {
            out.push(n.to_string());
        }
    }
    if out.is_empty() {
        return Err(format!(
            "{KEY} is a comma list of check names, such as tests,lint"
        ));
    }
    Ok(out.join(","))
}

/// The project's expected set, sorted; `None` when unset.
pub fn expected(c: &Connection, project: &str) -> rusqlite::Result<Option<Vec<String>>> {
    Ok(super::language::get(c, project, KEY)?.map(|v| {
        v.split(',')
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(String::from)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }))
}

/// `OWNER/NAME` of a GitHub origin.
fn repo_of(url: &str) -> Option<String> {
    let r = url.strip_prefix("https://github.com/")?;
    let r = r.strip_suffix(".git").unwrap_or(r);
    let (o, n) = r.split_once('/')?;
    (!o.is_empty() && !n.is_empty() && !n.contains('/')).then(|| r.to_string())
}

/// A project as it is read: slug, `OWNER/NAME`, default branch.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    slug: String,
    repo: String,
    branch: String,
}

fn targets(c: &Connection) -> rusqlite::Result<Vec<Target>> {
    let rows: Vec<(String, Option<String>, String)> = c
        .prepare(
            "SELECT slug, origin_url, coalesce(default_branch, 'main') FROM projects
             WHERE status = 'active' ORDER BY id",
        )?
        .query_map([], |r| r.try_into())?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(slug, url, branch)| {
            Some(Target {
                slug,
                repo: repo_of(url.as_deref()?)?,
                branch,
            })
        })
        .collect())
}

/// The newest good read of `t`: its payload and when it was made.
fn newest_ok(c: &Connection, t: &Target) -> rusqlite::Result<Option<(Value, String)>> {
    let row: Option<(String, String)> = c
        .query_row(
            "SELECT payload_json, occurred_at FROM events
             WHERE kind = ?1 AND json_extract(payload_json, '$.project') = ?2
               AND json_extract(payload_json, '$.repo') = ?3
               AND json_extract(payload_json, '$.branch') = ?4
               AND json_extract(payload_json, '$.ok') = 1
             ORDER BY id DESC LIMIT 1",
            rusqlite::params![EVENT, t.slug, t.repo, t.branch],
            |r| r.try_into(),
        )
        .optional()?;
    Ok(row.map(|(p, at)| (serde_json::from_str(&p).unwrap_or(Value::Null), at)))
}

/// The newest failed read of `t` after its newest good one: when, and its error.
fn newest_failed(c: &Connection, t: &Target) -> rusqlite::Result<Option<(String, String)>> {
    c.query_row(
        "SELECT occurred_at, coalesce(json_extract(payload_json, '$.error'), '') FROM events
         WHERE kind = ?1 AND json_extract(payload_json, '$.project') = ?2
           AND json_extract(payload_json, '$.repo') = ?3
           AND json_extract(payload_json, '$.branch') = ?4
           AND json_extract(payload_json, '$.ok') = 0
           AND id > coalesce((SELECT max(id) FROM events
                              WHERE kind = ?1 AND json_extract(payload_json, '$.project') = ?2
                                AND json_extract(payload_json, '$.repo') = ?3
                                AND json_extract(payload_json, '$.branch') = ?4
                                AND json_extract(payload_json, '$.ok') = 1), 0)
         ORDER BY id DESC LIMIT 1",
        rusqlite::params![EVENT, t.slug, t.repo, t.branch],
        |r| r.try_into(),
    )
    .optional()
}

fn names(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n.as_str().map(String::from))
        .collect()
}

/// The expected checks the newest good read of `t` lacks, against the current setting.
fn missing_now(c: &Connection, t: &Target) -> rusqlite::Result<Option<(Vec<String>, String)>> {
    let Some(expected) = expected(c, &t.slug)? else {
        return Ok(None);
    };
    let Some((read, at)) = newest_ok(c, t)? else {
        return Ok(None);
    };
    let have: BTreeSet<String> = names(&read["read"]).into_iter().collect();
    let missing: Vec<String> = expected.into_iter().filter(|e| !have.contains(e)).collect();
    Ok((!missing.is_empty()).then_some((missing, at)))
}

/// Why a merge into `repo`'s default branch is refused now (Issue 621), or `None`.
pub fn refusal(c: &Connection, repo: &str) -> rusqlite::Result<Option<String>> {
    for t in targets(c)? {
        if !t.repo.eq_ignore_ascii_case(repo) {
            continue;
        }
        if let Some((missing, at)) = missing_now(c, &t)? {
            return Ok(Some(format!(
                "{} of {} does not require {} (read at {at}), which project {}'s {KEY} expects; makibad merges nothing into it until they are required again",
                t.branch,
                t.repo,
                missing.join(", "),
                t.slug
            )));
        }
    }
    Ok(None)
}

/// Issue 2566: the names of every check known to be required on `branch` of `repo`: those of the
/// newest read and those the person expects. `None` when that is not known: a branch that is not
/// the default one, no good read, a failed read after it, a read that found something it cannot
/// name (`unnamed`, or a read made before it was recorded), or no name at all (a branch that
/// requires nothing tells no check that matters from one that does not).
pub(super) fn known(
    c: &Connection,
    repo: &str,
    branch: &str,
) -> rusqlite::Result<Option<BTreeSet<String>>> {
    let mut all = BTreeSet::new();
    for t in targets(c)? {
        if !t.repo.eq_ignore_ascii_case(repo) || t.branch != branch {
            continue;
        }
        let Some((read, _)) = newest_ok(c, &t)? else {
            return Ok(None);
        };
        if read["unnamed"] != json!([]) || newest_failed(c, &t)?.is_some() {
            return Ok(None);
        }
        all.extend(names(&read["read"]));
        all.extend(expected(c, &t.slug)?.unwrap_or_default());
    }
    Ok((!all.is_empty()).then_some(all))
}

/// The read surface of one project (`makiba status`, `projects[].required_checks`).
/// Always the same fields: with no GitHub repository, each is null.
pub fn surface(c: &Connection, slug: &str) -> Value {
    let none = json!({"repo": null, "branch": null, "read": null, "expected": null,
                      "missing": null, "extra": null, "read_at": null, "failed_at": null,
                      "error": null, "history_missing": null});
    let Some(t) = targets(c)
        .ok()
        .and_then(|ts| ts.into_iter().find(|t| t.slug == slug))
    else {
        return none;
    };
    let expected = expected(c, slug).ok().flatten();
    let good = newest_ok(c, &t).ok().flatten();
    let failed = newest_failed(c, &t).ok().flatten();
    let read = good.as_ref().map(|(p, _)| names(&p["read"]));
    let (missing, extra) = match (&expected, &read) {
        (Some(e), Some(r)) => (
            json!(e.iter().filter(|n| !r.contains(n)).collect::<Vec<_>>()),
            json!(r.iter().filter(|n| !e.contains(n)).collect::<Vec<_>>()),
        ),
        _ => (Value::Null, Value::Null),
    };
    json!({"repo": t.repo, "branch": t.branch, "read": read, "expected": expected,
           "missing": missing, "extra": extra,
           "read_at": good.as_ref().map(|(_, at)| at),
           "failed_at": failed.as_ref().map(|(at, _)| at),
           "error": failed.as_ref().map(|(_, e)| e),
           "history_missing": newest_history(c, &t).ok().flatten()
               .filter(|_| !limits(c, slug))
               .map(|(p, _)| p["history_missing"].clone())})
}

/// The text line of the read surface, only when something is missing or extra.
pub fn surface_line(v: &Value) -> Option<String> {
    let missing = names(&v["missing"]);
    let extra = names(&v["extra"]);
    if missing.is_empty() && extra.is_empty() {
        return None;
    }
    let list = |l: &[String]| {
        if l.is_empty() {
            "none".to_string()
        } else {
            l.join(", ")
        }
    };
    Some(format!(
        "required checks of {}: missing {}; extra {} (read at {})",
        v["branch"].as_str().unwrap_or("?"),
        list(&missing),
        list(&extra),
        v["read_at"].as_str().unwrap_or("?")
    ))
}

/// What one read found: the history rules of the branch (Issue 242) and its required checks,
/// each with its own error.
struct Found {
    history: std::result::Result<Vec<String>, String>,
    checks: std::result::Result<Checks, String>,
}

/// The required checks one read found.
struct Checks {
    protection: Vec<String>,
    rulesets: Vec<String>,
    /// What may require a check that neither list names: a rule type outside `NAMED_RULES`, or a
    /// protection GitHub does not show this login (Issue 2566).
    unnamed: Vec<String>,
}

/// A 404 of the protection read: no protection, or no required checks on it.
fn not_found(f: &super::gh::Failure) -> bool {
    f.exit == Some(1)
        && (f.stderr.contains("(HTTP 404)")
            || serde_json::from_str::<Value>(&f.stdout).is_ok_and(|v| v["status"] == json!("404")))
}

/// The message GitHub gave with a 404: the body's, else the one in gh's error line.
fn message(f: &super::gh::Failure) -> Option<String> {
    let body = serde_json::from_str::<Value>(&f.stdout).ok();
    if let Some(m) = body.as_ref().and_then(|v| v["message"].as_str()) {
        return Some(m.to_string());
    }
    let m = f.stderr.trim().strip_prefix("gh: ")?;
    Some(m.strip_suffix(" (HTTP 404)")?.to_string())
}

fn failure(e: GhError) -> String {
    match e {
        GhError::Missing => "gh is not installed".into(),
        GhError::Cancelled => "cancelled".into(),
        GhError::Failed(f) => {
            let err = f.stderr.trim();
            if err.is_empty() {
                f.message
            } else {
                format!("{}: {err}", f.message)
            }
        }
    }
}

/// Of the projects due, the one never read by this start, else the one read longest ago, so a
/// project read again and again cannot keep another from its read.
fn oldest<T>(due: Vec<(Option<Instant>, Target, T)>) -> Option<(Target, T)> {
    due.into_iter()
        .enumerate()
        .min_by_key(|(i, (at, _, _))| (*at, *i))
        .map(|(_, (_, t, x))| (t, x))
}

/// A branch name as a part of an API path: every byte but letters, digits, `-`, `.`, `_`, `~`
/// and `/` percent-encoded, so `#`, `?` or `%` in a name cannot cut or change the path.
fn path_part(branch: &str) -> String {
    branch
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// What GitHub says of a branch's classic protection.
pub(super) enum Protection {
    /// The checks it requires.
    Checks(Vec<String>),
    /// GitHub's 404 "Required status checks not enabled": protected, with no required checks.
    NoChecks,
    /// GitHub's 404 "Branch not protected".
    NotProtected,
    /// Any other 404, with its error: GitHub gives one to a login that may not read it too.
    Hidden(String),
}

/// The default branch as `makiba setup` reads it (Issue 1438), each part with its own error.
pub(super) struct Readiness {
    /// The checks the rulesets require, and the history rules no active ruleset has.
    pub rules: std::result::Result<(Vec<String>, Vec<String>), String>,
    pub protection: std::result::Result<Protection, String>,
    /// Whether an active ruleset gives the branch a merge queue, when the rules were read.
    pub queue: Option<bool>,
}

pub(super) fn readiness(gh: &str, repo: &str, branch: &str, cancel: &AtomicBool) -> Readiness {
    let branch = path_part(branch);
    let rules = read_rules(gh, repo, &branch, cancel);
    let queue = rules
        .as_ref()
        .ok()
        .map(|(_, found, _)| found.iter().any(|k| k == MERGE_QUEUE_RULE));
    Readiness {
        rules: rules.map(|(checks, history, _)| (checks, history_missing(&history))),
        protection: read_protection(gh, repo, &branch, cancel),
        queue,
    }
}

/// The read on its thread (Issue 242: the rules first, so a refused protection read cannot hide
/// the history rules, which need only read access).
fn read(gh: &str, t: &Target, cancel: &AtomicBool) -> std::result::Result<Found, String> {
    let branch = path_part(&t.branch);
    let rules = read_rules(gh, &t.repo, &branch, cancel);
    let history = rules
        .as_ref()
        .map(|(_, h, _)| {
            h.iter()
                .filter(|k| *k != MERGE_QUEUE_RULE)
                .cloned()
                .collect()
        })
        .map_err(Clone::clone);
    let checks = read_protection(gh, &t.repo, &branch, cancel).and_then(|protection| {
        let (rulesets, _, mut unnamed) = rules?;
        // Every 404 is none here (Issue 621); one that may hide a protection is said.
        let protection = match protection {
            Protection::Checks(n) => n,
            Protection::NoChecks | Protection::NotProtected => Vec::new(),
            Protection::Hidden(_) => {
                unnamed.push("protection".into());
                Vec::new()
            }
        };
        Ok(Checks {
            protection,
            rulesets,
            unnamed,
        })
    });
    Ok(Found { history, checks })
}

/// The branch protection's required checks, or which 404 GitHub answered.
fn read_protection(
    gh: &str,
    repo: &str,
    branch: &str,
    cancel: &AtomicBool,
) -> std::result::Result<Protection, String> {
    let path = format!("repos/{repo}/branches/{branch}/protection/required_status_checks");
    let args = ["api", "--hostname", "github.com", &path];
    Ok(match run_gh(gh, &args, cancel) {
        Ok(out) => {
            let v: Value = serde_json::from_str(&out)
                .map_err(|e| format!("the protection's answer is not JSON: {e}"))?;
            let mut n = names(&v["contexts"]);
            n.extend(
                v["checks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c["context"].as_str().map(String::from)),
            );
            // `checks` names again what `contexts` names.
            Protection::Checks(n.into_iter().collect::<BTreeSet<_>>().into_iter().collect())
        }
        Err(GhError::Failed(f)) if not_found(&f) => match message(&f).as_deref() {
            Some("Branch not protected") => Protection::NotProtected,
            Some("Required status checks not enabled") => Protection::NoChecks,
            _ => Protection::Hidden(format!("reading {path}: {}", failure(GhError::Failed(f)))),
        },
        Err(e) => return Err(format!("reading {path}: {}", failure(e))),
    })
}

/// Every page of the rules that apply to the branch: the checks the rulesets require, the
/// history rules among them (`HISTORY_RULES`), sorted, and the types outside `NAMED_RULES`.
#[allow(clippy::type_complexity)]
fn read_rules(
    gh: &str,
    repo: &str,
    branch: &str,
    cancel: &AtomicBool,
) -> std::result::Result<(Vec<String>, Vec<String>, Vec<String>), String> {
    let path = format!("repos/{repo}/rules/branches/{branch}");
    let args = ["api", "--paginate", "--hostname", "github.com", &path];
    let out = run_gh(gh, &args, cancel).map_err(|e| format!("reading {path}: {}", failure(e)))?;
    let mut rulesets = Vec::new();
    let (mut history, mut unnamed) = (BTreeSet::new(), BTreeSet::new());
    // `--paginate` writes one JSON array per page.
    for page in serde_json::Deserializer::from_str(&out).into_iter::<Value>() {
        let page = page.map_err(|e| format!("the rules' answer is not JSON: {e}"))?;
        let Some(rules) = page.as_array() else {
            return Err("the rules' answer is not a list".into());
        };
        history.extend(
            rules
                .iter()
                .filter_map(|r| r["type"].as_str())
                .filter(|k| HISTORY_RULES.contains(k) || *k == MERGE_QUEUE_RULE)
                .map(String::from),
        );
        unnamed.extend(
            rules
                .iter()
                .map(|r| r["type"].as_str().unwrap_or("?"))
                .filter(|k| !NAMED_RULES.contains(k))
                .map(String::from),
        );
        for r in rules
            .iter()
            .filter(|r| r["type"] == json!("required_status_checks"))
        {
            rulesets.extend(
                r["parameters"]["required_status_checks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c["context"].as_str().map(String::from)),
            );
        }
    }
    Ok((
        rulesets,
        history.into_iter().collect(),
        unnamed.into_iter().collect(),
    ))
}

struct Job {
    target: Target,
    landed: i64,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    rx: Receiver<std::result::Result<Found, String>>,
}

/// The pass of the loop.
pub struct RequiredChecks {
    interval: Duration,
    job: Option<Job>,
    /// Per project, by this start: what was read last, the newest `pr_merged` its read began
    /// after, when it ended, and whether the project's history rules line is shown since
    /// (Issue 1460).
    last: HashMap<String, Last>,
}

struct Last {
    target: Target,
    landed: i64,
    at: Instant,
    history_missing: bool,
    /// The mode of the project when it was read: a change reads it again (Issue 2354).
    limits: bool,
    /// Whether the newest read of the rules was made under `limits`: while the project is under
    /// it and this is not so (a rules read failed since the mode changed), the read is retried
    /// on the interval until the loss has been told.
    history_limits: bool,
}

impl RequiredChecks {
    pub fn from_env() -> RequiredChecks {
        let interval = std::env::var(INTERVAL_ENV)
            .ok()
            .and_then(|v| v.parse().ok())
            .map_or(Duration::from_secs(600), Duration::from_millis);
        RequiredChecks {
            interval,
            job: None,
            last: HashMap::new(),
        }
    }

    pub fn pass(&mut self, w: &StateWriter) -> Result<()> {
        if let Some(job) = &mut self.job {
            let got = match job.rx.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => Err("the read ended without an answer".into()),
            };
            let mut job = self.job.take().expect("a job is running");
            if let Some(h) = job.handle.take() {
                let _ = h.join();
            }
            // Dropped when the project is no longer this repository and branch.
            if targets(w.conn())?.contains(&job.target) {
                write(w, &job.target, got)?;
                // From the ledger, as the line is: a read whose rules part failed keeps it shown.
                let history_missing = newest_history(w.conn(), &job.target)?
                    .is_some_and(|(p, _)| !names(&p["history_missing"]).is_empty());
                let history_limits = newest_history(w.conn(), &job.target)?
                    .is_some_and(|(p, _)| p["history_limits"] == json!(true));
                self.last.insert(
                    job.target.slug.clone(),
                    Last {
                        target: job.target.clone(),
                        landed: job.landed,
                        at: Instant::now(),
                        history_missing,
                        limits: limits(w.conn(), &job.target.slug),
                        history_limits,
                    },
                );
            }
        }
        let followed = super::prwatch::followed_kept(w)?;
        let now = Instant::now();
        let mut due = Vec::new();
        for t in targets(w.conn())? {
            let landed = w.kept(
                format!("required_checks: newest landing {}", t.slug),
                || newest_landing(w.conn(), &t.slug),
            )?;
            let limited = limits(w.conn(), &t.slug);
            let (go, at) = match self.last.get(&t.slug) {
                None => (true, None),
                Some(last) => (
                    last.target != t
                        || landed > last.landed
                        || last.limits != limited
                        || (now.duration_since(last.at) >= self.interval
                            && ((limited && !last.history_limits)
                                || (last.history_missing && !limited)
                                || followed
                                    .iter()
                                    .any(|f| f.repo.eq_ignore_ascii_case(&t.repo)))),
                    Some(last.at),
                ),
            };
            if go {
                due.push((at, t, landed));
            }
        }
        let Some((target, landed)) = oldest(due) else {
            return Ok(());
        };
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let handle = {
            let (t, cancel, gh) = (target.clone(), cancel.clone(), super::gh::program());
            std::thread::spawn(move || {
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    read(&gh, &t, &cancel)
                }))
                .unwrap_or_else(|_| Err("the read panicked".into()));
                let _ = tx.send(r);
            })
        };
        self.job = Some(Job {
            target,
            landed,
            cancel,
            handle: Some(handle),
            rx,
        });
        Ok(())
    }
}

impl Drop for RequiredChecks {
    fn drop(&mut self) {
        if let Some(job) = &mut self.job {
            job.cancel.store(true, Ordering::SeqCst);
            if let Some(h) = job.handle.take() {
                let _ = h.join();
            }
        }
    }
}

/// The id of the newest `pr_merged` of a run of `slug` (0: none).
fn newest_landing(c: &Connection, slug: &str) -> rusqlite::Result<i64> {
    c.query_row(
        "SELECT coalesce(max(e.id), 0) FROM events e
         JOIN runs r ON r.id = e.run_id JOIN projects p ON p.id = r.project_id
         WHERE e.kind = 'pr_merged' AND p.slug = ?1",
        [slug],
        |r| r.get(0),
    )
}

/// The read's record and its notice, in one transaction.
fn write(w: &StateWriter, t: &Target, got: std::result::Result<Found, String>) -> Result<()> {
    let Found { history, checks } = got.unwrap_or_else(|e| Found {
        history: Err(e.clone()),
        checks: Err(e),
    });
    let found = match checks {
        Ok(f) => f,
        Err(error) => {
            eprintln!(
                "makibad: required checks of {} of {}: {error}",
                t.branch, t.repo
            );
            return w.transaction(|w| {
                let mut payload = json!({"project": t.slug, "repo": t.repo, "branch": t.branch,
                                         "ok": false, "error": error});
                let tell = history_fields(w.conn(), t, &history, &mut payload)?;
                w.append_event(&NewEvent {
                    kind: EVENT,
                    actor: Some("makibad"),
                    payload: Some(&payload),
                    project_slug: Some(&t.slug),
                    ..Default::default()
                })?;
                tell_history(w, tell)
            });
        }
    };
    w.transaction(|w| {
        let read: BTreeSet<String> = found
            .protection
            .iter()
            .chain(&found.rulesets)
            .cloned()
            .collect();
        let expected = expected(w.conn(), &t.slug)?;
        let (missing, extra): (Vec<String>, Vec<String>) = match &expected {
            Some(e) => (
                e.iter().filter(|n| !read.contains(*n)).cloned().collect(),
                read.iter().filter(|n| !e.contains(n)).cloned().collect(),
            ),
            None => (Vec::new(), Vec::new()),
        };
        let prev = newest_ok(w.conn(), t)?.map(|(p, _)| (names(&p["missing"]), names(&p["extra"])));
        let differs = !missing.is_empty() || !extra.is_empty();
        let tell = if expected.is_none() {
            None
        } else if differs && prev.as_ref() != Some(&(missing.clone(), extra.clone())) {
            Some("differs")
        } else if !differs && prev.as_ref().is_some_and(|(m, x)| !m.is_empty() || !x.is_empty()) {
            Some("whole")
        } else {
            None
        };
        let gate = super::notify_gate::decide(KIND);
        let mut payload = json!({"project": t.slug, "repo": t.repo, "branch": t.branch, "ok": true,
            "read": read, "expected": expected, "missing": missing, "extra": extra,
            "protection": found.protection, "rulesets": found.rulesets, "unnamed": found.unnamed,
            "noticed": tell.filter(|_| gate.send)});
        if tell.is_some() && !gate.send {
            payload["suppressed"] = gate.reason.into();
        }
        let history_tell = history_fields(w.conn(), t, &history, &mut payload)?;
        w.append_event(&NewEvent {
            kind: EVENT,
            actor: Some("makibad"),
            payload: Some(&payload),
            project_slug: Some(&t.slug),
            ..Default::default()
        })?;
        tell_history(w, history_tell)?;
        let list = |l: &[String]| {
            if l.is_empty() {
                "none".to_string()
            } else {
                l.join(", ")
            }
        };
        let body = match tell {
            Some("differs") => format!(
                "The required checks of {branch} of {repo} differ from project {slug}'s {KEY}: missing {m}; extra {x}. While a check of that set is not required, makibad's merge verb refuses every merge into {branch}, and a pull request merged by hand or through the queue can land without it. The person restores the branch protection or the ruleset.",
                branch = t.branch,
                repo = t.repo,
                slug = t.slug,
                m = list(&missing),
                x = list(&extra),
            ),
            Some(_) => format!(
                "The required checks of {} of {} are whole again: {}. makibad's merge verb no longer refuses for them.",
                t.branch,
                t.repo,
                list(&read.iter().cloned().collect::<Vec<_>>())
            ),
            None => return Ok(()),
        };
        if gate.send {
            super::door::notice_untasked(w, AGENT_SECRETARY, &body)?;
        }
        eprintln!("makibad: {body}");
        Ok(())
    })
}

/// Issue 242: the history rules of a read whose rules read succeeded, into its payload
/// (`history_rules`, `history_missing`, `history_noticed`); the notice to send, when the missing
/// rules are not empty and differ from those of the newest earlier such read.
fn history_fields(
    c: &Connection,
    t: &Target,
    history: &std::result::Result<Vec<String>, String>,
    payload: &mut Value,
) -> rusqlite::Result<Option<String>> {
    let Ok(found) = history else {
        return Ok(None);
    };
    let missing = history_missing(found);
    // Issue 2354: told again when the mode changed between the reads (older reads: adapt).
    let limited = limits(c, &t.slug);
    let prev = newest_history(c, t)?.map(|(p, _)| {
        (
            names(&p["history_missing"]),
            p["history_limits"] == json!(true),
        )
    });
    let differs = !missing.is_empty() && prev.as_ref() != Some(&(missing.clone(), limited));
    let gate = super::notify_gate::decide(KIND);
    let body = (differs && gate.send).then(|| {
        let rules = rule_names(&missing);
        if limited {
            return format!(
                "The default branch {branch} of {repo} (project {slug}) has no active ruleset rule {rules} (line L-K3). The project's repository_mode is limits, so makiba changes no repository setting: a force push or deletion by anyone outside makiba is not stopped on GitHub. This is told once; makibad does not re-read the rules for it nor show it on every status.",
                branch = t.branch,
                repo = t.repo,
                slug = t.slug,
            );
        }
        format!(
            "The default branch {branch} of {repo} (project {slug}) has no active ruleset rule {rules} (line L-K3: no history-breaking change reaches the remote; makibad reads rulesets only, not classic branch protection). The person adds a ruleset on {branch} in the repository's settings (Rules, Rulesets) with {rules}, applied to everyone.",
            branch = t.branch,
            repo = t.repo,
            slug = t.slug,
        )
    });
    payload["history_rules"] = json!(found);
    payload["history_missing"] = json!(missing);
    payload["history_noticed"] = json!(body.is_some());
    payload["history_limits"] = json!(limited);
    if differs && !gate.send {
        payload["suppressed"] = gate.reason.into();
    }
    Ok(body)
}

/// The history rules' notice, when there is one.
fn tell_history(w: &StateWriter, body: Option<String>) -> Result<()> {
    if let Some(body) = body {
        super::door::notice_untasked(w, AGENT_SECRETARY, &body)?;
        eprintln!("makibad: {body}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_branch_name_cannot_cut_the_api_path() {
        assert_eq!(path_part("main"), "main");
        assert_eq!(path_part("release/1.x"), "release/1.x");
        assert_eq!(path_part("release#1"), "release%231");
        assert_eq!(path_part("a?b%c d"), "a%3Fb%25c%20d");
        assert_eq!(path_part("ä"), "%C3%A4");
    }

    #[test]
    fn the_project_due_longest_is_read_first() {
        let t = |s: &str| Target {
            slug: s.into(),
            repo: format!("o/{s}"),
            branch: "main".into(),
        };
        let now = Instant::now();
        let later = now + Duration::from_secs(1);
        // Never read comes first, whatever the order of the ids.
        let got = oldest(vec![(Some(now), t("a"), ()), (None, t("b"), ())]);
        assert_eq!(got.map(|(t, _)| t.slug).as_deref(), Some("b"));
        // Of those read, the one read longest ago, not the first by id.
        let got = oldest(vec![(Some(later), t("a"), ()), (Some(now), t("b"), ())]);
        assert_eq!(got.map(|(t, _)| t.slug).as_deref(), Some("b"));
        // Equal: the first by id.
        let got = oldest(vec![(None, t("a"), ()), (None, t("b"), ())]);
        assert_eq!(got.map(|(t, _)| t.slug).as_deref(), Some("a"));
        assert!(oldest::<()>(Vec::new()).is_none());
    }

    #[test]
    fn the_setting_is_a_list_of_names() {
        assert_eq!(value(" tests, lint ,,tests").unwrap(), "tests,lint");
        assert!(value(" , ").is_err());
        assert_eq!(repo_of("https://github.com/o/n").as_deref(), Some("o/n"));
        assert_eq!(
            repo_of("https://github.com/o/n.git").as_deref(),
            Some("o/n")
        );
        assert_eq!(repo_of("https://example.com/o/n"), None);
    }
}
