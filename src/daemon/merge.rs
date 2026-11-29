//! makibad's merge act (Issue 431, docs/design/merge-act.md section 4). The door's verb `merge`
//! commits each attempt (`merge_attempted`) with the gate's allowance before anything is sent;
//! this pass is the only writer of the attempts' outcomes. It neither judges nor watches.
//!
//! Each tick, every open attempt (one no outcome event names) without a thread gets one, as
//! `push.rs` gives a job one: the thread runs gh outside any transaction and touches no database,
//! and its outcome comes back on a channel and is written on the loop's thread, with the command's
//! end and one notice to the secretary, in one transaction; a write that fails is tried again on
//! the next tick. Unlike a push, an attempt is never sent twice:
//!
//! - An attempt of this start (`boot`) not yet started is **run** once: the pull request is read
//!   (one GraphQL query); then the REST landing bound to the head (`sha`), or on a branch that
//!   requires the merge queue the `enqueuePullRequest` mutation bound to it (`expectedHeadOid`).
//!   A readable success is `merge_done` or `merge_enqueued`; a definitive rejection is
//!   `merge_failed`; anything else is read again and recorded `merge_unknown` with what GitHub
//!   shows, never `merge_done`.
//! - Every other open attempt (one of an earlier start, or one whose run could not read the pull
//!   request after sending) is only **read**, and recorded `merge_unknown` with the actor unknown.
//!   A read that fails writes nothing and is tried again on a later tick, for up to 300 s from its
//!   first failure in this process; then the outcome is `unreadable`.
//!
//! The dequeue of an `UNMERGEABLE` queue entry (Issue 575, docs/design/queue-unmergeable.md) has the
//! same rule: each `queue_dequeue_requested` the PR watch wrote is run once by the start that wrote
//! it (read; send `dequeuePullRequest` only while GitHub shows the same entry `UNMERGEABLE` at the
//! request's head, after reading the whole queue of its base for the entries ahead), and only read
//! by any other start; its outcome is one `queue_dequeue_ended`, with `merge_dequeued` (`why`
//! `unmergeable`) and the PR watch's wait for a dequeue that took effect while the act or stay is
//! still the pull request's.
//!
//! `boot` is drawn once per process: a restart draws a new one, so every attempt an earlier start
//! left open is read, never sent. The claims about GitHub this relies on (merge-act.md section 10,
//! 1-4) are [unverified] until the first real landing.
//!
//! The owner's lift (Issue 682, merge-act.md section 13) is an attempt whose `merge_attempted`
//! carries `lift`: the snapshot of the branch's required checks the person approved, committed
//! before anything is written. Its one thread reads the pull request, that snapshot and the merge
//! queue (empty), takes the check off and reads it back, lands bound to the head, puts the snapshot
//! back only over the list it set and reads it back (at most three writes), and reads the queue
//! again; the landing's outcome and `merge_lift_ended` are written in one transaction. While a lift
//! of a repository has not ended, or ended without its check back (then a pending question asks the
//! person, and the list is read again every minute until it requires the check: `merge_lift_restored`),
//! no other attempt of that repository runs. `stop` lets a running lift put its checks back before
//! makibad exits; a lift an earlier start left open is put back first, then only read.

use super::door::{self, Awaiting, MERGE_OUTCOMES};
use super::gh::{self, GhError};
use super::prwatch;
use crate::db::Result;
use crate::db::writer::{NewEvent, StateWriter};
use crate::spec::AGENT_SECRETARY;
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// Each gh call of the act is ended after this (gh.rs's own bound).
const CALL_TIMEOUT: Duration = Duration::from_secs(120);
/// How long a read that fails is tried again before the outcome is `unreadable` (the PR watch's
/// budget, merge-act.md section 4.4).
const READ_BUDGET: Duration = Duration::from_secs(300);
/// The wait between two reads of an attempt that could not be read.
const READ_AGAIN: Duration = Duration::from_secs(5);
/// The most of gh's stderr a `merge_failed` keeps.
const KEPT_STDERR: usize = 2048;

/// REST statuses that say the landing was not carried out (merge-act.md 4.2, step 4).
const DEFINITIVE_REST: [u16; 5] = [403, 404, 405, 409, 422];
/// GraphQL error types that, with no data for the mutation, say the enqueue was not carried out.
const DEFINITIVE_GRAPHQL: [&str; 3] = ["UNPROCESSABLE", "FORBIDDEN", "NOT_FOUND"];

/// The read of the act: the pull request's node id, state, head, queue and landing.
const READ_QUERY: &str = "query($owner:String!,$name:String!,$number:Int!){repository(owner:$owner,name:$name){pullRequest(number:$number){id state headRefOid baseRefName isMergeQueueEnabled isInMergeQueue mergeQueueEntry{id state position} mergeCommit{oid} mergedAt}}}";
/// The enqueue, bound to the judged head.
const ENQUEUE_MUTATION: &str = "mutation($id:ID!,$head:GitObjectID!){enqueuePullRequest(input:{pullRequestId:$id,expectedHeadOid:$head}){mergeQueueEntry{id state position}}}";

/// This process's start: 128 random bits, hex, drawn once. The door writes it into each attempt.
pub fn boot() -> &'static str {
    static BOOT: OnceLock<String> = OnceLock::new();
    BOOT.get_or_init(|| {
        let mut bytes = [0u8; 16];
        let read = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes));
        if read.is_err() {
            // Never the same as an earlier start's: the time and the process id.
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            let seed = format!("{}-{}", now.as_nanos(), std::process::id());
            return door::sha256_hex(&seed)[..32].to_string();
        }
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    })
}

/// One `merge_attempted`, as the door wrote it.
#[derive(Debug, Clone)]
struct Attempt {
    id: i64,
    repo: String,
    pr: i64,
    head: String,
    method: String,
    command: Option<i64>,
    task: Option<String>,
    boot: String,
    /// Issue 682: the owner's lift the person approved (`check`, `branch`, `before`, ...).
    lift: Option<Value>,
    pending_id: Option<i64>,
}

/// What a thread found.
#[derive(Debug, Clone)]
enum Outcome {
    Done {
        merge_commit: Value,
        answer: Value,
    },
    Enqueued {
        entry: Value,
    },
    Failed {
        sent: bool,
        exit: Option<i32>,
        http_status: Option<u16>,
        stderr: String,
        state: Value,
        why: String,
    },
    Unknown {
        observed: &'static str,
        state: Value,
        why: String,
    },
    /// The pull request could not be read: nothing is written yet. `act`: why a run that sent
    /// cannot tell its outcome.
    NoRead {
        act: Option<String>,
        read: String,
    },
    /// Issue 682: a lift's act, its landing's outcome and what `merge_lift_ended` records.
    Lifted {
        merge: Box<Outcome>,
        end: Value,
    },
}

/// The pull request as the act reads it.
#[derive(Debug, Clone)]
struct PrRead {
    raw: Value,
    node: String,
    state: String,
    head: String,
    queue_required: Option<bool>,
    queued: bool,
}

pub struct Merge {
    /// The attempts this process ran (or began to run): never run again.
    started: HashSet<i64>,
    running: HashSet<i64>,
    /// The pull requests (`repo` lowercased, `pr`) with a thread.
    busy: HashSet<(String, i64)>,
    first_unreadable: HashMap<i64, Instant>,
    next_read: HashMap<i64, Instant>,
    /// Why a run that sent cannot tell its outcome, kept for its later reads.
    why: HashMap<i64, String>,
    tx: Sender<(Attempt, Outcome)>,
    rx: Receiver<(Attempt, Outcome)>,
    /// The dequeue requests (Issue 575).
    dq: Dequeues,
    dq_tx: Sender<(Request, DqOutcome)>,
    dq_rx: Receiver<(Request, DqOutcome)>,
    /// Issue 682: set by `stop`; every lift thread reads it between its steps.
    stopping: Arc<AtomicBool>,
    /// The lift attempts with a thread.
    lifting: HashSet<i64>,
    /// The lifts that ended without the check back (`merge_lift_ended` `restored` false), read
    /// again: those with a thread, and when the next read may start.
    rechecking: HashSet<i64>,
    next_recheck: HashMap<i64, Instant>,
    rs_tx: Sender<(Unrestored, Option<Value>)>,
    rs_rx: Receiver<(Unrestored, Option<Value>)>,
}

impl Default for Merge {
    fn default() -> Self {
        Self::new()
    }
}

impl Merge {
    pub fn new() -> Merge {
        let (tx, rx) = channel();
        let (dq_tx, dq_rx) = channel();
        let (rs_tx, rs_rx) = channel();
        Merge {
            stopping: Arc::new(AtomicBool::new(false)),
            lifting: HashSet::new(),
            rechecking: HashSet::new(),
            next_recheck: HashMap::new(),
            rs_tx,
            rs_rx,
            dq: Dequeues::default(),
            dq_tx,
            dq_rx,
            started: HashSet::new(),
            running: HashSet::new(),
            busy: HashSet::new(),
            first_unreadable: HashMap::new(),
            next_read: HashMap::new(),
            why: HashMap::new(),
            tx,
            rx,
        }
    }

    fn release(&mut self, a: &Attempt) {
        self.running.remove(&a.id);
        self.lifting.remove(&a.id);
        self.busy.remove(&(a.repo.to_lowercase(), a.pr));
    }

    /// Issue 682: makibad stops. Every lift thread is told to stop (one not yet at its landing
    /// sends none; each puts the required checks back), and their records are written as they
    /// come, for at most `stop_wait()`. A record that cannot be written ends nothing: the wait goes
    /// on until every lift thread has reported, and such a record is tried again meanwhile and for
    /// `STOP_GRACE` after the last report. A lift still running at the deadline is put back by the
    /// next start; so is a record still not written (its thread has put the checks back).
    pub fn stop(&mut self, w: &StateWriter) {
        self.stopping.store(true, Ordering::SeqCst);
        self.stop_until(w, Instant::now() + stop_wait());
    }

