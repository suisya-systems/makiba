//! Recording a CI result and telling the run.

use super::*;

/// Issue 1816: write a failed result of watch `id`, started at `stamp`, as the poller's does, with
/// `acceptance_approvable` for the record of Issue 1784. For tests of the one transaction only.
pub fn record_failed_result(
    w: &StateWriter,
    id: i64,
    stamp: &str,
    repo: &str,
    pr: i64,
    head: &str,
    acceptance_approvable: bool,
) -> Result<()> {
    let d = Done {
        id,
        stamp: stamp.to_string(),
        repo: repo.to_string(),
        pr,
        head: head.to_string(),
        outcome: Outcome::Concluded(
            Summary {
                status: "failed",
                fail_count: 1,
                pending_count: 0,
                total: 2,
            },
            1,
        ),
        excerpt: None,
    };
    record_result(w, &d, None, None, false, false, acceptance_approvable, 0)
}

/// What `makibad` tells the worker when CI failed at its test commit (Issue 1564).
fn go_on_text(short: &str, repo: &str, pr: i64) -> String {
    format!(
        "CI failed at your test commit {short} of {repo}#{pr}. Go on: commit the change if you have not, and report as your rules say. makibad tells you this in the secretary's place."
    )
}

/// Issue 1564, in the transaction of a failed result of a test commit alone: tell the worker of
/// watch `d`'s run to go on, as the secretary's message does (a run in review is at work again),
/// when the run is open and it was not told this before. Whether it was told now.
fn tell_to_go_on(w: &StateWriter, d: &Done, task: &str) -> Result<bool> {
    let agent = crate::spec::worker_agent_id(task);
    let mut text = go_on_text(&d.head[..d.head.len().min(7)], &d.repo, d.pr);
    // Issue 2411: a wait recorded for the run stands; the notice says so and does not say go on.
    if let Some(wait) = crate::daemon::auto_merge::standing_wait(w.conn(), task)? {
        text = format!(
            "CI failed at your test commit {} of {}#{}, as expected. {wait} makibad tells you this in the secretary's place.",
            &d.head[..d.head.len().min(7)],
            d.repo,
            d.pr
        );
    }
    let due: bool = w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM runs WHERE task_id = ?1
                        AND status IN ('queued', 'in_use', 'review', 'suspended', 'parked'))
            AND NOT EXISTS (SELECT 1 FROM messages
                            WHERE sender = 'makibad' AND recipient = ?2 AND body = ?3)",
        params![task, agent, text],
        |r| r.get(0),
    )?;
    if due {
        super::door::notice(w, &agent, task, &text)?;
        super::door::sent_back(w, &agent)?;
    }
    Ok(due)
}

/// Issue 1803: the failed CI's notice `body` (the failed jobs' links and the log's excerpt) to the
/// worker of `task`, whose run is at work, in review, queued or suspended (it reads the notice
/// when it resumes) and not held (`auto_refused::HELD`): it finds the cause. Whether a rerun of a flaky job is worth it stays the secretary's: `makibad`
/// reruns nothing. A parked run is woken by `wake_with_notice` instead. Whether it was sent.
fn tell_the_failure(w: &StateWriter, task: &str, body: &str, d: &Done) -> Result<bool> {
    let due: bool = w.conn().query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM runs r WHERE r.task_id = ?1
                            AND r.status IN ('queued', 'in_use', 'review', 'suspended')
                            AND NOT {})",
            super::auto_refused::HELD
        ),
        [task],
        |r| r.get(0),
    )?;
    if !due {
        return Ok(false);
    }
    let excerpt = d.excerpt.as_deref().unwrap_or("");
    let first = body.strip_suffix(excerpt).unwrap_or(body);
    let agent = crate::spec::worker_agent_id(task);
    let text = format!(
        "{first} Find the cause of each failed job and fix it, then report as your rules say. Whether to rerun a job that looks flaky is the secretary's choice: do not rerun it yourself. makibad tells you this in the secretary's place.{excerpt}"
    );
    super::door::notice(w, &agent, task, &text)?;
    super::door::sent_back(w, &agent)?;
    Ok(true)
}

