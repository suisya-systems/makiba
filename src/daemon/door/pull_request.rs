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
    let named = named(w, args)?;
    let Named {
        repo,
        number,
        head,
        task,
    } = named;
    if kind == "ci_rerun" {
        // Issue 375: the same head watched again after a rerun of its failed jobs. No new head
        // is recorded, so neither the check before CI nor the belt reads it.
        return match super::prwatch::rerun(w, task, repo, number, head).map_err(internal)? {
            Ok(r) => Ok(json!({"watch_id": r.watch_id, "status": r.status})),
            Err(why) => Err(named.no_rerun(why)),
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

/// The pull request, head and task a `pr` call names.
#[derive(Clone, Copy)]
struct Named<'a> {
    repo: &'a str,
    number: i64,
    head: &'a str,
    task: &'a str,
}

/// What `args` name, each in its form, of a task makibad has and on its branch (`head_on_branch`).
fn named<'a>(w: &StateWriter, args: &'a Value) -> Result<Named<'a>, DoorError> {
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
    Ok(Named {
        repo,
        number,
        head,
        task,
    })
}

impl Named<'_> {
    /// The refusal of a rerun that `prwatch` does not watch.
    fn no_rerun(&self, why: super::prwatch::RerunRefused) -> DoorError {
        use super::prwatch::RerunRefused;
        let Named {
            repo, number, head, ..
        } = self;
        let short = |h: &str| h[..h.len().min(12)].to_string();
        match why {
            RerunRefused::NotRecorded => refuse(
                ErrorKind::NotFound,
                format!("{repo}#{number} was never recorded at {}", short(head)),
                "record the head with pr opened or pushed; rerun watches a head already recorded",
            ),
            RerunRefused::NotCurrent(current) => refuse(
                ErrorKind::Conflict,
                format!(
                    "the head recorded last for {repo}#{number} is {}, not {}; a rerun is watched only on the pull request's current head",
                    short(&current),
                    short(head)
                ),
                "",
            ),
            RerunRefused::Passed => refuse(
                ErrorKind::Conflict,
                format!(
                    "CI already passed for {repo}#{number} at {}; there is nothing to rerun",
                    short(head)
                ),
                "",
            ),
        }
    }

    /// `<repo>#<n> at <head>`, as the answers of a rerun of the failed jobs name it.
    fn at(&self) -> String {
        format!("{}#{} at {}", self.repo, self.number, &self.head[..12])
    }

    /// A refusal of a rerun of the failed jobs, before anything is sent.
    fn not_rerun(&self, kind: ErrorKind, why: &str, hint: &str) -> DoorError {
        refuse(
            kind,
            format!("{}: {why}; nothing was rerun", self.at()),
            hint,
        )
    }
}

/// What `args` name, when the ledger lets makibad rerun its failed jobs (Issue 2734): the head
/// recorded last for the pull request, with no CI result that passed, that nothing watches and no
/// acceptance approval reruns.
fn rerunnable<'a>(w: &StateWriter, args: &'a Value) -> Result<Named<'a>, DoorError> {
    let n = named(w, args)?;
    let row = super::prwatch::rerun_row(w.conn(), n.repo, n.number, n.head).map_err(internal)?;
    if row.map_err(|why| n.no_rerun(why))?.status == "watching" {
        return Err(n.not_rerun(
            ErrorKind::Conflict,
            "its CI is being watched now",
            "wait for its CI notice",
        ));
    }
    if super::approved_steps::awaits(w.conn(), n.repo, n.number, n.head).map_err(internal)? {
        return Err(n.not_rerun(
            ErrorKind::Conflict,
            "makibad reruns its failed jobs itself, for the person's acceptance approval",
            "wait for its CI notice",
        ));
    }
    Ok(n)
}

/// What the call for one run came to.
#[derive(Clone, Copy, PartialEq)]
enum Sent {
    /// gh ended with success.
    Called,
    /// GitHub refused it, or nothing reached GitHub.
    Refused,
    /// Anything else: GitHub may have applied it.
    NotKnown,
    /// An earlier call's outcome was not known, so this one was not made.
    Skipped,
}

impl Sent {
    fn as_str(self) -> &'static str {
        match self {
            Sent::Called => "called",
            Sent::Refused => "refused",
            Sent::NotKnown => "not_known",
            Sent::Skipped => "not_sent",
        }
    }
}