    fn stop_until(&mut self, w: &StateWriter, until: Instant) {
        // The lift threads that have reported, written or not.
        let mut reported: HashSet<i64> = HashSet::new();
        let mut grace: Option<Instant> = None;
        while !self.lifting.is_empty() && Instant::now() < until {
            if self.lifting.iter().all(|id| reported.contains(id)) {
                let end = *grace.get_or_insert_with(|| Instant::now() + STOP_GRACE);
                if Instant::now() >= end {
                    break;
                }
            }
            match self.rx.recv_timeout(Duration::from_millis(50)) {
                Ok((a, o)) => {
                    reported.insert(a.id);
                    if !self.take(w, a, o) {
                        // `take` sent it back to the channel: tried again shortly.
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => break,
            }
        }
        if !self.lifting.is_empty() {
            eprintln!(
                "makibad: merge: lift attempt(s) {:?} did not end before the stop; the next start puts their required checks back",
                self.lifting
            );
        }
    }

    /// Write one thread's finding; false when it could not be written (tried again later).
    fn take(&mut self, w: &StateWriter, a: Attempt, o: Outcome) -> bool {
        let o = match o {
            Outcome::NoRead { act, read } => {
                if let Some(act) = act {
                    self.why.entry(a.id).or_insert(act);
                }
                let first = *self
                    .first_unreadable
                    .entry(a.id)
                    .or_insert_with(Instant::now);
                if first.elapsed() < READ_BUDGET {
                    self.next_read.insert(a.id, Instant::now() + READ_AGAIN);
                    self.release(&a);
                    return true;
                }
                Outcome::Unknown {
                    observed: "unreadable",
                    state: Value::Null,
                    why: format!(
                        "{}; the pull request could not be read for {} s ({read})",
                        self.why_of(&a),
                        READ_BUDGET.as_secs()
                    ),
                }
            }
            o => o,
        };
        match finish(w, &a, &o) {
            Ok(()) => {
                self.release(&a);
                self.first_unreadable.remove(&a.id);
                self.next_read.remove(&a.id);
                self.why.remove(&a.id);
                true
            }
            Err(e) => {
                eprintln!(
                    "makibad: merge attempt {}: cannot record its outcome: {e}",
                    a.id
                );
                // Tried again on the next tick.
                let _ = self.tx.send((a, o));
                false
            }
        }
    }

    /// Write what the threads found, then give every open attempt without a thread one.
    pub fn pass(&mut self, w: &StateWriter) -> Result<()> {
        while let Ok((a, o)) = self.rx.try_recv() {
            if !self.take(w, a, o) {
                break;
            }
        }
        self.rechecks(w)?;
        // Issue 682: no attempt of a repository runs while a lift of it holds, but the lift.
        let held = lift_holds(w.conn())?;
        for a in open_attempts(w)? {
            let pair = (a.repo.to_lowercase(), a.pr);
            if self.running.contains(&a.id)
                || self.busy.contains(&pair)
                || (a.lift.is_none() && held.contains(&pair.0))
                || self
                    .next_read
                    .get(&a.id)
                    .is_some_and(|t| Instant::now() < *t)
            {
                continue;
            }
            let run = a.boot == boot() && !self.started.contains(&a.id);
            if run {
                self.started.insert(a.id);
            }
            let why = self.why_of(&a);
            self.running.insert(a.id);
            self.busy.insert(pair);
            let (tx, program) = (self.tx.clone(), gh::program());
            if a.lift.is_some() {
                self.lifting.insert(a.id);
                let stopping = Arc::clone(&self.stopping);
                std::thread::spawn(move || {
                    let o = if run {
                        lift_act(&program, &a, &stopping)
                    } else {
                        lift_reconcile(&program, &a)
                    };
                    let _ = tx.send((a, o));
                });
                continue;
            }
            std::thread::spawn(move || {
                let o = if run {
                    act(&program, &a)
                } else {
                    reconcile(&program, &a, why)
                };
                let _ = tx.send((a, o));
            });
        }
        self.dequeues(w)
    }

    /// Issue 682: the lifts that ended without the check back are read again, at most once per
    /// `recheck_every()`: the snapshot without the check is put back as it was; a list that
    /// requires the check again ends the hold (`merge_lift_restored`); any other list waits for
    /// the person.
    fn rechecks(&mut self, w: &StateWriter) -> Result<()> {
        while let Ok((u, after)) = self.rs_rx.try_recv() {
            self.rechecking.remove(&u.attempt);
            self.next_recheck
                .insert(u.attempt, Instant::now() + recheck_every());
            if let Some(after) = after
                && let Err(e) = lift_restored(w, &u, &after)
            {
                eprintln!(
                    "makibad: merge: lift {}: cannot record that its checks are back: {e}",
                    u.attempt
                );
            }
        }
        for u in unrestored(w.conn())? {
            // The restore has just tried its writes: the first read again waits a whole interval.
            let next = *self
                .next_recheck
                .entry(u.attempt)
                .or_insert_with(|| Instant::now() + recheck_every());
            if self.rechecking.contains(&u.attempt) || Instant::now() < next {
                continue;
            }
            self.rechecking.insert(u.attempt);
            let (tx, program) = (self.rs_tx.clone(), gh::program());
            std::thread::spawn(move || {
                let after = recheck(&program, &u);
                let _ = tx.send((u, after));
            });
        }
        Ok(())
    }

    /// Why an attempt read only cannot be sent, or why its run cannot tell its outcome.
    fn why_of(&self, a: &Attempt) -> String {
        self.why.get(&a.id).cloned().unwrap_or_else(|| {
            if a.boot == boot() {
                "makibad cannot read the answer of its call".into()
            } else {
                "makibad started again with this attempt open; it is read, never sent again".into()
            }
        })
    }
}

/// The attempts no outcome names, oldest first.
fn open_attempts(w: &StateWriter) -> Result<Vec<Attempt>> {
    let mut st = w.conn().prepare(&format!(
        "SELECT e.id, e.payload_json FROM events e WHERE e.kind = 'merge_attempted'
           AND NOT EXISTS (SELECT 1 FROM events o WHERE o.kind IN ({MERGE_OUTCOMES})
                           AND json_extract(o.payload_json, '$.attempt') = e.id)
         ORDER BY e.id"
    ))?;
    let rows = st.query_map([], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, text) = row?;
        let v: Value = text
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
        let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        out.push(Attempt {
            id,
            repo: s("repo"),
            pr: v["pr"].as_i64().unwrap_or_default(),
            head: s("head"),
            method: s("method"),
            command: v["command"].as_i64(),
            task: v["task_id"].as_str().map(String::from),
            boot: s("boot"),
            lift: Some(v["lift"].clone()).filter(Value::is_object),
            pending_id: v["pending_id"].as_i64(),
        });
    }
    Ok(out)
}

/// One gh call, bounded: its stdout, or what its failure said.
fn call(program: &str, args: &[&str]) -> std::result::Result<String, GhError> {
    let never = AtomicBool::new(false);
    gh::run_bounded(program, args, None, &never, CALL_TIMEOUT, "gh")
        .map(|out| String::from_utf8_lossy(&out).into_owned())
}

fn gh_why(e: &GhError) -> String {
    match e {
        GhError::Missing => "no gh program".into(),
        GhError::Cancelled => "the call was cancelled".into(),
        GhError::Failed(f) => f.message.clone(),
    }
}

/// The act's read of the pull request.
fn read(program: &str, a: &Attempt) -> std::result::Result<PrRead, String> {
    let (owner, name) = a.repo.split_once('/').unwrap_or((&a.repo, ""));
    let out = call(
        program,
        &[
            "api",
            "graphql",
            "-f",
            &format!("query={READ_QUERY}"),
            "-f",
            &format!("owner={owner}"),
            "-f",
            &format!("name={name}"),
            "-F",
            &format!("number={}", a.pr),
        ],
    )
    .map_err(|e| gh_why(&e))?;
    let v: Value =
        serde_json::from_str(out.trim()).map_err(|e| format!("the read answered no JSON: {e}"))?;
    let p = &v["data"]["repository"]["pullRequest"];
    let text = |k: &str| p[k].as_str().map(String::from);
    let (Some(node), Some(state), Some(head)) = (text("id"), text("state"), text("headRefOid"))
    else {
        return Err(format!("the read answered {v}"));
    };
    if !["OPEN", "CLOSED", "MERGED"].contains(&state.as_str()) {
        return Err(format!("the read answered the state {state:?}"));
    }
    Ok(PrRead {
        raw: p.clone(),
        node,
        state,
        head,
        queue_required: p["isMergeQueueEnabled"].as_bool(),
        queued: p["isInMergeQueue"].as_bool() == Some(true),
    })
}

/// What GitHub shows of the attempt (merge-act.md section 4.4).
fn observed(a: &Attempt, r: &PrRead) -> &'static str {
    match r.state.as_str() {
        "MERGED" if r.head == a.head => "merged",
        "MERGED" => "merged_other_head",
        "CLOSED" => "closed",
        _ if r.queued && r.head == a.head => "enqueued",
        _ => "open",
    }
}

/// An answer that may have come after the act took effect: read again, never sent again.
fn after(program: &str, a: &Attempt, why: String) -> Outcome {
    match read(program, a) {
        Ok(r) => Outcome::Unknown {
            observed: observed(a, &r),
            state: r.raw,
            why,
        },
        Err(e) => Outcome::NoRead {
            act: Some(why),
            read: e,
        },
    }
}

/// An attempt that is only read.
fn reconcile(program: &str, a: &Attempt, why: String) -> Outcome {
    match read(program, a) {
        Ok(r) => Outcome::Unknown {
            observed: observed(a, &r),
            state: r.raw,
            why,
        },
        Err(e) => Outcome::NoRead { act: None, read: e },
    }
}

/// The state read right after a refusal, for its record; `null` when it cannot be read.
fn state_after(program: &str, a: &Attempt) -> Value {
    read(program, a).map(|r| r.raw).unwrap_or(Value::Null)
}

