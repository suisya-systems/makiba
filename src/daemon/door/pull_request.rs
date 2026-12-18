//! `pr opened|pushed|rerun` (spec section 12): a run's pull request and its head.

use super::*;

/// `pr opened|pushed|rerun` (spec section 12): the event, the older watches of the PR `superseded`
/// and the watch of the new head, as `prwatch::register` does in one transaction. `base_merge`:
/// the door found the pushed head to be a merge commit of the base onto the head recorded before
/// (Issues 358, 1194). makibad's own
/// update on its queue readiness judgement records its head through this too (`push.rs`, Issue
/// 475), in the transaction of the update's end.
pub(in crate::daemon) fn pr(w: &StateWriter, args: &Value, base_merge: bool) -> Response {
    pr_replacing(w, args, base_merge, None)
}

/// `pr`; `replaces` (Issue 2375): for `pr opened`, the closed pull request of the task this one
/// replaces and the test commit whose failed run there is its proof, as the door judged them
/// outside its lock (`pr_before_ci`) and read again inside it.
pub(in crate::daemon) fn pr_replacing(
    w: &StateWriter,
    args: &Value,
    base_merge: bool,
    replaces: Option<&(i64, String)>,
) -> Response {
    let state = str_arg(args, "state")?;
    let kind = match state {
        "opened" => "pr_opened",
        "pushed" => "fix_pushed",
        "rerun" => "ci_rerun",
        _ => {
            return Err(usage(format!(
                "state is opened, pushed or rerun, not {state:?}"
            )));
        }
    };
    let repo = str_arg(args, "repo")?;
    let repo_ok = repo.split_once('/').is_some_and(|(o, n)| {
        let part = |s: &str| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        };
        part(o) && part(n)
    });
    if !repo_ok {
        return Err(usage(format!("repo is owner/name, not {repo:?}")));
    }
    let number = args
        .get("pr")
        .and_then(Value::as_i64)
        .filter(|n| *n > 0)
        .ok_or_else(|| usage("the argument pr (a pull request number) is missing"))?;
    let head = str_arg(args, "head")?;
    if head.len() != 40 || !head.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')) {
        return Err(usage(format!(
            "head is a full commit id (40 lowercase hex), not {head:?}"
        )));
    }
    let task = str_arg(args, "task")?;
    if !run_exists(w, task)? {
        return Err(refuse(ErrorKind::NotFound, format!("no task {task:?}"), ""));
    }
    head_on_branch(w, task, repo, number, head)?;
    if kind == "ci_rerun" {
        // Issue 375: the same head watched again after a rerun of its failed jobs. No new head
        // is recorded, so neither the check before CI nor the belt reads it.
        use super::prwatch::RerunRefused;
        let short = |h: &str| h[..h.len().min(12)].to_string();
        return match super::prwatch::rerun(w, task, repo, number, head).map_err(internal)? {
            Ok(r) => Ok(json!({"watch_id": r.watch_id, "status": r.status})),
            Err(RerunRefused::NotRecorded) => Err(refuse(
                ErrorKind::NotFound,
                format!("{repo}#{number} was never recorded at {}", short(head)),
                "record the head with pr opened or pushed; rerun watches a head already recorded",
            )),
            Err(RerunRefused::NotCurrent(current)) => Err(refuse(
                ErrorKind::Conflict,
                format!(
                    "the head recorded last for {repo}#{number} is {}, not {}; a rerun is watched only on the pull request's current head",
                    short(&current),
                    short(head)
                ),
                "",
            )),
            Err(RerunRefused::Passed) => Err(refuse(
                ErrorKind::Conflict,
                format!(
                    "CI already passed for {repo}#{number} at {}; there is nothing to rerun",
                    short(head)
                ),
                "",
            )),
        };
    }
    // Issue 431 [R1]: the run's current pull request stays current while makibad's merge act on it
    // awaits its landing, so the PR watch, which follows the current one, reads that landing.
    let current: Option<(Option<String>, Option<i64>)> = w
        .conn()
        .query_row(
            &format!(
                "SELECT {}, {} FROM runs r WHERE r.task_id = ?1",
                super::belt::current_pr_sql("r", "repo"),
                super::belt::current_pr_sql("r", "pr")
            ),
            [task],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(internal)?;
    let follows_it = matches!(&current, Some((Some(crepo), Some(cpr)))
        if crepo.eq_ignore_ascii_case(repo) && *cpr == number);
    if let Some((Some(crepo), Some(cpr))) = current
        && !(crepo.eq_ignore_ascii_case(repo) && cpr == number)
        && let Some(a) = act_awaiting(w.conn(), &crepo, cpr).map_err(internal)?
    {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "{crepo}#{cpr}, the current pull request of {task}, has a merge act of makibad awaiting its landing (attempt {}); {repo}#{number} was not recorded",
                a.attempt
            ),
            "wait for its landing, or for the queue to drop it",
        ));
    }
    // Issue 1976: a held task takes up no pull request whose merge act awaits its landing, so a
    // hold and an act in flight never stand together (as `merge_hold` refuses a hold over one).
    if !follows_it
        && let Some(hold) = super::auto_merge::kept_hold(w.conn(), task).map_err(internal)?
        && let Some(a) = act_awaiting(w.conn(), repo, number).map_err(internal)?
    {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "{repo}#{number} has a merge act of makibad awaiting its landing (attempt {}) and task {task} is held (hold {hold}); {repo}#{number} was not recorded",
                a.attempt
            ),
            "wait for the act's notice, or lift the hold first",
        ));
    }
    // Issue 431 [R4]: a queue entry makibad made is bound to its head; a new head recorded for the
    // pull request ends that queue act.
    let dequeued = match act_awaiting(w.conn(), repo, number).map_err(internal)? {
        Some(a) if kind == "fix_pushed" && a.queue && a.head != head => Some(a),
        _ => None,
    };
    let base_merge = base_merge && kind == "fix_pushed";
    let replaces = replaces.filter(|_| kind == "pr_opened");
    let r =
        super::prwatch::register_replacing(w, kind, task, repo, number, head, base_merge, replaces)
            .map_err(internal)?;
    if let Some(a) = dequeued {
        merge_dequeued(w, task, repo, number, &a, "head recorded").map_err(internal)?;
    }
    // Issue 432: a pending merge of another head of this pull request, or of the pull request this
    // one replaces as the run's current one, is no longer what the person would approve.
    withdraw_merge_entries(
        w,
        task,
        repo,
        number,
        Some(head),
        true,
        &format!("a new head {} was recorded", &head[..12]),
    )
    .map_err(internal)?;
    // The belt (Issue 282): the stops of an older head go, and a fix that reaches the range's
    // `budget_fixes` is a stop of the task; a merge of the base is no fix (Issues 358, 1194). The
    // push is recorded whatever the count.
    super::belt::head_recorded(w, task, repo, number, head).map_err(internal)?;
    let mut answer = json!({"watch_id": r.watch_id, "status": r.status});
    if let Some((n1, _)) = replaces {
        answer["replaces"] = json!(n1);
    }
    Ok(answer)
}

