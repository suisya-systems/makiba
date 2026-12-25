//! `suite` (Issue 667): the full-suite grant.

use super::*;

/// `suite` (Issue 667, lines S-1 and S-2): the full-suite grant, one run at a time
/// (`super::suite`). `ask`, a worker on its own task: granted when no run holds it, recorded as
/// `suite_granted`; held already, answered so; else refused naming the holder (none while the
/// marker of a grant that is over keeps every grant back, Issue 2797), recorded as
/// `suite_refused` (an answer, not an error: an error would roll the record back). `release`: a
/// worker its own grant, the secretary or the person any, with a reason; recorded as
/// `suite_released`. `look`: the running suites an ask is answered from, looked for before the
/// transaction (`Door::begin_ask`, Issue 2795).
pub(super) fn suite(
    w: &StateWriter,
    actor: &str,
    role: Role,
    args: &Value,
    look: Option<&super::suite::Look>,
) -> Response {
    let state = str_arg(args, "state")?;
    let task = str_arg(args, "task")?;
    if !["ask", "release"].contains(&state) {
        return Err(usage(format!("state is ask or release, not {state:?}")));
    }
    if role == Role::Worker && actor != worker_agent_id(task) {
        return Err(refuse(
            ErrorKind::Denied,
            format!("{actor} asks for or releases the grant of its own task only, not of {task}"),
            "",
        ));
    }
    if !run_exists(w, task)? {
        return Err(refuse(ErrorKind::NotFound, format!("no task {task:?}"), ""));
    }
    if state == "ask" {
        if role != Role::Worker {
            return Err(usage(
                "only a run's worker asks for the full-suite grant; release takes a reason",
            ));
        }
        // A run that is over gets no grant: the ledger would not count it, so a second run
        // could be granted beside it while its terminal is still being torn down.
        let status: String = w
            .conn()
            .query_row("SELECT status FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .map_err(internal)?;
        if ["completed", "abandoned", "failed"].contains(&status.as_str()) {
            return Err(refuse(
                ErrorKind::Conflict,
                format!("task {task} is {status}: it gets no full-suite grant"),
                "",
            ));
        }
        // The first queued run is handed the grant before a later asker (Issue 749): its own ask
        // takes it at once, and another's ask hands it on and is then refused.
        let look = look.ok_or_else(|| internal("an ask is answered from a look"))?;
        let fresh = look.fresh(w.conn()).map_err(internal)?;
        let next = super::suite::next(w.conn(), look).map_err(internal)?;
        let answer = if next.as_deref() == Some(task) {
            super::suite::Ask::Grant
        } else {
            if next.is_some() {
                suite_hand_off(w, look).map_err(internal)?;
            }
            super::suite::ask(w.conn(), task, look).map_err(internal)?
        };
        return match answer {
            super::suite::Ask::Grant => {
                let payload = json!({"task_id": task});
                let event = write_event(w, "suite_granted", actor, Some(task), &payload)
                    .map_err(internal)?;
                Ok(json!({
                    "granted": true,
                    "task": task,
                    "event": event,
                    "ends": "at your next done or blocked report, a release, or the run's close; a suite still running in your worktree holds it until it ends",
                }))
            }
            super::suite::Ask::Held(h) => Ok(json!({
                "granted": true,
                "already": true,
                "task": task,
                "event": h.event,
                "since": h.since,
            })),
            answer @ (super::suite::Ask::Refused(_) | super::suite::Ask::Kept(_)) => {
                use super::suite::{Ask, InTheWay};
                // Nobody holds a grant that a marker keeps back (Issue 2797).
                let (how, why, holder) = match answer {
                    Ask::Refused(h) if h.granted => (
                        "granted",
                        format!("task {} holds the full-suite grant", h.task),
                        Some(h),
                    ),
                    // The asker named with no fresh look: what runs now is not known (Issue 2795).
                    Ask::Refused(h) if h.task == task && !fresh => (
                        "unsettled",
                        "the grants changed while makibad looked for running suites".to_string(),
                        Some(h),
                    ),
                    Ask::Refused(h) => (
                        "running",
                        format!("a suite still runs in the worktree of task {}", h.task),
                        Some(h),
                    ),
                    Ask::Kept(InTheWay::Unlisted) => (
                        "marker",
                        "makibad cannot list the markers of the grant, so one that is over may still be there".to_string(),
                        None,
                    ),
                    _ => (
                        "marker",
                        "the marker of a grant that is over is still there and makibad is removing it".to_string(),
                        None,
                    ),
                };
                // The refusal queues the asker (Issue 749): a run queued already keeps its place.
                let place = match super::suite::place(w.conn(), task).map_err(internal)? {
                    Some(p) => p,
                    None => super::suite::queued(w.conn()).map_err(internal)?.len() + 1,
                };
                let payload = json!({
                    "task_id": task,
                    "holder": holder.as_ref().map(|h| &h.task),
                    "holder_event": holder.as_ref().map_or(0, |h| h.event),
                    "how": how,
                    "place": place,
                });
                write_event(w, "suite_refused", actor, Some(task), &payload).map_err(internal)?;
                let hint = format!(
                    "{why}; you are queued at place {place}. Do not run the full suite now and do not ask again: makibad gives you the grant when it is your turn and sends you a notice \"{SUITE_YOURS}\". Meanwhile go on with other work, or end the turn with a report: your place is kept until you release it (suite state release) or the run closes"
                );
                Ok(json!({
                    "granted": false,
                    "queued": true,
                    "place": place,
                    "holder": holder.as_ref().map(|h| &h.task),
                    "since": holder.as_ref().map_or("", |h| h.since.as_str()),
                    "how": how,
                    "hint": hint,
                }))
            }
        };
    }
    let reason = match (role, args.get("reason").and_then(Value::as_str)) {
        (_, Some(r)) if !r.trim().is_empty() => r.trim().to_string(),
        (Role::Worker, _) => "released by its worker".to_string(),
        _ => {
            return Err(usage(
                "a release by the secretary or the person takes a reason (text)",
            ));
        }
    };
    let grant = super::suite::granted_to(w.conn(), task)
        .map_err(internal)?
        .map(|h| h.event);
    let queued = super::suite::place(w.conn(), task)
        .map_err(internal)?
        .is_some();
    let payload = json!({"task_id": task, "by": actor, "reason": reason, "grant": grant});
    let event = write_event(w, "suite_released", actor, Some(task), &payload).map_err(internal)?;
    Ok(json!({"released": grant.is_some(), "left_queue": queued, "task": task, "event": event}))
}

/// How often an ask looks for running suites before it answers from a look that is not fresh,
/// which grants nothing and queues the asker.
const LOOKS: usize = 3;

impl Door {
    /// Looks for the running suites with neither the write lock nor the door's lock held (Issue
    /// 2795): the ledger is read under the door's lock, which is given back before the processes
    /// and the folders are read.
    fn look_for_suites(
        &self,
        w: MutexGuard<'_, StateWriter>,
    ) -> rusqlite::Result<super::suite::Look> {
        let folders = super::suite::Folders::read(w.conn())?;
        drop(w);
        Ok(folders.look())
    }

    /// The look an ask is answered from, and the door's writer with the ask's transaction open
    /// (`label`). A look during which a grant was made or ended is made again, at most `LOOKS`
    /// times. On an error no transaction is open.
    pub(super) fn begin_ask<'a>(
        &'a self,
        mut w: MutexGuard<'a, StateWriter>,
        label: &str,
    ) -> Result<(MutexGuard<'a, StateWriter>, super::suite::Look), DoorError> {
        for left in (0..LOOKS).rev() {
            // Each look, so that a test can hold every one of them.
            crate::daemon::crash::arm(&self.state);
            let look = self.look_for_suites(w).map_err(internal)?;
            w = self.writer();
            begin_as(&w, label).map_err(internal)?;
            match look.fresh(w.conn()) {
                Ok(fresh) if fresh || left == 0 => return Ok((w, look)),
                r => {
                    w.rollback().map_err(internal)?;
                    r.map_err(internal)?;
                }
            }
        }
        Err(internal("no look for running suites was made"))
    }

    /// The grant handed on after a release or a report was committed and the ended grant's marker
    /// removed (Issues 749 and 2795), in a transaction of its own. What fails here is logged and
    /// left to the next pass of makibad's loop: the release or report stands. `fill`: the slot a
    /// report freed is filled here, after the run handed the grant is at work again and counts.
    pub(super) fn hand_suite_on(&self, w: MutexGuard<'_, StateWriter>, fill: bool) {
        let r = (|| -> crate::db::Result<()> {
            if super::suite::queued(w.conn())?.is_empty() {
                return Ok(());
            }
            crate::daemon::crash::arm(&self.state);
            let look = self.look_for_suites(w)?;
            let w = self.writer();
            let handed = w.transaction(|w| {
                let handed = suite_hand_off(w, &look)?;
                if fill {
                    super::belt::fill(w, &self.agent)?;
                }
                Ok(handed)
            })?;
            if let Some(task) = handed {
                super::suite::markers_agree(&w, &task);
            }
            Ok(())
        })();
        if let Err(e) = r {
            eprintln!("makibad: suite hand-off: {e}");
        }
    }
}

