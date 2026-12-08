//! What the organization's terminals report, written down as it happens (spec section 10):
//! `terminal_status`, `terminal_turn` and `terminal_gone`, for terminals that carry this
//! organization's `makiba.org` and tied to their run by `makiba.task_id`.
//!
//! The monitor lives as long as the daemon and is fed every `BaseEvent` of the subscription. It
//! keeps, per terminal, the tags and whether it exited (a removal carries only an id), the last
//! status that was written and the last turn that was written. A status identical to the last
//! written one is not written again; the record is updated only after the write succeeded.
//! A `Resync` rebuilds that memory from what is recorded and reconciles it with the base's list
//! (`recover.rs`, M2-5).
//!
//! An event is queued when it arrives, with the time it arrived, and written in arrival order.
//! One the database refused stays at the head of the queue and is tried again on every tick, with
//! its arrival time as `occurred_at`, for the retry window (`RETRY`, Issue 181); after it the event
//! is dropped, said in the log and recorded as `observation_lost` once the database takes writes.
//! A `Resync` is never dropped.
//!
//! Test seam (Issue 571): with `MAKIBA_WRITE_LOST_MARK` naming a file, the monitor appends to it,
//! when it drops an event, one JSON line per record it will write as `observation_lost`, before
//! that record is written. A test that holds the write lock reads it to know the event is dropped,
//! which nothing in the ledger can show while the lock is held.
//!
//! Test seam (Issue 606): with `MAKIBA_WRITE_KEPT_MARK` naming a file, the monitor appends to it,
//! when the database first refuses an event that it keeps for retry, one JSON line per record the
//! event would write (the shape of the lost mark's lines). A test that holds the write lock reads
//! it to know the monitor's write met the lock.

use crate::base::{BaseEvent, BlockKind, State, Terminal, TerminalEvent, TerminalRef};
use crate::db::writer::{NewEvent, StateWriter};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long an event the database refused is tried again before it is recorded as lost.
pub const RETRY: Duration = Duration::from_secs(60);
/// The test seam that sets the retry window in milliseconds (spec section 10).
pub const RETRY_ENV: &str = "MAKIBA_WRITE_RETRY_MS";

/// The test seam that names the file the monitor marks a dropped event in (spec section 2).
pub const LOST_MARK_ENV: &str = "MAKIBA_WRITE_LOST_MARK";

/// The test seam that names the file the monitor marks an event refused and kept for retry in
/// (spec section 2).
pub const KEPT_MARK_ENV: &str = "MAKIBA_WRITE_KEPT_MARK";

/// The mark file a test seam names, if it is set and not empty.
fn mark_from_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// The retry window: the seam when it holds a number, otherwise `RETRY`.
pub fn retry_from_env() -> Duration {
    std::env::var(RETRY_ENV)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(RETRY)
}

/// The last status written for a terminal: what is compared, nothing else.
pub(super) type Written = (State, Option<BlockKind>, Option<String>);

#[derive(Clone)]
pub(super) struct Tracked {
    pub(super) tags: BTreeMap<String, String>,
    pub(super) exited: bool,
}

/// What the monitor remembers. Cloned for a resync, so a rolled-back one leaves it as it was.
#[derive(Clone, Default)]
pub(super) struct Memory {
    pub(super) tracked: HashMap<TerminalRef, Tracked>,
    status: HashMap<TerminalRef, Written>,
    turn: HashMap<TerminalRef, u64>,
    /// A stop's count only (Issue 1204): whether the last `terminal_status` or `terminal_gone`
    /// counted as lost for a terminal is a gone, read in place of the ledger's last one.
    assumed_gone: HashMap<TerminalRef, bool>,
    /// The arrival time of the event being written: its records' `occurred_at`.
    at: Option<String>,
}

/// An event waiting to be written: its arrival time (as received, and as the database writes
/// times once SQLite formatted it), and when it was first refused.
struct Queued {
    event: BaseEvent,
    seen: SystemTime,
    at: Option<String>,
    refused: Option<Instant>,
}

pub struct Monitor {
    org: String,
    mem: Memory,
    /// A `Resync` has been handled: the next is not the start.
    started: bool,
    /// The events not yet written, oldest first.
    queue: VecDeque<Queued>,
    /// `observation_lost` payloads not yet written.
    lost: Vec<Value>,
    window: Duration,
    /// The file a dropped event is marked in (`LOST_MARK_ENV`), if set.
    mark: Option<PathBuf>,
    /// The file an event refused and kept for retry is marked in (`KEPT_MARK_ENV`), if set.
    kept_mark: Option<PathBuf>,
}

/// The identity of a terminal in the records: its `makiba.spawn` tag as it is, `None` without one.
/// Never made up here (spec section 10).
pub(super) fn spawn_of(tags: &BTreeMap<String, String>) -> Option<String> {
    tags.get(crate::spec::TAG_SPAWN).cloned()
}

pub(super) fn mine(org: &str, tags: &BTreeMap<String, String>) -> bool {
    tags.get("makiba.org").map(String::as_str) == Some(org)
}

fn state_name(s: State) -> &'static str {
    match s {
        State::Idle => "idle",
        State::Working => "working",
        State::Blocked => "blocked",
        State::Done => "done",
        State::Error => "error",
    }
}

