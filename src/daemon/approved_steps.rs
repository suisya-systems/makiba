//! makibad posts the acceptance approval's comment and reruns the failed jobs itself, after the
//! person's signed approval (Issue 1786, slice 1).
//!
//! The person's `merge approve` of an entry whose acceptance fails by construction writes
//! `acceptance_approved` (`door::acceptance_approved`) with the comment that carries the approval
//! text and the person's signature. For each such approval A that is still due, this pass:
//!
//! 1. reads the pull request's comments and, when none is A's comment, posts it exactly;
//! 2. then reruns the failed jobs of each failed workflow run of A's head, once per run, and
//!    records the rerun as `pr` state `rerun` does (`prwatch::rerun`).
//!
//! Every step is recorded as an `acceptance_step` event {approval: A, step, ...}:
//! `comment` (outcome `posted` or `present`), `rerun_asked` (run, attempt: written before the
//! call), `rerun_called` (run: the call answered success), `rerun` (the step's end: `watch` is
//! what `prwatch::rerun` did, or outcome `none_failed`), and `end` (outcome `withdrawn`, with
//! why). A step that failed its tries is recorded with outcome `failed` and told to the secretary
//! once. An approval with a `rerun` record or an outcome `failed` or `withdrawn` is no longer read:
//! the first pass reads the open ones whole, later passes only the approvals newer than the last
//! one read (only this pass ends one), so a pass's cost does not grow with ended approvals.
//!
//! A is due while it is the newest `acceptance_approved` of (repository, pull request, head); its
//! head is the pull request's current head across every task (no other head of it was recorded,
//! by any task, after A; the gate approved the head current then); a run follows
//! the pull request and has not read it closed (`prwatch::followed`); and no `merge_attempted` at
//! the head came after A. The merge request stays the secretary's (slice 2 moves it).
//!
//! GitHub is called on a spawned thread, one call in flight per approval and at most one act (a
//! post or one rerun) per call. A is checked due under the writer before each call, and again in
//! the transaction that writes `rerun_asked` before a rerun. A call's answer is taken up by a later
//! pass. A failed call is tried again `again` later, three tries in all per step; before a step is
//! made `failed`, a read shows whether GitHub applied the act whose answer was lost. Tries are
//! counted in memory: after a restart a step has three more, and the read before every act keeps a
//! try from acting twice.
//!
//! Issue 2371: a rerun keeps a run's event, and a `pull_request` run reads the comments of the
//! pull request its event named. A failed `pull_request` run is rerun only when its `acceptance`
//! job log names A's pull request in the env of the step that reads the approval comments
//! (`APPROVAL_STEP`); a run of another pull request, or one that cannot be told, is skipped and
//! listed in the `rerun` record (outcome `other_pr` when nothing was rerun), and the secretary is
//! told when no run of A's own pull request was rerun. Runs of other events are rerun as before.

use super::gh::{error_text, rerun_failed_jobs, run_gh, run_gh_tail};
use crate::db::Result;
use crate::db::writer::{StateWriter, write_event};
use crate::spec::AGENT_SECRETARY;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The event kind of a step of the pass.
pub const KIND: &str = "acceptance_step";

/// How many tries a step has before it fails.
const TRIES: u32 = 3;

/// How long a failed call, or a wait for runs still going, waits before the next read.
pub const AGAIN: Duration = Duration::from_secs(60);

/// The conclusions of a completed workflow run that are not a failure (`prwatch::bucket`'s pass
/// and skipping); every other conclusion of a completed run is a failure.
const NOT_FAILED: &[&str] = &["success", "skipped", "neutral"];

/// The events whose runs read the comments of the pull request the event named (Issue 2371).
const PR_EVENTS: &[&str] = &["pull_request", "pull_request_target"];

/// The job that reads the approval comments, and its step whose env names the pull request.
const ACCEPTANCE_JOB: &str = "acceptance";
const APPROVAL_STEP: &str = "Read the owner's approval comments";

/// How much of a job's log is read: its last 4 MiB (as the CI watch's failure log reads it).
const LOG_KEEP: usize = 4 << 20;

/// The notice the person's acceptance approval of pending entry `id` sends the secretary.
pub fn approval_notice(
    id: i64,
    (repo, pr, head, method): (&str, i64, &str, &str),
    failures: &[String],
    comment: &str,
) -> String {
    format!(
        "The person approved pending merge entry {id} ({repo}#{pr} at {}, by {method}): acceptance fails by construction ({}). makibad posts this comment on the pull request and reruns the failed jobs at this head, and records the rerun; when the CI notice says passed at this head and it can be queued, ask merge again with method {method}. The comment:\n{comment}",
        &head[..head.len().min(12)],
        failures.join("; ")
    )
}

/// A workflow run of the head, as GitHub lists it.
#[derive(Debug, Clone)]
struct Run {
    id: i64,
    attempt: i64,
    completed: bool,
    failed: bool,
    conclusion: String,
    event: String,
}

impl Run {
    /// Whether the run reads the comments of the pull request its event named.
    fn of_a_pull_request(&self) -> bool {
        PR_EVENTS.contains(&self.event.as_str())
    }
}