fn bounded(s: &str) -> String {
    let mut end = s.len().min(KEPT_STDERR);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

/// The HTTP status of `gh api --include`'s output, and its body.
fn http(out: &str) -> Option<(u16, Value)> {
    let first = out.lines().next()?.trim();
    let mut words = first.split_whitespace();
    if !words.next()?.starts_with("HTTP/") {
        return None;
    }
    let status = words.next()?.parse().ok()?;
    let body = out
        .find("\r\n\r\n")
        .map(|i| &out[i + 4..])
        .or_else(|| out.find("\n\n").map(|i| &out[i + 2..]))
        .unwrap_or_default();
    Some((
        status,
        serde_json::from_str(body.trim()).unwrap_or(Value::Null),
    ))
}

/// `after` when `reads`; otherwise (Issue 682: a lift puts the required checks back before it
/// reads anything more) the read is left to the caller, as `NoRead` with the act's why.
fn later(program: &str, a: &Attempt, reads: bool, why: String) -> Outcome {
    if reads {
        return after(program, a, why);
    }
    Outcome::NoRead {
        act: Some(why),
        read: "not read yet".into(),
    }
}

/// Run an attempt of this start, once.
fn act(program: &str, a: &Attempt) -> Outcome {
    let not_sent = |why: String, state: Value| Outcome::Failed {
        sent: false,
        exit: None,
        http_status: None,
        stderr: String::new(),
        state,
        why,
    };
    let r = match read(program, a) {
        Ok(r) => r,
        Err(e) => {
            return not_sent(
                format!("the pull request could not be read before sending ({e})"),
                Value::Null,
            );
        }
    };
    if r.state != "OPEN" {
        let why = format!("the pull request is {}", r.state.to_lowercase());
        return not_sent(why, r.raw);
    }
    if r.head != a.head {
        let why = format!("the pull request's head is {}, not {}", r.head, a.head);
        return not_sent(why, r.raw);
    }
    let Some(queue) = r.queue_required else {
        let why = "the read cannot tell whether the branch requires the merge queue".into();
        return not_sent(why, r.raw);
    };
    if queue {
        enqueue(program, a, &r, true)
    } else {
        land(program, a, true)
    }
}

/// The REST landing bound to the head.
fn land(program: &str, a: &Attempt, reads: bool) -> Outcome {
    let path = format!("repos/{}/pulls/{}/merge", a.repo, a.pr);
    let answer = call(
        program,
        &[
            "api",
            "--include",
            "-X",
            "PUT",
            &path,
            "-f",
            &format!("sha={}", a.head),
            "-f",
            &format!("merge_method={}", a.method),
        ],
    );
    match answer {
        Ok(out) => match http(&out) {
            Some((200, body)) if body["merged"] == json!(true) => Outcome::Done {
                merge_commit: body["sha"].clone(),
                answer: body["message"].clone(),
            },
            Some((status, _)) => later(
                program,
                a,
                reads,
                format!("GitHub answered {status} without saying the pull request merged"),
            ),
            None => later(
                program,
                a,
                reads,
                "GitHub's answer could not be read".into(),
            ),
        },
        Err(GhError::Failed(f)) => match http(&f.stdout) {
            Some((status, body)) if DEFINITIVE_REST.contains(&status) => {
                let message = body["message"].as_str().unwrap_or(&f.message);
                Outcome::Failed {
                    sent: true,
                    exit: f.exit,
                    http_status: Some(status),
                    stderr: bounded(&f.stderr),
                    state: if reads {
                        state_after(program, a)
                    } else {
                        Value::Null
                    },
                    why: format!("{status}: {message}"),
                }
            }
            Some((status, _)) => later(program, a, reads, format!("GitHub answered {status}")),
            None => later(
                program,
                a,
                reads,
                format!("{}, with no status that can be read", f.message),
            ),
        },
        Err(e) => later(program, a, reads, gh_why(&e)),
    }
}

/// The merge-queue enqueue bound to the head.
fn enqueue(program: &str, a: &Attempt, r: &PrRead, reads: bool) -> Outcome {
    let answer = call(
        program,
        &[
            "api",
            "graphql",
            "-f",
            &format!("query={ENQUEUE_MUTATION}"),
            "-f",
            &format!("id={}", r.node),
            "-f",
            &format!("head={}", a.head),
        ],
    );
    let (out, failure) = match answer {
        Ok(out) => (out, None),
        Err(GhError::Failed(f)) => (f.stdout.clone(), Some(f)),
        Err(e) => return later(program, a, reads, gh_why(&e)),
    };
    let unreadable = || match &failure {
        Some(f) => format!("{}, with no answer that can be read", f.message),
        None => "GitHub's answer could not be read".into(),
    };
    let Ok(v) = serde_json::from_str::<Value>(out.trim()) else {
        return later(program, a, reads, unreadable());
    };
    let errors: Vec<&Value> = v["errors"]
        .as_array()
        .map(|e| e.iter().collect())
        .unwrap_or_default();
    let data = &v["data"]["enqueuePullRequest"];
    let entry = &data["mergeQueueEntry"];
    if errors.is_empty() && entry.is_object() {
        return Outcome::Enqueued {
            entry: entry.clone(),
        };
    }
    let definitive = !errors.is_empty()
        && data.is_null()
        && errors.iter().all(|e| {
            e["type"]
                .as_str()
                .is_some_and(|t| DEFINITIVE_GRAPHQL.contains(&t))
        });
    if definitive {
        let message = errors
            .iter()
            .filter_map(|e| e["message"].as_str())
            .collect::<Vec<_>>()
            .join("; ");
        return Outcome::Failed {
            sent: true,
            exit: failure.as_ref().and_then(|f| f.exit),
            http_status: None,
            stderr: failure
                .as_ref()
                .map(|f| bounded(&f.stderr))
                .unwrap_or_default(),
            state: if reads {
                state_after(program, a)
            } else {
                Value::Null
            },
            why: message,
        };
    }
    if errors.is_empty() {
        return later(program, a, reads, unreadable());
    }
    later(
        program,
        a,
        reads,
        format!(
            "GitHub answered the enqueue with errors that do not say it was refused: {}",
            errors
                .iter()
                .map(|e| e.to_string())
                .collect::<Vec<_>>()
                .join("; ")
        ),
    )
}

/// The outcome event, the command's end and the notice, together; nothing when the attempt has an
/// outcome already.
fn finish(w: &StateWriter, a: &Attempt, o: &Outcome) -> Result<()> {
    // Issue 682: a lift's landing and its record in one transaction.
    if let Outcome::Lifted { merge, end } = o {
        return w.transaction(|w| {
            if finish_tx(w, a, merge)? {
                lift_ended(w, a, end)?;
            }
            Ok(())
        });
    }
    w.transaction(|w| finish_tx(w, a, o).map(|_| ()))
}

/// `finish` inside the caller's transaction; whether it wrote the outcome.
fn finish_tx(w: &StateWriter, a: &Attempt, o: &Outcome) -> Result<bool> {
    {
        let ended: bool = w.conn().query_row(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM events WHERE kind IN ({MERGE_OUTCOMES})
                   AND json_extract(payload_json, '$.attempt') = ?1)"
            ),
            [a.id],
            |r| r.get(0),
        )?;
        if ended {
            return Ok(false);
        }
        let at = format!("{}#{} at {}", a.repo, a.pr, a.head);
        let (kind, payload, body, done) = match o {
            Outcome::Done {
                merge_commit,
                answer,
            } => {
                let short = merge_commit
                    .as_str()
                    .map_or("unknown".to_string(), |s| s[..s.len().min(7)].to_string());
                (
                    "merge_done",
                    json!({"attempt": a.id, "merge_commit": merge_commit, "answer": answer}),
                    format!(
                        "makibad merged {at} (merge commit {short}). The PR watch records the landing."
                    ),
                    true,
                )
            }
            Outcome::Enqueued { entry } => (
                "merge_enqueued",
                json!({"attempt": a.id, "entry": entry}),
                format!(
                    "makibad added {at} to the merge queue. The PR watch tells you when it lands or leaves the queue."
                ),
                true,
            ),
            Outcome::Failed {
                sent,
                exit,
                http_status,
                stderr,
                state,
                why,
            } => {
                let shown = state["state"]
                    .as_str()
                    .map_or("not read".to_string(), str::to_lowercase);
                let body = if *sent {
                    format!(
                        "makibad's merge of {at} was refused by GitHub: {why}. Nothing was retried. The pull request is {shown}. Deal with the cause, then ask again with merge."
                    )
                } else {
                    format!(
                        "makibad did not send its merge of {at}: {why}. Nothing was sent. Deal with the cause, then ask again with merge."
                    )
                };
                (
                    "merge_failed",
                    json!({"attempt": a.id, "sent": sent, "exit": exit, "http_status": http_status,
                           "stderr": stderr, "state": state, "why": why}),
                    body,
                    false,
                )
            }
            Outcome::Unknown {
                observed,
                state,
                why,
            } => (
                "merge_unknown",
                json!({"attempt": a.id, "observed": observed, "actor": "unknown", "state": state,
                       "why": why}),
                format!(
                    "makibad cannot tell whether its merge of {at} ran ({why}); GitHub shows it {observed}. Nothing was retried. If it is open, ask again with merge; if it landed, the PR watch records the landing with the actor unknown."
                ),
                false,
            ),
            Outcome::NoRead { .. } | Outcome::Lifted { .. } => return Ok(false),
        };
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            run_task_id: a.task.as_deref(),
            ..Default::default()
        })?;
        if let Some(command) = a.command {
            let (status, error_kind) = if done {
                ("done", None)
            } else {
                ("failed", Some("conflict"))
            };
            w.conn().execute(
                "UPDATE commands SET status = ?1, error_kind = ?2,
                   result_json = json_set(COALESCE(result_json, '{}'), '$.outcome', ?3),
                   finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                 WHERE id = ?4 AND status = 'accepted'",
                params![status, error_kind, kind, command],
            )?;
        }
        match a.task.as_deref() {
            Some(task) => door::notice(w, AGENT_SECRETARY, task, &body)?,
            None => door::notice_untasked(w, AGENT_SECRETARY, &body)?,
        };
        // A queue act whose pull request had another head recorded after the attempt ends at once:
        // the entry was bound to the attempt's head (merge-act.md section 7).
        let queued = matches!(o, Outcome::Enqueued { .. })
            || matches!(o, Outcome::Unknown { observed, .. } if *observed == "enqueued");
        if queued {
            let moved: bool = w.conn().query_row(
                "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'fix_pushed' AND id > ?3
                   AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
                   AND json_extract(payload_json, '$.pr') = ?2
                   AND json_extract(payload_json, '$.head_oid') != ?4)",
                params![a.repo, a.pr, a.id, a.head],
                |r| r.get(0),
            )?;
            if moved {
                let act = Awaiting {
                    attempt: a.id,
                    head: a.head.clone(),
                    queue: true,
                };
                door::merge_dequeued(
                    w,
                    a.task.as_deref().unwrap_or_default(),
                    &a.repo,
                    a.pr,
                    &act,
                    "head recorded",
                )?;
            }
        }
        Ok(true)
    }
}

// ---- the owner's lift (Issue 682, docs/design/merge-act.md section 13) --------------------------

/// The most of one gh call of a lift's own reads and writes of branch protection.
const LIFT_CALL: Duration = Duration::from_secs(30);
/// How many times a lift writes the snapshot back before it says it could not.
const RESTORE_TRIES: u32 = 3;
/// The test seam: the wait in milliseconds between two tries of a restore (default 5000); a lift
/// that ended without the check back is read again every 12 such waits.
pub const LIFT_RETRY_ENV: &str = "MAKIBA_LIFT_RETRY_MS";

fn retry_wait() -> Duration {
    let ms = std::env::var(LIFT_RETRY_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(5000);
    Duration::from_millis(ms)
}

fn recheck_every() -> Duration {
    retry_wait() * 12
}

/// How long `stop` keeps trying a record it could not write once every lift thread has reported.
const STOP_GRACE: Duration = Duration::from_secs(1);

/// The most reads of the required checks one restore makes (`restore` stops at this many), and
/// the most waits between its calls (one fewer).
const RESTORE_READS: u32 = 2 * RESTORE_TRIES + 2;
const RESTORE_WAITS: u32 = RESTORE_READS - 1;

/// The longest one restore can take: each of its reads and writes bounded at `LIFT_CALL`, with a
/// `wait` between two calls.
fn restore_worst(wait: Duration) -> Duration {
    LIFT_CALL * (RESTORE_READS + RESTORE_TRIES) + wait * RESTORE_WAITS
}

/// How long `stop` waits for the lifts. A lift thread sees the stop before it takes a check off,
/// and then changes nothing; one already taking it off makes at most the dropping write and its
/// read back, the landing call, and a whole restore. Its queue read after the restore is left out
/// while makibad stops.
fn stop_wait() -> Duration {
    LIFT_CALL * 2 + CALL_TIMEOUT + restore_worst(retry_wait())
}

/// One gh call bounded at `LIFT_CALL`.
fn lift_call(program: &str, args: &[&str]) -> std::result::Result<String, String> {
    let never = AtomicBool::new(false);
    gh::run_bounded(program, args, None, &never, LIFT_CALL, "gh")
        .map(|out| String::from_utf8_lossy(&out).into_owned())
        .map_err(|e| match e {
            GhError::Failed(f) => {
                let first = f.stderr.lines().map(str::trim).find(|l| !l.is_empty());
                match first {
                    Some(l) => format!("{}: {l}", f.message),
                    None => f.message,
                }
            }
            e => gh_why(&e),
        })
}

/// The required checks of `branch` now, in `gate::required_snapshot`'s form: one read.
fn read_required(program: &str, repo: &str, branch: &str) -> std::result::Result<Value, String> {
    let path = super::gate::required_path(repo, branch);
    let out = lift_call(program, &["api", &path])?;
    let v: Value = serde_json::from_str(out.trim())
        .map_err(|e| format!("the read of {path} answered no JSON: {e}"))?;
    super::gate::required_snapshot(&v)
        .ok_or_else(|| format!("the read of {path} answered no required checks: {v}"))
}

/// Set the required checks of `branch` to `to` (`{strict, checks}`): `PATCH` with the body in a
/// file of its own, removed after.
fn write_required(
    program: &str,
    repo: &str,
    branch: &str,
    to: &Value,
) -> std::result::Result<(), String> {
    let path = super::gate::required_path(repo, branch);
    let mut bytes = [0u8; 8];
    let _ = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes));
    let name: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let file = std::env::temp_dir().join(format!("makiba-lift-{}-{name}.json", std::process::id()));
    std::fs::write(&file, super::gate::required_body(to).to_string())
        .map_err(|e| format!("cannot write {}: {e}", file.display()))?;
    let input = file.to_string_lossy().into_owned();
    let r = lift_call(program, &["api", "-X", "PATCH", &path, "--input", &input]);
    let _ = std::fs::remove_file(&file);
    r.map(|_| ())
}

/// What a restore found: whether the snapshot is back, the list read last, how many writes it
/// made, whether the first read already showed the snapshot, and why it is not back.
struct Restore {
    restored: bool,
    after: Value,
    tries: u32,
    /// How many reads it made (at most `RESTORE_READS`).
    reads: u32,
    first_was_before: Option<bool>,
    why: Option<String>,
}

/// Put back `before` (Issue 682, merge-act.md 13.4): only over the list the lift set (`before`
/// without the check), never over another; read back until it is `before`, at most
/// `RESTORE_TRIES` writes and `RESTORE_READS` reads, `wait` apart (`retry_wait()`).
fn restore(
    program: &str,
    repo: &str,
    branch: &str,
    check: &str,
    before: &Value,
    wait: Duration,
) -> Restore {
    let dropped = super::gate::without_check(before, check);
    let (mut tries, mut reads, mut after, mut why) = (0, 0, Value::Null, String::new());
    let mut first: Option<bool> = None;
    let end = |restored, after, tries, reads, first, why| Restore {
        restored,
        after,
        tries,
        reads,
        first_was_before: first,
        why,
    };
    loop {
        reads += 1;
        match read_required(program, repo, branch) {
            Ok(now) => {
                first.get_or_insert(now == *before);
                if now == *before {
                    return end(true, now, tries, reads, first, None);
                }
                if now != dropped {
                    let words = super::gate::snapshot_words(&now);
                    let why = format!(
                        "the required checks were changed by someone else during the lift (now: {words}); makibad does not write over them"
                    );
                    return end(false, now, tries, reads, first, Some(why));
                }
                after = now;
                if tries == RESTORE_TRIES {
                    break;
                }
                tries += 1;
                if let Err(e) = write_required(program, repo, branch, before) {
                    why = e;
                }
            }
            Err(e) => why = e,
        }
        if reads >= RESTORE_READS {
            break;
        }
        std::thread::sleep(wait);
    }
    let why = format!("the required checks could not be put back after {tries} write(s): {why}");
    end(false, after, tries, reads, first, Some(why))
}

