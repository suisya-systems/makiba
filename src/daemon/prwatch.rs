//! The PR watches (Issue M5-3, spec section 5.6): `makibad` owns them, so a watch is never a
//! process nobody can see (I-6) and its end is always written (I-8).
//!
//! `record_pr` is `makiba pr`: the event, the older watches `superseded` and the new row, in the
//! transaction of the door. `PrWatch::pass` makes the pollers a function of the table: every
//! `watching` row has a poller, the loop starts one for any that has none (every row, on start),
//! and a poller's result is written by the loop's thread only, once, for the row and the
//! activation it was read for.
//!
//! The checks are read from `gh` (`$MAKIBA_GH`, the test seam) for the exact head: the check
//! runs and the commit statuses of that commit, and its workflow runs. The reading and the
//! conclusion are carried from claude-org-ja `tools/pr_watch.py`. Not carried: the push to the
//! secretary and its transport switch (a notice goes through the ledger), the conflict announce
//! and the old-`gh` fallback.
//!
//! The pull request's state (Issue 388, in place of claude-org-ja's merge watch): each pull
//! request a run follows (`followed`, rebuilt from the ledger; a run closed with `--abandon` for
//! a day after its close, Issue 385) has one state poller, which reads
//! `gh pr view` each interval and brings back a merge, or a close or a reopen it did not start
//! with. The loop writes it (`apply_state`) only for the generation it was read for: the merge
//! (`pr_merged`, with who merged it, and `merged_via` read from makibad's merge act records only,
//! Issue 434: `gate`, `unknown` or `hand`; an allowance of the gate is no proof that anything ran,
//! Issue 424), the close (`pr_closed`) or the reopen
//! (`pr_reopened`), the pull request's watches ended, and the secretary told of each merge (its
//! text says whether the gate allowed that head) and of what else happened outside makiba. One
//! `gh` call cannot carry both reads: the state call has no workflow runs and no exact head,
//! which the CI reading relies on.
//!
//! makibad's merge act (Issue 434, docs/design/merge-act.md section 7): a pull request with an act
//! awaiting its landing (`door::act_awaiting`) is followed whatever its run's status or age, and
//! its state is read through GraphQL (`STATE_QUERY`, with the merge queue and its timeline items)
//! by a poller that keeps reading after a merge, close or reopen until the loop writes one. A read
//! is held while the attempt is open and dropped when it began before the act's outcome was
//! recorded (`act_holds`). `apply_queue` ends a queue act (`merge_dequeued`) on a read at another
//! head, or, on two reads an interval apart, out of the queue with a removal on its timeline; a
//! close ends it in `apply_state`. Not carried from the design: two reads out of the queue alone
//! do not end it (claim 6 is [unverified]), and the entry's id is not matched with the timeline.
//!
//! A pull request queued outside makibad (Issue 476, docs/design/merge-queue-watch.md): the
//! membership read (`memberships`) asks, per repository at most once per interval and in one
//! GraphQL call, whether each followed open pull request with no act and no open stay is in the
//! queue; one that is gets `merge_queue_entered` (`apply_entered`). Its stay (`open_stay`) makes
//! its state read GraphQL's, and `stay_queue` ends it as a queue act is ended, `attempt` null, but
//! with the newest queue item of the timeline a removal in place of a removal after the attempt.
//! While an act awaits its landing the stay writes nothing. `merge_dequeued` carries GitHub's
//! `reason` of that removal for both.
//!
//! An `UNMERGEABLE` entry (Issue 575, docs/design/queue-unmergeable.md): a read in the queue at the
//! head of a queue act (or of a stay, only with `MAKIBA_UNMERGEABLE_HAND=dequeue`) whose
//! `mergeQueueEntry.state` is `UNMERGEABLE` writes `queue_dequeue_requested`; the merge pass
//! (`merge.rs`) sends the dequeue and writes its outcome, `merge_dequeued` (`why` `unmergeable`)
//! and the wait (`unmergeable_wait`: a `queue_readiness` `update`, reason `unmergeable`, `waiting`
//! true, with the entries ahead). While a request is open, a read out of the queue does not end
//! the act as `left the queue`. The membership read also reads each open wait's entries ahead;
//! once each is merged, closed or out of the queue, and the pull request itself is read open, out
//! of the queue, with its own base, `end_wait` writes the closing record and, for a run with a
//! code worktree, an `update` command of its own with that base (Issue 1807), which the push pass
//! runs as a readiness update: the new head is recorded and watched. A run with no code worktree
//! is told what to do instead. The update named by the closing record (or another update of that
//! base) that merged nothing, or the same head recorded again, lets that head be judged again
//! (`wait_released`).
//!
//! The merge state (Issue 387, in place of claude-org-ja's conflict announce): the same state read
//! carries `mergeable`, `mergeStateStatus` and `isDraft`, and each open read is brought back to
//! the loop. A passed CI result waits for a read of its head made after it, for at most three
//! intervals, and its notice says whether GitHub lets the pull request merge now (behind its base,
//! a conflict, blocked, a draft, or not known yet). A later change of the merge state of a head
//! whose CI passed (main moved under it) is told once per change.
//!
//! What the open read saw (Issue 405): the loop records `pr_read` (the head, the title and the
//! merge state's class) for the pull request and generation still followed, only when the head or
//! the class differs from the newest `pr_read` of that pull request, or the title from the newest
//! title recorded for it (`pr_read`, `pr_closed`, `pr_merged`). The comparison is with the ledger,
//! so a restart records nothing again. `makiba status` reads it (`pull_requests[]`); nothing of
//! makibad reads it back.
//!
//! The attempt scout (Issue 427): a rerun nobody recorded with `pr rerun`. A failed result
//! carries the attempts of the head's workflow runs it concluded on (`run_attempts`, read before
//! the checks are read again). A candidate is a `completed` or `failed` row of the head recorded
//! last for its pull request whose newest `ci_completed` is failed, of a run that is followed or
//! is `failed` and closed less than a day ago, whose pull request has no `pr_merged` and is not
//! read closed. Each candidate has one scout, which reads the runs each interval and brings back
//! an attempt newer than every one concluded on (read from the ledger). The loop takes the row
//! up as `pr rerun` does (`take_up`), after checking the same rule again in that transaction;
//! the rerun's poller then writes the result.