/// What a call on GitHub answered.
enum Answer {
    Comments(std::result::Result<Vec<String>, String>),
    Posted(std::result::Result<(), String>),
    Runs(std::result::Result<Vec<Run>, String>),
    Rerun(i64, std::result::Result<(), String>),
    /// Run id -> the pull request its event named (None: cannot be told), or a failed read.
    Owner(i64, std::result::Result<Option<i64>, String>),
}

/// The approval as `acceptance_approved` holds it.
#[derive(Clone)]
struct Approval {
    id: i64,
    repo: String,
    github: String,
    pr: i64,
    head: String,
    task: String,
    pending: i64,
    comment: String,
    method: String,
}

/// The steps an approval has recorded.
#[derive(Default)]
struct Steps {
    comment: bool,
    /// run id -> the attempt it was at when the rerun was asked.
    asked: HashMap<i64, i64>,
    called: HashSet<i64>,
    /// Whether a run that the approval's own pull request started was asked for (Issue 2371).
    asked_own: bool,
}

/// The `gh` program and the flag that ends every call of the pass, with what it started.
#[derive(Clone)]
struct Gh {
    program: String,
    cancel: Arc<AtomicBool>,
}

pub struct ApprovedSteps {
    gh: Gh,
    again: Duration,
    running: HashMap<i64, JoinHandle<Answer>>,
    answers: HashMap<i64, Answer>,
    /// (approval, step) -> failed tries.
    tries: HashMap<(i64, &'static str), u32>,
    /// approval -> no call before this time.
    not_before: HashMap<i64, Instant>,
    /// Approvals whose comment this process tried to post.
    posted: HashSet<i64>,
    /// (approval, step) -> the last failed call's error, for the notice of a failed step.
    last: HashMap<(i64, &'static str), String>,
    /// The approvals not yet ended, read whole at the first pass and then only those newer than
    /// `seen`: only this pass ends one, so a pass's cost does not grow with ended approvals.
    open: Option<BTreeMap<i64, Approval>>,
    /// The newest `acceptance_approved` read so far.
    seen: i64,
    /// (approval, run) -> the pull request the run's event named, None when it cannot be told
    /// (Issue 2371). A read, not an act: after a restart it is read again.
    owners: HashMap<(i64, i64), Option<i64>>,
}

impl Default for ApprovedSteps {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ApprovedSteps {
    /// Every call in flight is ended, its `gh` child killed, and its thread joined: makibad drops
    /// the pass before it lets its lock go, so no call of this process lands after another makibad
    /// has started (the PR watch's own rule).
    fn drop(&mut self) {
        self.gh.cancel.store(true, Ordering::SeqCst);
        for (_, t) in std::mem::take(&mut self.running) {
            let _ = t.join();
        }
    }
}

impl ApprovedSteps {
    pub fn new() -> ApprovedSteps {
        ApprovedSteps {
            gh: Gh {
                program: super::gh::program(),
                cancel: Arc::new(AtomicBool::new(false)),
            },
            again: AGAIN,
            running: HashMap::new(),
            answers: HashMap::new(),
            tries: HashMap::new(),
            not_before: HashMap::new(),
            posted: HashSet::new(),
            last: HashMap::new(),
            open: None,
            seen: 0,
            owners: HashMap::new(),
        }
    }

    /// Wait `again` after a failed call or a wait for runs still going (`AGAIN` by default).
    pub fn again(mut self, again: Duration) -> ApprovedSteps {
        self.again = again;
        self
    }

    /// The calls still in flight.
    pub fn in_flight(&self) -> usize {
        self.running.len()
    }

    /// Wait for every call in flight to end; their answers are taken up by the next pass.
    pub fn settle(&mut self) {
        for (id, t) in std::mem::take(&mut self.running) {
            if let Ok(a) = t.join() {
                self.answers.insert(id, a);
            }
        }
    }

    /// One pass: take up the answers of the calls that ended, then go on with each open approval.
    pub fn pass(&mut self, w: &StateWriter) -> Result<()> {
        let done: Vec<i64> = self
            .running
            .iter()
            .filter(|(_, t)| t.is_finished())
            .map(|(id, _)| *id)
            .collect();
        for id in done {
            if let Some(t) = self.running.remove(&id)
                && let Ok(a) = t.join()
            {
                self.answers.insert(id, a);
            }
        }
        let upto = newest(w.conn())?;
        if self.open.is_none() || upto > self.seen {
            let after = if self.open.is_some() { self.seen } else { 0 };
            let found = open(w.conn(), after, upto)?;
            let known = self.open.get_or_insert_with(BTreeMap::new);
            known.extend(found.into_iter().map(|a| (a.id, a)));
            self.seen = upto;
        }
        let approvals: Vec<Approval> = self.open.iter().flat_map(|m| m.values().cloned()).collect();
        for a in approvals {
            if self.running.contains_key(&a.id) {
                continue;
            }
            let answer = self.answers.remove(&a.id);
            if let Some(why) = not_due(w.conn(), &a)? {
                self.withdraw(w, &a, answer, &why)?;
                continue;
            }
            let steps = steps(w.conn(), a.id)?;
            if !steps.comment {
                self.comment(w, &a, answer)?;
            } else {
                self.rerun(w, &a, answer, &steps)?;
            }
        }
        Ok(())
    }

    /// Whether a call for `a` may start now.
    fn ready(&self, a: i64) -> bool {
        self.not_before.get(&a).is_none_or(|t| Instant::now() >= *t)
    }

    /// One more failed try of `step` of `a`, which failed with `err`; the tries so far.
    fn failed_try(&mut self, a: i64, step: &'static str, err: &str) -> u32 {
        let n = self.tries.entry((a, step)).or_insert(0);
        *n += 1;
        let n = *n;
        self.not_before.insert(a, Instant::now() + self.again);
        self.last.insert((a, step), err.to_string());
        n
    }

    /// `why`, with the last failed call's error of `step` of `a` when there was one.
    fn with_last(&self, a: i64, step: &'static str, why: &str) -> String {
        match self.last.get(&(a, step)) {
            Some(e) if e != why => format!("{why} (last answer: {e})"),
            _ => why.to_string(),
        }
    }

    fn tries_of(&self, a: i64, step: &'static str) -> u32 {
        self.tries.get(&(a, step)).copied().unwrap_or(0)
    }

    fn spawn(&mut self, a: i64, call: impl FnOnce() -> Answer + Send + 'static) {
        self.not_before.remove(&a);
        self.running.insert(a, std::thread::spawn(call));
    }

    /// A no longer due: an act whose answer came back is recorded, then its end.
    fn withdraw(
        &mut self,
        w: &StateWriter,
        a: &Approval,
        answer: Option<Answer>,
        why: &str,
    ) -> Result<()> {
        w.transaction(|w| {
            match answer {
                Some(Answer::Posted(Ok(()))) => {
                    record(
                        w,
                        a,
                        json!({"step": "comment", "outcome": "posted", "withdrawn": true}),
                    )?;
                }
                Some(Answer::Rerun(run, Ok(()))) => {
                    record(
                        w,
                        a,
                        json!({"step": "rerun_called", "run": run, "withdrawn": true}),
                    )?;
                }
                _ => {}
            }
            record(
                w,
                a,
                json!({"step": "end", "outcome": "withdrawn", "why": why}),
            )?;
            Ok(())
        })?;
        self.forget(a.id);
        Ok(())
    }

    fn forget(&mut self, a: i64) {
        self.tries.retain(|(id, _), _| *id != a);
        self.last.retain(|(id, _), _| *id != a);
        self.not_before.remove(&a);
        self.posted.remove(&a);
        self.owners.retain(|(id, _), _| *id != a);
        if let Some(open) = self.open.as_mut() {
            open.remove(&a);
        }
    }

    /// The step `failed`, and one notice to the secretary.
    fn fail(&mut self, w: &StateWriter, a: &Approval, step: &'static str, why: &str) -> Result<()> {
        let what = if step == "comment" {
            "post the approval comment"
        } else {
            "rerun the failed jobs"
        };
        w.transaction(|w| {
            record(w, a, json!({"step": step, "outcome": "failed", "reason": why}))?;
            super::door::notice(
                w,
                AGENT_SECRETARY,
                &a.task,
                &format!(
                    "makibad could not {what} for the person's approval in pending entry {} ({}#{} at {}): {why}. Tell the person.",
                    a.pending,
                    a.repo,
                    a.pr,
                    &a.head[..a.head.len().min(12)]
                ),
            )?;
            Ok(())
        })?;
        self.forget(a.id);
        Ok(())
    }

    /// Step 1: the comment.
    fn comment(&mut self, w: &StateWriter, a: &Approval, answer: Option<Answer>) -> Result<()> {
        const STEP: &str = "comment";
        match answer {
            Some(Answer::Comments(Ok(bodies))) => {
                let want = a.comment.trim_end_matches(['\n', '\r']);
                if bodies
                    .iter()
                    .any(|b| b.trim_end_matches(['\n', '\r']) == want)
                {
                    let outcome = if self.posted.contains(&a.id) {
                        "posted"
                    } else {
                        "present"
                    };
                    record(w, a, json!({"step": STEP, "outcome": outcome}))?;
                    self.tries.remove(&(a.id, STEP));
                } else if self.tries_of(a.id, STEP) >= TRIES {
                    let why = self.with_last(a.id, STEP, "the comment is not on the pull request");
                    self.fail(w, a, STEP, &why)?;
                } else {
                    let (gh, ep, body) = (self.gh.clone(), comments_ep(a), a.comment.clone());
                    self.posted.insert(a.id);
                    self.spawn(a.id, move || Answer::Posted(post(&gh, &ep, &body)));
                }
            }
            Some(Answer::Comments(Err(e))) => {
                if self.failed_try(a.id, STEP, &e) >= TRIES {
                    self.fail(w, a, STEP, &e)?;
                }
            }
            Some(Answer::Posted(Ok(()))) => {
                record(w, a, json!({"step": STEP, "outcome": "posted"}))?;
                self.tries.remove(&(a.id, STEP));
            }
            // A post whose answer failed may still have been applied: the next read decides, also
            // after the last try.
            Some(Answer::Posted(Err(e))) => {
                self.failed_try(a.id, STEP, &e);
            }
            Some(Answer::Runs(_) | Answer::Rerun(..) | Answer::Owner(..)) | None => {
                if self.ready(a.id) {
                    let (gh, ep) = (self.gh.clone(), comments_ep(a));
                    self.spawn(a.id, move || Answer::Comments(read_comments(&gh, &ep)));
                }
            }
        }
        Ok(())
    }

    /// Step 2: the rerun of the failed runs of the head.
    fn rerun(
        &mut self,
        w: &StateWriter,
        a: &Approval,
        answer: Option<Answer>,
        steps: &Steps,
    ) -> Result<()> {
        const STEP: &str = "rerun";
        match answer {
            Some(Answer::Runs(Ok(runs))) => self.decide(w, a, &runs, steps)?,
            Some(Answer::Runs(Err(e))) => {
                if self.failed_try(a.id, STEP, &e) >= TRIES {
                    self.fail(w, a, STEP, &e)?;
                }
            }
            Some(Answer::Rerun(run, Ok(()))) => {
                record(w, a, json!({"step": "rerun_called", "run": run}))?;
            }
            // Whether GitHub took it up is read from the run's attempt by the next read.
            Some(Answer::Rerun(_, Err(e))) => {
                self.failed_try(a.id, STEP, &e);
            }
            // Issue 2371: the pull request a run's event named; the runs are read again after it.
            Some(Answer::Owner(run, Ok(pr))) => {
                self.tries.remove(&(a.id, OWNER));
                self.owners.insert((a.id, run), pr);
                self.read_runs_of(a);
            }
            // A read that failed its tries leaves the run's pull request unknown: not rerun.
            Some(Answer::Owner(run, Err(e))) => {
                if self.failed_try(a.id, OWNER, &e) >= TRIES {
                    self.tries.remove(&(a.id, OWNER));
                    self.owners.insert((a.id, run), None);
                }
            }
            Some(Answer::Comments(_) | Answer::Posted(_)) | None => self.read_runs_of(a),
        }
        Ok(())
    }

    /// The read of the head's runs, when a call for `a` may start now.
    fn read_runs_of(&mut self, a: &Approval) {
        if self.ready(a.id) {
            let (gh, ep) = (self.gh.clone(), runs_ep(a));
            self.spawn(a.id, move || Answer::Runs(read_runs(&gh, &ep)));
        }
    }

    /// What the runs read call for.
    fn decide(&mut self, w: &StateWriter, a: &Approval, runs: &[Run], steps: &Steps) -> Result<()> {
        const STEP: &str = "rerun";
        let mut failed_unasked = None;
        let mut not_taken = None;
        let mut going = false;
        // Issue 2371: a failed pull_request run whose pull request is not yet read, and those of
        // another pull request or none that can be told: (run, pull request).
        let mut unread = None;
        let mut skipped: Vec<(i64, Option<i64>)> = Vec::new();
        for r in runs {
            match steps.asked.get(&r.id) {
                Some(at) => {
                    let taken = steps.called.contains(&r.id) || r.attempt > *at || !r.completed;
                    if !taken && r.failed && not_taken.is_none() {
                        not_taken = Some(r.clone());
                    }
                }
                None if !r.completed => going = true,
                None if r.failed && r.of_a_pull_request() => match self.owners.get(&(a.id, r.id)) {
                    None => {
                        if unread.is_none() {
                            unread = Some(r.id);
                        }
                    }
                    Some(Some(pr)) if *pr == a.pr => {
                        if failed_unasked.is_none() {
                            failed_unasked = Some((r.clone(), Some(*pr)));
                        }
                    }
                    Some(pr) => skipped.push((r.id, *pr)),
                },
                None if r.failed && failed_unasked.is_none() => {
                    failed_unasked = Some((r.clone(), None));
                }
                None => {}
            }
        }
        if let Some((r, own)) = failed_unasked {
            if self.tries_of(a.id, STEP) >= TRIES {
                let why = self.with_last(
                    a.id,
                    STEP,
                    &format!("run {} ({}) was not rerun", r.id, r.conclusion),
                );
                return self.fail(w, a, STEP, &why);
            }
            let asked = w.transaction(|w| {
                if not_due(w.conn(), a)?.is_some() {
                    return Ok(false);
                }
                let mut asked = json!({"step": "rerun_asked", "run": r.id, "attempt": r.attempt});
                if let Some(pr) = own {
                    // `record` writes the approval's own `pr`; the run's pull request has a key of its own.
                    asked["run_pr"] = json!(pr);
                }
                record(w, a, asked)?;
                Ok(true)
            })?;
            if asked {
                self.spawn_rerun(a, r.id);
            }
        } else if let Some(r) = not_taken {
            if self.tries_of(a.id, STEP) >= TRIES {
                let why = self.with_last(
                    a.id,
                    STEP,
                    &format!("GitHub did not rerun run {} ({})", r.id, r.conclusion),
                );
                return self.fail(w, a, STEP, &why);
            }
            if not_due(w.conn(), a)?.is_none() {
                self.spawn_rerun(a, r.id);
            }
        } else if let Some(run) = unread {
            if self.ready(a.id) {
                let (gh, github) = (self.gh.clone(), a.github.clone());
                self.spawn(a.id, move || {
                    Answer::Owner(run, read_owner(&gh, &github, run))
                });
            }
        } else if going {
            self.not_before.insert(a.id, Instant::now() + self.again);
        } else {
            let asked: Vec<i64> = {
                let mut v: Vec<i64> = steps.asked.keys().copied().collect();
                v.sort_unstable();
                v
            };
            skipped.sort_unstable();
            let listed: Vec<Value> = skipped
                .iter()
                .map(|(run, pr)| json!({"run": run, "pr": pr}))
                .collect();
            w.transaction(|w| {
                if !skipped.is_empty() && !steps.asked_own {
                    super::door::notice(
                        w,
                        AGENT_SECRETARY,
                        &a.task,
                        &other_pr_notice(a, &skipped),
                    )?;
                }
                if asked.is_empty() {
                    let done = if skipped.is_empty() {
                        json!({"step": STEP, "outcome": "none_failed"})
                    } else {
                        json!({"step": STEP, "outcome": "other_pr", "skipped": listed})
                    };
                    record(w, a, done)?;
                    return Ok(());
                }
                // `prwatch::rerun` answers `watching` both for a watch it took up again and for one
                // it left active: the status before the call tells them apart.
                let active: bool = w.conn().query_row(
                    "SELECT coalesce((SELECT status = 'watching' FROM pr_watches
                       WHERE lower(repo) = lower(?1) AND pr = ?2 AND head_oid = ?3
                       ORDER BY id DESC LIMIT 1), 0)",
                    params![a.repo, a.pr, a.head],
                    |r| r.get(0),
                )?;
                let watch = match super::prwatch::rerun(w, &a.task, &a.repo, a.pr, &a.head)? {
                    Ok(_) if active => json!("watching"),
                    Ok(_) => json!("taken_up"),
                    Err(super::prwatch::RerunRefused::Passed) => json!("passed"),
                    Err(e) => json!({"ended": format!("{e:?}")}),
                };
                let mut done = json!({"step": STEP, "runs": asked, "watch": watch});
                if !listed.is_empty() {
                    done["skipped"] = json!(listed);
                }
                record(w, a, done)?;
                Ok(())
            })?;
            self.forget(a.id);
        }
        Ok(())
    }

    fn spawn_rerun(&mut self, a: &Approval, run: i64) {
        let gh = self.gh.clone();
        let github = a.github.clone();
        self.spawn(a.id, move || {
            Answer::Rerun(
                run,
                rerun_failed_jobs(&gh.program, &github, run, &gh.cancel).map_err(error_text),
            )
        });
    }
}

fn comments_ep(a: &Approval) -> String {
    format!("repos/{}/issues/{}/comments", a.github, a.pr)
}

fn runs_ep(a: &Approval) -> String {
    format!(
        "repos/{}/actions/runs?head_sha={}&per_page=100",
        a.github, a.head
    )
}

/// The tries' key of the read of a run's pull request (Issue 2371).
const OWNER: &str = "owner";

/// The notice of runs not rerun because another pull request's event, or none makibad could
/// tell, started them, when no run of `a`'s own pull request was rerun (Issue 2371).
fn other_pr_notice(a: &Approval, skipped: &[(i64, Option<i64>)]) -> String {
    let runs: Vec<String> = skipped
        .iter()
        .map(|(run, pr)| match pr {
            Some(pr) => format!("run {run}, started by the pull_request event of #{pr}"),
            None => format!(
                "run {run}, whose event's pull request makibad could not tell from its acceptance job log"
            ),
        })
        .collect();
    let n = a.pr;
    format!(
        "makibad did not rerun {} for the person's approval in pending entry {} ({}#{n} at {}): a rerun keeps a run's event, so it would read that pull request's comments, not the approval comment posted on #{n}. No run of this head started by #{n}'s own pull_request event was rerun, so the approval cannot be read yet: tell the person that this head needs a run started by #{n}'s own pull_request event. A close and reopen of #{n} starts one at this head, and the approval comment stays on #{n} for it (makibad does not close or reopen); a push to the branch makes a new head, which needs a new approval. Once its CI notice says passed and it can be queued, ask merge again with method {}.",
        runs.join("; "),
        a.pending,
        a.repo,
        &a.head[..a.head.len().min(12)],
        a.method
    )
}

/// The pull request whose comments workflow run `run` reads: the `PR` of the env of the step
/// `APPROVAL_STEP` of its `acceptance` job, from the job's log (Issue 2371). `Ok(None)` when it
/// cannot be told (`approval_step_pr`); `Err` when a read failed.
fn read_owner(gh: &Gh, github: &str, run: i64) -> std::result::Result<Option<i64>, String> {
    let jobs = call(
        gh,
        &[
            "api",
            "--paginate",
            &format!("repos/{github}/actions/runs/{run}/jobs?per_page=100"),
            "--jq",
            &format!(
                ".jobs[] | select(.name == \"{ACCEPTANCE_JOB}\") | {{id, steps: [.steps[]? | {{name, conclusion, started_at}}]}}"
            ),
            "--hostname",
            "github.com",
        ],
    )?;
    let jobs: Vec<Value> = jobs
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).map_err(|e| format!("a job could not be read: {e}")))
        .collect::<std::result::Result<_, _>>()?;
    let [job] = jobs.as_slice() else {
        return Ok(None);
    };
    let Some(at) = step_at(job) else {
        return Ok(None);
    };
    let Some(id) = job["id"].as_i64() else {
        return Ok(None);
    };
    let (raw, cut) = run_gh_tail(
        &gh.program,
        &[
            "api",
            &format!("repos/{github}/actions/jobs/{id}/logs"),
            "--hostname",
            "github.com",
        ],
        &gh.cancel,
        LOG_KEEP,
    )
    .map_err(error_text)?;
    let log = String::from_utf8_lossy(&raw);
    Ok(approval_step_pr(&log, cut, &at))
}