/// What makibad's notice to the worker handed the full-suite grant begins with (Issue 749).
const SUITE_YOURS: &str = "the full-suite grant is yours";

/// The full-suite grant handed to the first queued run when no run holds it (Issue 749, line
/// S-20, `super::suite::next`): a `suite_granted` by `makibad` (`handed` true), the run back from
/// review to `in_use`, and a notice to its worker. Called by the door after a release and a
/// worker's done or blocked report, before an ask, and by makibad's pass (a run's close, a suite
/// that ended, a restart), each with a `look` made before the transaction; one that is not fresh
/// hands nothing on. Returns the task handed it. Its marker is written by the caller once
/// the hand-off is committed (`super::suite::markers_agree`, Issue 1244), never here.
pub(in crate::daemon) fn suite_hand_off(
    w: &StateWriter,
    look: &super::suite::Look,
) -> crate::db::Result<Option<String>> {
    let Some(task) = super::suite::next(w.conn(), look)? else {
        return Ok(None);
    };
    let payload = json!({"task_id": task, "handed": true});
    write_event(w, "suite_granted", "makibad", Some(&task), &payload)?;
    // The notice starts a turn that runs the suite: a run in review is at work again and counts
    // again, as a message sends it back (`sent_back`, Issue 654).
    sent_back(w, &worker_agent_id(&task))?;
    notice(
        w,
        &worker_agent_id(&task),
        &task,
        &format!(
            "{SUITE_YOURS}: you were first in its queue. Run the full suite now; do not ask again. It ends at your next done or blocked report, a release (suite state release), or the run's close."
        ),
    )?;
    Ok(Some(task))
}