/// Issue 1188: `pr` names the task whose branch holds the head. makibad's own push records of
/// `head` in `repo` (`branch_pushed`, `branch_updated`, through their run's project whose origin
/// names `repo`) that put it only on branches other than the run's refuse the call, naming the
/// task of the newest such record. No record of the head in `repo` lets it through here; the pull
/// request's head branch at GitHub is compared before, outside the lock (Issue 1189,
/// `pr_before_ci`, `pr_head_branch`). The run's branch is `makiba/<task>` when it has none, as
/// push.rs takes it.
fn head_on_branch(
    w: &StateWriter,
    task: &str,
    repo: &str,
    number: i64,
    head: &str,
) -> Result<(), DoorError> {
    let c = w.conn();
    let mine: String = c
        .query_row(
            "SELECT COALESCE(branch, 'makiba/' || task_id) FROM runs WHERE task_id = ?1",
            [task],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let rows: Vec<(String, Option<String>, Option<String>)> = c
        .prepare(
            "SELECT r.task_id, json_extract(e.payload_json, '$.branch'), p.origin_url
               FROM events e JOIN runs r ON r.id = e.run_id
               JOIN projects p ON p.id = r.project_id
              WHERE (e.kind = 'branch_pushed' AND json_extract(e.payload_json, '$.head') = ?1)
                 OR (e.kind = 'branch_updated' AND json_extract(e.payload_json, '$.new') = ?1)
              ORDER BY e.id DESC",
        )
        .and_then(|mut st| {
            st.query_map([head], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()
        })
        .map_err(internal)?;
    let here: Vec<(String, String)> = rows
        .into_iter()
        .filter(|(_, _, url)| {
            url.as_deref()
                .and_then(super::triage::owner_repo_from_url)
                .is_some_and(|r| r.eq_ignore_ascii_case(repo))
        })
        .filter_map(|(t, b, _)| Some((t, b?)))
        .collect();
    match here.first() {
        Some((owner, branch)) if !here.iter().any(|(_, b)| *b == mine) => Err(refuse(
            ErrorKind::Conflict,
            format!(
                "{repo}#{number}: the head {} was pushed on {branch}, the branch of {owner}, not on {mine}, the branch of {task}; nothing was recorded",
                &head[..12]
            ),
            format!("record it with task {owner}"),
        )),
        _ => Ok(()),
    }
}