use super::belt::{AWAITED, current_pr_sql, pr_closed_sql};
use super::gh::{Failure, GhError, SLICE, run_gh};
use super::{
    auto_merge, auto_refused, belt, close, delivery, door, gate, gh, merge, park, ready, run_repo,
    verify,
};
use crate::db::Result;
use crate::db::writer::{NewEvent, StateWriter, write_event};
use crate::spec::AGENT_SECRETARY;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const DEFAULT_INTERVAL: Duration = Duration::from_secs(30);
/// How long an empty or unreadable observation is retried (the carried empty-race budget).
const DEFAULT_BUDGET: Duration = Duration::from_secs(300);

/// The delay before makibad watches a head again after its watch ended without a result, and
/// how many times it does (Issue 1806): `$MAKIBA_PRWATCH_RETRY_DELAY_MS`, `$MAKIBA_PRWATCH_RETRIES`.
const DEFAULT_RETRY_DELAY: Duration = Duration::from_secs(60);
const DEFAULT_RETRIES: i64 = 3;

fn millis_env(name: &str, default: Duration) -> Duration {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or(default, Duration::from_millis)
}

// ---- reading the checks (carried) -------------------------------------------------------------

mod checks;
pub use checks::*;

// ---- one poller --------------------------------------------------------------------------------

mod poller;
use poller::*;

// ---- the failed step's log (Issue 327) ------------------------------------------------------------

mod failure_log;
pub use failure_log::*;

// ---- the loop's side ----------------------------------------------------------------------------

pub struct PrWatch {
    gh: String,
    interval: Duration,
    budget: Duration,
    /// Issue 2383: the base of the wait between reruns of a head GitHub never started.
    infra_wait: Duration,
    /// Issue 1806: the delay and the number of watches again of a head that ended without a result.
    retry_delay: Duration,
    retries: i64,
    pollers: HashMap<i64, Poller>,
    tx: Sender<Finished>,
    rx: Receiver<Finished>,
    /// Results read from the pollers and not written yet, with the time the loop received each:
    /// kept until their transaction commits (a passed one also until its merge state is read).
    queued: Vec<(Finished, Instant)>,
    /// The attempt scouts (Issue 427), by watch: one for each candidate (`scout_candidates`).
    scouts: HashMap<i64, Scout>,
    seen_tx: Sender<Seen>,
    seen_rx: Receiver<Seen>,
    /// Newer attempts seen and not written yet: kept until their transaction commits.
    seen_queued: Vec<Seen>,
    /// The state pollers, by task (Issue 388).
    states: HashMap<String, StatePoller>,
    state_tx: Sender<StateDone>,
    state_rx: Receiver<StateDone>,
    /// State results not written yet: kept until their transaction commits.
    state_queued: Vec<StateDone>,
    /// The open reads of the state pollers (Issue 387).
    merge_tx: Sender<MergeRead>,
    merge_rx: Receiver<MergeRead>,
    /// The newest valid open read, by task.
    merges: HashMap<String, MergeRead>,
    /// The merge class last told to the secretary, by (repository lowercased, number, head).
    told: HashMap<(String, i64, String), String>,
    /// When the loop received the passed CI result of a head, by the same key: a read that began
    /// before it is not that head's state after its CI passed.
    ci_seen: HashMap<(String, i64, String), Instant>,
    /// The first read out of the merge queue with a removal on its timeline, by queue act (its
    /// attempt), with its pull request (Issue 434). Memory only: a restart costs one more read.
    dequeue_seen: HashMap<i64, (String, i64, Instant)>,
    /// The repositories folder (`$MAKIBA_REPOS_DIR`), where the readiness readers run git (Issue
    /// 475).
    repos: PathBuf,
    /// The readiness readers, by task (Issue 475).
    readers: HashMap<String, Reader>,
    /// Each reading with the peers its reader was started for (Issue 631) and, Issue 2394, the
    /// door stamp it was read under.
    ready_tx: Sender<(ReadDone, Vec<super::ready::Peer>, i64)>,
    ready_rx: Receiver<(ReadDone, Vec<super::ready::Peer>, i64)>,
    /// Readings not written yet: kept until their transaction commits.
    ready_queued: Vec<(ReadDone, Vec<super::ready::Peer>, i64)>,
    /// Issue 2394: the door stamp of the reading being decided, which its transaction checks.
    reading_stamp: Option<i64>,
    /// Issue 2394: the door stamp each head's `covered` entry was last seen under, by `told_key`.
    covered_door: HashMap<(String, i64, String), i64>,
    /// The base tip a watching reader last found nothing in, by `told_key`.
    covered: HashMap<(String, i64, String), String>,
    /// The `queue_readiness` `ready` records this process counts (Issue 919).
    counted: ReadyCounted,
    /// When the first failed reading of a head came back, by `told_key`, with the peers it was
    /// read against (Issue 631: other peers start the budget again).
    read_failing: HashMap<(String, i64, String), Failing>,
    /// The membership reads (Issue 476), by repository lowercased: the newest one's start and
    /// thread. Memory only: a restart starts them again on its first pass.
    members: HashMap<String, Member>,
    member_tx: Sender<MemberRead>,
    member_rx: Receiver<MemberRead>,
    /// Membership reads not written yet: kept until their transaction commits.
    member_queued: Vec<MemberRead>,
    /// The next membership read's `seq`.
    member_seq: u64,
    /// The entries ahead each open wait's reads answered gone (`GoneSeen`). Memory only: lost
    /// at a restart, which then costs at most one more membership interval.
    gone_seen: GoneSeen,
    /// Whether each followed pull request's base branch has a merge queue
    /// (`isMergeQueueEnabled` of the membership read, Issue 1589), by repository lowercased and
    /// number; no entry: not known. Memory only: a restart reads it again.
    queue_enabled: HashMap<(String, i64), bool>,
    /// The door the gate is asked through before a landing-driven update (Issue 1611); none: it
    /// is not asked.
    door: Option<Arc<super::door::Door>>,
    /// The heads the gate was asked about for that (queue-ready.md section 17), as `told_key`:
    /// the thread while it runs, `None` once it answered. Memory only: the ledger holds what it
    /// found, and a restart asks again.
    gates: HashMap<(String, i64, String), Option<JoinHandle<()>>>,
    /// Whether a stay queued outside makibad whose entry turns `UNMERGEABLE` is taken out of the
    /// queue too (`MAKIBA_UNMERGEABLE_HAND` is `dequeue`, Issue 575).
    hand: bool,
}