/// Where the step `APPROVAL_STEP`'s header is in a job's log: the second it started in (the first
/// 19 characters, `YYYY-MM-DDTHH:MM:SS`, of its `started_at`), and how many steps before it ran
/// and started in that same second, each of which writes its own `##[group]Run ` header there
/// first. "Set up job" writes none, and a skipped step writes nothing.
#[derive(Debug, PartialEq)]
struct StepAt {
    second: String,
    before: usize,
}

fn second_of(t: &str) -> Option<String> {
    (t.len() >= 19 && t.is_char_boundary(19)).then(|| t[..19].to_string())
}

/// `StepAt` of the step `APPROVAL_STEP` of a job as the jobs read gives it.
fn step_at(job: &Value) -> Option<StepAt> {
    let steps = job["steps"].as_array()?;
    let i = steps
        .iter()
        .position(|s| s["name"].as_str() == Some(APPROVAL_STEP))?;
    let second = second_of(steps[i]["started_at"].as_str()?)?;
    let before = steps[..i]
        .iter()
        .filter(|s| {
            s["name"].as_str() != Some("Set up job")
                && s["conclusion"].as_str() != Some("skipped")
                && s["started_at"].as_str().and_then(second_of).as_deref() == Some(&second)
        })
        .count();
    Some(StepAt { second, before })
}

