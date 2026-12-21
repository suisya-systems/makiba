//! Reading the checks of a head and calling `gh` for them.

use super::*;

/// `gh`'s bucket for one check run or commit status, as the carried `_rollup_entry_bucket`: a
/// commit status has a `state`, a check run a `status` and, once completed, a `conclusion`.
/// What cannot be read conclusively is `pending`: a `pass` is never made up.
///
/// A GitHub Actions check run is read by its conclusion whatever its status (Issue 1215): GitHub
/// may keep reporting a finished run `in_progress` beside its conclusion, and an Actions rerun
/// makes new check runs, so an Actions run with a conclusion is finished. Another producer may
/// put an old check run back to work with its old conclusion on it: its status decides.
pub fn bucket(entry: &Value) -> &'static str {
    let up = |k: &str| {
        entry
            .get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_uppercase()
    };
    let state = up("state");
    if !state.is_empty() {
        return match state.as_str() {
            "SUCCESS" => "pass",
            "FAILURE" | "ERROR" => "fail",
            _ => "pending",
        };
    }
    let concluded = match up("conclusion").as_str() {
        "SUCCESS" => "pass",
        "SKIPPED" | "NEUTRAL" => "skipping",
        "FAILURE" | "CANCELLED" | "TIMED_OUT" | "ACTION_REQUIRED" | "STARTUP_FAILURE" | "STALE" => {
            "fail"
        }
        _ => return "pending",
    };
    let status = up("status");
    let actions = entry.get("app").and_then(Value::as_str) == Some("github-actions");
    if !actions && !status.is_empty() && status != "COMPLETED" {
        return "pending";
    }
    concluded
}

/// What the checks add up to, as the carried `_summarize_checks`.
#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Summary {
    /// `passed`, `failed` or `incomplete` (nothing, or something not decided yet).
    pub status: &'static str,
    pub fail_count: usize,
    pub pending_count: usize,
    pub total: usize,
}

pub fn summarize(entries: &[Value]) -> Summary {
    let (mut fail_count, mut pending_count) = (0, 0);
    for e in entries {
        match bucket(e) {
            "fail" => fail_count += 1,
            "pass" | "skipping" => {}
            _ => pending_count += 1,
        }
    }
    let status = if fail_count > 0 {
        "failed"
    } else if entries.is_empty() || pending_count > 0 {
        "incomplete"
    } else {
        "passed"
    };
    Summary {
        status,
        fail_count,
        pending_count,
        total: entries.len(),
    }
}

/// A workflow run in one of these statuses will still produce checks (carried #1044): a workflow
/// queued behind a concurrency group has no check run yet, so the checks alone read "all pass".
pub fn run_unfinished(status: &str) -> bool {
    ["queued", "in_progress", "waiting", "requested", "pending"].contains(&status.trim())
}

// ---- calling gh --------------------------------------------------------------------------------

/// The lines of `gh api --paginate --jq` output: one JSON value each.
fn json_lines(text: &str) -> std::result::Result<Vec<Value>, GhError> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            serde_json::from_str(l).map_err(|_| GhError::Failed(Failure::new("gh wrote no JSON")))
        })
        .collect()
}

/// The checks of `head` and whether a workflow run of it is still going.
pub(super) fn observe(
    gh: &str,
    repo: &str,
    head: &str,
    cancel: &AtomicBool,
) -> std::result::Result<Vec<Value>, GhError> {
    let runs = run_gh(
        gh,
        &[
            "api",
            "--paginate",
            &format!("repos/{repo}/commits/{head}/check-runs?per_page=100"),
            "--jq",
            ".check_runs[] | {name, status, conclusion, id, node: .node_id, app: .app.slug, url: .html_url, suite: .check_suite.id}",
            "--hostname",
            "github.com",
        ],
        cancel,
    )?;
    let by_hand = dispatched_suites(gh, repo, head, cancel)?;
    let statuses = run_gh(
        gh,
        &[
            "api",
            "--paginate",
            &format!("repos/{repo}/commits/{head}/status?per_page=100"),
            "--jq",
            ".statuses[] | {context, state, url: .target_url}",
            "--hostname",
            "github.com",
        ],
        cancel,
    )?;
    let mut all = json_lines(&runs)?;
    // Issue 2211: a job of a run started by hand is no check of the pull request.
    all.retain(|e| e["suite"].as_i64().is_none_or(|s| !by_hand.contains(&s)));
    all.extend(json_lines(&statuses)?);
    Ok(all)
}