/// The switch of Issue 575 for pull requests queued outside makibad.
pub const HAND_ENV: &str = "MAKIBA_UNMERGEABLE_HAND";

/// One membership read of a repository (Issue 476).
struct Member {
    started: Instant,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Member {
    fn stop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// What a membership read brought back: for each pull request of `repo` it named, GitHub's answer
/// (`number`, `state`, `headRefOid`, `isInMergeQueue`, `mergeQueueEntry`). `mark`: the newest
/// event id when it was started.
struct Membership {
    repo: String,
    mark: i64,
    /// Each pull request with the follow (task and generation) it was read for.
    reads: Vec<(Followed, Value)>,
}

/// A membership read as its thread sends it: the read, and every answer by number, followed or
/// not, for the entries ahead an open wait reads (Issue 575).
struct MemberRead {
    m: Membership,
    waited: Vec<(i64, Value)>,
    /// The order the reads were begun in (one counter per PrWatch): an earlier read has a
    /// smaller one. Marks can be equal across reads; this cannot.
    seq: u64,
}

/// By wait (its record's id), each entry ahead answered gone from the queue, with the `seq` of
/// the earliest read in a row that answered it so (Issue 575): an entry answered `OPEN` out of
/// the queue counts as gone only when an earlier read answered it gone too. Memory only.
type GoneSeen = HashMap<i64, HashMap<i64, u64>>;

/// The `queue_readiness` `ready` records this process counts (Issue 919): one it wrote, or one a
/// reading of this process covered (its watched reading found no landing that counts). A record
/// of a process before is not counted until then: a landing made while makibad was down may have
/// revoked it. Memory only, shared with makibad's own merge request (`AutoMerge::counting`).
#[derive(Debug, Clone, Default)]
pub struct ReadyCounted(Arc<Mutex<HashSet<i64>>>);

impl ReadyCounted {
    /// Whether the `queue_readiness` event `id` is counted.
    pub fn holds(&self, id: i64) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&id)
    }

    fn mark(&self, id: i64) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id);
    }
}

impl PrWatch {
    /// Ask the gate through `door` before a landing-driven update (Issue 1611).
    pub fn judge_through(&mut self, door: Arc<super::door::Door>) {
        self.door = Some(door);
    }

    /// The `ready` records this process counts, as they are marked from now on.
    pub fn counted(&self) -> ReadyCounted {
        self.counted.clone()
    }

    /// Count the newest `queue_readiness` of `repo#pr` at `head` when it is `ready` (Issue 919).
    fn count_ready(&self, w: &StateWriter, repo: &str, pr: i64, head: &str) -> Result<()> {
        if let Some(r) = newest_readiness(w.conn(), repo, pr, head)?
            && r.verdict == "ready"
        {
            self.counted.mark(r.id);
        }
        Ok(())
    }
    /// `$MAKIBA_GH` (default `gh`), `$MAKIBA_PRWATCH_INTERVAL_MS`, `$MAKIBA_PRWATCH_BUDGET_MS`
    /// and the repositories folder as `Places` reads it.
    pub fn from_env() -> PrWatch {
        let (tx, rx) = channel();
        let (state_tx, state_rx) = channel();
        let (merge_tx, merge_rx) = channel();
        let (seen_tx, seen_rx) = channel();
        let (ready_tx, ready_rx) = channel();
        let (member_tx, member_rx) = channel();
        PrWatch {
            repos: super::prepare::repos_from_env(),
            readers: HashMap::new(),
            ready_tx,
            ready_rx,
            ready_queued: Vec::new(),
            reading_stamp: None,
            covered_door: HashMap::new(),
            covered: HashMap::new(),
            counted: ReadyCounted::default(),
            read_failing: HashMap::new(),
            gh: super::gh::program(),
            interval: millis_env("MAKIBA_PRWATCH_INTERVAL_MS", DEFAULT_INTERVAL),
            budget: millis_env("MAKIBA_PRWATCH_BUDGET_MS", DEFAULT_BUDGET),
            infra_wait: millis_env("MAKIBA_PRWATCH_INFRA_WAIT_MS", Duration::from_secs(60)),
            retry_delay: millis_env("MAKIBA_PRWATCH_RETRY_DELAY_MS", DEFAULT_RETRY_DELAY),
            retries: std::env::var("MAKIBA_PRWATCH_RETRIES")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(DEFAULT_RETRIES),
            pollers: HashMap::new(),
            tx,
            rx,
            queued: Vec::new(),
            scouts: HashMap::new(),
            seen_tx,
            seen_rx,
            seen_queued: Vec::new(),
            states: HashMap::new(),
            state_tx,
            state_rx,
            state_queued: Vec::new(),
            merge_tx,
            merge_rx,
            merges: HashMap::new(),
            told: HashMap::new(),
            ci_seen: HashMap::new(),
            dequeue_seen: HashMap::new(),
            members: HashMap::new(),
            member_tx,
            member_rx,
            member_queued: Vec::new(),
            member_seq: 0,
            gone_seen: HashMap::new(),
            queue_enabled: HashMap::new(),
            door: None,
            gates: HashMap::new(),
            hand: std::env::var(HAND_ENV).is_ok_and(|v| v == "dequeue"),
        }
    }