/// The one pull request number of the lines `  PR: <n>` of the approval step's header in `log`:
/// the header group that is the `before + 1`-th `##[group]Run ` line stamped in `at.second` or
/// later (in log order, which is time order), up to its `##[endgroup]` (Issue 2371, diff review
/// rounds 1 and 2: only that block, so another step's env in the same seconds does not count, and
/// a header written after the next second began is still found). None when the log was cut, has
/// no such header, or the header holds no such line or two numbers.
///
/// A hand reader of GitHub's log text, kept to plain std string handling: no library reads an
/// Actions log, and its assumptions are the header and env shape GitHub writes (`##[group]Run `,
/// `  PR: <n>`, `##[endgroup]`, a fixed-width UTC timestamp). No other product of the person needs
/// this judgement; it serves makibad's own approval step alone.
fn approval_step_pr(log: &str, cut: bool, at: &StepAt) -> Option<i64> {
    if cut {
        return None;
    }
    let mut headers = 0;
    let mut inside = false;
    let mut found = None;
    for line in log.lines() {
        let Some((ts, text)) = line.split_once(' ') else {
            continue;
        };
        if !inside {
            // Stamped in the step's start second or later: `started_at` holds whole seconds, and
            // the header may be written after the next second began (diff review round 2).
            if text.starts_with("##[group]Run ")
                && second_of(ts).is_some_and(|s| s.as_str() >= at.second.as_str())
            {
                headers += 1;
                inside = headers == at.before + 1;
            }
            continue;
        }
        if text == "##[endgroup]" {
            return found;
        }
        let Some(n) = text
            .strip_prefix("  PR: ")
            .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|n| n.parse::<i64>().ok())
        else {
            continue;
        };
        match found {
            None => found = Some(n),
            Some(m) if m == n => {}
            Some(_) => return None,
        }
    }
    // A header never closed: the log does not show its end.
    None
}