/// A finding of the lift's act before anything was sent: nothing changed.
/// A restore after a dropping write whose answer was not read (`unanswered`): that write may
/// still take effect after the restore's read, so a read showing `before` proves nothing. The lift
/// ends `restored` false, which keeps the hold, tells the secretary and asks the person; the
/// re-read one interval later ends the hold only when it shows the check bound as before (and
/// writes `before` back if the late write took the check off meanwhile).
fn unanswered_drop(mut back: Restore, unanswered: bool) -> Restore {
    if unanswered && back.restored {
        back.restored = false;
        back.why = Some(
            "the dropping write's answer was not read: the list is read again before the hold ends"
                .into(),
        );
    }
    back
}

/// `after`: the required checks as the act last read them (null when it read none). Nothing was
/// taken off, so nothing was put back: `restored` is null, not true.
fn lift_not_sent(why: String, state: Value, stopped: bool, after: Value) -> Outcome {
    Outcome::Lifted {
        merge: Box::new(Outcome::Failed {
            sent: false,
            exit: None,
            http_status: None,
            stderr: String::new(),
            state,
            why: why.clone(),
        }),
        end: json!({
            "dropped": false, "after": after, "restored": null, "tries": 0,
            "landing": {"kind": "refused", "why": why}, "others_in_window": [],
            "interrupted": if stopped { json!("stop") } else { Value::Null },
            "why": format!("nothing was taken off: {why}"),
        }),
    }
}

/// An outcome of the landing with no read left to make: one that could not read is `unreadable`.
fn settled(o: Outcome) -> Outcome {
    match o {
        Outcome::NoRead { act, read } => Outcome::Unknown {
            observed: "unreadable",
            state: Value::Null,
            why: format!(
                "{}; the pull request could not be read ({read})",
                act.unwrap_or_else(|| "makibad cannot read the answer of its call".into())
            ),
        },
        o => o,
    }
}

/// The landing in `merge_lift_ended`'s words.
fn landing_of(o: &Outcome) -> Value {
    match o {
        Outcome::Done { merge_commit, .. } => {
            json!({"kind": "merged", "merge_commit": merge_commit})
        }
        Outcome::Enqueued { entry } => json!({"kind": "enqueued", "entry": entry}),
        Outcome::Failed { why, .. } => json!({"kind": "refused", "why": why}),
        Outcome::Unknown { observed, why, .. } => {
            json!({"kind": "unknown", "observed": observed, "why": why})
        }
        _ => json!({"kind": "unknown"}),
    }
}

/// The pull requests in the queue of `branch` other than `pr`, read after the restore: what
/// entered during the window. `null` when the read failed.
fn others_in_queue(program: &str, repo: &str, branch: &str, pr: i64) -> Value {
    match queue_entries(program, repo, branch) {
        Ok(entries) => json!(
            entries
                .iter()
                .filter(|(_, n)| *n != pr)
                .map(|(_, n)| *n)
                .collect::<Vec<_>>()
        ),
        Err(_) => Value::Null,
    }
}

/// The lift's act, run once by the start that wrote the attempt (merge-act.md 13.3): read the pull
/// request (open, at the head, on the branch), the required checks (the snapshot the person
/// approved) and the queue (empty); drop the check and read back; land bound to the head; put the
/// snapshot back whatever happened; read the queue again.
fn lift_act(program: &str, a: &Attempt, stopping: &AtomicBool) -> Outcome {
    let lift = a.lift.clone().unwrap_or_default();
    let (check, branch) = (
        lift["check"].as_str().unwrap_or_default().to_string(),
        lift["branch"].as_str().unwrap_or_default().to_string(),
    );
    let before = lift["before"].clone();
    let stopped = || stopping.load(Ordering::SeqCst);
    if stopped() {
        return lift_not_sent(
            "makibad stopped before the lift began".into(),
            Value::Null,
            true,
            Value::Null,
        );
    }
    let r = match read(program, a) {
        Ok(r) => r,
        Err(e) => {
            let why = format!("the pull request could not be read before the lift ({e})");
            return lift_not_sent(why, Value::Null, false, Value::Null);
        }
    };
    if r.state != "OPEN" {
        let why = format!("the pull request is {}", r.state.to_lowercase());
        return lift_not_sent(why, r.raw, false, Value::Null);
    }
    if r.head != a.head {
        let why = format!("the pull request's head is {}, not {}", r.head, a.head);
        return lift_not_sent(why, r.raw, false, Value::Null);
    }
    if r.raw["baseRefName"].as_str() != Some(branch.as_str()) {
        let why = format!(
            "the pull request's base is {}, not {branch}, whose required checks the person approved lifting",
            r.raw["baseRefName"]
        );
        return lift_not_sent(why, r.raw, false, Value::Null);
    }
    let Some(queue) = r.queue_required else {
        let why = "the read cannot tell whether the branch requires the merge queue".into();
        return lift_not_sent(why, r.raw, false, Value::Null);
    };
    match read_required(program, &a.repo, &branch) {
        Ok(now) if now == before => {}
        Ok(now) => {
            let why = format!(
                "the required checks of {branch} changed since the approval (now: {})",
                super::gate::snapshot_words(&now)
            );
            return lift_not_sent(why, r.raw, false, now);
        }
        Err(e) => return lift_not_sent(e, r.raw, false, Value::Null),
    }
    match queue_entries(program, &a.repo, &branch) {
        Ok(entries) if entries.is_empty() => {}
        Ok(entries) => {
            let n: Vec<String> = entries.iter().map(|(_, n)| format!("#{n}")).collect();
            let why = format!("the merge queue of {branch} is not empty: {}", n.join(", "));
            return lift_not_sent(why, r.raw, false, before.clone());
        }
        Err(e) => {
            let why = format!("the merge queue of {branch} could not be read: {}", e.why());
            return lift_not_sent(why, r.raw, false, before.clone());
        }
    }
    if stopped() {
        return lift_not_sent(
            "makibad stopped before the lift began".into(),
            r.raw,
            true,
            before.clone(),
        );
    }
    let dropped = super::gate::without_check(&before, &check);
    let drop = write_required(program, &a.repo, &branch, &dropped);
    // A dropping write whose answer was not read (an error, a timeout) may still take effect at
    // GitHub after any read: no landing goes out on it, and the restore is not trusted (below).
    let unanswered = drop.is_err();
    let taken = matches!(read_required(program, &a.repo, &branch), Ok(now) if now == dropped);
    let merge = if stopped() {
        Outcome::Failed {
            sent: false,
            exit: None,
            http_status: None,
            stderr: String::new(),
            state: r.raw.clone(),
            why: "makibad stopped during the lift, before the landing was sent".into(),
        }
    } else if unanswered || !taken {
        Outcome::Failed {
            sent: false,
            exit: None,
            http_status: None,
            stderr: String::new(),
            state: r.raw.clone(),
            why: format!(
                "the required check {check:?} could not be taken off {branch} ({}); nothing was landed",
                drop.err()
                    .unwrap_or_else(|| "the read back still shows it".into())
            ),
        }
    } else if queue {
        enqueue(program, a, &r, false)
    } else {
        land(program, a, false)
    };
    // The list goes back as soon as the landing call returned; only then is the pull request read
    // for an answer that could not tell, or for the state after a refusal.
    let back = unanswered_drop(
        restore(program, &a.repo, &branch, &check, &before, retry_wait()),
        unanswered,
    );
    // While makibad stops, the record is written without that read (the stop's bound holds).
    let merge = match merge {
        Outcome::NoRead {
            act: Some(why),
            read,
        } if read == "not read yet" && !stopped() => settled(after(program, a, why)),
        Outcome::Failed {
            sent: true,
            exit,
            http_status,
            stderr,
            state: Value::Null,
            why,
        } if !stopped() => Outcome::Failed {
            sent: true,
            exit,
            http_status,
            stderr,
            state: state_after(program, a),
            why,
        },
        o => settled(o),
    };
    // While makibad stops, the queue is not read again (it changes nothing on GitHub): null.
    let others = if stopped() {
        Value::Null
    } else {
        others_in_queue(program, &a.repo, &branch, a.pr)
    };
    Outcome::Lifted {
        end: json!({
            "dropped": true, "after": back.after, "restored": back.restored, "tries": back.tries, "reads": back.reads,
            "landing": landing_of(&merge), "others_in_window": others,
            "queue_read": if stopped() { "not read: makibad stopped" } else { "read" },
            "interrupted": if stopped() { json!("stop") } else { Value::Null },
            "why": back.why,
        }),
        merge: Box::new(merge),
    }
}

/// A lift attempt an earlier start left open (merge-act.md 13.5): the snapshot is put back first,
/// over the list the lift set only; the pull request is read and never landed again.
fn lift_reconcile(program: &str, a: &Attempt) -> Outcome {
    let lift = a.lift.clone().unwrap_or_default();
    let (check, branch) = (
        lift["check"].as_str().unwrap_or_default(),
        lift["branch"].as_str().unwrap_or_default(),
    );
    let back = restore(
        program,
        &a.repo,
        branch,
        check,
        &lift["before"],
        retry_wait(),
    );
    let why = "makibad started again with this lift open; the required checks were put back first, and the pull request is read, never landed again".to_string();
    let merge = match read(program, a) {
        Ok(r) => Outcome::Unknown {
            observed: observed(a, &r),
            state: r.raw,
            why,
        },
        Err(e) => Outcome::Unknown {
            observed: "unreadable",
            state: Value::Null,
            why: format!("{why} ({e})"),
        },
    };
    let others = others_in_queue(program, &a.repo, branch, a.pr);
    Outcome::Lifted {
        end: json!({
            "dropped": back.first_was_before.map(|b| !b), "after": back.after,
            "restored": back.restored, "tries": back.tries, "reads": back.reads, "landing": landing_of(&merge),
            "others_in_window": others, "interrupted": "restart", "why": back.why,
        }),
        merge: Box::new(merge),
    }
}