    /// Write what the pollers found, then the newer attempts the scouts saw, end the watches of
    /// merged pull requests, then give every `watching` row a poller of its activation, every
    /// candidate an attempt scout and every followed pull request a state poller.
    pub fn pass(&mut self, w: &StateWriter) -> Result<()> {
        let now = Instant::now();
        while let Ok(d) = self.rx.try_recv() {
            self.queued.push((d, now));
        }
        // A merge, close or reopen is written first: the follows read after it no longer hold an
        // older generation, so an open read queued before it is dropped, not told (Issue 387).
        while let Ok(d) = self.state_rx.try_recv() {
            self.state_queued.push(d);
        }
        for d in std::mem::take(&mut self.state_queued) {
            if let Err(e) = apply_state(w, &d) {
                eprintln!(
                    "makibad: pr watch {}#{}: cannot record its state: {e}",
                    d.f.repo, d.f.pr
                );
                self.state_queued.push(d);
            }
        }
        // A pull request read in the merge queue with no act or stay of it (Issue 476), before
        // the follows are read: its stay makes it read through GraphQL from now on.
        while let Ok(m) = self.member_rx.try_recv() {
            self.member_queued.push(m);
        }
        for m in std::mem::take(&mut self.member_queued) {
            let repo = m.m.repo.to_lowercase();
            for (pr, v) in &m.waited {
                // An answer without the field says nothing: what was known stays.
                if let Some(enabled) = v["isMergeQueueEnabled"].as_bool() {
                    self.queue_enabled.insert((repo.clone(), *pr), enabled);
                }
            }
            if let Err(e) =
                apply_entered(w, &m.m).and_then(|()| apply_waits_seen(w, &m, &mut self.gone_seen))
            {
                eprintln!(
                    "makibad: pr watch {}: cannot record its merge queue entries: {e}",
                    m.m.repo
                );
                self.member_queued.push(m);
            }
        }
        let follows = followed_kept(w)?;
        let mut fresh = Vec::new();
        while let Ok(r) = self.merge_rx.try_recv() {
            // A read held by makibad's merge act (Issue 434: the attempt open, or the read begun
            // before its outcome was recorded) is used for nothing: not cached for the CI notice,
            // not recorded (`pr_read`), not told as a merge state, not read for the queue.
            if follows.contains(&r.f) && !act_holds(w.conn(), &r.f.repo, r.f.pr, r.started_ms)? {
                self.merges.insert(r.f.task.clone(), r.clone());
                fresh.push(r);
            }
        }
        self.merges
            .retain(|task, r| follows.iter().any(|f| &f.task == task && *f == r.f));
        let still = |(repo, pr, _): &(String, i64, String)| {
            follows
                .iter()
                .any(|f| f.pr == *pr && f.repo.eq_ignore_ascii_case(repo))
        };
        self.told.retain(|k, _| still(k));
        self.ci_seen.retain(|k, _| still(k));
        self.queue_enabled.retain(|(repo, pr), _| {
            follows
                .iter()
                .any(|f| f.pr == *pr && f.repo.eq_ignore_ascii_case(repo))
        });
        for (f, received) in std::mem::take(&mut self.queued) {
            let d = &f.done;
            let Some((sentence, class)) = self.merge_of(d, received, &follows) else {
                self.queued.push((f, received));
                continue;
            };
            let unfollowed = matches!(&d.outcome, Outcome::Concluded(s, _) if s.status == "passed")
                && !follows
                    .iter()
                    .any(|o| o.pr == d.pr && o.repo.eq_ignore_ascii_case(&d.repo));
            match record_result_lines(
                w,
                d,
                Some(&sentence),
                f.run_attempts.as_ref(),
                f.lone_test_commit,
                unfollowed,
                f.acceptance_approvable,
                self.retries,
                f.acceptance_lines.as_deref(),
                class.as_deref(),
                f.infra.as_ref(),
                &f.checks,
                &f.failed,
            ) {
                Ok(()) => {
                    if let Some(class) = class {
                        let key = told_key(&d.repo, d.pr, &d.head);
                        self.ci_seen.insert(key.clone(), received);
                        self.told.insert(key, class);
                    }
                    if self.pollers.get(&d.id).is_some_and(|p| p.stamp == d.stamp)
                        && let Some(mut p) = self.pollers.remove(&d.id)
                    {
                        p.stop();
                    }
                }
                Err(e) => {
                    eprintln!("makibad: pr watch {}: cannot record its result: {e}", d.id);
                    self.queued.push((f, received));
                }
            }
        }
        // A newer attempt a scout saw (Issue 427), after the results: one written above may
        // have changed what is a candidate, which `apply_seen` reads again.
        while let Ok(s) = self.seen_rx.try_recv() {
            self.seen_queued.push(s);
        }
        for s in std::mem::take(&mut self.seen_queued) {
            if let Err(e) = apply_seen(w, &s) {
                eprintln!(
                    "makibad: pr watch {}: cannot take up the newer attempt {} of run {}: {e}",
                    s.id, s.run_attempt, s.run_id
                );
                self.seen_queued.push(s);
            }
        }
        // The merge queue (Issue 434): each open read, in order, before the merge state.
        for r in &fresh {
            match apply_queue_with(w, r, &self.dequeue_seen, self.interval, self.hand) {
                Ok(QueueStep::Nothing) => {}
                Ok(QueueStep::Note(attempt)) => {
                    self.dequeue_seen
                        .insert(attempt, (r.f.repo.clone(), r.f.pr, r.started));
                }
                Ok(QueueStep::Clear(attempt) | QueueStep::Ended(attempt)) => {
                    self.dequeue_seen.remove(&attempt);
                }
                Err(e) => eprintln!(
                    "makibad: pr watch {}#{}: cannot record its merge queue: {e}",
                    r.f.repo, r.f.pr
                ),
            }
        }
        let mut gone = Vec::new();
        for (attempt, (repo, pr, _)) in &self.dequeue_seen {
            // The note of a queue act (its attempt), or of a stay makibad did not make (its
            // entry, Issue 476), while that act or stay is the pull request's.
            let kept = match super::door::act_awaiting(w.conn(), repo, *pr)? {
                Some(a) => a.attempt == *attempt && a.queue,
                None => open_stay(w.conn(), repo, *pr)?.is_some_and(|(s, _)| s == *attempt),
            };
            if !kept {
                gone.push(*attempt);
            }
        }
        for attempt in gone {
            self.dequeue_seen.remove(&attempt);
        }
        for r in newest_per_task(fresh) {
            if let Err(e) = record_read(w, &r) {
                eprintln!(
                    "makibad: pr watch {}#{}: cannot record its read: {e}",
                    r.f.repo, r.f.pr
                );
            }
            let key = told_key(&r.f.repo, r.f.pr, &r.head);
            if began_before_ci(&r, self.ci_seen.get(&key)) {
                continue;
            }
            match apply_merge(w, &r, self.told.get(&key)) {
                Ok(Some(class)) => {
                    self.told.insert(key, class);
                }
                Ok(None) => {}
                Err(e) => eprintln!(
                    "makibad: pr watch {}#{}: cannot record its merge state: {e}",
                    r.f.repo, r.f.pr
                ),
            }
        }
        // Queue readiness (Issue 475), on the CI results and merge reads written above.
        if let Err(e) = self.readiness(w) {
            eprintln!("makibad: pr watch: cannot judge queue readiness: {e}");
        }
        end_merged(w)?;
        watch_again(w, self.retry_delay, self.retries)?;
        let rows = w.kept("prwatch: watching", || {
            w.conn()
                .prepare(
                    "SELECT id, repo, pr, head_oid, started_at FROM pr_watches
                     WHERE status = 'watching'",
                )?
                .query_map([], |r| r.try_into())?
                .collect::<rusqlite::Result<Vec<(i64, String, i64, String, String)>>>()
        })?;
        // A poller of a row that is not `watching` any more, or of an earlier activation.
        let ids: Vec<i64> = self.pollers.keys().copied().collect();
        for id in ids {
            let current = rows.iter().find(|r| r.0 == id).map(|r| r.4.as_str());
            if self.pollers.get(&id).map(|p| p.stamp.as_str()) != current
                && let Some(mut p) = self.pollers.remove(&id)
            {
                p.stop();
            }
        }
        for (id, repo, pr, head, stamp) in rows {
            if self.pollers.contains_key(&id) {
                continue;
            }
            let rerun = is_rerun(w, id, &stamp)?;
            // Issue 2339: whether the watch has a task to tell, and whether this head was rerun
            // already because GitHub never started its jobs.
            let (has_task, infra_tries): (bool, i64) = w.conn().query_row(
                "SELECT EXISTS (SELECT 1 FROM pr_watches p JOIN runs r ON r.id = p.run_id
                                 WHERE p.id = ?1),
                        max((SELECT count(*) FROM events WHERE kind = 'ci_infra_rerun'
                                 AND json_valid(payload_json)
                                 AND lower(json_extract(payload_json, '$.repo')) = lower(?2)
                                 AND json_extract(payload_json, '$.pr') = ?3
                                 AND json_extract(payload_json, '$.head_oid') = ?4),
                            -- A stop (also one after a rerun call that reported failure, which
                            -- may have been applied) is final: the bound counts as reached.
                            CASE WHEN EXISTS (SELECT 1 FROM events WHERE kind = 'ci_infra_stop'
                                 AND json_valid(payload_json)
                                 AND lower(json_extract(payload_json, '$.repo')) = lower(?2)
                                 AND json_extract(payload_json, '$.pr') = ?3
                                 AND json_extract(payload_json, '$.head_oid') = ?4)
                                 THEN ?5 ELSE 0 END)",
                params![id, repo, pr, head, poller::MAX_INFRA_RERUNS],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let clone = watched_clone(w.conn(), &self.repos, id)?;
            let cancel = Arc::new(AtomicBool::new(false));
            let handle = {
                let (gh, tx, cancel) = (self.gh.clone(), self.tx.clone(), Arc::clone(&cancel));
                let (interval, budget) = (self.interval, self.budget);
                let infra_wait = self.infra_wait;
                let done = (id, stamp.clone(), repo.clone(), pr, head.clone());
                std::thread::spawn(move || {
                    let (id, stamp, repo, pr, head) = done;
                    let mut seen = Vec::new();
                    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        poll_finished(
                            &gh,
                            &repo,
                            &head,
                            (interval, budget),
                            rerun,
                            &cancel,
                            &mut seen,
                        )
                    }));
                    let (outcome, run_attempts) = match run {
                        Ok(Some(o)) => o,
                        Ok(None) => return,
                        Err(_) => (Outcome::Failed("poller_crashed".into()), None),
                    };
                    // Issue 2339: a failed head whose jobs GitHub never started is rerun here
                    // (once; the loop records it), and carries no log to read.
                    let never = match &outcome {
                        Outcome::Concluded(s, _) if s.status == "failed" && has_task => {
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                never_started(&gh, &repo, &seen, &cancel)
                            }))
                            .unwrap_or(None)
                        }
                        _ => None,
                    };
                    let infra = match never {
                        Some(n) => match infra_end(&gh, &repo, n, infra_tries, infra_wait, &cancel)
                        {
                            Some(i) => Some(i),
                            None => return,
                        },
                        None => None,
                    };
                    // Issue 1948: the acceptance job's lines of a failure not approvable, read
                    // first: the notice's sentence of them takes its room from the excerpt.
                    let acceptance_lines = match &outcome {
                        Outcome::Concluded(s, _) if s.status == "failed" && infra.is_none() => {
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                not_approvable_lines(&gh, &repo, &seen, &cancel)
                            }))
                            .unwrap_or(None)
                        }
                        _ => None,
                    };
                    // The failed jobs' logs, read here and never on the loop's thread (Issue 327).
                    let excerpt = match &outcome {
                        Outcome::Concluded(s, _) if s.status == "failed" && infra.is_none() => {
                            let read =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    match acceptance_lines.as_deref() {
                                        None => failure_excerpt(&gh, &repo, &seen, &cancel),
                                        Some(l) => failure_excerpt_within(
                                            &gh,
                                            &repo,
                                            &seen,
                                            &cancel,
                                            EXCERPT_CHARS.saturating_sub(
                                                acceptance_sentence(l).chars().count(),
                                            ),
                                        ),
                                    }
                                }));
                            match read {
                                Ok(Some(text)) => Some(text),
                                Ok(None) => return,
                                Err(_) => None,
                            }
                        }
                        _ => None,
                    };
                    // Git is read here, never on the loop's thread (Issue 1564).
                    // Of a failed result, for the go-on; of a passed one, so that its notice is not
                    // held (Issue 1989): its test did not fail first.
                    let lone_test_commit = matches!(
                        &outcome,
                        Outcome::Concluded(s, _) if s.status == "failed" || s.status == "passed"
                    ) && clone.as_ref().is_some_and(|(dir, branch)| {
                        std::panic::catch_unwind(|| lone_test_commit(dir, branch, &head))
                            .unwrap_or(false)
                    });
                    let acceptance_approvable = matches!(
                        &outcome,
                        Outcome::Concluded(s, _) if s.status == "failed"
                    ) && infra.is_none()
                        && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            only_approvable_acceptance(&gh, &repo, &seen, &cancel)
                        }))
                        .unwrap_or(false);
                    // Issue 2329: the checks a passed test commit alone was concluded on.
                    let checks = match &outcome {
                        Outcome::Concluded(s, _) if s.status == "passed" && lone_test_commit => {
                            check_names(&seen)
                        }
                        _ => Vec::new(),
                    };
                    // Issue 2566: which checks failed, and whether GitHub requires each.
                    let failed = match &outcome {
                        Outcome::Concluded(s, _) if s.status == "failed" => {
                            match failed_checks(&gh, &repo, pr, &head, &seen, &cancel) {
                                Some(f) => f,
                                None => return,
                            }
                        }
                        _ => Value::Null,
                    };
                    let _ = tx.send(Finished {
                        done: Done {
                            id,
                            stamp,
                            repo,
                            pr,
                            head,
                            outcome,
                            excerpt,
                        },
                        run_attempts,
                        lone_test_commit,
                        acceptance_approvable,
                        acceptance_lines,
                        infra,
                        checks,
                        failed,
                    });
                })
            };
            self.pollers.insert(
                id,
                Poller {
                    stamp,
                    cancel,
                    handle: Some(handle),
                },
            );
        }
        // Read once after the pass's last write (`end_merged`): the scouts, the state pollers
        // and the membership read write nothing, so they share it (Issue 1203).
        let (follows, scouted) = scouted_kept(w)?;
        self.scouts(w, scouted)?;
        self.state_pollers(w, &follows)?;
        self.memberships(w, &follows)
    }

    /// The membership read (Issue 476): per repository, at most once per interval, one GraphQL
    /// call asks whether each followed open pull request with no act awaiting its landing and no
    /// open stay (`Followed::act` false) is in the merge queue. A pull request followed with an
    /// act or a stay is read by its own state poller, which alone decides its leaving.
    fn memberships(&mut self, w: &StateWriter, follows: &[Followed]) -> Result<()> {
        let mut groups: Vec<(String, String, Vec<Followed>, Vec<i64>)> = Vec::new();
        for f in follows.iter().cloned() {
            if f.closed || f.act {
                continue;
            }
            let key = f.repo.to_lowercase();
            match groups.iter_mut().find(|g| g.0 == key) {
                Some(g) if !g.2.iter().any(|o| o.pr == f.pr) => g.2.push(f),
                Some(_) => {}
                None => groups.push((key, f.repo.clone(), vec![f], Vec::new())),
            }
        }
        // The entries ahead of each open wait (Issue 575), followed or not, in the same read.
        for wait in open_waits_of(w.conn(), follows.to_vec())? {
            let key = wait.f.repo.to_lowercase();
            let at = match groups.iter().position(|g| g.0 == key) {
                Some(i) => i,
                None => {
                    groups.push((key, wait.f.repo.clone(), Vec::new(), Vec::new()));
                    groups.len() - 1
                }
            };
            let g = &mut groups[at];
            // The pull request itself too: its wait ends only on a read of its own base.
            if !g.3.contains(&wait.f.pr) {
                g.3.push(wait.f.pr);
            }
            for n in wait.waits_for {
                if !g.3.contains(&n) {
                    g.3.push(n);
                }
            }
        }
        for m in self.members.values_mut() {
            if m.handle.as_ref().is_some_and(JoinHandle::is_finished) {
                m.stop();
            }
        }
        let interval = self.interval;
        self.members
            .retain(|_, m| m.handle.is_some() || m.started.elapsed() < interval);
        if groups.iter().all(|g| self.members.contains_key(&g.0)) {
            return Ok(());
        }
        let mark: i64 = w
            .conn()
            .query_row("SELECT coalesce(max(id), 0) FROM events", [], |r| r.get(0))?;
        for (key, repo, follows, ahead) in groups {
            if self.members.contains_key(&key) {
                continue;
            }
            self.member_seq += 1;
            let seq = self.member_seq;
            let cancel = Arc::new(AtomicBool::new(false));
            let handle = {
                let (gh, tx, cancel) =
                    (self.gh.clone(), self.member_tx.clone(), Arc::clone(&cancel));
                std::thread::spawn(move || {
                    let mut prs: Vec<i64> = follows.iter().map(|f| f.pr).collect();
                    for n in ahead {
                        if !prs.contains(&n) {
                            prs.push(n);
                        }
                    }
                    let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        read_membership(&gh, &repo, &prs, &cancel)
                    }));
                    if let Ok(Some(answers)) = read {
                        let reads = answers
                            .iter()
                            .filter_map(|(pr, v)| {
                                Some((follows.iter().find(|f| f.pr == *pr)?.clone(), v.clone()))
                            })
                            .collect();
                        let _ = tx.send(MemberRead {
                            m: Membership { repo, mark, reads },
                            waited: answers,
                            seq,
                        });
                    }
                })
            };
            self.members.insert(
                key,
                Member {
                    started: Instant::now(),
                    cancel,
                    handle: Some(handle),
                },
            );
        }
        Ok(())
    }

    /// Every candidate in `now` (`scouted_kept`) has one attempt scout of its `finished_at`: one of
    /// a row no longer a candidate, or of another `finished_at`, is stopped, and so is one that has
    /// ended with nothing of it queued (it crashed, or what it saw was dropped); the missing ones
    /// are started, each with the baseline read from the ledger now.
    fn scouts(&mut self, w: &StateWriter, now: Vec<Candidate>) -> Result<()> {
        // What a scout sent since the pass read the channel is its; written on the next pass.
        while let Ok(s) = self.seen_rx.try_recv() {
            self.seen_queued.push(s);
        }
        let ids: Vec<i64> = self.scouts.keys().copied().collect();
        for id in ids {
            let keep = self.scouts.get(&id).is_some_and(|s| {
                now.iter()
                    .any(|c| c.id == id && c.finished_at == s.finished_at)
                    && (!s.handle.as_ref().is_none_or(JoinHandle::is_finished)
                        || self.seen_queued.iter().any(|q| q.id == id))
            });
            if !keep && let Some(mut s) = self.scouts.remove(&id) {
                s.stop();
            }
        }
        for c in now {
            if self.scouts.contains_key(&c.id) {
                continue;
            }
            let consumed = consumed_attempts(w.conn(), &c.repo, c.pr, &c.head)?;
            let cancel = Arc::new(AtomicBool::new(false));
            let handle = {
                let (prog, tx) = (self.gh.clone(), self.seen_tx.clone());
                let (interval, c, cancel) = (self.interval, c.clone(), Arc::clone(&cancel));
                std::thread::spawn(move || {
                    let seen = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        scout(&prog, &c, &consumed, interval, &cancel)
                    }));
                    if let Ok(Some(seen)) = seen {
                        let _ = tx.send(seen);
                    }
                })
            };
            self.scouts.insert(
                c.id,
                Scout {
                    finished_at: c.finished_at,
                    cancel,
                    handle: Some(handle),
                },
            );
        }
        Ok(())
    }

    /// The merge sentence of a result, once it can be written, and the class it tells (none for a
    /// pull request not followed). `None`: a passed result still waits for a read of its head
    /// made after it was received, for at most three intervals. Any other result has no sentence.
    fn merge_of(
        &self,
        d: &Done,
        received: Instant,
        follows: &[Followed],
    ) -> Option<(String, Option<String>)> {
        if !matches!(&d.outcome, Outcome::Concluded(s, _) if s.status == "passed") {
            return Some((String::new(), None));
        }
        let Some(f) = follows
            .iter()
            .find(|f| f.pr == d.pr && f.repo.eq_ignore_ascii_case(&d.repo))
        else {
            return Some((merge_sentence(MergeSeen::NotFollowed, &d.repo, d.pr), None));
        };
        let read = self
            .merges
            .get(&f.task)
            .filter(|r| r.head.eq_ignore_ascii_case(&d.head) && r.started >= received && r.f == *f);
        let known = read.filter(|r| merge_class(&r.status, r.draft) != "unknown");
        let read = match known {
            Some(r) => Some(r),
            None if received.elapsed() >= self.interval * 3 => read,
            None => return None,
        };
        Some(match read {
            Some(r) => (
                merge_sentence(MergeSeen::Read(&r.status, r.draft), &d.repo, d.pr),
                Some(merge_class(&r.status, r.draft)),
            ),
            None => (
                merge_sentence(MergeSeen::NotRead, &d.repo, d.pr),
                Some("unknown".to_string()),
            ),
        })
    }

    /// Every followed pull request has one state poller of its generation: one of a task no longer
    /// followed, of another key, or that has ended (its result sent, or crashed) is stopped, and
    /// the missing ones are started, each with the project's clone it fetches a landing into
    /// (`clone_of`, Issue 1220).
    fn state_pollers(&mut self, w: &StateWriter, follows: &[Followed]) -> Result<()> {
        let now = follows.to_vec();
        let tasks: Vec<String> = self.states.keys().cloned().collect();
        for task in tasks {
            let keep = self.states.get(&task).is_some_and(|p| {
                !p.handle.as_ref().is_none_or(JoinHandle::is_finished) && now.contains(&p.key)
            });
            if !keep && let Some(mut p) = self.states.remove(&task) {
                p.stop();
            }
        }
        for f in now {
            if self.states.contains_key(&f.task) {
                continue;
            }
            let clone = clone_of(w.conn(), &self.repos, &f)?;
            let cancel = Arc::new(AtomicBool::new(false));
            let handle = {
                let (gh, tx, cancel) =
                    (self.gh.clone(), self.state_tx.clone(), Arc::clone(&cancel));
                let (interval, f, merge_tx) = (self.interval, f.clone(), self.merge_tx.clone());
                std::thread::spawn(move || {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        poll_state(&gh, &f, clone.as_ref(), interval, &cancel, &tx, &merge_tx)
                    }));
                })
            };
            self.states.insert(
                f.task.clone(),
                StatePoller {
                    key: f,
                    cancel,
                    handle: Some(handle),
                },
            );
        }
        Ok(())
    }
}