fn call(gh: &Gh, args: &[&str]) -> std::result::Result<String, String> {
    run_gh(&gh.program, args, &gh.cancel).map_err(error_text)
}

/// Every comment's body, one JSON string a line, so a body's own lines keep it whole.
fn read_comments(gh: &Gh, ep: &str) -> std::result::Result<Vec<String>, String> {
    let out = call(
        gh,
        &[
            "api",
            "--paginate",
            ep,
            "--jq",
            ".[] | .body | tojson",
            "--hostname",
            "github.com",
        ],
    )?;
    out.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            serde_json::from_str::<String>(l)
                .map_err(|e| format!("a comment's body could not be read: {e}"))
        })
        .collect()
}

/// Post `body` as it is: a raw field, never read as a file or a number.
fn post(gh: &Gh, ep: &str, body: &str) -> std::result::Result<(), String> {
    call(
        gh,
        &[
            "api",
            "--method",
            "POST",
            ep,
            "-f",
            &format!("body={body}"),
            "--hostname",
            "github.com",
        ],
    )
    .map(|_| ())
}

fn read_runs(gh: &Gh, ep: &str) -> std::result::Result<Vec<Run>, String> {
    let out = call(
        gh,
        &[
            "api",
            "--paginate",
            ep,
            "--jq",
            ".workflow_runs[] | {id, run_attempt, status, conclusion, event}",
            "--hostname",
            "github.com",
        ],
    )?;
    out.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let v: Value =
                serde_json::from_str(l).map_err(|e| format!("a run could not be read: {e}"))?;
            let conclusion = v["conclusion"].as_str().unwrap_or("").to_ascii_lowercase();
            let completed = v["status"].as_str() == Some("completed");
            Ok(Run {
                id: v["id"].as_i64().ok_or("a run has no id")?,
                attempt: v["run_attempt"].as_i64().unwrap_or(1),
                completed,
                failed: completed && !NOT_FAILED.contains(&conclusion.as_str()),
                conclusion,
                event: v["event"].as_str().unwrap_or("").to_string(),
            })
        })
        .collect()
}