/// The base of a pull request, the checks of a commit, and of each whether GitHub requires it of
/// the pull request.
const REQUIRED_QUERY: &str = "query($owner:String!,$name:String!,$number:Int!,$head:GitObjectID!){repository(owner:$owner,name:$name){pullRequest(number:$number){baseRefName} object(oid:$head){... on Commit{statusCheckRollup{contexts(first:100){pageInfo{hasNextPage} nodes{__typename ... on CheckRun{id name isRequired(pullRequestNumber:$number)} ... on StatusContext{context isRequired(pullRequestNumber:$number)}}}}}}}}";

/// Issue 2566: the failed checks among `entries`, as a failed `ci_completed` carries them
/// (`failed_checks`): `{base, checks: [{name, url, required}]}`, with the base branch of pull
/// request `pr` and whether GitHub requires each check of it. `required` is true when GitHub
/// requires any check of that name (two producers may share one); false when it does not and
/// answers for this very check: a check run by its node id, a status by its context, which a
/// commit holds once; else null, also when the list is longer than one page, whose rest may hold
/// the name again. Null when GitHub gave no answer. `None`: cancelled.
pub(super) fn failed_checks(
    gh: &str,
    repo: &str,
    pr: i64,
    head: &str,
    entries: &[Value],
    cancel: &AtomicBool,
) -> Option<Value> {
    let (owner, name) = repo.split_once('/').unwrap_or((repo, ""));
    let answer = match run_gh(
        gh,
        &[
            "api",
            "graphql",
            "--hostname",
            "github.com",
            "-f",
            &format!("query={REQUIRED_QUERY}"),
            "-f",
            &format!("owner={owner}"),
            "-f",
            &format!("name={name}"),
            "-F",
            &format!("number={pr}"),
            "-f",
            &format!("head={head}"),
        ],
        cancel,
    ) {
        Err(GhError::Cancelled) => return None,
        Err(_) => Value::Null,
        Ok(text) => serde_json::from_str(&text).unwrap_or(Value::Null),
    };
    let repository = &answer["data"]["repository"];
    let contexts = &repository["object"]["statusCheckRollup"]["contexts"];
    let Some(nodes) = contexts["nodes"].as_array() else {
        return Some(Value::Null);
    };
    let whole = contexts["pageInfo"]["hasNextPage"] == json!(false);
    let name_of = super::super::main_checks::name_of;
    let required = |e: &Value| {
        let same: Vec<&Value> = nodes.iter().filter(|n| name_of(n) == name_of(e)).collect();
        let is_it = |n: &Value| match e["context"].as_str() {
            Some(_) => n["context"].is_string(),
            None => e["node"].is_string() && n["id"] == e["node"],
        };
        if same.iter().any(|n| n["isRequired"] == json!(true)) {
            Some(true)
        } else if whole
            && same
                .iter()
                .any(|n| is_it(n) && n["isRequired"] == json!(false))
        {
            Some(false)
        } else {
            None
        }
    };
    let checks: Vec<Value> = entries
        .iter()
        .filter(|e| bucket(e) == "fail")
        .map(|e| json!({"name": name_of(e), "url": e["url"], "required": required(e)}))
        .collect();
    Some(json!({"base": repository["pullRequest"]["baseRefName"], "checks": checks}))
}

/// Issue 2211: the check suites of the runs of `head` that its pull request's own events did not
/// start (`workflow_dispatch`, such as a release rehearsal started by hand on the branch). An
/// answer that is not a list of run objects names none: the checks stay as read.
fn dispatched_suites(
    gh: &str,
    repo: &str,
    head: &str,
    cancel: &AtomicBool,
) -> std::result::Result<Vec<i64>, GhError> {
    let text = match run_gh(
        gh,
        &[
            "api",
            "--paginate",
            &format!(
                "repos/{repo}/actions/runs?head_sha={head}&event=workflow_dispatch&per_page=100"
            ),
            "--jq",
            ".workflow_runs[] | {check_suite_id}",
            "--hostname",
            "github.com",
        ],
        cancel,
    ) {
        Err(GhError::Cancelled) => return Err(GhError::Cancelled),
        Err(GhError::Missing) => return Err(GhError::Missing),
        // Unreadable: the checks are judged as before, never held or failed by this read.
        Err(GhError::Failed(_)) => return Ok(Vec::new()),
        Ok(t) => t,
    };
    Ok(text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| v["check_suite_id"].as_i64())
        .collect())
}