/// `merge_lift_ended` (merge-act.md 13.4) in the transaction of the landing's outcome, with one
/// notice to the secretary; when the snapshot is not back, the notice says so loudly and the
/// person is asked with a pending question.
fn lift_ended(w: &StateWriter, a: &Attempt, end: &Value) -> Result<()> {
    let lift = a.lift.clone().unwrap_or_default();
    let (check, branch) = (
        lift["check"].as_str().unwrap_or_default(),
        lift["branch"].as_str().unwrap_or_default(),
    );
    let before = &lift["before"];
    let words = super::gate::snapshot_words(before);
    let at = format!("{}#{} at {}", a.repo, a.pr, a.head);
    let mut payload = end.clone();
    for (k, v) in [
        ("attempt", json!(a.id)),
        ("repo", json!(a.repo)),
        ("pr", json!(a.pr)),
        ("head", json!(a.head)),
        ("branch", json!(branch)),
        ("check", json!(check)),
        ("before", before.clone()),
        ("by", json!("person")),
        ("pending_id", json!(a.pending_id)),
        ("boot", json!(a.boot)),
        ("task_id", json!(a.task)),
    ] {
        payload[k] = v;
    }
    // `restored` null: nothing was taken off (the act ended before its first write).
    let untouched = end["restored"].is_null();
    let restored = untouched || end["restored"] == json!(true);
    let mut body = if untouched {
        format!(
            "The owner's lift of {at} took nothing off: {}. makibad did not change the required checks of {} {branch}.",
            end["landing"]["why"].as_str().unwrap_or("not known"),
            a.repo
        )
    } else if restored {
        format!(
            "The owner's lift of {at}: the required checks of {} {branch} are back ({words}); landing: {}.",
            a.repo, end["landing"]
        )
    } else {
        format!(
            "THE REQUIRED CHECKS OF {} {branch} WERE NOT PUT BACK after the owner's lift of {at}: {}. Required before the lift: {words}; read last: {}. makibad holds its merges and enqueues in {} until it reads {check:?} required again; the person is asked to put it back. Landing: {}.",
            a.repo,
            end["why"].as_str().unwrap_or("not known"),
            super::gate::snapshot_words(&end["after"]),
            a.repo,
            end["landing"]
        )
    };
    if let Some(others) = end["others_in_window"].as_array().filter(|o| !o.is_empty()) {
        body.push_str(&format!(
            " OTHER PULL REQUESTS ENTERED THE MERGE QUEUE OF {branch} DURING THE LIFT: {}.",
            others
                .iter()
                .map(|n| format!("#{n}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if !restored {
        let question = format!(
            "Put back the required check {check:?} of {} {branch} (the list before the lift: {}); answer yes once it is back. makibad reads it every minute and holds its merges in {} until it reads {check:?} required again.",
            a.repo, before, a.repo
        );
        let context = json!({"lift_attempt": a.id, "repo": a.repo, "branch": branch,
                             "check": check, "before": before});
        w.conn().execute(
            "INSERT INTO pending (run_id, kind, question, context_json)
             VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'question', ?2, ?3)",
            params![a.task, question, context.to_string()],
        )?;
        payload["question"] = json!(w.conn().last_insert_rowid());
    }
    w.append_event(&NewEvent {
        kind: "merge_lift_ended",
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: a.task.as_deref(),
        ..Default::default()
    })?;
    match a.task.as_deref() {
        Some(task) => door::notice(w, AGENT_SECRETARY, task, &body)?,
        None => door::notice_untasked(w, AGENT_SECRETARY, &body)?,
    };
    Ok(())
}

/// A lift that ended without its snapshot back and is not restored since.
#[derive(Debug, Clone)]
pub(super) struct Unrestored {
    attempt: i64,
    repo: String,
    branch: String,
    check: String,
    before: Value,
    question: Option<i64>,
    task: Option<String>,
}

/// The lifts whose `merge_lift_ended` says `restored` false and that no `merge_lift_restored`
/// names, oldest first.
fn unrestored(c: &rusqlite::Connection) -> rusqlite::Result<Vec<Unrestored>> {
    let mut st = c.prepare(
        "SELECT e.payload_json FROM events e WHERE e.kind = 'merge_lift_ended'
           AND json_extract(e.payload_json, '$.restored') = 0
           AND NOT EXISTS (SELECT 1 FROM events r WHERE r.kind = 'merge_lift_restored'
                           AND json_extract(r.payload_json, '$.attempt')
                             = json_extract(e.payload_json, '$.attempt'))
         ORDER BY e.id",
    )?;
    let rows = st.query_map([], |r| r.get::<_, Option<String>>(0))?;
    let mut out = Vec::new();
    for row in rows {
        let v: Value = row?
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
        let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        out.push(Unrestored {
            attempt: v["attempt"].as_i64().unwrap_or_default(),
            repo: s("repo"),
            branch: s("branch"),
            check: s("check"),
            before: v["before"].clone(),
            question: v["question"].as_i64(),
            task: v["task_id"].as_str().map(String::from),
        });
    }
    Ok(out)
}

/// The repositories (lower case) a lift holds (merge-act.md 13.6): one of its lift attempts has no
/// `merge_lift_ended` yet, or ended without its snapshot back and is not restored since. The door
/// refuses a new lift there, and the merge pass runs no other attempt there.
pub(super) fn lift_holds(c: &rusqlite::Connection) -> rusqlite::Result<HashSet<String>> {
    let mut st = c.prepare(
        "SELECT lower(json_extract(e.payload_json, '$.repo')) FROM events e
         WHERE e.kind = 'merge_attempted' AND json_extract(e.payload_json, '$.lift') IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM events d WHERE d.kind = 'merge_lift_ended'
                           AND json_extract(d.payload_json, '$.attempt') = e.id)",
    )?;
    let mut held: HashSet<String> = st
        .query_map([], |r| r.get::<_, Option<String>>(0))?
        .filter_map(|r| r.ok().flatten())
        .collect();
    held.extend(unrestored(c)?.into_iter().map(|u| u.repo.to_lowercase()));
    Ok(held)
}

/// Whether the list `now` requires the check `check` again as `before` required it: the same
/// context bound to the same app (or to any source, as `before` had it). A check of that name
/// from another app does not end the hold.
fn requires_again(before: &Value, check: &str, now: &Value) -> bool {
    let of = |v: &Value| -> Vec<Value> {
        v["checks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| c["context"].as_str() == Some(check))
            .cloned()
            .collect()
    };
    let (wanted, there) = (of(before), of(now));
    !wanted.is_empty() && wanted.iter().all(|c| there.contains(c))
}

/// One read again of an unrestored lift: the snapshot without the check is written back (the
/// list the lift set, as it was); the list read when it requires the check again; `None`
/// otherwise.
fn recheck(program: &str, u: &Unrestored) -> Option<Value> {
    let requires = |v: &Value| requires_again(&u.before, &u.check, v);
    let now = read_required(program, &u.repo, &u.branch).ok()?;
    if requires(&now) {
        return Some(now);
    }
    if now != super::gate::without_check(&u.before, &u.check) {
        return None;
    }
    write_required(program, &u.repo, &u.branch, &u.before).ok()?;
    read_required(program, &u.repo, &u.branch)
        .ok()
        .filter(requires)
}

/// `merge_lift_restored`: the check is required again, read `after`; the question is withdrawn and
/// the secretary told, in one transaction.
fn lift_restored(w: &StateWriter, u: &Unrestored, after: &Value) -> Result<()> {
    w.transaction(|w| {
        let done: bool = w.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'merge_lift_restored'
               AND json_extract(payload_json, '$.attempt') = ?1)",
            [u.attempt],
            |r| r.get(0),
        )?;
        if done {
            return Ok(());
        }
        w.append_event(&NewEvent {
            kind: "merge_lift_restored",
            actor: Some("makibad"),
            payload: Some(&json!({"attempt": u.attempt, "repo": u.repo, "branch": u.branch,
                                  "check": u.check, "after": after, "question": u.question})),
            run_task_id: u.task.as_deref(),
            ..Default::default()
        })?;
        if let Some(q) = u.question {
            w.conn().execute(
                "UPDATE pending SET status = 'withdrawn'
                 WHERE id = ?1 AND kind = 'question' AND status IN ('open', 'escalated')",
                [q],
            )?;
        }
        let body = format!(
            "The required check {:?} of {} {} is required again (read: {}); makibad's merges there go on.",
            u.check,
            u.repo,
            u.branch,
            super::gate::snapshot_words(after)
        );
        match u.task.as_deref() {
            Some(task) => door::notice(w, AGENT_SECRETARY, task, &body)?,
            None => door::notice_untasked(w, AGENT_SECRETARY, &body)?,
        };
        Ok(())
    })
}

// ---- the dequeue of an UNMERGEABLE entry (Issue 575, docs/design/queue-unmergeable.md) ---------

/// The read before a dequeue: the pull request's node id, state, head, base and queue entry.
const DEQUEUE_READ: &str = "query($owner:String!,$name:String!,$number:Int!){repository(owner:$owner,name:$name){pullRequest(number:$number){id state headRefOid baseRefName isInMergeQueue mergeQueueEntry{id state position}}}}";
/// The queue of a base, one page.
const QUEUE_READ: &str = "query($owner:String!,$name:String!,$branch:String!,$cursor:String){repository(owner:$owner,name:$name){mergeQueue(branch:$branch){entries(first:100,after:$cursor){pageInfo{hasNextPage endCursor} nodes{position pullRequest{number}}}}}}";
/// The most pages of a queue read: a longer queue is never taken as read whole.
const QUEUE_PAGES: usize = 10;
/// The dequeue of a pull request ([unverified]: the input `id` is the pull request's node id).
const DEQUEUE_MUTATION: &str =
    "mutation($id:ID!){dequeuePullRequest(input:{id:$id}){mergeQueueEntry{id}}}";

/// One `queue_dequeue_requested`, as the PR watch wrote it.
#[derive(Debug, Clone)]
struct Request {
    id: i64,
    repo: String,
    pr: i64,
    head: String,
    task: String,
    key: prwatch::DequeueKey,
    entry_id: Option<String>,
    boot: String,
}

/// The pull request as the dequeue reads it.
#[derive(Debug, Clone)]
struct DqRead {
    raw: Value,
    node: String,
    state: String,
    head: String,
    base: String,
    queued: bool,
    entry_id: Option<String>,
    entry_state: Option<String>,
}

/// What a dequeue thread found.
#[derive(Debug, Clone)]
enum DqOutcome {
    /// `dequeued`, `not_sent`, `failed`, `unknown` or `moot`.
    Ended {
        outcome: &'static str,
        ahead: Vec<i64>,
        state: Value,
        why: String,
    },
    /// Nothing could be read; `sent`: whether the mutation was sent (then it is never sent again).
    NoRead {
        sent: bool,
        ahead: Option<Vec<i64>>,
        why: String,
    },
}

/// The dequeue requests of the merge pass: run once by the start that wrote them, else only read.
#[derive(Default)]
struct Dequeues {
    running: HashSet<i64>,
    /// The requests whose mutation this process sent: never sent again.
    sent: HashSet<i64>,
    /// The entries ahead read before a send whose answer could not be read.
    ahead: HashMap<i64, Vec<i64>>,
    first_unreadable: HashMap<i64, Instant>,
    next_read: HashMap<i64, Instant>,
}

impl Merge {
    /// Write what the dequeue threads found, then give every open request without a thread one.
    fn dequeues(&mut self, w: &StateWriter) -> Result<()> {
        while let Ok((r, o)) = self.dq_rx.try_recv() {
            let o = match o {
                DqOutcome::NoRead { sent, ahead, why } => {
                    if sent {
                        self.dq.sent.insert(r.id);
                    }
                    if let Some(a) = ahead {
                        self.dq.ahead.insert(r.id, a);
                    }
                    let first = *self
                        .dq
                        .first_unreadable
                        .entry(r.id)
                        .or_insert_with(Instant::now);
                    if first.elapsed() < READ_BUDGET {
                        self.dq.next_read.insert(r.id, Instant::now() + READ_AGAIN);
                        self.dq.running.remove(&r.id);
                        continue;
                    }
                    DqOutcome::Ended {
                        outcome: "unreadable",
                        ahead: Vec::new(),
                        state: Value::Null,
                        why: format!(
                            "the pull request could not be read for {} s ({why})",
                            READ_BUDGET.as_secs()
                        ),
                    }
                }
                o => o,
            };
            match finish_dequeue(w, &r, &o) {
                Ok(()) => {
                    self.dq.running.remove(&r.id);
                    self.dq.first_unreadable.remove(&r.id);
                    self.dq.next_read.remove(&r.id);
                    self.dq.ahead.remove(&r.id);
                }
                Err(e) => {
                    eprintln!(
                        "makibad: dequeue request {}: cannot record its outcome: {e}",
                        r.id
                    );
                    let _ = self.dq_tx.send((r, o));
                    break;
                }
            }
        }
        for r in open_requests(w)? {
            if self.dq.running.contains(&r.id)
                || self
                    .dq
                    .next_read
                    .get(&r.id)
                    .is_some_and(|t| Instant::now() < *t)
            {
                continue;
            }
            // Sent only by the start that wrote the request, and only while this process has
            // not sent it: every other request is read.
            let run = r.boot == boot() && !self.dq.sent.contains(&r.id);
            let known = self.dq.ahead.get(&r.id).cloned();
            self.dq.running.insert(r.id);
            let (tx, program) = (self.dq_tx.clone(), gh::program());
            std::thread::spawn(move || {
                let o = if run {
                    dequeue(&program, &r)
                } else {
                    dequeue_read_only(&program, &r, known)
                };
                let _ = tx.send((r, o));
            });
        }
        Ok(())
    }
}

/// The requests no `queue_dequeue_ended` names, oldest first.
fn open_requests(w: &StateWriter) -> Result<Vec<Request>> {
    let mut st = w.conn().prepare(
        "SELECT e.id, e.payload_json FROM events e WHERE e.kind = 'queue_dequeue_requested'
           AND NOT EXISTS (SELECT 1 FROM events o WHERE o.kind = 'queue_dequeue_ended'
                           AND json_extract(o.payload_json, '$.request') = e.id)
         ORDER BY e.id",
    )?;
    let rows = st.query_map([], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, text) = row?;
        let v: Value = text
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
        let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        let key = match (v["attempt"].as_i64(), v["stay"].as_i64()) {
            (Some(a), _) => prwatch::DequeueKey::Act(a),
            (None, Some(s)) => prwatch::DequeueKey::Stay(s),
            (None, None) => continue,
        };
        out.push(Request {
            id,
            repo: s("repo"),
            pr: v["pr"].as_i64().unwrap_or_default(),
            head: s("head"),
            task: s("task_id"),
            key,
            entry_id: v["entry"]["id"].as_str().map(String::from),
            boot: s("boot"),
        });
    }
    Ok(out)
}

