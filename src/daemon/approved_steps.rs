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
    head: String,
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
    /// None is made while the door's `pr` reruns the head's failed jobs (Issue 2734): the approval
    /// came after that call took its turn, and a list read now may not show its reruns. Once it has
    /// ended, GitHub's list alone says what became of its reruns, also when their outcome is not
    /// known: a run still at its failed attempt is rerun for the approval, a request of its own. To
    /// wait for the `pr` call's rerun instead would leave the approval waiting for good for one
    /// that GitHub never got.
    fn read_runs_of(&mut self, a: &Approval) {
        if self.ready(a.id) && !super::gh::rerunning(&a.repo, &a.head) {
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
    head_runs_ep(&a.github, &a.head)
}

fn head_runs_ep(repo: &str, head: &str) -> String {
    format!("repos/{repo}/actions/runs?head_sha={head}&per_page=100")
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
                ".jobs[] | select(.name == \"{ACCEPTANCE_JOB}\") | {{id, steps: [.steps[]? | {{name, started_at, completed_at}}]}}"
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
    let Some(window) = step_window(job) else {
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
    Ok(approval_step_pr(&log, cut, &window))
}

/// The seconds, as whole seconds since 1970-01-01 UTC, from which a step header in a job's log is
/// read: from one second before the step `APPROVAL_STEP` started to one second after it completed
/// (GitHub gives both in whole seconds, and a header may be stamped across a second's edge).
#[derive(Debug, PartialEq)]
struct Window {
    from: i64,
    to: i64,
}

/// Whole seconds since 1970-01-01 UTC of a timestamp that starts `YYYY-MM-DDTHH:MM:SS` (GitHub's
/// UTC form, in a job's steps and on each log line). None for any other text.
fn seconds_of(t: &str) -> Option<i64> {
    let b = t.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' {
        return None;
    }
    if b[16] != b':' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let s = t.get(r)?;
        s.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| s.parse().ok())
            .flatten()
    };
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, s) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    // Days from 1970-01-01 of a civil date (the proleptic Gregorian calendar).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + s)
}

/// `Window` of the step `APPROVAL_STEP` of a job as the jobs read gives it.
fn step_window(job: &Value) -> Option<Window> {
    let step = job["steps"]
        .as_array()?
        .iter()
        .find(|s| s["name"].as_str() == Some(APPROVAL_STEP))?;
    let from = seconds_of(step["started_at"].as_str()?)?;
    let to = seconds_of(step["completed_at"].as_str()?)?;
    (from <= to).then_some(Window {
        from: from - 1,
        to: to + 1,
    })
}