impl Drop for PrWatch {
    /// Every poller is told to stop, its `gh` child is killed and its thread is joined.
    fn drop(&mut self) {
        for p in self.pollers.values() {
            p.cancel.store(true, Ordering::SeqCst);
        }
        for p in self.states.values() {
            p.cancel.store(true, Ordering::SeqCst);
        }
        for s in self.scouts.values() {
            s.cancel.store(true, Ordering::SeqCst);
        }
        for r in self.readers.values() {
            r.cancel.store(true, Ordering::SeqCst);
        }
        for r in self.readers.values_mut() {
            if let Some(h) = r.handle.take() {
                let _ = h.join();
            }
        }
        for p in self.pollers.values_mut() {
            p.stop();
        }
        for m in self.members.values() {
            m.cancel.store(true, Ordering::SeqCst);
        }
        for m in self.members.values_mut() {
            m.stop();
        }
        for p in self.states.values_mut() {
            p.stop();
        }
        for s in self.scouts.values_mut() {
            s.stop();
        }
    }
}

mod result;
pub use result::*;

// ---- the pull request's state (Issue 388) --------------------------------------------------------

mod state;
pub(super) use state::*;

// ---- the merge state (Issue 387) ---------------------------------------------------------------

mod merge_state;
use merge_state::*;