/// Write one result: the row, the event and the notice, together, with `merge` (Issue 387)
/// appended to the notice of a passed result, and `run_attempts` (Issue 427) in the event of a
/// failed one. For a failed result of a head that is its test commit alone (`lone_test_commit`,
/// Issue 1564) the worker is told to go on, and the secretary's notice says so and is held. Only
/// the activation the poller was started for may conclude the row, so a late result of a
/// superseded watch writes nothing.
#[allow(clippy::too_many_arguments)]
pub(super) fn record_result(
    w: &StateWriter,
    d: &Done,
    merge: Option<&str>,
    run_attempts: Option<&Value>,
    lone_test_commit: bool,
    unfollowed: bool,
    acceptance_approvable: bool,
    retries: i64,
) -> Result<()> {
    record_result_lines(
        w,
        d,
        merge,
        run_attempts,
        lone_test_commit,
        unfollowed,
        acceptance_approvable,
        retries,
        None,
        None,
        None,
        &[],
        &Value::Null,
    )
}

/// Issue 2329: the first sentence of the record of a test commit whose CI did not fail.
fn unproven_sentence(d: &Done) -> String {
    format!(
        "This repository's CI did not fail at the test commit {} of {}#{}, so CI cannot prove the test first here.",
        &d.head[..d.head.len().min(7)],
        d.repo,
        d.pr
    )
}

/// Issue 2329, in the transaction of a passed result of a head that is its test commit alone
/// (`lone_test_commit`) of `task`'s watch: record once, per pull request and test commit, that
/// CI did not fail there (`test_commit_unproven`, with the checks it concluded on and the
/// project's `repository_mode` read now). Under `limits` the fix may go at once; under `adapt`,
/// or with no mode chosen, the person is asked first (`admit::put_to_person`), and the record
/// names that entry. The worker of a run at work, in review, queued, suspended or parked, and not
/// held (`auto_refused::HELD`), is told; under `limits` it goes back to work. The sentence for the
/// secretary's notice, or `None` when the record was there already, or when a failed CI run is
/// recorded at that commit (a rerun that passed after it): that run is the test-first proof.
fn record_unproven(
    w: &StateWriter,
    d: &Done,
    task: &str,
    checks: &[String],
) -> Result<Option<String>> {
    let known: bool = w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'test_commit_unproven'
           AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
           AND json_valid(payload_json) AND json_extract(payload_json, '$.pr') = ?2
           AND json_extract(payload_json, '$.test_commit') = ?3)",
        params![d.repo, d.pr, d.head],
        |r| r.get(0),
    )?;
    if known || super::door::failed_heads(w.conn(), &d.repo, d.pr)?.contains(&d.head) {
        return Ok(None);
    }
    let mode = match super::gate::project_of(w.conn(), task)? {
        Some(p) => crate::daemon::language::get(
            w.conn(),
            &p,
            crate::daemon::settings::REPOSITORY_MODE_KEY,
        )?,
        None => None,
    };
    let limits = mode.as_deref() == Some("limits");
    let short = &d.head[..d.head.len().min(7)];
    let first = unproven_sentence(d);
    let pending = if limits {
        None
    } else {
        let range: Option<i64> = w
            .conn()
            .query_row(
                "SELECT range_id FROM runs WHERE task_id = ?1",
                [task],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let ask = crate::daemon::admit::OwnerAsk {
            task,
            range,
            line: UNPROVEN_LINE,
            question: format!(
                "CI did not fail at the test commit {short} of {}#{}: add CI that runs the declared test, or go on without the test-first proof?",
                d.repo, d.pr
            ),
            background: format!(
                "{first} Every CI check at the test commit finished and none failed ({}), so the declared test was not shown to fail before the change. makiba takes the test-first proof only from a failed CI run there.",
                if checks.is_empty() {
                    "no check named".to_string()
                } else {
                    checks.join(", ")
                }
            ),
            if_yes: "go on: the fix may be pushed, and its merge comes to your key with a warning"
                .to_string(),
            if_no: "the task waits for a failed CI run at the test commit, as today (add CI, then push the test commit again)".to_string(),
            recommend: "none",
            why: "whether the repository's CI should run the declared test is the person's choice",
            object: vec![(
                "test_commit_unproven",
                json!({"repo": d.repo, "pr": d.pr, "test_commit": d.head}),
            )],
        };
        let key = format!("{UNPROVEN_LINE}:{}#{}:{}", d.repo, d.pr, d.head);
        Some(crate::daemon::admit::put_to_person(w, ask, || Ok(key))?)
    };
    write_event(
        w,
        "test_commit_unproven",
        "makibad",
        Some(task),
        &json!({"repo": d.repo, "pr": d.pr, "test_commit": d.head, "checks": checks,
                "mode": mode, "pending": pending}),
    )?;
    let (to_worker, to_secretary) = match pending {
        None => (
            format!(
                "{first} Go on: commit the change and report as your rules say; the merge will need the person's key."
            ),
            format!(
                "{first} The fix may be pushed; its merge comes to the person's key with a warning."
            ),
        ),
        Some(id) => (
            format!(
                "{first} Wait: the person is asked whether to go on without the proof; the secretary tells you the answer."
            ),
            format!(
                "{first} The person is asked, in pending entry {id}, whether to add CI that runs the declared test or go on without the test-first proof."
            ),
        ),
    };
    let agent = crate::spec::worker_agent_id(task);
    let due: bool = w.conn().query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM runs r WHERE r.task_id = ?1
                            AND r.status IN ('queued', 'in_use', 'review', 'suspended', 'parked')
                            AND NOT {})
               AND NOT EXISTS (SELECT 1 FROM messages
                               WHERE sender = 'makibad' AND recipient = ?2 AND body = ?3)",
            super::auto_refused::HELD
        ),
        params![task, agent, to_worker],
        |r| r.get(0),
    )?;
    if due {
        super::door::notice(w, &agent, task, &to_worker)?;
        if pending.is_none() {
            super::door::sent_back(w, &agent)?;
        }
    }
    Ok(Some(to_secretary))
}