pub(super) fn parse_state(s: &str) -> Option<State> {
    [
        State::Idle,
        State::Working,
        State::Blocked,
        State::Done,
        State::Error,
    ]
    .into_iter()
    .find(|&x| state_name(x) == s)
}

fn kind_name(k: BlockKind) -> &'static str {
    match k {
        BlockKind::Permission => "permission",
        BlockKind::Question => "question",
        BlockKind::Auth => "auth",
    }
}

pub(super) fn parse_kind(s: &str) -> Option<BlockKind> {
    [BlockKind::Permission, BlockKind::Question, BlockKind::Auth]
        .into_iter()
        .find(|&x| kind_name(x) == s)
}

impl Monitor {
    /// `org` is the value of `makiba.org` of this daemon's own organization; the retry window is
    /// read from the environment (`retry_from_env`).
    pub fn new(org: &str) -> Monitor {
        let window = retry_from_env();
        Monitor {
            org: org.into(),
            mem: Memory::default(),
            started: false,
            queue: VecDeque::new(),
            lost: Vec::new(),
            window,
            mark: mark_from_env(LOST_MARK_ENV),
            kept_mark: mark_from_env(KEPT_MARK_ENV),
        }
    }

    /// A `Resync` has been handled and none is waiting: the view is built.
    pub fn reconciled(&self) -> bool {
        self.started
            && !self
                .queue
                .iter()
                .any(|q| matches!(q.event, BaseEvent::Resync(_)))
    }

    /// Queue an event with `seen`, the time the subscription received it, formatted by SQLite
    /// (which takes no lock for it).
    pub fn push(&mut self, w: &StateWriter, event: BaseEvent, seen: SystemTime) {
        self.queue.push_back(Queued {
            event,
            seen,
            at: time_text(w, seen),
            refused: None,
        });
    }

    /// Issue 1223: the time before which every event received is written, as its records or as
    /// its `observation_lost`: the earliest of `cutoff` (when the tick's intake began; every event
    /// stamped before it was taken in), the arrival of every event still queued, and the
    /// `observed_at` of every loss not yet written. A queued event whose time could not be
    /// formatted is formatted again here (and keeps it for its write); `None`, no mark, while any
    /// pending event or loss has no known time.
    pub fn written_through(&mut self, w: &StateWriter, cutoff: &str) -> Option<String> {
        for q in self.queue.iter_mut().filter(|q| q.at.is_none()) {
            q.at = time_text(w, q.seen);
        }
        let queued = self.queue.iter().map(|q| q.at.as_deref());
        let lost = self.lost.iter().map(|p| p["observed_at"].as_str());
        queued
            .chain(lost)
            .chain(std::iter::once(Some(cutoff)))
            .collect::<Option<Vec<&str>>>()?
            .into_iter()
            .min()
            .map(str::to_string)
    }

    /// Write what is queued, in order, until the database refuses one; called on every tick.
    /// An event whose arrival time cannot be formatted yet waits, as a refused one does, for the
    /// retry window, so its records carry its arrival (Issue 1223); past it, it is dated at its
    /// write.
    pub fn drain(&mut self, w: &StateWriter) {
        self.write_lost(w);
        while let Some(q) = self.queue.front_mut() {
            if q.at.is_none() {
                q.at = time_text(w, q.seen);
            }
            if q.at.is_none() {
                let first = q.refused.is_none();
                let since = *q.refused.get_or_insert_with(Instant::now);
                if since.elapsed() < self.window {
                    if first {
                        eprintln!("makibad: cannot read a terminal event's time (tried again)");
                    }
                    break;
                }
            }
            let event = q.event.clone();
            self.mem.at = q.at.clone();
            let result = self.handle(w, event);
            self.mem.at = None;
            let Err(e) = result else {
                self.queue.pop_front();
                continue;
            };
            let q = self.queue.front_mut().expect("the head was just tried");
            let first = q.refused.is_none();
            let since = *q.refused.get_or_insert_with(Instant::now);
            if !matches!(q.event, BaseEvent::Resync(_)) && since.elapsed() >= self.window {
                let q = self.queue.pop_front().expect("the head was just tried");
                eprintln!(
                    "makibad: lost a terminal event after {} ms of retries: {e}",
                    since.elapsed().as_millis()
                );
                let lost = self.records(&q, &e);
                mark(self.mark.as_ref(), &lost, "a dropped event");
                self.lost.extend(lost);
                continue;
            }
            if first {
                eprintln!("makibad: cannot record a terminal event (tried again): {e}");
                if self.kept_mark.is_some() {
                    let q = self.queue.front().expect("the head was just tried");
                    let kept = self.records(q, &e);
                    mark(self.kept_mark.as_ref(), &kept, "an event kept for retry");
                }
            }
            break;
        }
        self.write_lost(w);
    }

    /// The `observation_lost` payloads of `q`, refused with `e`: one per record it would write.
    fn records(&self, q: &Queued, e: &crate::db::Error) -> Vec<Value> {
        payloads(
            self.mem.unwritten(&self.org, &q.event),
            q.at.as_deref(),
            &e.to_string(),
        )
    }