fn record(w: &StateWriter, a: &Approval, mut payload: Value) -> Result<i64> {
    payload["approval"] = json!(a.id);
    payload["repo"] = json!(a.repo);
    payload["pr"] = json!(a.pr);
    payload["head"] = json!(a.head);
    write_event(
        w,
        KIND,
        "makibad",
        (!a.task.is_empty()).then_some(a.task.as_str()),
        &payload,
    )
}

/// The newest `acceptance_approved` (0: none), read through the kind's index.
fn newest(c: &Connection) -> Result<i64> {
    Ok(c.query_row(
        "SELECT coalesce(max(id), 0) FROM events WHERE kind = 'acceptance_approved'",
        [],
        |r| r.get(0),
    )?)
}

/// The approvals after `after` and up to `upto` not yet ended: no `rerun` record, no outcome
/// `failed` or `withdrawn`.
fn open(c: &Connection, after: i64, upto: i64) -> Result<Vec<Approval>> {
    let rows: Vec<(i64, String)> = c
        .prepare(
            "SELECT a.id, a.payload_json FROM events a
             WHERE a.kind = 'acceptance_approved' AND a.id > ?1 AND a.id <= ?2
               AND NOT EXISTS (SELECT 1 FROM events s WHERE s.kind = 'acceptance_step'
                                 AND json_extract(s.payload_json, '$.approval') = a.id
                                 AND (json_extract(s.payload_json, '$.step') = 'rerun'
                                      OR json_extract(s.payload_json, '$.outcome')
                                         IN ('failed', 'withdrawn')))
             ORDER BY a.id",
        )?
        .query_map([after, upto], |r| {
            Ok((
                r.get(0)?,
                r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows
        .into_iter()
        .map(|(id, p)| {
            let p: Value = serde_json::from_str(&p).unwrap_or_default();
            let s = |k: &str| p[k].as_str().unwrap_or_default().to_string();
            let repo = s("repo");
            let github = p["github_repo"]
                .as_str()
                .filter(|g| !g.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| repo.clone());
            Approval {
                id,
                github,
                repo,
                pr: p["pr"].as_i64().unwrap_or_default(),
                head: s("head"),
                task: s("task_id"),
                pending: p["pending_id"].as_i64().unwrap_or_default(),
                comment: s("comment"),
                method: s("method"),
            }
        })
        .collect())
}

fn steps(c: &Connection, a: i64) -> Result<Steps> {
    let rows: Vec<String> = c
        .prepare(
            "SELECT payload_json FROM events WHERE kind = 'acceptance_step' AND id > ?1
               AND json_extract(payload_json, '$.approval') = ?1 ORDER BY id",
        )?
        .query_map([a], |r| {
            r.get::<_, Option<String>>(0).map(Option::unwrap_or_default)
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut s = Steps::default();
    for p in rows {
        let p: Value = serde_json::from_str(&p).unwrap_or_default();
        match p["step"].as_str() {
            Some("comment") if p["outcome"] != json!("failed") => s.comment = true,
            Some("rerun_asked") => {
                if let (Some(run), Some(at)) = (p["run"].as_i64(), p["attempt"].as_i64()) {
                    s.asked.insert(run, at);
                }
                // Only a run of the approval's own pull request is asked with `run_pr`.
                if p["run_pr"].is_i64() {
                    s.asked_own = true;
                }
            }
            Some("rerun_called") => {
                if let Some(run) = p["run"].as_i64() {
                    s.called.insert(run);
                }
            }
            _ => {}
        }
    }
    Ok(s)
}

/// Why `a` is no longer due, or None while it is.
fn not_due(c: &Connection, a: &Approval) -> Result<Option<String>> {
    if a.repo.is_empty() || a.head.is_empty() || a.pr <= 0 || a.comment.is_empty() {
        return Ok(Some("the approval's record lacks a field".into()));
    }
    let newer: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'acceptance_approved' AND id > ?4
           AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
           AND json_extract(payload_json, '$.pr') = ?2
           AND json_extract(payload_json, '$.head') = ?3)",
        params![a.repo, a.pr, a.head, a.id],
        |r| r.get(0),
    )?;
    if newer {
        return Ok(Some("a newer approval of the head".into()));
    }
    // The pull request's current head across tasks (as `belt::pr_head_sql` reads it), read only
    // among the heads recorded after the approval: the gate approved the head current then, so
    // only a later one can replace it, and the read does not grow with the pull request's history.
    let later: Option<String> = c
        .query_row(
            "SELECT json_extract(payload_json, '$.head_oid') FROM events
             WHERE kind IN ('pr_opened', 'fix_pushed') AND id > ?3
               AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
               AND json_extract(payload_json, '$.pr') = ?2
             ORDER BY id DESC LIMIT 1",
            params![a.repo, a.pr, a.id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    if later.is_some_and(|h: String| !h.eq_ignore_ascii_case(&a.head)) {
        return Ok(Some(
            "another head is the pull request's current head".into(),
        ));
    }
    let followed = super::prwatch::followed(c, Some(&a.task))?
        .into_iter()
        .any(|f| !f.closed && f.pr == a.pr && f.repo.eq_ignore_ascii_case(&a.repo));
    if !followed {
        return Ok(Some("the pull request is no longer followed open".into()));
    }
    let attempted: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'merge_attempted' AND id > ?4
           AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
           AND json_extract(payload_json, '$.pr') = ?2
           AND json_extract(payload_json, '$.head') = ?3)",
        params![a.repo, a.pr, a.head, a.id],
        |r| r.get(0),
    )?;
    if attempted {
        return Ok(Some("a merge attempt at the head came after it".into()));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(before: usize) -> StepAt {
        StepAt {
            second: "2026-12-18T04:00:03".into(),
            before,
        }
    }

    /// A step before, then the approval step, then the next one, all in one second, each with a
    /// `PR:` of its own.
    const LOG: &str = "2026-12-18T04:00:02.9000000Z   PR: 1\n\
                       2026-12-18T04:00:03.0100000Z ##[group]Run other\n\
                       2026-12-18T04:00:03.0200000Z env:\n\
                       2026-12-18T04:00:03.0300000Z   PR: 9\n\
                       2026-12-18T04:00:03.0400000Z ##[endgroup]\n\
                       2026-12-18T04:00:03.1000000Z ##[group]Run dir=x\n\
                       2026-12-18T04:00:03.1100000Z env:\n\
                       2026-12-18T04:00:03.1200000Z   GH_TOKEN: ***\n\
                       2026-12-18T04:00:03.1300000Z   PR: 7\n\
                       2026-12-18T04:00:03.1400000Z ##[endgroup]\n\
                       2026-12-18T04:00:03.5000000Z approval comments: 0\n\
                       2026-12-18T04:00:03.6000000Z ##[group]Run next\n\
                       2026-12-18T04:00:03.6100000Z env:\n\
                       2026-12-18T04:00:03.6200000Z   PR: 8\n\
                       2026-12-18T04:00:03.6300000Z ##[endgroup]\n";

    /// Diff review round 1: a step before the approval step, or after it, in the same second and
    /// with a `PR:` of its own, does not make the approval step's untold.
    #[test]
    fn only_the_approval_steps_header_counts() {
        assert_eq!(approval_step_pr(LOG, false, &at(1)), Some(7));
        assert_eq!(approval_step_pr(LOG, false, &at(0)), Some(9));
    }

    /// Diff review round 2: the step started in second 03, its header was written in 04; a header
    /// of an earlier step in 02 does not count.
    #[test]
    fn a_header_written_in_the_next_second_is_found() {
        let log = "2026-12-18T04:00:02.9000000Z ##[group]Run earlier\n\
                   2026-12-18T04:00:02.9100000Z   PR: 9\n\
                   2026-12-18T04:00:02.9200000Z ##[endgroup]\n\
                   2026-12-18T04:00:04.0010000Z ##[group]Run dir=x\n\
                   2026-12-18T04:00:04.0020000Z env:\n\
                   2026-12-18T04:00:04.0030000Z   PR: 7\n\
                   2026-12-18T04:00:04.0040000Z ##[endgroup]\n";
        assert_eq!(approval_step_pr(log, false, &at(0)), Some(7));
    }

    /// Issue 2371: a log read only in its end may have lost an earlier, other number.
    #[test]
    fn a_cut_log_cannot_be_told() {
        assert_eq!(approval_step_pr(LOG, true, &at(1)), None);
    }

    #[test]
    fn two_numbers_none_or_no_header_cannot_be_told() {
        let two = LOG.replace("GH_TOKEN: ***", "PR: 2359");
        assert_eq!(approval_step_pr(&two, false, &at(1)), None);
        let bad = LOG.replace("  PR: 7", "  PR: x7");
        assert_eq!(approval_step_pr(&bad, false, &at(1)), None);
        assert_eq!(approval_step_pr(LOG, false, &at(5)), None);
        let open = "2026-12-18T04:00:03.1000000Z ##[group]Run dir=x\n\
                    2026-12-18T04:00:03.1300000Z   PR: 7\n";
        assert_eq!(approval_step_pr(open, false, &at(0)), None);
    }

    #[test]
    fn the_steps_before_in_the_same_second_are_counted() {
        let job = json!({"id": 1, "steps": [
            {"name": "Set up job", "conclusion": "success",
             "started_at": "2026-12-18T04:00:03Z"},
            {"name": "skipped", "conclusion": "skipped", "started_at": "2026-12-18T04:00:03Z"},
            {"name": "earlier", "conclusion": "success", "started_at": "2026-12-18T04:00:02Z"},
            {"name": "other", "conclusion": "success", "started_at": "2026-12-18T04:00:03Z"},
            {"name": APPROVAL_STEP, "conclusion": "success",
             "started_at": "2026-12-18T04:00:03Z"},
            {"name": "next", "conclusion": "failure", "started_at": "2026-12-18T04:00:03Z"}]});
        assert_eq!(step_at(&job), Some(at(1)));
        assert_eq!(step_at(&json!({"id": 1, "steps": []})), None);
    }
}