/// What `apply_queue` did with an open read, for the notes of `PrWatch::dequeue_seen`.
#[derive(Debug, PartialEq, Eq)]
enum QueueStep {
    Nothing,
    /// The read shows the entry, or no removal: the note of the attempt goes.
    Clear(i64),
    /// A first read out of the queue with a removal on its timeline: noted.
    Note(i64),
    /// The queue act ended (`merge_dequeued`).
    Ended(i64),
}

/// An open read of a pull request whose queue act awaits its landing (Issue 434), in one
/// transaction: a read `act_holds` drops does nothing; a read at another head than the act's ends
/// it (`head moved`); a read out of the queue at its head whose newest queue item on the timeline
/// after the attempt is a removal ends it (`left the queue`) only when the note of that attempt in
/// `notes`, the start of such a read before it, is at least `interval` earlier (claim 6 of
/// merge-act.md section 10 is [unverified]: a pull request leaving the queue to land may be read
/// so for a moment). A read out of the queue with no such removal never ends it: the act stays
/// followed, and its landing is read.
///
/// Issue 575 (docs/design/queue-unmergeable.md): a read in the queue at the act's head whose entry
/// is `UNMERGEABLE` asks the merge pass to take it out (`request_dequeue`); while that request is
/// open, a read out of the queue does not end the act as `left the queue` (the dequeue's outcome
/// does). A stay queued outside makibad is asked for only when `hand` (`MAKIBA_UNMERGEABLE_HAND`
/// is `dequeue`).
fn apply_queue_with(
    w: &StateWriter,
    r: &MergeRead,
    notes: &HashMap<i64, (String, i64, Instant)>,
    interval: Duration,
    hand: bool,
) -> Result<QueueStep> {
    w.transaction(|w| {
        let (task, repo, pr) = (r.f.task.as_str(), r.f.repo.as_str(), r.f.pr);
        let Some(a) = super::door::act_awaiting(w.conn(), repo, pr)? else {
            return stay_queue(w, r, notes, interval, hand);
        };
        if !a.queue || act_holds(w.conn(), repo, pr, r.started_ms)? {
            return Ok(QueueStep::Nothing);
        }
        if !r.head.is_empty() && !r.head.eq_ignore_ascii_case(&a.head) {
            super::door::merge_dequeued(w, task, repo, pr, &a, "head moved")?;
            return Ok(QueueStep::Ended(a.attempt));
        }
        let key = DequeueKey::Act(a.attempt);
        match r.queued {
            Some(true) => {
                request_dequeue(w, r, &a.head, key)?;
                Ok(QueueStep::Clear(a.attempt))
            }
            Some(false) if dequeue_open(w.conn(), key)? => Ok(QueueStep::Nothing),
            Some(false) => {
                // Evidence of leaving the queue: the newest queue item in the window (the
                // timeline lists them oldest first) is a removal; one followed by another
                // addition is not, since the pull request was queued again.
                let removed = match (boundary_of(w.conn(), a.attempt)?, &r.timeline) {
                    (Some(b), Some(items)) => items
                        .iter()
                        .rfind(|(_, t)| *t >= b)
                        .is_some_and(|(added, _)| !added),
                    _ => false,
                };
                if !removed {
                    return Ok(QueueStep::Clear(a.attempt));
                }
                // The note of this attempt only: one an earlier act of the pull request left
                // never counts for a later one.
                match notes.get(&a.attempt).map(|n| n.2) {
                    Some(t) if r.started >= t + interval => {
                        super::door::merge_dequeued_with(
                            w,
                            task,
                            repo,
                            pr,
                            &a.head,
                            Some(a.attempt),
                            "left the queue",
                            r.removal_reason.as_deref(),
                        )?;
                        Ok(QueueStep::Ended(a.attempt))
                    }
                    Some(_) => Ok(QueueStep::Nothing),
                    None => Ok(QueueStep::Note(a.attempt)),
                }
            }
            None => Ok(QueueStep::Nothing),
        }
    })
}