    /// At a stop (Issue 1204): every queued event is tried once, in order; the first one the
    /// database refuses, and every one after it, is recorded as lost, one `observation_lost` per
    /// record it would still have written. `ready` false (the subscription was never recorded):
    /// nothing is written before `dispatcher_started`, so every queued event is lost. The losses,
    /// with any left from before, are written once; one the database still refuses is said in the
    /// log, one line each.
    pub fn stop(&mut self, w: &StateWriter, ready: bool) {
        let queued = self.queue.len();
        let mut written = 0;
        let mut refusal =
            (!ready).then(|| "makibad stopped before the subscription was recorded".to_string());
        // What the events not written would have changed, as if each had been written.
        let mut assumed: Option<Memory> = None;
        while let Some(q) = self.queue.pop_front() {
            if refusal.is_none() {
                self.mem.at = q.at.clone();
                let result = self.handle(w, q.event.clone());
                self.mem.at = None;
                match result {
                    Ok(()) => {
                        written += 1;
                        continue;
                    }
                    Err(e) => {
                        if matches!(q.event, BaseEvent::Resync(_)) {
                            eprintln!("makibad: a stop could not write a resync of the base: {e}");
                        }
                        refusal = Some(e.to_string());
                    }
                }
            }
            let error = refusal.as_deref().unwrap_or_default();
            let mem = assumed.get_or_insert_with(|| self.mem.clone());
            let lost = payloads(mem.lose(w, &self.org, &q.event), q.at.as_deref(), error);
            mark(self.mark.as_ref(), &lost, "an event lost at the stop");
            self.lost.extend(lost);
        }
        if queued > 0 {
            eprintln!(
                "makibad: at the stop, {queued} terminal event(s) were queued: {written} written, \
                 {} recorded as lost",
                queued - written
            );
        }
        self.write_lost(w);
        for p in self.lost.drain(..) {
            eprintln!("makibad: a stop could not record a lost terminal record: {p}");
        }
    }

    /// The losses recorded so far, each once; one the database refuses waits for the next tick.
    fn write_lost(&mut self, w: &StateWriter) {
        while let Some(p) = self.lost.first() {
            let task = p["task_id"].as_str().map(str::to_string);
            if append(w, "observation_lost", task.as_deref(), p).is_err() {
                return;
            }
            self.lost.remove(0);
        }
    }

    pub(super) fn handle(&mut self, w: &StateWriter, event: BaseEvent) -> crate::db::Result<()> {
        match event {
            BaseEvent::Resync(list) => self.resync(w, list),
            BaseEvent::Event(TerminalEvent::Created(t) | TerminalEvent::StatusChanged(t)) => {
                self.mem.observe(&self.org, w, &t)
            }
            BaseEvent::Event(TerminalEvent::Exited(t)) => {
                self.mem.observe(&self.org, w, &t)?;
                self.mem.gone(w, &t.id, Some(t.exit_code), "exited")
            }
            BaseEvent::Event(TerminalEvent::Removed(id)) => {
                let result = self.mem.gone(w, &id, None, "removed");
                if result.is_ok() {
                    self.mem.forget(&id);
                }
                result
            }
        }
    }

    /// Rebuild the view from `list` in one transaction (`recover.rs`). The memory changes only
    /// when it commits; on a failure the `Resync` stays queued.
    fn resync(&mut self, w: &StateWriter, list: Vec<Terminal>) -> crate::db::Result<()> {
        let reason = if self.started { "resync" } else { "start" };
        let mut mem = self.mem.clone();
        w.transaction(|w| super::recover::rebuild(w, &self.org, &mut mem, &list, reason))?;
        self.mem = mem;
        self.started = true;
        Ok(())
    }
}

/// `at` as the database writes times, formatted by SQLite (which takes no lock for it).
pub(super) fn time_text(w: &StateWriter, at: SystemTime) -> Option<String> {
    let secs = at
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    w.conn()
        .query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1, 'unixepoch')",
            [secs],
            |r| r.get(0),
        )
        .ok()
}

/// The test seams: one line per record, appended to the mark file `path` if one is named. A mark
/// that cannot be written is said in the log; the monitor goes on.
fn mark(path: Option<&PathBuf>, records: &[Value], what: &str) {
    let Some(path) = path else {
        return;
    };
    let text: String = records.iter().map(|p| format!("{p}\n")).collect();
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut f| f.write_all(text.as_bytes()));
    if let Err(e) = written {
        eprintln!("makibad: cannot mark {what} in {}: {e}", path.display());
    }
}

impl Memory {
    pub(super) fn forget(&mut self, id: &TerminalRef) {
        self.tracked.remove(id);
        self.status.remove(id);
        self.turn.remove(id);
        self.assumed_gone.remove(id);
    }

    /// A terminal address now carries another identity than the one remembered for it: nothing
    /// remembered under that address belongs to the new terminal.
    pub(super) fn retag(&mut self, t: &Terminal) {
        if let Some(old) = self.tracked.get(&t.id)
            && spawn_of(&old.tags) != spawn_of(&t.tags)
        {
            self.forget(&t.id);
        }
    }

    /// What was recorded for a terminal before this process started.
    pub(super) fn restore(&mut self, id: &TerminalRef, status: Option<Written>, turn: Option<u64>) {
        if let Some(s) = status {
            self.status.insert(id.clone(), s);
        }
        if let Some(t) = turn {
            self.turn.insert(id.clone(), t);
        }
    }