/// Issue 2329: the stop line of the question `record_unproven` puts to the person.
const UNPROVEN_LINE: &str = "test_first";

/// Issue 2339: the secretary's notice of a failed head whose jobs GitHub never started and that
/// is not rerun again: it says what happened and that no worker was told.
fn infra_notice(d: &Done, infra: &InfraEnd) -> String {
    let names: Vec<&str> = infra.names.iter().map(String::as_str).collect();
    let why = match &infra.kind {
        InfraKind::RerunFailed(msg) => format!(
            "the rerun call reported failure ({}), and it may still have been applied",
            clip(msg, 200)
        ),
        InfraKind::Second(n) => format!(
            "the head was rerun {n} times, with a growing wait between the tries, and GitHub did not start it again; makibad stops rerunning it"
        ),
        InfraKind::Rerun => "the head was rerun and GitHub did not start it again".to_string(),
    };
    let what_to_do = match &infra.kind {
        InfraKind::Second(_) => {
            " When runners are free, have makibad rerun the failed jobs (mcp__makiba__pr with `state` `rerun` and `failed_jobs` true), or rerun them by hand on the Actions page: makibad watches the head again either way."
        }
        _ => "",
    };
    format!(
        "GitHub did not start {} of {}#{} at {} (runner capacity): {why}. This is not a failure of the change; makibad told no worker.{what_to_do}",
        name_list(&names),
        d.repo,
        d.pr,
        &d.head[..d.head.len().min(7)]
    )
}