/// A message to the worker `recipient` of a run in `review` sends it back to work (Issue 654):
/// every message starts a turn of the worker that ends in a report, so the run is `in_use`, as
/// after a rework `start`, and counts again until its next `done`. Called where a message to a
/// worker is stored: `store_message`, and the transaction of `delivery::send_typed` that records
/// a typed one before it is typed (undone with `not_sent_back` when the base refuses it). Whether
/// the run moved.
pub(in crate::daemon) fn sent_back(w: &StateWriter, recipient: &str) -> crate::db::Result<bool> {
    let Some(task) = recipient.strip_prefix(crate::spec::WORKER_AGENT_PREFIX) else {
        return Ok(false);
    };
    let n = w.conn().execute(
        "UPDATE runs SET status = 'in_use' WHERE task_id = ?1 AND status = 'review'",
        [task],
    )?;
    Ok(n == 1)
}

/// The undoing of a `sent_back` that moved the run, for a typed message the base refused (nothing
/// was typed): the run is in review again, unless it has moved on since.
pub(in crate::daemon) fn not_sent_back(w: &StateWriter, recipient: &str) -> crate::db::Result<()> {
    if let Some(task) = recipient.strip_prefix(crate::spec::WORKER_AGENT_PREFIX) {
        w.conn().execute(
            "UPDATE runs SET status = 'review' WHERE task_id = ?1 AND status = 'in_use'",
            [task],
        )?;
    }
    Ok(())
}