    /// The status and turn of a terminal of ours, each written if it differs from the last written.
    pub(super) fn observe(
        &mut self,
        org: &str,
        w: &StateWriter,
        t: &Terminal,
    ) -> crate::db::Result<()> {
        if !mine(org, &t.tags) {
            return Ok(());
        }
        self.retag(t);
        let tracked = self.tracked.entry(t.id.clone()).or_insert(Tracked {
            tags: t.tags.clone(),
            exited: false,
        });
        tracked.tags = t.tags.clone();
        let task = t.tags.get("makiba.task_id").cloned();
        let role = t.tags.get("makiba.role").cloned();
        let spawn = spawn_of(&t.tags);
        // An absent status does not erase the last one written.
        if let Some(s) = &t.status {
            let now: Written = (s.state, s.kind, s.msg.clone());
            if self.status.get(&t.id) != Some(&now) {
                let payload = json!({
                    "task_id": task, "role": role, "spawn_id": spawn,
                    "state": state_name(s.state), "kind": s.kind.map(kind_name), "msg": s.msg,
                });
                append_at(
                    w,
                    "terminal_status",
                    task.as_deref(),
                    &payload,
                    self.at.as_deref(),
                )?;
                self.status.insert(t.id.clone(), now);
            }
        }
        // The turn is tracked on its own: an identical status must not hide a turn end.
        if let Some(turn) = t.turn
            && turn > self.turn.get(&t.id).copied().unwrap_or(0)
        {
            let payload = json!({
                "task_id": task, "role": role, "spawn_id": spawn, "turn": turn,
            });
            append_at(
                w,
                "terminal_turn",
                task.as_deref(),
                &payload,
                self.at.as_deref(),
            )?;
            self.turn.insert(t.id.clone(), turn);
        }
        Ok(())
    }

    /// One `terminal_gone` per terminal: an exit is followed by a removal that adds nothing.
    /// `exit_code` is `Some` when the base reported an exit.
    pub(super) fn gone(
        &mut self,
        w: &StateWriter,
        id: &TerminalRef,
        exit_code: Option<Option<i32>>,
        reason: &str,
    ) -> crate::db::Result<()> {
        let Some(tracked) = self.tracked.get_mut(id) else {
            return Ok(());
        };
        if tracked.exited {
            return Ok(());
        }
        let task = tracked.tags.get("makiba.task_id").cloned();
        let role = tracked.tags.get("makiba.role").cloned();
        let spawn = spawn_of(&tracked.tags);
        let payload = json!({
            "task_id": task, "role": role, "spawn_id": spawn, "reason": reason,
            "exit_code": exit_code.flatten(),
        });
        append_at(
            w,
            "terminal_gone",
            task.as_deref(),
            &payload,
            self.at.as_deref(),
        )?;
        tracked.exited = true;
        Ok(())
    }
}