fn owner_name(repo: &str) -> (&str, &str) {
    repo.split_once('/').unwrap_or((repo, ""))
}

/// The read before (and after) a dequeue.
fn dq_read(program: &str, r: &Request) -> std::result::Result<DqRead, String> {
    let (owner, name) = owner_name(&r.repo);
    let out = call(
        program,
        &[
            "api",
            "graphql",
            "--hostname",
            "github.com",
            "-f",
            &format!("query={DEQUEUE_READ}"),
            "-f",
            &format!("owner={owner}"),
            "-f",
            &format!("name={name}"),
            "-F",
            &format!("number={}", r.pr),
        ],
    )
    .map_err(|e| gh_why(&e))?;
    let v: Value =
        serde_json::from_str(out.trim()).map_err(|e| format!("the read answered no JSON: {e}"))?;
    let p = &v["data"]["repository"]["pullRequest"];
    let text = |k: &str| p[k].as_str().map(String::from);
    let (Some(node), Some(state), Some(head)) = (text("id"), text("state"), text("headRefOid"))
    else {
        return Err(format!("the read answered {v}"));
    };
    if !["OPEN", "CLOSED", "MERGED"].contains(&state.as_str()) {
        return Err(format!("the read answered the state {state:?}"));
    }
    let entry = &p["mergeQueueEntry"];
    Ok(DqRead {
        raw: p.clone(),
        node,
        state,
        head,
        base: text("baseRefName").unwrap_or_default(),
        queued: p["isInMergeQueue"].as_bool() == Some(true),
        entry_id: entry["id"].as_str().map(String::from),
        entry_state: entry["state"].as_str().map(String::from),
    })
}

/// Why a queue read gave no whole list.
pub(super) enum QueueErr {
    Read(String),
    /// A queue makibad cannot take as every entry ahead: longer than it reads, or an entry
    /// without a readable position or pull request (GitHub's fields are nullable). Why.
    Incomplete(String),
}

impl QueueErr {
    pub(super) fn why(&self) -> &str {
        match self {
            QueueErr::Read(w) | QueueErr::Incomplete(w) => w,
        }
    }
}