// ---- an UNMERGEABLE queue entry (Issue 575) ----------------------------------------------------

mod unmergeable;
pub(super) use unmergeable::*;

// ---- queue readiness (Issue 475, docs/design/queue-ready.md) ------------------------------------

mod readiness;
pub(super) use readiness::*;

/// A followed pull request whose head is judged for the queue (queue-ready.md section 3.1).
#[derive(Debug, Clone)]
struct ReadyCand {
    f: Followed,
    head: String,
    /// The project's default branch.
    base: String,
    branch: String,
    /// The project's repository.
    dir: PathBuf,
    has_worktree: bool,
    /// When the head's newest `queue_readiness` is `ready` (watched): its base tip.
    ready: Option<Option<String>>,
    /// When the head's newest `queue_readiness` is `hold` (held, Issue 573): that hold.
    held: Option<Held>,
    /// The followed pull requests before it in the queue's order (Issue 573,
    /// docs/design/queue-overlap.md section 3.2), by number.
    peers: Vec<super::ready::Peer>,
    /// A hand-merge request for the head waits for the person (Issue 1589).
    hand: bool,
    /// Issue 2394: the lists the person set at the door for the project, and `Door::stamp` (the id
    /// of the newest `config_set` of them). A `ready` record older than the stamp covers no base
    /// tip, and a reader started before the stamp changed is read again.
    door: super::design_approval::Door,
    door_stamp: i64,
}

mod ready_read;
use ready_read::*;

// ---- `makiba pr` -------------------------------------------------------------------------------

mod register;
pub use register::*;

// ---- the attempt scout (Issue 427) -------------------------------------------------------------

mod attempt_scout;
use attempt_scout::*;

#[cfg(test)]
mod tests;