/// Kind, task, role and spawn of a record.
type Lost = (&'static str, Option<String>, Option<String>, Option<String>);

/// The `observation_lost` payloads of `lost`, observed at `at` and refused with `error`.
fn payloads(lost: Vec<Lost>, at: Option<&str>, error: &str) -> Vec<Value> {
    lost.into_iter()
        .map(|(kind, task, role, spawn)| {
            json!({
                "kind": kind, "task_id": task, "role": role, "spawn_id": spawn,
                "observed_at": at, "error": error,
            })
        })
        .collect()
}

impl Memory {
    /// The records `event` would still write, as `handle` and `rebuild` decide them, and the
    /// memory advanced as if they had been written: a stop counts each lost record once
    /// (Issue 1204). An identity change at an address is applied before deciding, as `observe`
    /// applies it. For a `Resync`, a terminal the memory does not know under its identity is
    /// first restored from what is recorded, as `rebuild` restores it, so a record already written
    /// is not counted as lost.
    fn lose(&mut self, w: &StateWriter, org: &str, event: &BaseEvent) -> Vec<Lost> {
        match event {
            BaseEvent::Resync(list) => {
                let ours: Vec<&Terminal> = list.iter().filter(|t| mine(org, &t.tags)).collect();
                let vanished: Vec<TerminalRef> = self
                    .tracked
                    .keys()
                    .filter(|id| !ours.iter().any(|t| &t.id == *id))
                    .cloned()
                    .collect();
                let mut out = Vec::new();
                for id in vanished {
                    out.extend(self.lose_gone(&id));
                    self.forget(&id);
                }
                for t in ours {
                    let known = self
                        .tracked
                        .get(&t.id)
                        .is_some_and(|tr| spawn_of(&tr.tags) == spawn_of(&t.tags));
                    if !known {
                        self.retag(t);
                        // A read: a refused write does not stop it. One that fails counts
                        // from the memory alone.
                        let _ = super::recover::restore(w, self, t);
                    }
                    out.extend(self.lose_seen(org, t, false));
                    // As `rebuild` decides it after its writes: the terminal's exit is what its
                    // last status or gone says, here the last one counted, else the ledger's.
                    let recorded = !t.alive
                        && match self.assumed_gone.get(&t.id) {
                            Some(&gone) => gone,
                            None => super::recover::recorded_gone(w, t).unwrap_or(false),
                        };
                    if let Some(tr) = self.tracked.get_mut(&t.id) {
                        tr.exited = recorded;
                    }
                    if !t.alive {
                        out.extend(self.lose_gone(&t.id));
                    }
                }
                out
            }
            BaseEvent::Event(TerminalEvent::Removed(id)) => {
                let out = self.lose_gone(id);
                self.forget(id);
                out
            }
            BaseEvent::Event(TerminalEvent::Created(t) | TerminalEvent::StatusChanged(t)) => {
                self.lose_seen(org, t, false)
            }
            BaseEvent::Event(TerminalEvent::Exited(t)) => self.lose_seen(org, t, true),
        }
    }

    /// As `observe`, and `gone` when `exited`, without writing.
    fn lose_seen(&mut self, org: &str, t: &Terminal, exited: bool) -> Vec<Lost> {
        if !mine(org, &t.tags) {
            return Vec::new();
        }
        self.retag(t);
        self.tracked
            .entry(t.id.clone())
            .or_insert(Tracked {
                tags: t.tags.clone(),
                exited: false,
            })
            .tags = t.tags.clone();
        let task = t.tags.get("makiba.task_id").cloned();
        let role = t.tags.get("makiba.role").cloned();
        let spawn = spawn_of(&t.tags);
        let mut out = Vec::new();
        if let Some(s) = &t.status {
            let now: Written = (s.state, s.kind, s.msg.clone());
            if self.status.get(&t.id) != Some(&now) {
                out.push(("terminal_status", task.clone(), role.clone(), spawn.clone()));
                self.status.insert(t.id.clone(), now);
                self.assumed_gone.insert(t.id.clone(), false);
            }
        }
        if let Some(turn) = t.turn
            && turn > self.turn.get(&t.id).copied().unwrap_or(0)
        {
            out.push(("terminal_turn", task, role, spawn));
            self.turn.insert(t.id.clone(), turn);
        }
        if exited {
            out.extend(self.lose_gone(&t.id));
        }
        out
    }

    /// As `gone`, without writing.
    fn lose_gone(&mut self, id: &TerminalRef) -> Vec<Lost> {
        let Some(tr) = self.tracked.get_mut(id).filter(|tr| !tr.exited) else {
            return Vec::new();
        };
        tr.exited = true;
        self.assumed_gone.insert(id.clone(), true);
        vec![(
            "terminal_gone",
            tr.tags.get("makiba.task_id").cloned(),
            tr.tags.get("makiba.role").cloned(),
            spawn_of(&tr.tags),
        )]
    }

    /// The records an event would still write, as `observe` and `gone` decide them.
    fn unwritten(&self, org: &str, event: &BaseEvent) -> Vec<Lost> {
        let ident = |tags: &BTreeMap<String, String>| {
            (
                tags.get("makiba.task_id").cloned(),
                tags.get("makiba.role").cloned(),
                spawn_of(tags),
            )
        };
        let mut out = Vec::new();
        let gone = |id: &TerminalRef, out: &mut Vec<Lost>| {
            if let Some(tr) = self.tracked.get(id).filter(|tr| !tr.exited) {
                let (task, role, spawn) = ident(&tr.tags);
                out.push(("terminal_gone", task, role, spawn));
            }
        };
        match event {
            BaseEvent::Resync(_) => {}
            BaseEvent::Event(TerminalEvent::Removed(id)) => gone(id, &mut out),
            BaseEvent::Event(
                TerminalEvent::Created(t)
                | TerminalEvent::StatusChanged(t)
                | TerminalEvent::Exited(t),
            ) => {
                if !mine(org, &t.tags) {
                    return out;
                }
                let (task, role, spawn) = ident(&t.tags);
                if let Some(s) = &t.status
                    && self.status.get(&t.id) != Some(&(s.state, s.kind, s.msg.clone()))
                {
                    out.push(("terminal_status", task.clone(), role.clone(), spawn.clone()));
                }
                if let Some(turn) = t.turn
                    && turn > self.turn.get(&t.id).copied().unwrap_or(0)
                {
                    out.push(("terminal_turn", task.clone(), role.clone(), spawn.clone()));
                }
                if matches!(event, BaseEvent::Event(TerminalEvent::Exited(_))) {
                    match self.tracked.get(&t.id) {
                        Some(_) => gone(&t.id, &mut out),
                        None => out.push(("terminal_gone", task, role, spawn)),
                    }
                }
            }
        }
        out
    }
}

pub(super) fn append(
    w: &StateWriter,
    kind: &str,
    task: Option<&str>,
    payload: &Value,
) -> crate::db::Result<()> {
    append_at(w, kind, task, payload, None)
}

/// As `append`, at `at` (now when `None`).
fn append_at(
    w: &StateWriter,
    kind: &str,
    task: Option<&str>,
    payload: &Value,
    at: Option<&str>,
) -> crate::db::Result<()> {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(payload),
        occurred_at: at,
        run_task_id: task,
        ..Default::default()
    })
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::Status;

    fn term(state: Option<State>, turn: Option<u64>, org: &str) -> Terminal {
        Terminal {
            id: TerminalRef("t".into()),
            name: "t".into(),
            tags: BTreeMap::from([
                ("makiba.org".to_string(), org.to_string()),
                ("makiba.task_id".to_string(), "k".to_string()),
            ]),
            status: state.map(|state| Status {
                state,
                kind: None,
                msg: None,
            }),
            turn,
            alive: true,
            replaced: false,
            exit_code: None,
        }
    }

    fn run(events: Vec<TerminalEvent>) -> Vec<(String, Value)> {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        let mut m = Monitor::new("me");
        for e in events {
            m.handle(&w, BaseEvent::Event(e)).unwrap();
        }
        let mut q = w
            .conn()
            .prepare("SELECT kind, payload_json FROM events ORDER BY id")
            .unwrap();
        q.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                serde_json::from_str(&r.get::<_, String>(1)?).unwrap(),
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    fn states(got: &[(String, Value)]) -> Vec<String> {
        got.iter()
            .map(|(k, p)| format!("{k}:{}", p["state"].as_str().unwrap_or("")))
            .collect()
    }

    #[test]
    fn only_the_last_record_is_compared_and_an_absent_status_erases_nothing() {
        use State::{Blocked, Working};
        let ev = |s| TerminalEvent::StatusChanged(term(s, None, "me"));
        let got = run(vec![
            ev(Some(Working)),
            ev(Some(Working)),
            ev(None),
            ev(Some(Working)),
            ev(Some(Blocked)),
            ev(Some(Working)),
        ]);
        assert_eq!(
            states(&got),
            [
                "terminal_status:working",
                "terminal_status:blocked",
                "terminal_status:working"
            ]
        );
    }

    #[test]
    fn a_turn_is_written_although_the_status_is_the_same() {
        let ev = |turn| TerminalEvent::StatusChanged(term(Some(State::Idle), Some(turn), "me"));
        let got = run(vec![ev(0), ev(1), ev(1), ev(2)]);
        let kinds: Vec<_> = got.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(kinds, ["terminal_status", "terminal_turn", "terminal_turn"]);
        assert_eq!(got[2].1["turn"], 2);
    }

    #[test]
    fn a_removal_is_a_gone_unless_the_terminal_exited_first_and_foreign_ones_are_ignored() {
        let id = TerminalRef("t".into());
        let removed = run(vec![
            TerminalEvent::Created(term(None, None, "me")),
            TerminalEvent::Removed(id.clone()),
        ]);
        assert_eq!(removed[0].0, "terminal_gone");
        assert_eq!(removed[0].1["reason"], "removed");
        assert_eq!(removed[0].1["exit_code"], Value::Null);

        let mut dead = term(Some(State::Done), None, "me");
        (dead.alive, dead.exit_code) = (false, Some(3));
        let exited = run(vec![
            TerminalEvent::Exited(dead),
            TerminalEvent::Removed(id.clone()),
        ]);
        let gone: Vec<_> = exited
            .iter()
            .filter(|(k, _)| k == "terminal_gone")
            .collect();
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].1["exit_code"], 3);

        let foreign = run(vec![
            TerminalEvent::StatusChanged(term(Some(State::Working), Some(1), "other")),
            TerminalEvent::Removed(id),
        ]);
        assert!(foreign.is_empty());
    }

    /// An address that comes back with another `makiba.spawn` inherits nothing of the old one.
    #[test]
    fn a_reused_address_with_another_identity_starts_clean() {
        let with = |spawn: &str, state| {
            let mut t = term(Some(state), Some(1), "me");
            t.tags.insert("makiba.spawn".into(), spawn.into());
            TerminalEvent::StatusChanged(t)
        };
        let got = run(vec![
            with("a", State::Working),
            with("b", State::Working),
            with("b", State::Working),
        ]);
        let spawns: Vec<_> = got
            .iter()
            .map(|(k, p)| format!("{k}:{}", p["spawn_id"].as_str().unwrap()))
            .collect();
        assert_eq!(
            spawns,
            [
                "terminal_status:a",
                "terminal_turn:a",
                "terminal_status:b",
                "terminal_turn:b"
            ]
        );
    }

    fn spawned(spawn: &str, state: State, turn: u64) -> Terminal {
        let mut t = term(Some(state), Some(turn), "me");
        t.tags.insert("makiba.spawn".into(), spawn.into());
        t
    }

    fn ev(e: TerminalEvent) -> BaseEvent {
        BaseEvent::Event(e)
    }

    /// Issue 1204: the records a stop marks lost while another connection holds the write lock,
    /// as `kind:spawn_id`, in order.
    fn lost_at_a_locked_stop(events: Vec<BaseEvent>) -> Vec<String> {
        lost_at_a_locked_stop_after(|_, _| {}, events)
    }

    /// As `lost_at_a_locked_stop`, with `seed` written to the ledger before the lock is taken.
    fn lost_at_a_locked_stop_after(
        seed: impl FnOnce(&StateWriter, &mut Monitor),
        events: Vec<BaseEvent>,
    ) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let w = StateWriter::open(&path).unwrap();
        let mut m = Monitor::new("me");
        seed(&w, &mut m);
        w.conn().busy_timeout(Duration::from_millis(50)).unwrap();
        let lock = crate::db::open(&path).unwrap();
        lock.execute_batch("BEGIN IMMEDIATE").unwrap();
        m.mark = Some(dir.path().join("lost.mark"));
        for e in events {
            m.push(&w, e, SystemTime::now());
        }
        m.stop(&w, true);
        lock.execute_batch("COMMIT").unwrap();
        let text = std::fs::read_to_string(dir.path().join("lost.mark")).unwrap_or_default();
        text.lines()
            .map(|l| {
                let v: Value = serde_json::from_str(l).unwrap();
                assert!(v["observed_at"].is_string(), "no arrival time: {v}");
                format!(
                    "{}:{}",
                    v["kind"].as_str().unwrap(),
                    v["spawn_id"].as_str().unwrap_or("")
                )
            })
            .collect()
    }

    /// Issue 1204: a queue the database takes at the stop is written, in order, at the arrival
    /// times, and nothing is lost.
    #[test]
    fn a_stop_writes_the_queue_when_the_database_takes_writes() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        let mut m = Monitor::new("me");
        let seen = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        m.push(
            &w,
            ev(TerminalEvent::StatusChanged(spawned(
                "a",
                State::Working,
                1,
            ))),
            seen,
        );
        m.push(
            &w,
            ev(TerminalEvent::StatusChanged(spawned("a", State::Idle, 2))),
            seen,
        );
        m.stop(&w, true);
        let rows: Vec<(String, String)> = w
            .conn()
            .prepare("SELECT kind, occurred_at FROM events ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let kinds: Vec<_> = rows.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            kinds,
            [
                "terminal_status",
                "terminal_turn",
                "terminal_status",
                "terminal_turn"
            ]
        );
        assert!(
            rows.iter()
                .all(|(_, at)| at.starts_with("2001-09-09T01:46:40"))
        );
        assert!(m.queue.is_empty() && m.lost.is_empty());
    }

    /// Issue 1204: behind a refused head, a record is counted once: a second identical report
    /// writes nothing, so it loses nothing.
    #[test]
    fn a_stop_counts_a_repeated_report_once() {
        let working = || {
            ev(TerminalEvent::StatusChanged(spawned(
                "a",
                State::Working,
                1,
            )))
        };
        assert_eq!(
            lost_at_a_locked_stop(vec![working(), working()]),
            ["terminal_status:a", "terminal_turn:a"]
        );
    }

    /// Issue 1204: a queued event of another spawn at the same address loses its own records,
    /// and its exit is a gone of the new spawn.
    #[test]
    fn a_stop_counts_a_reused_address_under_its_new_identity() {
        let mut dead = spawned("b", State::Working, 1);
        (dead.alive, dead.exit_code) = (false, Some(0));
        assert_eq!(
            lost_at_a_locked_stop(vec![
                ev(TerminalEvent::StatusChanged(spawned(
                    "a",
                    State::Working,
                    1
                ))),
                ev(TerminalEvent::Exited(dead)),
            ]),
            [
                "terminal_status:a",
                "terminal_turn:a",
                "terminal_status:b",
                "terminal_turn:b",
                "terminal_gone:b"
            ]
        );
    }

    /// Issue 1204: a refused `Resync` counts the records its rebuild would write, and a removal
    /// queued after it is a gone of the terminal only its list showed.
    #[test]
    fn a_stop_counts_a_refused_resync_and_the_removal_after_it() {
        let mut t = term(None, None, "me");
        t.tags.insert("makiba.spawn".into(), "x".into());
        assert_eq!(
            lost_at_a_locked_stop(vec![
                BaseEvent::Resync(vec![t]),
                ev(TerminalEvent::Removed(TerminalRef("t".into()))),
            ]),
            ["terminal_gone:x"]
        );
    }

    /// Issue 1204: a stop before the subscription was recorded writes no terminal record; each
    /// is recorded as lost.
    #[test]
    fn a_stop_before_the_subscription_was_recorded_loses_every_record() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        let mut m = Monitor::new("me");
        m.push(
            &w,
            ev(TerminalEvent::StatusChanged(spawned(
                "a",
                State::Working,
                1,
            ))),
            SystemTime::now(),
        );
        m.stop(&w, false);
        let kinds: Vec<(String, String)> = w
            .conn()
            .prepare(
                "SELECT json_extract(payload_json, '$.kind'), json_extract(payload_json, '$.error')
                 FROM events WHERE kind = 'observation_lost' ORDER BY id",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            kinds.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
            ["terminal_status", "terminal_turn"]
        );
        assert!(
            kinds
                .iter()
                .all(|(_, e)| e.contains("before the subscription"))
        );
        let written: i64 = w
            .conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind LIKE 'terminal_%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(written, 0);
    }

    /// Issue 1204: a refused `Resync` of a fresh monitor does not count as lost what is already
    /// recorded for its terminals (rebuild restores it first); without a record, each is lost.
    #[test]
    fn a_stop_counts_a_refused_resync_against_what_is_recorded() {
        let dead = || {
            let mut t = spawned("x", State::Done, 1);
            (t.alive, t.exit_code) = (false, Some(0));
            t
        };
        let recorded = |w: &StateWriter| {
            let who = json!({"task_id": "k", "role": null, "spawn_id": "x"});
            let with = |extra: Value| {
                let mut p = who.clone();
                p.as_object_mut()
                    .unwrap()
                    .extend(extra.as_object().unwrap().clone());
                p
            };
            for (kind, p) in [
                (
                    "terminal_status",
                    with(json!({"state": "done", "kind": null, "msg": null})),
                ),
                ("terminal_turn", with(json!({"turn": 1}))),
                (
                    "terminal_gone",
                    with(json!({"reason": "exited", "exit_code": 0})),
                ),
            ] {
                append(w, kind, Some("k"), &p).unwrap();
            }
        };
        assert!(
            lost_at_a_locked_stop_after(|w, _| recorded(w), vec![BaseEvent::Resync(vec![dead()])])
                .is_empty()
        );
        assert_eq!(
            lost_at_a_locked_stop(vec![BaseEvent::Resync(vec![dead()])]),
            ["terminal_status:x", "terminal_turn:x", "terminal_gone:x"]
        );
        // A changed status is written after the recorded gone: rebuild writes the gone again.
        let mut changed = dead();
        changed.status.as_mut().unwrap().state = State::Error;
        assert_eq!(
            lost_at_a_locked_stop_after(|w, _| recorded(w), vec![BaseEvent::Resync(vec![changed])]),
            ["terminal_status:x", "terminal_gone:x"]
        );
    }

    /// Issue 1204: after this monitor wrote a terminal's exit, a refused `Resync` that reports a
    /// changed status for it counts the status and, as `rebuild` writes it again after that
    /// status, a second gone; an unchanged status counts nothing.
    #[test]
    fn a_stop_counts_a_second_gone_after_a_changed_status_of_an_exited_terminal() {
        let dead = |state| {
            let mut t = spawned("x", state, 1);
            (t.alive, t.exit_code) = (false, Some(0));
            t
        };
        let exited = |w: &StateWriter, m: &mut Monitor| {
            m.handle(w, ev(TerminalEvent::Exited(dead(State::Done))))
                .unwrap();
        };
        assert_eq!(
            lost_at_a_locked_stop_after(exited, vec![BaseEvent::Resync(vec![dead(State::Error)])]),
            ["terminal_status:x", "terminal_gone:x"]
        );
        assert!(
            lost_at_a_locked_stop_after(exited, vec![BaseEvent::Resync(vec![dead(State::Done)])])
                .is_empty()
        );
    }

    /// Issue 1223: the mark is the earliest of the cutoff, every queued event's arrival (in any
    /// order: a wall clock that stepped back) and every loss not yet written; with nothing
    /// pending, the cutoff.
    #[test]
    fn written_through_is_the_earliest_pending_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        let mut m = Monitor::new("me");
        let cutoff = "2026-12-04T10:00:10.000Z";
        assert_eq!(m.written_through(&w, cutoff).as_deref(), Some(cutoff));
        let at = |s: u64| UNIX_EPOCH + Duration::from_secs(s);
        let ev = || BaseEvent::Event(TerminalEvent::StatusChanged(term(None, None, "me")));
        // 2026-12-04T10:00:05Z, then 10:00:02Z: queued in arrival order, stamps decreasing.
        m.push(&w, ev(), at(1_796_378_405));
        m.push(&w, ev(), at(1_796_378_402));
        assert_eq!(
            m.written_through(&w, cutoff).as_deref(),
            Some("2026-12-04T10:00:02.000Z")
        );
        // A queued event whose time is not known yet is formatted again; one still unknown
        // holds every mark.
        m.queue[1].at = None;
        assert_eq!(
            m.written_through(&w, cutoff).as_deref(),
            Some("2026-12-04T10:00:02.000Z")
        );
        m.lost
            .push(json!({"kind": "terminal_status", "observed_at": null}));
        assert_eq!(m.written_through(&w, cutoff), None);
        m.lost.clear();
        // A loss not yet written holds the mark at its time.
        m.queue.clear();
        m.lost
            .push(json!({"kind": "terminal_status", "observed_at": "2026-12-04T10:00:01.500Z"}));
        assert_eq!(
            m.written_through(&w, cutoff).as_deref(),
            Some("2026-12-04T10:00:01.500Z")
        );
        // Once written, nothing pending: the cutoff.
        m.write_lost(&w);
        assert!(m.lost.is_empty());
        assert_eq!(m.written_through(&w, cutoff).as_deref(), Some(cutoff));
    }

    /// Issue 1223: an event whose arrival time was not formatted when it was queued is formatted
    /// again before its write, so its record carries its arrival, not the time of the write.
    #[test]
    fn a_drain_dates_an_event_by_its_arrival_when_formatted_late() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        let mut m = Monitor::new("me");
        let ev = BaseEvent::Event(TerminalEvent::StatusChanged(term(
            Some(State::Working),
            None,
            "me",
        )));
        // 2026-12-04T10:00:05Z.
        m.push(&w, ev, UNIX_EPOCH + Duration::from_secs(1_796_378_405));
        m.queue[0].at = None;
        m.drain(&w);
        assert!(m.queue.is_empty());
        let at: String = w
            .conn()
            .query_row(
                "SELECT occurred_at FROM events WHERE kind = 'terminal_status'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(at, "2026-12-04T10:00:05.000Z");
    }
}