/// The pull request the approval step's env names (Issue 2371, rule C1 of the person's answer to
/// pending entry 1449): every line `  PR: <n>` inside a `##[group]Run ` header block, up to its
/// `##[endgroup]`, whose header is stamped inside `w`. When they all give one number, that number;
/// None when the log was cut, holds no such line, gives two numbers, or leaves such a block open.
/// Conservative on purpose: it never gives a number another step's env alone would give when the
/// approval step's own says another; a neighbouring step with an env `PR` of its own in those
/// seconds makes the run untold (not rerun, the secretary told).
///
/// A hand reader of GitHub's log text, kept to plain std string handling: no library reads an
/// Actions log, and its assumptions are the header and env shape GitHub writes (`##[group]Run `,
/// `  PR: <n>`, `##[endgroup]`, a UTC timestamp at the start of each line). No other product of
/// the person needs this judgement; it serves makibad's own approval step alone.
fn approval_step_pr(log: &str, cut: bool, w: &Window) -> Option<i64> {
    if cut {
        return None;
    }
    let mut inside = false;
    let mut found = None;
    for line in log.lines() {
        let Some((ts, text)) = line.split_once(' ') else {
            continue;
        };
        if text.starts_with("##[group]Run ") {
            if inside {
                // A block never closed before the next header.
                return None;
            }
            inside = seconds_of(ts).is_some_and(|s| w.from <= s && s <= w.to);
            continue;
        }
        if !inside {
            continue;
        }
        if text == "##[endgroup]" {
            inside = false;
            continue;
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
    if inside {
        // A block in the window that the log does not show the end of.
        return None;
    }
    found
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

/// A completed, failed run of a head, for the door's `pr` (Issue 2734).
pub(super) struct FailedRun {
    pub(super) id: i64,
    pub(super) attempt: i64,
}

/// Every completed, failed run of `head`, by its id; or the ids of the runs still going, when
/// there are any. A run by hand (`workflow_dispatch`) and one of another head are left out.
pub(super) fn failed_runs(
    repo: &str,
    head: &str,
) -> std::result::Result<std::result::Result<Vec<FailedRun>, Vec<i64>>, String> {
    let gh = Gh {
        program: super::gh::program(),
        cancel: Arc::new(AtomicBool::new(false)),
    };
    let mut runs = read_runs(&gh, &head_runs_ep(repo, head))?;
    runs.retain(|r| r.head == head && r.event != "workflow_dispatch");
    runs.sort_by_key(|r| r.id);
    let going: Vec<i64> = runs.iter().filter(|r| !r.completed).map(|r| r.id).collect();
    if !going.is_empty() {
        return Ok(Err(going));
    }
    let failed = runs.iter().filter(|r| r.failed).map(|r| FailedRun {
        id: r.id,
        attempt: r.attempt,
    });
    Ok(Ok(failed.collect()))
}

/// Whether an approval of `head` of the pull request is not yet ended, so that this pass reruns
/// its failed jobs itself.
pub(super) fn awaits(c: &Connection, repo: &str, pr: i64, head: &str) -> Result<bool> {
    Ok(open(c, 0, newest(c)?)?
        .iter()
        .any(|a| a.pr == pr && a.head == head && a.repo.eq_ignore_ascii_case(repo)))
}

fn read_runs(gh: &Gh, ep: &str) -> std::result::Result<Vec<Run>, String> {
    let out = call(
        gh,
        &[
            "api",
            "--paginate",
            ep,
            "--jq",
            ".workflow_runs[] | {id, run_attempt, status, conclusion, event, head_sha}",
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
                head: v["head_sha"].as_str().unwrap_or("").to_string(),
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

    /// The approval step ran from second 03 to 05: headers stamped from 02 to 06 are read.
    fn window() -> Window {
        Window {
            from: seconds_of("2026-12-18T04:00:02").unwrap(),
            to: seconds_of("2026-12-18T04:00:06").unwrap(),
        }
    }

    /// A header block stamped at `ts` with env line `pr`.
    fn block(ts: &str, pr: &str) -> String {
        format!(
            "2026-12-18T04:00:{ts}0Z ##[group]Run step\n\
             2026-12-18T04:00:{ts}1Z env:\n\
             2026-12-18T04:00:{ts}2Z   {pr}\n\
             2026-12-18T04:00:{ts}3Z ##[endgroup]\n"
        )
    }

    #[test]
    fn the_approval_steps_own_number_is_read() {
        let log = format!(
            "{}2026-12-18T04:00:03.5Z approval comments: 0\n",
            block("03.1", "PR: 7")
        );
        assert_eq!(approval_step_pr(&log, false, &window()), Some(7));
    }

    /// Diff review round 2: a header stamped in the second after the step's start is read.
    #[test]
    fn a_header_stamped_across_a_second_is_read() {
        let w = Window {
            from: seconds_of("2026-12-18T04:00:02").unwrap(),
            to: seconds_of("2026-12-18T04:00:04").unwrap(),
        };
        assert_eq!(
            approval_step_pr(&block("04.0", "PR: 7"), false, &w),
            Some(7)
        );
    }

    /// Rule C1: a neighbouring step's env `PR` with another number in the window makes the run
    /// untold, never a wrong number (diff review rounds 1 and 3); one with the same number, or one
    /// outside the window, changes nothing.
    #[test]
    fn a_neighbours_other_number_in_the_window_is_untold() {
        let before = format!("{}{}", block("02.9", "PR: 9"), block("03.1", "PR: 7"));
        assert_eq!(approval_step_pr(&before, false, &window()), None);
        let after = format!("{}{}", block("03.1", "PR: 7"), block("06.5", "PR: 8"));
        assert_eq!(approval_step_pr(&after, false, &window()), None);
        let same = format!("{}{}", block("02.9", "PR: 7"), block("03.1", "PR: 7"));
        assert_eq!(approval_step_pr(&same, false, &window()), Some(7));
        let outside = format!("{}{}", block("00.5", "PR: 9"), block("03.1", "PR: 7"));
        assert_eq!(approval_step_pr(&outside, false, &window()), Some(7));
    }

    /// Issue 2371: a log read only in its end may have lost an earlier, other number.
    #[test]
    fn a_cut_log_cannot_be_told() {
        assert_eq!(
            approval_step_pr(&block("03.1", "PR: 7"), true, &window()),
            None
        );
    }

    #[test]
    fn none_a_bad_number_or_an_open_block_cannot_be_told() {
        assert_eq!(
            approval_step_pr(&block("03.1", "X: 7"), false, &window()),
            None
        );
        assert_eq!(
            approval_step_pr(&block("03.1", "PR: x7"), false, &window()),
            None
        );
        let open = "2026-12-18T04:00:03.1Z ##[group]Run dir=x\n\
                    2026-12-18T04:00:03.2Z   PR: 7\n";
        assert_eq!(approval_step_pr(open, false, &window()), None);
        let unclosed = format!("{open}{}", block("03.5", "PR: 7"));
        assert_eq!(approval_step_pr(&unclosed, false, &window()), None);
        // A `PR:` line outside any header block is not read.
        let bare = "2026-12-18T04:00:03.1Z   PR: 7\n";
        assert_eq!(approval_step_pr(bare, false, &window()), None);
    }

    #[test]
    fn seconds_are_counted_from_1970() {
        assert_eq!(seconds_of("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(seconds_of("2000-03-01T00:00:00Z"), Some(951_868_800));
        assert_eq!(seconds_of("2024-02-29T23:59:59.5Z"), Some(1_709_251_199));
        assert_eq!(seconds_of("2024-13-01T00:00:00Z"), None);
        assert_eq!(seconds_of("2024-02-29 23:59:59"), None);
        assert_eq!(seconds_of("short"), None);
    }

    #[test]
    fn the_window_spans_the_approval_step_and_a_second_each_side() {
        let job = json!({"id": 1, "steps": [
            {"name": "Set up job", "started_at": "2026-12-18T04:00:00Z",
             "completed_at": "2026-12-18T04:00:02Z"},
            {"name": APPROVAL_STEP, "started_at": "2026-12-18T04:00:03Z",
             "completed_at": "2026-12-18T04:00:05Z"}]});
        assert_eq!(step_window(&job), Some(window()));
        assert_eq!(step_window(&json!({"id": 1, "steps": []})), None);
    }
}