/// Every entry of the queue of `base` in `repo`: (position, number), page after page (at most
/// `QUEUE_PAGES`). Also the owner's lift's read (Issue 682).
pub(super) fn queue_entries(
    program: &str,
    repo: &str,
    base: &str,
) -> std::result::Result<Vec<(i64, i64)>, QueueErr> {
    let (owner, name) = owner_name(repo);
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..QUEUE_PAGES {
        let mut args = vec![
            "api".to_string(),
            "graphql".into(),
            "--hostname".into(),
            "github.com".into(),
            "-f".into(),
            format!("query={QUEUE_READ}"),
            "-f".into(),
            format!("owner={owner}"),
            "-f".into(),
            format!("name={name}"),
            "-f".into(),
            format!("branch={base}"),
        ];
        if let Some(c) = &cursor {
            args.push("-f".into());
            args.push(format!("cursor={c}"));
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let text = call(program, &args).map_err(|e| QueueErr::Read(gh_why(&e)))?;
        let v: Value = serde_json::from_str(text.trim())
            .map_err(|e| QueueErr::Read(format!("the queue read answered no JSON: {e}")))?;
        let queue = &v["data"]["repository"]["mergeQueue"];
        if queue.is_null() && v["data"]["repository"].is_object() {
            return Ok(out);
        }
        let entries = &queue["entries"];
        let Some(nodes) = entries["nodes"].as_array() else {
            return Err(QueueErr::Read(format!("the queue read answered {v}")));
        };
        for n in nodes {
            let (Some(p), Some(number)) =
                (n["position"].as_i64(), n["pullRequest"]["number"].as_i64())
            else {
                return Err(QueueErr::Incomplete(format!(
                    "an entry of the merge queue has no readable position or pull request ({n})"
                )));
            };
            out.push((p, number));
        }
        if entries["pageInfo"]["hasNextPage"].as_bool() != Some(true) {
            return Ok(out);
        }
        cursor = entries["pageInfo"]["endCursor"].as_str().map(String::from);
        if cursor.is_none() {
            return Err(QueueErr::Read("the queue read gave no cursor".into()));
        }
    }
    Err(QueueErr::Incomplete(format!(
        "the merge queue is longer than makibad reads ({QUEUE_PAGES} pages)"
    )))
}

/// Every pull request in the queue other than `pr`, by position (a dequeue read after the fact, when
/// the pull request's own position is gone: all of them count as ahead).
fn all_ahead(entries: &[(i64, i64)], pr: i64) -> Vec<i64> {
    let mut v: Vec<(i64, i64)> = entries.iter().filter(|(_, n)| *n != pr).copied().collect();
    v.sort();
    v.into_iter().map(|(_, n)| n).collect()
}

/// Why `read` is no dequeue to send for `r` (`entry`: the entry id it must still have, when
/// known), or `None`.
fn not_to_send(read: &DqRead, r: &Request, entry: Option<&str>) -> Option<String> {
    if read.state != "OPEN" {
        return Some(format!("the pull request is {}", read.state.to_lowercase()));
    }
    if !read.head.eq_ignore_ascii_case(&r.head) {
        return Some(format!("the pull request's head is {}", read.head));
    }
    if !read.queued {
        return Some("the pull request is not in the merge queue".into());
    }
    if read.entry_id.is_some() && entry.is_some() && read.entry_id.as_deref() != entry {
        return Some("the queue entry was replaced".into());
    }
    if read.entry_state.as_deref() != Some("UNMERGEABLE") {
        return Some(format!(
            "the queue entry is {}",
            read.entry_state.as_deref().unwrap_or("not readable")
        ));
    }
    None
}

/// A request of this start, run once: read, and send only when GitHub still shows the same entry
/// `UNMERGEABLE` at the request's head, read again after the queue's pages, just before sending.
fn dequeue(program: &str, r: &Request) -> DqOutcome {
    let unread = |why: String| DqOutcome::NoRead {
        sent: false,
        ahead: None,
        why,
    };
    let read = match dq_read(program, r) {
        Ok(read) => read,
        Err(e) => return unread(e),
    };
    let not_sent = |read: &DqRead, why: String| DqOutcome::Ended {
        outcome: "not_sent",
        ahead: Vec::new(),
        state: read.raw.clone(),
        why,
    };
    if let Some(why) = not_to_send(&read, r, r.entry_id.as_deref()) {
        return not_sent(&read, why);
    }
    let entries = match queue_entries(program, &r.repo, &read.base) {
        Ok(e) => e,
        Err(QueueErr::Read(e)) => return unread(e),
        Err(QueueErr::Incomplete(why)) => {
            return DqOutcome::Ended {
                outcome: "failed",
                ahead: Vec::new(),
                state: read.raw.clone(),
                why: format!("{why}; nothing was sent"),
            };
        }
    };
    // Its own position from the same snapshot as the others (the read before is older: an entry
    // may have moved ahead since); missing from the snapshot, every entry counts as ahead.
    let own = entries.iter().find(|(_, n)| *n == r.pr).map(|(p, _)| *p);
    let ahead = match own {
        Some(p) => {
            let mut v: Vec<(i64, i64)> = entries
                .iter()
                .filter(|(q, n)| *q < p && *n != r.pr)
                .copied()
                .collect();
            v.sort();
            v.into_iter().map(|(_, n)| n).collect()
        }
        None => all_ahead(&entries, r.pr),
    };
    // Diff review round 2: the queue pages take time, and the pull request may have been updated
    // and queued again meanwhile. Read it again just before sending: the same node, base and
    // entry (its id as the first read showed it), still `UNMERGEABLE` at the request's head.
    let again = match dq_read(program, r) {
        Ok(again) => again,
        Err(e) => return unread(e),
    };
    let entry = read.entry_id.as_deref().or(r.entry_id.as_deref());
    if let Some(why) = not_to_send(&again, r, entry) {
        return not_sent(&again, format!("{why} (read again before sending)"));
    }
    if again.node != read.node || again.base != read.base || again.entry_id.is_none() {
        return not_sent(
            &again,
            "the pull request read again before sending is not the one read before".into(),
        );
    }
    let read = again;
    let answer = call(
        program,
        &[
            "api",
            "graphql",
            "--hostname",
            "github.com",
            "-f",
            &format!("query={DEQUEUE_MUTATION}"),
            "-f",
            &format!("id={}", read.node),
        ],
    );
    let (out, failure) = match answer {
        Ok(out) => (out, None),
        Err(GhError::Failed(f)) => (f.stdout.clone(), Some(f)),
        Err(e) => return after_dequeue(program, r, ahead, gh_why(&e)),
    };
    let unreadable = || match &failure {
        Some(f) => format!("{}, with no answer that can be read", f.message),
        None => "GitHub's answer could not be read".into(),
    };
    let Ok(v) = serde_json::from_str::<Value>(out.trim()) else {
        return after_dequeue(program, r, ahead, unreadable());
    };
    let errors: Vec<&Value> = v["errors"]
        .as_array()
        .map(|e| e.iter().collect())
        .unwrap_or_default();
    let data = &v["data"]["dequeuePullRequest"];
    if errors.is_empty() && data.is_object() {
        return DqOutcome::Ended {
            outcome: "dequeued",
            ahead,
            state: read.raw,
            why: String::new(),
        };
    }
    let definitive = !errors.is_empty()
        && data.is_null()
        && errors.iter().all(|e| {
            e["type"]
                .as_str()
                .is_some_and(|t| DEFINITIVE_GRAPHQL.contains(&t))
        });
    let message = errors
        .iter()
        .filter_map(|e| e["message"].as_str())
        .collect::<Vec<_>>()
        .join("; ");
    if definitive {
        return DqOutcome::Ended {
            outcome: "failed",
            ahead: Vec::new(),
            state: read.raw,
            why: format!("GitHub refused the dequeue: {message}"),
        };
    }
    after_dequeue(
        program,
        r,
        ahead,
        format!(
            "GitHub answered the dequeue with errors that do not say it was refused: {message}"
        ),
    )
}

/// A sent dequeue whose answer could not be read: read again, never sent again.
fn after_dequeue(program: &str, r: &Request, ahead: Vec<i64>, why: String) -> DqOutcome {
    match dq_read(program, r) {
        Ok(read) => {
            let out =
                read.state == "OPEN" && read.head.eq_ignore_ascii_case(&r.head) && !read.queued;
            DqOutcome::Ended {
                outcome: if out { "dequeued" } else { "unknown" },
                ahead: if out { ahead } else { Vec::new() },
                state: read.raw,
                why,
            }
        }
        Err(e) => DqOutcome::NoRead {
            sent: true,
            ahead: Some(ahead),
            why: format!("{why}; {e}"),
        },
    }
}

/// A request of an earlier start, or one this process sent and could not read: only read, and
/// every successful read ends it.
fn dequeue_read_only(program: &str, r: &Request, known: Option<Vec<i64>>) -> DqOutcome {
    let read = match dq_read(program, r) {
        Ok(read) => read,
        Err(e) => {
            return DqOutcome::NoRead {
                sent: false,
                ahead: known,
                why: e,
            };
        }
    };
    if read.state != "OPEN" || !read.head.eq_ignore_ascii_case(&r.head) {
        return DqOutcome::Ended {
            outcome: "moot",
            ahead: Vec::new(),
            state: read.raw,
            why: format!(
                "GitHub shows it {} at {}",
                read.state.to_lowercase(),
                read.head
            ),
        };
    }
    if read.queued {
        return DqOutcome::Ended {
            outcome: "unknown",
            ahead: Vec::new(),
            state: read.raw,
            why: "the dequeue may have been sent by an earlier start of makibad; GitHub shows it still queued, and it is not sent again".into(),
        };
    }
    let ahead = match known {
        Some(a) => a,
        None => match queue_entries(program, &r.repo, &read.base) {
            Ok(e) => all_ahead(&e, r.pr),
            Err(QueueErr::Read(e)) => {
                return DqOutcome::NoRead {
                    sent: false,
                    ahead: None,
                    why: e,
                };
            }
            Err(QueueErr::Incomplete(why)) => {
                return DqOutcome::Ended {
                    outcome: "unknown",
                    ahead: Vec::new(),
                    state: read.raw,
                    why: format!("out of the queue, but {why}, so what is ahead is not known"),
                };
            }
        },
    };
    DqOutcome::Ended {
        outcome: "dequeued",
        ahead,
        state: read.raw,
        why: "read after the fact".into(),
    }
}

/// The outcome of a dequeue request, on the loop's thread, in one transaction (nothing when it has
/// one already): `queue_dequeue_ended`; for `dequeued`, while the request's act or stay is still
/// the pull request's, its follow holds and its head is the run's newest, `merge_dequeued` (`why`
/// `unmergeable`) and the wait (`prwatch::unmergeable_wait`); the notice.
fn finish_dequeue(w: &StateWriter, r: &Request, o: &DqOutcome) -> Result<()> {
    let DqOutcome::Ended {
        outcome,
        ahead,
        state,
        why,
    } = o
    else {
        return Ok(());
    };
    w.transaction(|w| {
        let ended: bool = w.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'queue_dequeue_ended'
               AND json_extract(payload_json, '$.request') = ?1)",
            [r.id],
            |q| q.get(0),
        )?;
        if ended {
            return Ok(());
        }
        w.append_event(&NewEvent {
            kind: "queue_dequeue_ended",
            actor: Some("makibad"),
            payload: Some(&json!({"request": r.id, "repo": r.repo, "pr": r.pr, "head": r.head,
                                  "outcome": outcome, "ahead": ahead, "state": state,
                                  "why": why})),
            run_task_id: Some(&r.task),
            ..Default::default()
        })?;
        let at = format!("{}#{} at {}", r.repo, r.pr, r.head);
        match *outcome {
            "dequeued" => {
                let holds = prwatch::dequeue_key_holds(w.conn(), &r.repo, r.pr, r.key)?
                    && prwatch::followed(w.conn(), Some(&r.task))?
                        .iter()
                        .any(|f| !f.closed && f.pr == r.pr && f.repo.eq_ignore_ascii_case(&r.repo))
                    && prwatch::newest_head(w.conn(), &r.task)?
                        .is_some_and(|h| h.eq_ignore_ascii_case(&r.head));
                if holds {
                    let attempt = match r.key {
                        prwatch::DequeueKey::Act(a) => Some(a),
                        prwatch::DequeueKey::Stay(_) => None,
                    };
                    let base = state["baseRefName"].as_str().unwrap_or("its base");
                    let dequeued = door::merge_dequeued_unmergeable(
                        w, &r.task, &r.repo, r.pr, &r.head, attempt, ahead, base,
                    )?;
                    prwatch::unmergeable_wait(
                        w, &r.task, &r.repo, r.pr, &r.head, dequeued, ahead,
                        state["baseRefName"].as_str(),
                    )?;
                } else {
                    door::notice(
                        w,
                        AGENT_SECRETARY,
                        &r.task,
                        &format!(
                            "makibad took {at} out of the merge queue (its entry was UNMERGEABLE); its queue entry had already ended otherwise, so nothing more follows from makibad."
                        ),
                    )?;
                }
            }
            "failed" | "unknown" | "unreadable" => {
                door::notice(
                    w,
                    AGENT_SECRETARY,
                    &r.task,
                    &format!(
                        "makibad could not take {at} out of the merge queue (its entry is UNMERGEABLE): {why}. Take it out on GitHub; the PR watch tells you when it leaves the queue."
                    ),
                )?;
            }
            _ => {}
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    /// Issue 682: the stop waits at least as long as a lift that is taking its check off can
    /// still take: the dropping write and its read back, the landing call, and a whole restore,
    /// whose reads `restore` itself stops at `RESTORE_READS`.
    #[test]
    fn the_stop_waits_out_a_whole_restore() {
        use super::*;
        let before = json!({"strict": false, "checks": [{"context": "acceptance", "app_id": 1}]});
        // Every read fails at once: the restore makes all its reads and no write.
        let back = restore(
            "/nonexistent/makiba-test-gh",
            "o/r",
            "main",
            "acceptance",
            &before,
            Duration::ZERO,
        );
        assert!(!back.restored);
        assert_eq!(back.reads, RESTORE_READS);
        assert_eq!(back.tries, 0);
        let wait = retry_wait();
        assert!(
            restore_worst(wait)
                >= LIFT_CALL * (back.reads + RESTORE_TRIES) + wait * (RESTORE_READS - 1)
        );
        assert!(stop_wait() >= LIFT_CALL * 2 + CALL_TIMEOUT + restore_worst(wait));
        // The default: 2 x 30 s + 120 s + (8 + 3) x 30 s + 7 x 5 s.
        if std::env::var(LIFT_RETRY_ENV).is_err() {
            assert_eq!(stop_wait(), Duration::from_secs(545));
        }
    }

    /// Issue 682: after a dropping write whose answer was not read, a restore that read `before`
    /// back is not trusted: the lift ends not restored (the hold stays). An answered drop, or a
    /// restore that failed anyway, is left as it is.
    #[test]
    fn an_unanswered_drop_keeps_the_hold_though_the_list_reads_back() {
        use super::*;
        let before = json!({"strict": false, "checks": [{"context": "acceptance", "app_id": 1}]});
        let back = |restored: bool| Restore {
            restored,
            after: before.clone(),
            tries: 0,
            reads: 1,
            first_was_before: Some(true),
            why: None,
        };
        let r = unanswered_drop(back(true), true);
        assert!(!r.restored);
        assert!(
            r.why
                .as_deref()
                .is_some_and(|w| w.contains("answer was not read")),
            "{:?}",
            r.why
        );
        assert_eq!(r.after, before);
        let r = unanswered_drop(back(true), false);
        assert!(r.restored && r.why.is_none());
        let r = unanswered_drop(back(false), true);
        assert!(!r.restored && r.why.is_none());
    }

    /// Issue 682: a lift that ended before its first write took nothing off: its record says
    /// `restored` null, `dropped` false, and the list it read last, not the approved snapshot.
    #[test]
    fn a_lift_that_took_nothing_off_says_so() {
        use super::*;
        let now = json!({"strict": false, "checks": [{"context": "extra", "app_id": 1}]});
        let Outcome::Lifted { merge, end } =
            lift_not_sent("the list changed".into(), Value::Null, false, now.clone())
        else {
            panic!("not a lift's outcome");
        };
        assert!(matches!(*merge, Outcome::Failed { sent: false, .. }));
        assert_eq!(end["restored"], Value::Null, "{end}");
        assert_eq!(end["dropped"], json!(false), "{end}");
        assert_eq!(end["after"], now, "{end}");
        assert_eq!(end["tries"], json!(0), "{end}");
        let Outcome::Lifted { end, .. } =
            lift_not_sent("no read".into(), Value::Null, true, Value::Null)
        else {
            panic!("not a lift's outcome");
        };
        assert_eq!(end["after"], Value::Null, "{end}");
        assert_eq!(end["interrupted"], json!("stop"), "{end}");
    }

    /// Issue 682: while makibad stops, a lift's record that cannot be written does not end the
    /// wait for the other lifts: the one that reports later is still written.
    #[test]
    fn a_record_that_cannot_be_written_does_not_end_the_stop_wait() {
        use super::*;
        let w = StateWriter::new(crate::db::open_in_memory().unwrap()).unwrap();
        w.conn()
            .execute_batch(
                "CREATE TRIGGER refuse_first BEFORE INSERT ON events
                 WHEN json_extract(NEW.payload_json, '$.attempt') = 1
                 BEGIN SELECT RAISE(ABORT, 'refused'); END;",
            )
            .unwrap();
        fn attempt(id: i64) -> Attempt {
            Attempt {
                id,
                repo: "o/r".into(),
                pr: id,
                head: "a".repeat(40),
                method: "squash".into(),
                command: None,
                task: None,
                boot: boot().to_string(),
                lift: Some(json!({"check": "acceptance", "branch": "main"})),
                pending_id: None,
            }
        }
        let mut m = Merge::new();
        m.lifting.insert(1);
        m.lifting.insert(2);
        let tx = m.tx.clone();
        tx.send((
            attempt(1),
            Outcome::Enqueued {
                entry: json!({"id": "E1"}),
            },
        ))
        .unwrap();
        let late = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            tx.send((
                attempt(2),
                Outcome::Enqueued {
                    entry: json!({"id": "E2"}),
                },
            ))
            .unwrap();
        });
        m.stop_until(&w, Instant::now() + Duration::from_secs(20));
        late.join().unwrap();
        let written = |id: i64| -> i64 {
            w.conn()
                .query_row(
                    "SELECT count(*) FROM events WHERE kind = 'merge_enqueued'
                     AND json_extract(payload_json, '$.attempt') = ?1",
                    [id],
                    |r| r.get(0),
                )
                .unwrap()
        };
        assert_eq!(written(2), 1, "the later lift's record is written");
        assert_eq!(written(1), 0);
        assert_eq!(m.lifting, HashSet::from([1]));
    }

    /// Issue 682: a hold ends only when the check is required again as it was before the lift,
    /// bound to the same app; a check of that name from another app does not end it.
    #[test]
    fn a_lift_hold_ends_only_on_the_check_bound_as_before() {
        use serde_json::json;
        let before = json!({"strict": false, "checks": [
            {"context": "acceptance", "app_id": 15368}, {"context": "lint", "app_id": 15368}]});
        let back = json!({"strict": true, "checks": [
            {"context": "acceptance", "app_id": 15368}, {"context": "extra", "app_id": 1}]});
        assert!(super::requires_again(&before, "acceptance", &back));
        let other_app = json!({"strict": false, "checks": [
            {"context": "acceptance", "app_id": 4242}, {"context": "lint", "app_id": 15368}]});
        assert!(!super::requires_again(&before, "acceptance", &other_app));
        let gone = json!({"strict": false, "checks": [{"context": "lint", "app_id": 15368}]});
        assert!(!super::requires_again(&before, "acceptance", &gone));
        let any = json!({"strict": false, "checks": [{"context": "acceptance", "app_id": null}]});
        assert!(super::requires_again(&any, "acceptance", &any));
        assert!(!super::requires_again(&any, "acceptance", &before));
    }

    #[test]
    fn the_status_line_and_the_body_are_read_from_an_included_answer() {
        let (status, body) =
            super::http("HTTP/2.0 405 Method Not Allowed\r\nA: b\r\n\r\n{\"message\":\"no\"}")
                .unwrap();
        assert_eq!(status, 405);
        assert_eq!(body["message"], "no");
        assert_eq!(
            super::http("HTTP/1.1 502 Bad Gateway\n\n<html>").unwrap().0,
            502
        );
        assert!(super::http("{\"message\":\"no\"}").is_none());
        assert!(super::http("").is_none());
    }

    #[test]
    fn boot_is_128_bits_and_stays() {
        assert_eq!(super::boot().len(), 32);
        assert_eq!(super::boot(), super::boot());
    }

    // ---- the dequeue (Issue 575) ----------------------------------------------------------------

    use super::{DqOutcome, Request, dequeue, dequeue_read_only};
    use crate::daemon::prwatch::DequeueKey;

    /// A stand-in gh in a folder of its own: the pull request read answers the file `read` (or
    /// `read_paged` once the queue was read, `read_after` once the mutation was called), the queue read answers `page1` and, with a
    /// cursor, `page2`, and the mutation answers `mutation`; every mutation call is logged in
    /// `sent`. The folder and the program's path.
    fn stand_in() -> (tempfile::TempDir, String) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().display().to_string();
        let body = format!(
            r#"#!/bin/sh
d='{d}'
cursor=
for a in "$@"; do case "$a" in cursor=*) cursor=${{a#cursor=}} ;; esac; done
case "$*" in
  *dequeuePullRequest*) echo x >> "$d/sent"; cat "$d/mutation" ;;
  *mergeQueue\(*) touch "$d/paged"; if [ -n "$cursor" ]; then cat "$d/page2"; else cat "$d/page1"; fi ;;
  *baseRefName*) if [ -e "$d/sent" ] && [ -e "$d/read_after" ]; then cat "$d/read_after"; elif [ -e "$d/paged" ] && [ -e "$d/read_paged" ]; then cat "$d/read_paged"; else cat "$d/read"; fi ;;
  *) echo "unexpected: $*" >&2; exit 2 ;;