/// Whether a workflow run of `head` has not finished. Unreadable counts as finished: a hiccup
/// can only fall back to the verdict of the checks, never hold the watch.
pub(super) fn unfinished_runs(gh: &str, repo: &str, head: &str, cancel: &AtomicBool) -> bool {
    runs_going(gh, repo, head, cancel).unwrap_or(false)
}

/// Whether a workflow run of `head` has not finished, or why it cannot be read. A rerun's watch
/// (Issue 375) takes an unreadable list as unreadable, never as finished.
pub(super) fn runs_going(
    gh: &str,
    repo: &str,
    head: &str,
    cancel: &AtomicBool,
) -> std::result::Result<bool, GhError> {
    run_gh(
        gh,
        &[
            "api",
            "--paginate",
            &format!("repos/{repo}/actions/runs?head_sha={head}&per_page=100"),
            "--jq",
            ".workflow_runs[] | select(.event != \"workflow_dispatch\") | .status",
            "--hostname",
            "github.com",
        ],
        cancel,
    )
    .map(|text| text.lines().any(run_unfinished))
}

/// The workflow runs of `head` (Issue 427): `(run id, run_attempt, status)` of each.
pub(super) fn run_attempts(
    gh: &str,
    repo: &str,
    head: &str,
    cancel: &AtomicBool,
) -> std::result::Result<Vec<(i64, i64, String)>, GhError> {
    let text = run_gh(
        gh,
        &[
            "api",
            "--paginate",
            &format!("repos/{repo}/actions/runs?head_sha={head}&per_page=100"),
            "--jq",
            ".workflow_runs[] | select(.event != \"workflow_dispatch\") | {id, run_attempt, status}",
            "--hostname",
            "github.com",
        ],
        cancel,
    )?;
    Ok(json_lines(&text)?
        .iter()
        .filter_map(|v| {
            Some((
                v["id"].as_i64()?,
                v["run_attempt"].as_i64()?,
                v["status"].as_str().unwrap_or("").to_string(),
            ))
        })
        .collect())
}

/// The baseline a failed result carries (Issue 427): `{"<run id>": n}`, n the run's attempt when
/// it has finished and the one before it when it has not (that attempt is not concluded on yet).
fn baseline_of(runs: &[(i64, i64, String)]) -> Value {
    let mut out = serde_json::Map::new();
    for (id, attempt, status) in runs {
        let n = if run_unfinished(status) {
            attempt - 1
        } else {
            *attempt
        };
        let key = id.to_string();
        let max = out
            .get(&key)
            .and_then(Value::as_i64)
            .map_or(n, |m| m.max(n));
        out.insert(key, json!(max));
    }
    Value::Object(out)
}

/// What the reading after a failed conclusion found.
pub(super) enum AfterFailed {
    /// The checks read again are decided failed: that summary, with the runs read before them
    /// (`None`: unreadable) and the entries it was read from.
    Failed(Summary, Option<Value>, Vec<Value>),
    /// The checks read again are not a decided failure: the poll goes on.
    GoOn,
    Cancelled,
}

/// After a poller concluded failed: the head's runs (S), and only then its checks again (C), so
/// an attempt that finished between the two readings is either in S or changes C.
pub(super) fn after_failed(gh: &str, repo: &str, head: &str, cancel: &AtomicBool) -> AfterFailed {
    let runs = match run_attempts(gh, repo, head, cancel) {
        Err(GhError::Cancelled) => return AfterFailed::Cancelled,
        // A list with no run carries nothing: a run not named is at its first attempt.
        Err(_) => None,
        Ok(runs) if runs.is_empty() => None,
        Ok(runs) => Some(baseline_of(&runs)),
    };
    match observe(gh, repo, head, cancel) {
        Err(GhError::Cancelled) => AfterFailed::Cancelled,
        Err(_) => AfterFailed::GoOn,
        Ok(entries) => {
            let s = summarize(&entries);
            if s.status == "failed" && s.pending_count == 0 && s.total > 0 {
                AfterFailed::Failed(s, runs, entries)
            } else {
                AfterFailed::GoOn
            }
        }
    }
}