/// Rerun the failed jobs of `run`, once, and what gh said when it failed.
fn send_rerun(repo: &str, run: i64) -> (Sent, String) {
    use super::gh::{GhError, error_text, program, rerun_failed_jobs};
    let never = std::sync::atomic::AtomicBool::new(false);
    let Err(e) = rerun_failed_jobs(&program(), repo, run, &never) else {
        return (Sent::Called, String::new());
    };
    let status = super::issue_verb::status(&e);
    let sent = match (&e, status) {
        (GhError::Missing, _) => Sent::Refused,
        // 408 is a time that ran out, not a refusal.
        (_, Some(s)) if (400..500).contains(&s) && s != 408 => Sent::Refused,
        // gh's own exit code for a login that is missing: it asked nothing.
        (GhError::Failed(f), None) if f.exit == Some(4) => Sent::Refused,
        _ => Sent::NotKnown,
    };
    (sent, error_text(e))
}

impl Door {
    /// `pr` with `failed_jobs` true (Issue 2734): makibad reruns the failed jobs of the newest
    /// recorded head of a recorded pull request, once for each failed run, and watches the head
    /// again. The act is recorded, its answer saying that the outcome is not known, before
    /// anything is sent, and makibad never sends it again. No call of gh holds the door's lock.
    pub(super) fn rerun_failed_jobs(
        &self,
        w: MutexGuard<'_, StateWriter>,
        actor: &str,
        args: &Value,
        idem: Option<&str>,
    ) -> Response {
        let verb = Verb::Pr.as_str();
        let refused = |w: &StateWriter, e: DoorError| -> Response {
            let r = Err(e);
            let _ = record(w, actor, verb, args, idem, &r);
            r
        };
        let n = match rerunnable(&w, args) {
            Ok(n) => n,
            Err(e) => return refused(&w, e),
        };
        // Held to the end. An approval recorded before this call's own record refuses it there;
        // one recorded later meets this turn (`approved_steps`).
        let Some(_turn) = super::gh::rerun_turn(n.repo, n.head) else {
            let e = n.not_rerun(
                ErrorKind::Conflict,
                "another request is rerunning its failed jobs now",
                "wait for that request's answer",
            );
            return refused(&w, e);
        };
        let mine = run_branch(w.conn(), n.task)
            .map_err(internal)?
            .unwrap_or_default();
        let projects = active_projects(&w).map_err(internal)?;
        drop(w);
        let branch = pr_head_branch(&projects, n.repo, n.number);
        let runs = matches!(&branch, Ok(Some(b)) if *b == mine)
            .then(|| super::approved_steps::failed_runs(n.repo, n.head));
        let w = self.writer();
        // The same request may have been recorded while the lock was released.
        if let Some(idem) = idem
            && let Some(first) = replay(&w, actor, idem).map_err(internal)?
        {
            return first;
        }
        let again = "a call that failed is no answer: ask again";
        let runs = match (branch, runs) {
            (_, Some(Ok(Ok(runs)))) if !runs.is_empty() => Ok(runs),
            (_, Some(Ok(Ok(_)))) => Err(n.not_rerun(
                ErrorKind::Conflict,
                "GitHub lists no failed run of this head",
                "",
            )),
            (_, Some(Ok(Err(going)))) => Err(n.not_rerun(
                ErrorKind::Conflict,
                &format!("still going: run {}", numbers(&going)),
                "ask again once every run of the head has ended",
            )),
            (_, Some(Err(why))) => {
                let why = self.said(&w, &why, n.repo);
                let why = format!("its runs cannot be read ({why})");
                Err(n.not_rerun(ErrorKind::Unavailable, &why, again))
            }
            (Ok(Some(b)), None) => {
                Err(branch_refusal(&w, args, n.repo, n.number, Some(&mine), &b)?)
            }
            (Ok(None), None) => Err(n.not_rerun(
                ErrorKind::Conflict,
                "its repository is not that of an active project whose clone makibad has",
                "",
            )),
            (Err(why), None) => {
                let why = self.said(&w, &why, n.repo);
                Err(n.not_rerun(ErrorKind::Unavailable, &why, again))
            }
        };
        let runs = match runs {
            Ok(runs) => runs,
            Err(e) => return refused(&w, e),
        };
        let not_known = |why: &str| -> Response {
            Err(refuse(
                ErrorKind::Unavailable,
                format!(
                    "{}: it is not known whether GitHub took the request: it may have been rerun{why}",
                    n.at()
                ),
                "wait for the CI notice of this head; if none comes, ask again with failed_jobs true: makibad reads the runs first, and it does not send this request again itself",
            ))
        };
        let listed: Vec<Value> = runs
            .iter()
            .map(|r| json!({"run_id": r.id, "run_attempt": r.attempt}))
            .collect();
        let of_head = |runs: &[Value]| json!({"repo": n.repo, "pr": n.number, "head_oid": n.head, "runs": runs});
        // The ledger is asked again in the transaction that records the act: a head, a watch or
        // an approval recorded while GitHub was read stops it.
        begin_as(&w, "pr failed_jobs").map_err(internal)?;
        let recorded = rerunnable(&w, args).and_then(|_| {
            write_event(&w, "ci_rerun_asked", actor, Some(n.task), &of_head(&listed))
                .map_err(internal)?;
            insert_command(&w, actor, verb, args, idem, "accepted", &not_known(""))
                .ok_or_else(|| internal("cannot record the request; nothing was sent"))
        });
        let id = match recorded.and_then(|id| w.commit().map(|()| id).map_err(internal)) {
            Ok(id) => id,
            Err(e) => {
                let _ = w.rollback();
                return refused(&w, e);
            }
        };
        drop(w);
        let mut sent: Vec<(i64, Sent, String)> = Vec::new();
        for r in &runs {
            let (to, why) = match sent.last() {
                Some((_, Sent::NotKnown | Sent::Skipped, _)) => (Sent::Skipped, String::new()),
                _ => send_rerun(n.repo, r.id),
            };
            sent.push((r.id, to, why));
        }
        let w = self.writer();
        let mut answered = listed;
        let mut whys = Vec::new();
        for (v, (run, to, why)) in answered.iter_mut().zip(&sent) {
            v["outcome"] = json!(to.as_str());
            if !why.is_empty() {
                let why = self.said(&w, why, n.repo);
                whys.push(format!("run {run}: {why}"));
                v["reason"] = json!(why);
            }
        }
        let any = |to: Sent| sent.iter().any(|(_, s, _)| *s == to);
        let whys = whys.join("; ");
        let ended = w.transaction(|w| {
            write_event(
                w,
                "ci_rerun_answered",
                actor,
                Some(n.task),
                &of_head(&answered),
            )?;
            // Where the scout reads the head it sees a rerun that GitHub did take; a watch taken
            // up on a guess would tell the worker of the old failure again.
            let guess = any(Sent::NotKnown)
                && !super::prwatch::scouted(w.conn(), n.repo, n.number, n.head)?;
            let watch = if any(Sent::Called) || guess {
                Some(super::prwatch::rerun(w, n.task, n.repo, n.number, n.head)?)
            } else {
                None
            };
            let r = if any(Sent::Called) {
                let mut v = match watch {
                    Some(Ok(r)) => json!({"watch_id": r.watch_id, "status": r.status}),
                    Some(Err(why)) => {
                        json!({"status": "not_watched", "reason": n.no_rerun(why).message})
                    }
                    None => json!({}),
                };
                v["runs"] = json!(answered);
                Ok(v)
            } else if any(Sent::NotKnown) {
                not_known(&format!(" ({whys})"))
            } else {
                Err(n.not_rerun(ErrorKind::Conflict, &format!("refused ({whys})"), ""))
            };
            finish_command(w, id, &r);
            Ok(r)
        });
        ended.unwrap_or_else(|e| {
            eprintln!(
                "makibad: cannot record how the rerun of {} ended: {e}",
                n.at()
            );
            not_known("")
        })
    }

    /// gh's words as an answer and its record keep them: none that hold a private string.
    fn said(&self, w: &StateWriter, why: &str, repo: &str) -> String {
        if keeps_answer(w, &self.state, &json!(why), repo) {
            return why.to_string();
        }
        "what gh said held a string private to the person's machine and is not kept".into()
    }
}

fn numbers(ids: &[i64]) -> String {
    let ids: Vec<String> = ids.iter().map(i64::to_string).collect();
    ids.join(", ")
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