esac
"#
        );
        let path = dir.path().join("gh");
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let program = path.display().to_string();
        (dir, program)
    }

    fn put(dir: &tempfile::TempDir, name: &str, v: &serde_json::Value) {
        std::fs::write(dir.path().join(name), v.to_string()).unwrap();
    }

    fn sent(dir: &tempfile::TempDir) -> usize {
        std::fs::read_to_string(dir.path().join("sent"))
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }

    const HEAD: &str = "1111111111111111111111111111111111111111";

    fn request(boot: &str) -> Request {
        Request {
            id: 7,
            repo: "o/r".into(),
            pr: 1,
            head: HEAD.into(),
            task: "t".into(),
            key: DequeueKey::Act(3),
            entry_id: Some("MQE_1".into()),
            boot: boot.into(),
        }
    }

    fn pr(state: &str, queued: bool, position: i64) -> serde_json::Value {
        let entry = if queued {
            serde_json::json!({"id": "MQE_1", "state": "UNMERGEABLE", "position": position})
        } else {
            serde_json::Value::Null
        };
        serde_json::json!({"data": {"repository": {"pullRequest": {
            "id": "PR_1", "state": state, "headRefOid": HEAD, "baseRefName": "main",
            "isInMergeQueue": queued, "mergeQueueEntry": entry}}}})
    }

    fn page(entries: &[(i64, i64)], next: Option<&str>) -> serde_json::Value {
        let nodes: Vec<serde_json::Value> = entries
            .iter()
            .map(|(p, n)| serde_json::json!({"position": p, "pullRequest": {"number": n}}))
            .collect();
        serde_json::json!({"data": {"repository": {"mergeQueue": {"entries": {
            "pageInfo": {"hasNextPage": next.is_some(), "endCursor": next},
            "nodes": nodes}}}}})
    }

    fn ended(o: &DqOutcome) -> (&'static str, Vec<i64>) {
        match o {
            DqOutcome::Ended { outcome, ahead, .. } => (outcome, ahead.clone()),
            DqOutcome::NoRead { .. } => panic!("not ended: {o:?}"),
        }
    }

    /// A request of an earlier start is only read: still queued is `unknown` and nothing is sent;
    /// out of the queue at its head is `dequeued` with every entry now queued ahead; merged is
    /// `moot`.
    #[test]
    fn a_request_of_an_earlier_start_is_read_and_never_sent() {
        let (dir, gh) = stand_in();
        put(&dir, "page1", &page(&[(1, 2), (2, 4)], None));
        put(&dir, "read", &pr("OPEN", true, 3));
        let r = request("an earlier start");
        assert_eq!(ended(&dequeue_read_only(&gh, &r, None)).0, "unknown");
        assert_eq!(sent(&dir), 0, "an earlier start's request is never sent");
        put(&dir, "read", &pr("OPEN", false, 0));
        assert_eq!(
            ended(&dequeue_read_only(&gh, &r, None)),
            ("dequeued", vec![2, 4])
        );
        put(&dir, "read", &pr("MERGED", false, 0));
        assert_eq!(ended(&dequeue_read_only(&gh, &r, None)).0, "moot");
        assert_eq!(sent(&dir), 0);
    }

    /// A sent dequeue whose answer cannot be read is read again and never sent again: out of the
    /// queue is `dequeued`, still queued is `unknown`; the queue is read page after page for the
    /// entries ahead.
    #[test]
    fn a_sent_dequeue_whose_answer_cannot_be_read_is_read_not_sent_again() {
        let (dir, gh) = stand_in();
        put(&dir, "page1", &page(&[(1, 2)], Some("c1")));
        put(&dir, "page2", &page(&[(2, 4), (3, 1), (4, 5)], None));
        put(&dir, "read", &pr("OPEN", true, 3));
        std::fs::write(dir.path().join("mutation"), "not json").unwrap();
        put(&dir, "read_after", &pr("OPEN", false, 0));
        let r = request(super::boot());
        assert_eq!(ended(&dequeue(&gh, &r)), ("dequeued", vec![2, 4]));
        assert_eq!(sent(&dir), 1);

        // The entries ahead come from the queue's own snapshot, not the earlier read's position:
        // PR 5 moved ahead of it between the two reads.
        let (dir, gh) = stand_in();
        put(&dir, "page1", &page(&[(1, 2), (2, 5), (3, 1)], None));
        put(&dir, "read", &pr("OPEN", true, 2));
        put(
            &dir,
            "mutation",
            &serde_json::json!({"data": {"dequeuePullRequest": {"mergeQueueEntry": {"id": "MQE_1"}}}}),
        );
        assert_eq!(ended(&dequeue(&gh, &r)), ("dequeued", vec![2, 5]));
        let (dir, gh) = stand_in();
        put(&dir, "page1", &page(&[(1, 2), (2, 4)], None));
        put(&dir, "read", &pr("OPEN", true, 1));
        put(
            &dir,
            "mutation",
            &serde_json::json!({"data": {"dequeuePullRequest": {"mergeQueueEntry": {"id": "MQE_1"}}}}),
        );
        assert_eq!(
            ended(&dequeue(&gh, &r)),
            ("dequeued", vec![2, 4]),
            "missing from the snapshot: every entry is ahead"
        );

        let (dir, gh) = stand_in();
        put(&dir, "page1", &page(&[(1, 2), (2, 1)], None));
        put(&dir, "read", &pr("OPEN", true, 2));
        std::fs::write(dir.path().join("mutation"), "not json").unwrap();
        assert_eq!(ended(&dequeue(&gh, &r)).0, "unknown");
        assert_eq!(sent(&dir), 1, "sent once");
    }

    /// A queue longer than makibad reads is `failed` and nothing is sent; a read that shows
    /// another entry, or no longer `UNMERGEABLE`, is `not_sent`.
    #[test]
    fn a_queue_too_long_to_read_or_a_changed_entry_sends_nothing() {
        let (dir, gh) = stand_in();
        put(&dir, "page1", &page(&[(1, 2)], Some("c1")));
        put(&dir, "page2", &page(&[(2, 4)], Some("c2")));
        put(&dir, "read", &pr("OPEN", true, 9));
        let r = request(super::boot());
        assert_eq!(ended(&dequeue(&gh, &r)).0, "failed");
        assert_eq!(sent(&dir), 0, "an incomplete queue sends nothing");

        let mut other = pr("OPEN", true, 2);
        other["data"]["repository"]["pullRequest"]["mergeQueueEntry"]["id"] =
            serde_json::json!("MQE_9");
        put(&dir, "read", &other);
        assert_eq!(ended(&dequeue(&gh, &r)).0, "not_sent");
        let mut fine = pr("OPEN", true, 2);
        fine["data"]["repository"]["pullRequest"]["mergeQueueEntry"]["state"] =
            serde_json::json!("AWAITING_CHECKS");
        put(&dir, "read", &fine);
        assert_eq!(ended(&dequeue(&gh, &r)).0, "not_sent");
        assert_eq!(sent(&dir), 0);
    }

    /// Diff review round 2: the pull request updated and queued again while the queue's pages
    /// are read (another entry, another head, no longer `UNMERGEABLE`) is read again just before
    /// sending, and nothing is sent.
    #[test]
    fn an_entry_replaced_while_the_queue_is_read_is_not_dequeued() {
        let r = request(super::boot());
        let replaced = |f: &dyn Fn(&mut serde_json::Value)| {
            let mut v = pr("OPEN", true, 3);
            f(&mut v["data"]["repository"]["pullRequest"]);
            v
        };
        let cases: Vec<(&str, serde_json::Value)> = vec![
            (
                "another entry",
                replaced(&|p| p["mergeQueueEntry"]["id"] = serde_json::json!("MQE_2")),
            ),
            (
                "another head",
                replaced(&|p| p["headRefOid"] = serde_json::json!("2".repeat(40))),
            ),
            (
                "queued again, not yet UNMERGEABLE",
                replaced(&|p| p["mergeQueueEntry"]["state"] = serde_json::json!("AWAITING_CHECKS")),
            ),
            ("out of the queue", pr("OPEN", false, 0)),
        ];
        for (what, paged) in cases {
            let (dir, gh) = stand_in();
            put(&dir, "page1", &page(&[(1, 2), (2, 1)], None));
            put(&dir, "read", &pr("OPEN", true, 2));
            put(&dir, "read_paged", &paged);
            put(
                &dir,
                "mutation",
                &serde_json::json!({"data": {"dequeuePullRequest": {"mergeQueueEntry": {"id": "MQE_1"}}}}),
            );
            let o = dequeue(&gh, &r);
            assert_eq!(ended(&o).0, "not_sent", "{what}: {o:?}");
            assert_eq!(sent(&dir), 0, "{what}: nothing sent");
        }
    }

    /// Diff review round 1: an entry of the queue without a readable position or pull request
    /// (GitHub's fields are nullable) is never skipped: before sending it is `failed` and nothing
    /// is sent; an earlier start's request read out of the queue is `unknown`, never `dequeued`
    /// with an entry ahead missing.
    #[test]
    fn a_queue_entry_without_a_position_or_pull_request_sends_nothing() {
        let blank = |node: serde_json::Value| {
            serde_json::json!({"data": {"repository": {"mergeQueue": {"entries": {
                "pageInfo": {"hasNextPage": false, "endCursor": null},
                "nodes": [{"position": 1, "pullRequest": {"number": 2}}, node,
                          {"position": 3, "pullRequest": {"number": 1}}]}}}}})
        };
        let r = request(super::boot());
        for node in [
            serde_json::json!({"position": 2, "pullRequest": null}),
            serde_json::json!({"position": null, "pullRequest": {"number": 4}}),
            serde_json::Value::Null,
        ] {
            let (dir, gh) = stand_in();
            put(&dir, "page1", &blank(node.clone()));
            put(&dir, "read", &pr("OPEN", true, 3));
            let o = dequeue(&gh, &r);
            assert_eq!(ended(&o).0, "failed", "{node}: {o:?}");
            assert_eq!(sent(&dir), 0, "{node}: nothing sent");
            put(&dir, "read", &pr("OPEN", false, 0));
            let o = dequeue_read_only(&gh, &request("an earlier start"), None);
            assert_eq!(ended(&o).0, "unknown", "{node}: {o:?}");
            assert_eq!(sent(&dir), 0);
        }
    }
}