/// `record_result` with the acceptance job's lines of a failure not approvable (Issue 1948): kept
/// in a failed `ci_completed` as `acceptance_check`, and named in its notice before the log's
/// excerpt. `class` is the merge class of a passed head, as `merge_of` read it (none: not followed).
/// `failed` goes into a failed `ci_completed` as `failed_checks` (Issue 2566), absent when null.
#[allow(clippy::too_many_arguments)]
pub(super) fn record_result_lines(
    w: &StateWriter,
    d: &Done,
    merge: Option<&str>,
    run_attempts: Option<&Value>,
    lone_test_commit: bool,
    unfollowed: bool,
    acceptance_approvable: bool,
    retries: i64,
    acceptance_lines: Option<&[String]>,
    class: Option<&str>,
    infra: Option<&InfraEnd>,
    checks: &[String],
    failed: &Value,
) -> Result<()> {
    w.transaction(|w| {
        let (status, conclusion) = match &d.outcome {
            Outcome::Concluded(s, _) => ("completed", Some(s.status)),
            Outcome::Failed(_) => ("failed", None),
        };
        let n = w.conn().execute(
            "UPDATE pr_watches SET status = ?1, conclusion = ?2,
               finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE id = ?3 AND status = 'watching' AND started_at = ?4",
            params![status, conclusion, d.id, d.stamp],
        )?;
        if n == 0 {
            return Ok(());
        }
        let task: Option<String> = w
            .conn()
            .query_row(
                "SELECT r.task_id FROM pr_watches p JOIN runs r ON r.id = p.run_id WHERE p.id = ?1",
                [d.id],
                |r| r.get(0),
            )
            .optional()?;
        // Issue 2339: the first time a head's jobs were never started, the rerun is asked and the
        // head is watched again, in this transaction: no result, no notice, no wake. The row was
        // just ended above, and `take_up` makes it `watching` as a new activation of a rerun.
        let infra = infra.filter(|_| task.is_some());
        let key_payload = |i: &InfraEnd, reason: &str| {
            json!({"repo": d.repo, "pr": d.pr, "head_oid": d.head, "runs": i.runs,
                   "names": i.names, "reason": reason})
        };
        if let (Some(i), Some(task)) = (infra, &task)
            && matches!(i.kind, InfraKind::Rerun)
        {
            super::register::take_up(w, d.id, task, &d.repo, d.pr, &d.head, i.seen)?;
            let payload = key_payload(i, "runner_not_acquired");
            write_event(w, "ci_infra_rerun", "makibad", Some(task), &payload)?;
            return Ok(());
        }
        let short = &d.head[..d.head.len().min(7)];
        let (kind, mut payload, body) = match &d.outcome {
            Outcome::Concluded(s, attempts) => (
                "ci_completed",
                json!({"repo": d.repo, "pr": d.pr, "head_oid": d.head, "status": s.status,
                       "fail_count": s.fail_count, "pending_count": s.pending_count,
                       "total_checks": s.total, "probe_attempts": attempts}),
                format!(
                    "CI {} for {}#{} at {short}: {} of {} checks failed.{}{}{}",
                    s.status,
                    d.repo,
                    d.pr,
                    s.fail_count,
                    s.total,
                    acceptance_lines
                        .filter(|_| s.status == "failed")
                        .map(acceptance_sentence)
                        .unwrap_or_default(),
                    merge.unwrap_or(""),
                    d.excerpt.as_deref().unwrap_or("")
                ),
            ),
            Outcome::Failed(reason) if known_without_ci(w.conn(), &d.repo, reason)? => (
                "ci_watch_failed",
                json!({"repo": d.repo, "pr": d.pr, "head_oid": d.head, "reason": reason,
                       "no_ci": true}),
                format!(
                    "The CI watch of {}#{} at {short} ended without a result: {reason}. The project's default branch held no CI file when it was fetched and no CI result was ever recorded for this repository, so makibad does not watch this head again: ask for its landing now with mcp__makiba__merge `request` at this head.",
                    d.repo, d.pr,
                ),
            ),
            Outcome::Failed(reason) => (
                "ci_watch_failed",
                json!({"repo": d.repo, "pr": d.pr, "head_oid": d.head, "reason": reason}),
                format!(
                    "The CI watch of {}#{} at {short} ended without a result: {reason}. {}Run `makiba pr pushed` again for this head to watch it again.",
                    d.repo,
                    d.pr,
                    if watch_events(w.conn(), "ci_watch_retried", &d.repo, d.pr, &d.head)? > 0 {
                        "makibad watched this head again and it ended the same way. "
                    } else {
                        ""
                    }
                ),
            ),
        };
        // Issue 1806: makibad watches the head again itself (`watch_again`); the secretary hears
        // only once the tries are used up. Issue 1892: not a `no_checks:` end in a repository
        // known to have no CI, which the secretary hears at once.
        if let Outcome::Failed(reason) = &d.outcome
            && retryable(reason)
            && !known_without_ci(w.conn(), &d.repo, reason)?
            && watch_events(w.conn(), "ci_watch_retried", &d.repo, d.pr, &d.head)? < retries
            && watch_events(w.conn(), "ci_watch_failed", &d.repo, d.pr, &d.head)? < retries
        {
            write_event(w, kind, "makibad", task.as_deref(), &payload)?;
            return Ok(());
        }
        if let (Outcome::Concluded(s, _), Some(runs)) = (&d.outcome, run_attempts)
            && s.status == "failed"
        {
            payload["run_attempts"] = runs.clone();
        }
        // Issue 1948: the acceptance job's lines of a failure not approvable.
        if let (Outcome::Concluded(s, _), Some(lines)) = (&d.outcome, acceptance_lines)
            && s.status == "failed"
        {
            payload["acceptance_check"] = json!(lines);
        }
        // Issue 2566: read by the door when a done report names this head.
        if !failed.is_null() {
            payload["failed_checks"] = failed.clone();
        }
        write_event(w, kind, "makibad", task.as_deref(), &payload)?;
        // Issue 2329: a passed test commit alone did not show its test failing first.
        let unproven = match (&d.outcome, &task) {
            (Outcome::Concluded(s, _), Some(task))
                if s.status == "passed" && lone_test_commit && infra.is_none() =>
            {
                record_unproven(w, d, task, checks)?
            }
            _ => None,
        };
        // Issue 2339: a head GitHub never started again, or whose rerun call reported failure,
        // goes to the secretary only. A rerun call that failed may have been applied, so the head
        // is marked rerun as well, and no scout or later watch asks it again.
        if let Some(i) = infra {
            let reason = match &i.kind {
                InfraKind::RerunFailed(msg) => {
                    let reason = format!("rerun_failed: {}", clip(msg, 200));
                    write_event(
                        w,
                        "ci_infra_rerun",
                        "makibad",
                        task.as_deref(),
                        &key_payload(i, "runner_not_acquired"),
                    )?;
                    reason
                }
                _ => "runner_not_acquired_again".to_string(),
            };
            write_event(
                w,
                "ci_infra_stop",
                "makibad",
                task.as_deref(),
                &key_payload(i, &reason),
            )?;
        }
        // A failed CI brings a parked run back with that reason (Issue 283). A watch that ended
        // without a result does not: it goes to the secretary only.
        let failed_task = match (&d.outcome, &task) {
            (Outcome::Concluded(s, _), Some(task)) if s.status == "failed" && infra.is_none() => {
                Some(task)
            }
            _ => None,
        };
        let woke = match failed_task {
            Some(task) => super::park::wake_with_notice(
                w,
                task,
                "ci_failed",
                json!({"repo": d.repo, "pr": d.pr, "head_oid": d.head}),
                &body,
            )?,
            None => false,
        };
        // Issue 1816: makibad's own merge request of a head whose only failed check is an
        // approvable acceptance (Issue 1784) is recorded with the result, never after it.
        if let (Outcome::Concluded(s, _), Some(task)) = (&d.outcome, &task)
            && s.status == "failed"
            && acceptance_approvable
        {
            write_event(
                w,
                "acceptance_approvable",
                "makibad",
                Some(task),
                &json!({"repo": d.repo, "pr": d.pr, "head_oid": d.head}),
            )?;
        }
        let told = match failed_task {
            Some(task) if lone_test_commit => tell_to_go_on(w, d, task)?,
            _ => false,
        };
        // Issue 1803: any other failed head reaches the worker with the same links and log, unless
        // the run was woken with this notice just now.
        let sent = match failed_task {
            Some(task) if !lone_test_commit && !woke && !acceptance_approvable => {
                tell_the_failure(w, task, &body, d)?
            }
            _ => false,
        };
        // The sentence goes before the log's excerpt, which is data.
        let sentence = if told {
            " makibad told the worker to go on."
        } else if sent {
            " makibad sent the worker this notice."
        } else {
            ""
        };
        let body = if let Some(i) = infra {
            infra_notice(d, i)
        } else if sentence.is_empty() {
            body
        } else {
            let excerpt = d.excerpt.as_deref().unwrap_or("");
            let first = body.strip_suffix(excerpt).unwrap_or(&body);
            format!("{first}{sentence}{excerpt}")
        };
        let body = match &unproven {
            Some(said) => format!("{body} {said}"),
            None => body,
        };
        // The notice (spec 5.4): the event, the message, the pending delivery with no attempt.
        let event = w.append_event(&NewEvent {
            kind: "message_sent",
            actor: Some("makibad"),
            run_task_id: task.as_deref(),
            ..Default::default()
        })?;
        w.conn().execute(
            "INSERT INTO messages (event_id, sender, recipient, kind, run_id, body)
             VALUES (?1, 'makibad', ?2, 'notice', (SELECT run_id FROM pr_watches WHERE id = ?3), ?4)",
            params![event, AGENT_SECRETARY, d.id, body],
        )?;
        let message = w.conn().last_insert_rowid();
        w.conn().execute(
            "UPDATE events SET payload_json = json_object('message_id', ?1) WHERE id = ?2",
            params![message, event],
        )?;
        w.conn().execute(
            "INSERT INTO event_deliveries (source_event_id, recipient) VALUES (?1, ?2)",
            params![event, AGENT_SECRETARY],
        )?;
        // It asks nothing of the secretary (Issue 1555).
        if told {
            super::delivery::hold(w, message)?;
        }
        // Issue 1989: a passed head whose merge state is ready, behind or not computed leaves the
        // secretary nothing to do: makibad judges it for the queue next and tells. A blocked,
        // conflicting or draft head, or one not followed, needs its judgment and wakes it, and so
        // does a passed test commit alone: its test did not fail first.
        if matches!(&d.outcome, Outcome::Concluded(s, _) if s.status == "passed")
            && !lone_test_commit
            && matches!(class, Some("ready" | "behind" | "unknown"))
        {
            super::delivery::hold(w, message)?;
        }
        // CI passed on a pull request no run follows: only the person can merge it, and makibad
        // makes that request itself, which holds the task (Issue 1791).
        // Only for the task's current pull request: a result of one the task replaced asks nothing.
        let current: bool = match (&task, unfollowed) {
            (Some(task), true) => w
                .conn()
                .query_row(
                    &format!(
                        "SELECT lower({repo}) = lower(?2) AND {pr} = ?3 FROM runs r
                         WHERE r.task_id = ?1",
                        repo = super::belt::current_pr_sql("r", "repo"),
                        pr = super::belt::current_pr_sql("r", "pr"),
                    ),
                    params![task, d.repo, d.pr],
                    |r| r.get::<_, Option<bool>>(0),
                )
                .optional()?
                .flatten()
                .unwrap_or(false),
            _ => false,
        };
        // A request for this head that already exists, in any state, stands as it is: it keeps
        // its reason and order, and one withdrawn is not made again.
        let asked: bool = current
            && w.conn().query_row(
                "SELECT EXISTS (SELECT 1 FROM pending WHERE kind = 'merge'
                   AND json_extract(context_json, '$.hand') = 1
                   AND lower(json_extract(context_json, '$.repo')) = lower(?1)
                   AND json_extract(context_json, '$.pr') = ?2
                   AND lower(json_extract(context_json, '$.head')) = lower(?3))",
                params![d.repo, d.pr, d.head],
                |r| r.get(0),
            )?;
        if current && !asked && let Some(task) = &task {
            if super::auto_merge::ordinary_hold(w.conn(), task)?.is_none() {
                write_event(
                    w,
                    "merge_held",
                    "makibad",
                    Some(task),
                    &json!({"keep": true, "task_id": task,
                            "reason": "not followed", "by": "makibad"}),
                )?;
            }
            let h = super::belt::HandMerge {
                task,
                repo: &d.repo,
                pr: d.pr,
                head: &d.head,
                cause: "told",
                reason: "not followed",
                gate_event: None,
                after_prs: &[],
                detail: None,
            };
            // Issue 1938: the notice names the person's merge orders not yet landed, as the
            // gate's request does.
            let ordered: Vec<String> = super::gate::person_orders(w.conn(), &d.repo, d.pr)?
                .iter()
                .filter(|o| !o.landed)
                .map(super::gate::After::named)
                .collect();
            super::belt::hand_alone(w, &h, &ordered)?;
        }
        Ok(())
    })
}
