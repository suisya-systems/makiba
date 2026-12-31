//! The anomaly rules of spec section 11, and the pass that applies them.
//!
//! Two halves. The rules are pure: `run_rules` and `secretary_rules` take a typed scene and `now`
//! (milliseconds since the epoch) and say which rules hold. The pass reads the scenes from
//! `state.db`, compares the rules that hold with the anomalies that are open, and writes the
//! difference: `anomaly_raised` / `anomaly_cleared`, and for a raise told to the secretary the
//! notice (spec 5.4), and for `gone` the run's failure, all in one transaction. What is open is
//! read from the latest raised / cleared event of each subject; the memory kept in `Anomalies` is a
//! cache of that, changed only after a commit and dropped when a write fails.
//!
//! What the scenes are made of: the run's `terminal_status`, `terminal_turn` and `terminal_gone`
//! events since its latest launch (`run_launch.created_at`; none: no `no_status`), with an
//! `observation_lost` of kind `terminal_gone` (the gone the database refused) counted as a gone
//! at its `observed_at` (#560), and its reports
//! (`messages` of kind `report_done` / `report_blocked`). The secretary has no run: its records are
//! the events whose `role` is `secretary`, one terminal generation per `agents` row of
//! `secretary`, and a renewal under way is a `renew` row of `commands` that is `accepted`, or
//! `done` with the gone inside the time it took, of the terminal it replaces. Elapsed time is
//! measured from persisted times and the `now` given; which turn a report is in is by the time each
//! record says it happened (`occurred_at`), not by event id, since the monitor may insert a turn's
//! end after a later report (Issue 1124). The time of a status is when it was recorded, which is
//! when it changed (the monitor writes only changes).
//!
//! Not here: the `pending` entry of `blocked_permission` (spec 7, the permission relay), delivery
//! of the notices (M2-4) and the relaunch of the secretary (secretary.rs, M6-5).

use super::run_repo::Failing;
use crate::db::{Result, StateWriter};
use crate::spec::AGENT_SECRETARY;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

const BLOCKED_QUESTION_MS: i64 = 60_000;
const DONE_NO_REPORT_MS: i64 = 120_000;
const NO_STATUS_MS: i64 = 180_000;
const SECRETARY_NO_STATUS_MS: i64 = 180_000;
const SECRETARY_STILL_MS: i64 = 600_000;
/// How long a head a done report names may stay off origin before `unpushed_head` (Issue 1770).
const UNPUSHED_HEAD_MS: i64 = 600_000;
/// How long a holding folder fails to be read or listed before `holding_unreadable` (Issue 726):
/// 10 minutes, unless `HOLDING_UNREADABLE_ENV` says otherwise.
const HOLDING_UNREADABLE_MS: i64 = 600_000;
/// The setting of that wait in milliseconds, read once at start.
pub const HOLDING_UNREADABLE_ENV: &str = "MAKIBA_HOLDING_UNREADABLE_MS";
/// How often a pass runs at most.
const EVERY: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Rule {
    BlockedQuestion,
    BlockedPermission,
    BlockedAuth,
    Error,
    Gone,
    DoneNoReport,
    NoStatus,
    SecretaryGone,
    SecretaryStill,
    /// A holding folder the emptier has not read or listed through for `HOLDING_UNREADABLE_MS`
    /// (Issue 726).
    HoldingUnreadable,
    /// A secretary turn that ended with a question to the person and no pending entry for it
    /// (Issue 1774, unasked.rs).
    UnaskedQuestion,
    /// A run in review whose newest done report names a head not at origin 10 minutes after it
    /// (Issue 1770).
    UnpushedHead,
}

impl Rule {
    pub const ALL: [Rule; 12] = [
        Rule::BlockedQuestion,
        Rule::BlockedPermission,
        Rule::BlockedAuth,
        Rule::Error,
        Rule::Gone,
        Rule::DoneNoReport,
        Rule::NoStatus,
        Rule::SecretaryGone,
        Rule::SecretaryStill,
        Rule::HoldingUnreadable,
        Rule::UnaskedQuestion,
        Rule::UnpushedHead,
    ];

    /// The name written in events (spec section 11).
    pub const fn name(self) -> &'static str {
        match self {
            Rule::BlockedQuestion => "blocked_question",
            Rule::BlockedPermission => "blocked_permission",
            Rule::BlockedAuth => "blocked_auth",
            Rule::Error => "error",
            Rule::Gone => "gone",
            Rule::DoneNoReport => "done_no_report",
            Rule::NoStatus => "no_status",
            Rule::SecretaryGone => "secretary_gone",
            Rule::SecretaryStill => "secretary_still",
            Rule::HoldingUnreadable => "holding_unreadable",
            Rule::UnaskedQuestion => "unasked_question",
            Rule::UnpushedHead => "unpushed_head",
        }
    }

    fn from_name(n: &str) -> Option<Rule> {
        Rule::ALL.into_iter().find(|r| r.name() == n)
    }

    /// The two rules told to the person (the log and `makiba status`) rather than the secretary.
    const fn about_secretary(self) -> bool {
        matches!(self, Rule::SecretaryGone | Rule::SecretaryStill)
    }

    fn text(self) -> &'static str {
        match self {
            Rule::BlockedQuestion => "the worker has been blocked on a question for over 60 s.",
            Rule::BlockedPermission => "the worker is blocked on a permission prompt.",
            Rule::BlockedAuth => "the worker is blocked on authentication and needs the person.",
            Rule::Error => "the worker's terminal reports an error.",
            Rule::Gone => {
                "the worker's terminal is gone and no report_done was made; the run is now failed."
            }
            Rule::DoneNoReport => {
                "the worker has been done for over 120 s with no report_done or report_blocked during or after its latest turn."
            }
            Rule::NoStatus => "no status was recorded within 180 s of the launch.",
            Rule::SecretaryGone
            | Rule::SecretaryStill
            | Rule::HoldingUnreadable
            | Rule::UnaskedQuestion
            | Rule::UnpushedHead => "",
        }
    }
}

/// A terminal's latest status record: when it was written, and what it said.
#[derive(Clone)]
pub struct Status {
    pub at: i64,
    pub state: String,
    pub kind: Option<String>,
}

/// What the worker rules need to know about one run.
#[derive(Clone)]
pub struct RunScene {
    /// The latest launch, if one is recorded.
    pub launched: Option<i64>,
    /// The latest status record since the launch.
    pub status: Option<Status>,
    /// A `terminal_gone` since the launch.
    pub gone: bool,
    /// A `report_done` for the run, ever.
    pub report_done: bool,
    /// When the last `terminal_turn` since the launch was recorded.
    pub turn_at: Option<i64>,
    /// A `report_done` or `report_blocked` in the turn that just ended or after it: after the
    /// `terminal_turn` before the last one (since the launch when the last is turn 1), or after
    /// the last one when the turn before it was not recorded (Issue 218); by `occurred_at`, not
    /// by event id (Issue 1124).
    pub reported_in_turn: bool,
    /// Until when a status of the newest launch is its startup dialogs' (spec section 7; Issue
    /// 1193): `i64::MAX` while the launch is at `launched` or `dialog_passed`, the time of the
    /// record its `worker_spawn_verified` names once it is verified, `None` otherwise (no
    /// terminal yet, or a launch verified with no such event).
    pub startup_until: Option<i64>,
}

/// What the secretary rules need to know about the current secretary terminal.
pub struct SecretaryScene {
    pub launched: i64,
    /// A `terminal_gone` of the secretary in this generation that no renewal accounts for.
    pub gone: bool,
    pub status_at: Option<i64>,
}

/// The rules that hold for a run at `now`, whatever its state: the caller decides which count.
pub fn run_rules(s: &RunScene, now: i64) -> Vec<Rule> {
    let mut out = Vec::new();
    if let Some(st) = &s.status {
        let age = now - st.at;
        match (st.state.as_str(), st.kind.as_deref()) {
            // The folder-trust dialog is shown as blocked, permission (spec section 7): a status
            // from before the launch's first turn is its startup dialogs', no prompt (Issue 1193),
            // and no question either.
            ("blocked", Some("permission"))
                if s.startup_until.is_none_or(|until| st.at >= until) =>
            {
                out.push(Rule::BlockedPermission)
            }
            ("blocked", Some("permission")) => {}
            ("blocked", Some("auth")) => out.push(Rule::BlockedAuth),
            ("blocked", _) if age >= BLOCKED_QUESTION_MS => out.push(Rule::BlockedQuestion),
            ("error", _) => out.push(Rule::Error),
            // The wait is the turn's own: a turn can end with the `done` of the last one unchanged.
            ("done", _)
                if now - st.at.max(s.turn_at.unwrap_or(st.at)) >= DONE_NO_REPORT_MS
                    && !s.reported_in_turn =>
            {
                out.push(Rule::DoneNoReport)
            }
            _ => {}
        }
    } else if let Some(l) = s.launched
        && now - l >= NO_STATUS_MS
    {
        out.push(Rule::NoStatus);
    }
    if s.gone && !s.report_done {
        out.push(Rule::Gone);
    }
    out
}

/// The rules that hold for the secretary at `now`; `worker_anomaly` is whether any worker anomaly
/// is open, `open_entry_at` when the oldest `pending` entry still `open` was created.
pub fn secretary_rules(
    s: &SecretaryScene,
    worker_anomaly: bool,
    open_entry_at: Option<i64>,
    now: i64,
) -> Vec<Rule> {
    let mut out = Vec::new();
    if s.gone || (s.status_at.is_none() && now - s.launched >= SECRETARY_NO_STATUS_MS) {
        out.push(Rule::SecretaryGone);
    }
    // An open entry waits on the secretary (`escalated` waits on the person): carried from
    // `pending_decisions.py` `list_pending_older_than`, by the entry's age alone.
    let open_entry = open_entry_at.is_some_and(|at| now - at >= SECRETARY_STILL_MS);
    if open_entry
        || (worker_anomaly && now - s.status_at.unwrap_or(s.launched) >= SECRETARY_STILL_MS)
    {
        out.push(Rule::SecretaryStill);
    }
    out
}

/// What an anomaly is about: a run (by task id), a secretary terminal generation, a holding
/// folder (by its path), or a secretary turn (`<spawn_id>#<turn>`, Issue 1774).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Subject {
    task: Option<String>,
    rule: Rule,
    generation: Option<i64>,
    folder: Option<String>,
    turn_key: Option<String>,
    /// The head an `unpushed_head` names (Issue 1770).
    head: Option<String>,
}

impl Subject {
    fn payload(&self) -> Value {
        let mut p = json!({"task_id": self.task, "rule": self.rule.name()});
        if let Some(g) = self.generation {
            p["generation"] = g.into();
        }
        if let Some(f) = &self.folder {
            p["folder"] = f.as_str().into();
        }
        if let Some(k) = &self.turn_key {
            p["turn_key"] = k.as_str().into();
        }
        if let Some(h) = &self.head {
            p["head"] = h.as_str().into();
        }
        p
    }
}

/// A secretary turn read as asking with no pending entry in it (Issue 1774): what its subject is
/// raised with, and the newest `commands` row when it was read.
struct Unasked {
    about: Value,
    through: i64,
}

/// The emptier's failing holding folders and the wait before they raise (Issue 726).
struct Holding {
    failing: Failing,
    after_ms: i64,
}

pub struct Anomalies {
    /// The open anomalies, once read from the events.
    open: Option<HashSet<Subject>>,
    next: Instant,
    holding: Option<Holding>,
    /// The newest `secretary_turn_read` judged (Issue 1774); `None` until the first pass, which
    /// judges them all.
    read_mark: Option<i64>,
    /// The turns read as asking that no pending call covers yet, by turn key. A turn once covered
    /// stays covered, so only these and the reads after the mark are judged again.
    unasked: HashMap<String, Unasked>,
}

impl Default for Anomalies {
    fn default() -> Self {
        Self::new()
    }
}

/// When the oldest `pending` entry still `open` for the secretary was created (milliseconds). A
/// pending merge (Issue 432) waits for the person's key, not the secretary, so it does not count.
fn open_entry_at(w: &StateWriter) -> Result<Option<i64>> {
    Ok(w.conn().query_row(
        &format!(
            "SELECT MIN({}) FROM pending WHERE status = 'open' AND kind != 'merge'",
            ms("created_at")
        ),
        [],
        |r| r.get(0),
    )?)
}

/// `col` (a UTC text time) as milliseconds since the epoch.
fn ms(col: &str) -> String {
    format!("CAST(ROUND((julianday({col}) - 2440587.5) * 86400000.0) AS INTEGER)")
}

/// An event that says a terminal is gone: its `terminal_gone`, or the `observation_lost` the
/// monitor records when the database refused that write (#560). `e` is the events table. The kinds
/// stand in an `IN` of their own: with an `OR` of the two SQLite does not use the index of a
/// terminal's events (`idx_events_spawn_id`, Issue 2975).
const GONE_EVENT: &str = "(e.kind IN ('terminal_gone', 'observation_lost')
    AND json_valid(e.payload_json)
    AND (e.kind = 'terminal_gone'
         OR coalesce(json_extract(e.payload_json, '$.kind') = 'terminal_gone', 0)))";

/// When a gone event says the terminal went, in milliseconds: a lost observation's
/// `observed_at`, since it is recorded later; else when it was recorded.
fn gone_at() -> String {
    ms("CASE WHEN e.kind = 'observation_lost'
          THEN COALESCE(json_extract(e.payload_json, '$.observed_at'), e.occurred_at)
          ELSE e.occurred_at END")
}

impl Anomalies {
    pub fn new() -> Anomalies {
        Anomalies {
            open: None,
            next: Instant::now(),
            holding: None,
            read_mark: None,
            unasked: HashMap::new(),
        }
    }

    /// Read the emptier's failing holding folders (Issue 726) from `failing`, and raise
    /// `holding_unreadable` for one once it has failed for `HOLDING_UNREADABLE_ENV` milliseconds
    /// (10 minutes when unset or unreadable).
    pub fn with_holding(mut self, failing: Failing) -> Anomalies {
        let after_ms = std::env::var(HOLDING_UNREADABLE_ENV)
            .ok()
            .and_then(|v| v.parse::<i64>().ok())
            .filter(|v| *v >= 0)
            .unwrap_or(HOLDING_UNREADABLE_MS);
        self.holding = Some(Holding { failing, after_ms });
        self
    }

    /// One pass, at most once a second, at the database's clock sampled once.
    pub fn pass(&mut self, w: &StateWriter) -> Result<()> {
        if Instant::now() < self.next {
            return Ok(());
        }
        self.next = Instant::now() + EVERY;
        let now: String =
            w.conn()
                .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| {
                    r.get(0)
                })?;
        self.pass_at(w, &now)
    }

    /// One pass at `now` (a UTC text time as the database writes it). A write that fails leaves
    /// nothing of its anomaly behind and is tried again by the next pass.
    pub fn pass_at(&mut self, w: &StateWriter, now: &str) -> Result<()> {
        let open = match self.open.take() {
            Some(o) => o,
            None => load_open(w)?,
        };
        // Whatever happens below, what is open is read again unless it is put back at the end.
        let now_ms: i64 = w
            .conn()
            .query_row(&format!("SELECT {}", ms("?1")), [now], |r| r.get(0))?;
        let mut desired = evaluate(w, &open, now_ms)?;
        if let Some(h) = &self.holding {
            desired.extend(holding_subjects(h, now_ms));
        }
        desired.extend(self.unasked_subjects(w)?);
        let mut open = open;
        let mut first_err = None;
        let wanted: HashSet<&Subject> = desired.iter().collect();
        let to_clear: Vec<Subject> = open
            .iter()
            .filter(|s| !wanted.contains(s))
            .cloned()
            .collect();
        for s in to_clear {
            match w.transaction(|w| {
                w.append_event(&crate::db::writer::NewEvent {
                    kind: "anomaly_cleared",
                    actor: Some("makibad"),
                    payload: Some(&s.payload()),
                    occurred_at: Some(now),
                    run_task_id: s.task.as_deref(),
                    ..Default::default()
                })
                .map(|_| ())
            }) {
                Ok(()) => {
                    open.remove(&s);
                }
                Err(e) => first_err = first_err.or(Some(e)),
            }
        }
        let to_raise: Vec<&Subject> = desired.iter().filter(|s| !open.contains(*s)).collect();
        for s in to_raise {
            let about = s
                .turn_key
                .as_ref()
                .and_then(|k| self.unasked.get(k))
                .map(|u| &u.about);
            match w
                .transaction(|w| raise(w, s, now, self.holding.as_ref().map(|h| h.after_ms), about))
            {
                Ok(failed) => {
                    // Issue 1104: a failed run's grant ended with that commit; its marker goes
                    // now, not at makibad's next `suite_markers` pass. Inside a caller's open
                    // transaction nothing is committed yet: the marker is left to `suite_markers`.
                    if let (true, Some(task), true) =
                        (failed, s.task.as_deref(), w.conn().is_autocommit())
                    {
                        super::suite::remove_marker_of(w, task);
                    }
                    if s.rule.about_secretary() {
                        eprintln!("makibad: anomaly {}", s.rule.name());
                    }
                    open.insert(s.clone());
                }
                Err(e) => first_err = first_err.or(Some(e)),
            }
        }
        match first_err {
            None => {
                self.open = Some(open);
                Ok(())
            }
            Some(e) => Err(e),
        }
    }

    /// The `unasked_question` subjects that hold (Issue 1774): each turn read as asking, with no
    /// pending add or escalate in it, that no later `pending` call of the secretary covers. A
    /// later call covers it when it names the turn's key in `covers` and is an add, an escalate,
    /// or a `not_pending` (which the door takes only for a raised one).
    fn unasked_subjects(&mut self, w: &StateWriter) -> Result<Vec<Subject>> {
        let c = w.conn();
        let reads: Vec<(i64, String)> = c
            .prepare(
                "SELECT id, payload_json FROM events
                 WHERE kind = 'secretary_turn_read' AND id > ?1 ORDER BY id",
            )?
            .query_map([self.read_mark.unwrap_or(0)], |r| r.try_into())?
            .collect::<std::result::Result<_, _>>()?;
        let mut mark = self.read_mark;
        for (id, payload) in reads {
            mark = Some(id);
            let p: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
            let (Some(spawn), Some(turn), Some(question)) = (
                p["spawn_id"].as_str(),
                p["turn"].as_i64(),
                p["question"].as_str(),
            ) else {
                continue;
            };
            if p["pending_in_turn"] == true {
                continue;
            }
            self.unasked.insert(
                format!("{spawn}#{turn}"),
                Unasked {
                    about: json!({"turn": turn, "ended_at": p["ended_at"], "question": question}),
                    through: p["commands_through"].as_i64().unwrap_or(0),
                },
            );
        }
        let mut covered = Vec::new();
        for (key, u) in &self.unasked {
            let by: bool = c.query_row(
                "SELECT EXISTS (SELECT 1 FROM commands
                   WHERE id > ?1 AND actor = ?3 AND verb = 'pending' AND status = 'done'
                     AND CASE WHEN json_valid(args_json)
                           THEN COALESCE(json_extract(args_json, '$.covers') = ?2
                                AND json_extract(args_json, '$.action')
                                    IN ('add', 'escalate', 'not_pending'), 0)
                           ELSE 0 END)",
                params![u.through, key, AGENT_SECRETARY],
                |r| r.get(0),
            )?;
            if by {
                covered.push(key.clone());
            }
        }
        for key in covered {
            self.unasked.remove(&key);
        }
        self.read_mark = mark;
        Ok(self
            .unasked
            .keys()
            .map(|k| Subject {
                task: None,
                rule: Rule::UnaskedQuestion,
                generation: None,
                folder: None,
                turn_key: Some(k.clone()),
                head: None,
            })
            .collect())
    }
}

/// The open anomalies: the subjects whose latest raised / cleared event is a raise.
fn load_open(w: &StateWriter) -> Result<HashSet<Subject>> {
    let mut q = w.conn().prepare(
        "SELECT kind, payload_json FROM events
         WHERE kind IN ('anomaly_raised', 'anomaly_cleared') ORDER BY id",
    )?;
    let rows = q.query_map([], |r| <(String, String)>::try_from(r))?;
    let mut open = HashSet::new();
    for row in rows {
        let (kind, payload) = row?;
        let p: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
        let Some(rule) = p["rule"].as_str().and_then(Rule::from_name) else {
            continue;
        };
        let s = Subject {
            task: p["task_id"].as_str().map(String::from),
            rule,
            generation: p["generation"].as_i64(),
            folder: p["folder"].as_str().map(String::from),
            turn_key: p["turn_key"].as_str().map(String::from),
            head: p["head"].as_str().map(String::from),
        };
        if kind == "anomaly_raised" {
            open.insert(s);
        } else {
            open.remove(&s);
        }
    }
    Ok(open)
}

/// The holding folders that have failed for the wait at `now`; the lock is held only to copy.
fn holding_subjects(h: &Holding, now: i64) -> Vec<Subject> {
    let failing = h
        .failing
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    failing
        .into_iter()
        .filter(|(_, since)| now - since >= h.after_ms)
        .map(|(folder, _)| Subject {
            task: None,
            rule: Rule::HoldingUnreadable,
            generation: None,
            folder: Some(folder.to_string_lossy().into_owned()),
            turn_key: None,
            head: None,
        })
        .collect()
}

/// The subjects whose rule holds at `now`, workers first (`secretary_still` needs them).
fn evaluate(w: &StateWriter, open: &HashSet<Subject>, now: i64) -> Result<Vec<Subject>> {
    let mut out = Vec::new();
    let runs: Vec<(i64, String, bool)> = {
        let mut q = w
            .conn()
            .prepare("SELECT id, task_id, status FROM runs ORDER BY id")?;
        let rows = q.query_map([], |r| {
            let status: String = r.get(2)?;
            Ok((
                r.get(0)?,
                r.get(1)?,
                status == "in_use" || status == "review",
            ))
        })?;
        rows.collect::<std::result::Result<_, _>>()?
    };
    for (id, task, active) in runs {
        let held_gone = Subject {
            task: Some(task.clone()),
            rule: Rule::Gone,
            generation: None,
            folder: None,
            turn_key: None,
            head: None,
        };
        // A run that ended keeps only the anomaly it already had: `gone` makes it `failed`.
        if !active && !open.contains(&held_gone) {
            continue;
        }
        // The scene holds times, not ages: it is kept until the ledger changes (Issue 2562), and
        // the rules compare it with the clock on each pass.
        let scene = w.kept(format!("anomalies: run {id}"), || run_scene(w, id))?;
        for rule in run_rules(&scene, now) {
            if active || rule == Rule::Gone {
                out.push(Subject {
                    task: Some(task.clone()),
                    rule,
                    generation: None,
                    folder: None,
                    turn_key: None,
                    head: None,
                });
            }
        }
    }
    out.extend(unpushed_heads(w, now)?);
    let worker_anomaly = !out.is_empty();
    let latest: Option<(i64, i64, Option<String>)> = w
        .conn()
        .query_row(
            &format!(
                "SELECT id, {}, spawn_id FROM agents WHERE agent_id = ?1 ORDER BY id DESC LIMIT 1",
                ms("created_at")
            ),
            [AGENT_SECRETARY],
            |r| r.try_into(),
        )
        .optional()?;
    if let Some((generation, launched, spawn)) = latest {
        let scene = secretary_scene(w, launched, spawn.as_deref())?;
        let open_entry_at = open_entry_at(w)?;
        for rule in secretary_rules(&scene, worker_anomaly, open_entry_at, now) {
            out.push(Subject {
                task: None,
                rule,
                generation: Some(generation),
                folder: None,
                turn_key: None,
                head: None,
            });
        }
    }
    Ok(out)
}

/// SQL (Issue 2468): makibad itself holds the push of `rep.head` of run `rep.run`: an `accepted`
/// command has a `push_waits` for that head, and it has not been resumed `?1 - ?2` ms ago or more.
/// So the hold, and the push that runs for the bound after the landing it waited for, are no
/// unpushed head; past the bound it is told, with its cause.
fn held_push_sql() -> String {
    format!(
        "EXISTS (SELECT 1 FROM events pw
           JOIN commands pc ON pc.status = 'accepted'
            AND pc.id = CASE WHEN json_valid(pw.payload_json)
                             THEN json_extract(pw.payload_json, '$.command') END
          WHERE pw.run_id = rep.run AND pw.kind = 'push_waits'
            AND json_extract(pw.payload_json, '$.head') = rep.head
            AND NOT EXISTS (SELECT 1 FROM events px
                  WHERE px.run_id = pw.run_id AND px.kind = 'push_resumes' AND px.id > pw.id
                    AND CASE WHEN json_valid(px.payload_json)
                             THEN json_extract(px.payload_json, '$.command') END = pc.id
                    AND ?1 - {px_at} >= ?2))",
        px_at = ms("px.occurred_at")
    )
}

/// The runs in review (newest launch a code launch) whose newest done report names a head, at
/// least `UNPUSHED_HEAD_MS` ago, that no record of the run puts at origin (Issue 1770). A run with
/// no done report, or whose newest one names no head, has no row: NULL never matches.
fn unpushed_heads(w: &StateWriter, now: i64) -> Result<Vec<Subject>> {
    let mut q = w.conn().prepare(&format!(
        "WITH rep AS (
           SELECT r.id AS run, r.task_id AS task,
                  json_extract(e.payload_json, '$.head') AS head,
                  COALESCE(json_extract(e.payload_json, '$.head_covered'), 0) AS covered, {at} AS at
             FROM runs r JOIN events e ON e.id =
                  (SELECT x.id FROM events x
                    WHERE x.run_id = r.id AND x.kind = 'worker_reported'
                      AND json_valid(x.payload_json)
                      AND json_extract(x.payload_json, '$.state') = 'done'
                    ORDER BY x.id DESC LIMIT 1)
            WHERE r.status = 'review'
              AND (SELECT l.kind FROM run_launch l WHERE l.run_id = r.id
                    ORDER BY l.id DESC LIMIT 1) = 'code')
         SELECT task, head FROM rep
          WHERE head IS NOT NULL AND covered = 0 AND ?1 - at >= ?2
            AND NOT EXISTS (SELECT 1 FROM events o WHERE o.run_id = rep.run AND json_valid(o.payload_json)
                  AND ((o.kind = 'branch_pushed' AND json_extract(o.payload_json, '$.head') = rep.head)
                    OR (o.kind = 'branch_updated' AND json_extract(o.payload_json, '$.new') = rep.head)
                    OR (o.kind IN ('pr_opened', 'fix_pushed')
                        AND json_extract(o.payload_json, '$.head_oid') = rep.head)))
            AND NOT EXISTS (SELECT 1 FROM pr_watches p
                             WHERE p.run_id = rep.run AND p.head_oid = rep.head)
            AND NOT {held}
          ORDER BY run",
        held = held_push_sql(),
        at = ms("e.occurred_at")
    ))?;
    let rows = q.query_map(params![now, UNPUSHED_HEAD_MS], |r| {
        <(String, String)>::try_from(r)
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (task, head) = row?;
        out.push(Subject {
            task: Some(task),
            rule: Rule::UnpushedHead,
            generation: None,
            folder: None,
            turn_key: None,
            head: Some(head),
        });
    }
    Ok(out)
}

fn run_scene(w: &StateWriter, run: i64) -> Result<RunScene> {
    let c = w.conn();
    let launched: Option<i64> = c
        .query_row(
            &format!(
                "SELECT {} FROM run_launch WHERE run_id = ?1 ORDER BY id DESC LIMIT 1",
                ms("created_at")
            ),
            [run],
            |r| r.get(0),
        )
        .optional()?;
    let since = launched.unwrap_or(i64::MIN);
    let at = ms("occurred_at");
    let status = c
        .query_row(
            &format!(
                "SELECT {at}, payload_json FROM events
                 WHERE run_id = ?1 AND kind = 'terminal_status' AND {at} >= ?2
                 ORDER BY occurred_at DESC, id DESC LIMIT 1"
            ),
            params![run, since],
            |r| <(i64, String)>::try_from(r),
        )
        .optional()?
        .map(|(at, payload)| {
            let p: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
            Status {
                at,
                state: p["state"].as_str().unwrap_or("").into(),
                kind: p["kind"].as_str().map(String::from),
            }
        });
    // Only a gone of the newest launch's terminal (or one recorded without an identity): an
    // earlier terminal ended while its replacement runs is no gone of the run (Issue 41).
    let gone: bool = c.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM events e
             WHERE e.run_id = ?1 AND {GONE_EVENT} AND {} >= ?2
               AND (json_extract(e.payload_json, '$.spawn_id') IS NULL
                    OR json_extract(e.payload_json, '$.spawn_id') IS
                       (SELECT spawn_id FROM run_launch WHERE run_id = ?1
                        ORDER BY id DESC LIMIT 1)))",
            gone_at()
        ),
        params![run, since],
        |r| r.get(0),
    )?;
    // The last two turn ends: (turn counter, time). A worker reports inside its turn, before the
    // turn's end is recorded, so a report counts from the end of the turn before (Issue 218).
    // A report is placed against them by time, never by id: the monitor writes a turn end with
    // the time it arrived, sometimes after a later report was already inserted (Issue 1124). The
    // turn ends themselves are taken by id, which stops at the newest two: the monitor writes them
    // in arrival order, so among them id order is time order.
    let turns: Vec<(Option<i64>, i64)> = c
        .prepare(&format!(
            "SELECT json_extract(payload_json, '$.turn'), {at} FROM events
             WHERE run_id = ?1 AND kind = 'terminal_turn' AND {at} >= ?2
             ORDER BY id DESC LIMIT 2"
        ))?
        .query_map(params![run, since], |r| r.try_into())?
        .collect::<std::result::Result<_, _>>()?;
    // A turn whose start is not recorded (the counter jumped, as after a resync) counts only the
    // reports after its end, as before. `None`: every report since the launch counts.
    let from: Option<i64> = match turns.as_slice() {
        [] => None,
        [(Some(1), _)] => None,
        [(Some(n), _), (Some(m), prev)] if *n == m + 1 => Some(*prev),
        [(_, last), ..] => Some(*last),
    };
    let turn_at = turns.first().map(|t| t.1);
    let report_done: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM messages WHERE run_id = ?1 AND kind = 'report_done')",
        [run],
        |r| r.get(0),
    )?;
    let reported_in_turn: bool = c.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM messages m JOIN events e ON e.id = m.event_id
             WHERE m.run_id = ?1 AND m.kind IN ('report_done', 'report_blocked')
               AND (?2 IS NULL OR {at_e} > ?2) AND {at_e} >= ?3)",
            at_e = ms("e.occurred_at")
        ),
        params![run, from, since],
        |r| r.get(0),
    )? || resumed_report_stands(w, run, since)?;
    // The newest launch's stage, and the time of the record that verified it (Issue 1193).
    let startup_until: Option<i64> = c
        .query_row(
            &format!(
                "SELECT CASE WHEN l.stage IN ('launched', 'dialog_passed') THEN ?2
                        WHEN l.stage = 'verified' THEN
                          (SELECT {} FROM events v JOIN events e
                             ON e.id = json_extract(v.payload_json, '$.event_id')
                           WHERE v.run_id = l.run_id AND v.kind = 'worker_spawn_verified'
                             AND json_valid(v.payload_json)
                             AND json_extract(v.payload_json, '$.spawn_id') = +l.spawn_id
                           ORDER BY v.id DESC LIMIT 1)
                        END
                 FROM run_launch l WHERE l.run_id = ?1 ORDER BY l.id DESC LIMIT 1",
                ms("e.occurred_at")
            ),
            params![run, i64::MAX],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    Ok(RunScene {
        launched,
        status,
        gone,
        report_done,
        turn_at,
        reported_in_turn,
        startup_until,
    })
}

/// Whether the turn that just ended is the first one after a resume whose report still stands
/// (Issue 426): `RESUME_PROMPT` tells a worker that already reported done or blocked to do nothing
/// and not report again, so that one turn counts as reported. All three hold: the newest launch's
/// `worker_spawned` carries `prompt` `resume` (a launch recorded before Issue 426 carries none);
/// the turn ends since that launch are none, or exactly one, turn 1 of that launch's terminal; and
/// the run's newest report (by event) among start, done and blocked is done or blocked. Any other
/// silent turn still shows (G7). A run with no report yet makes the last test NULL, which counts
/// as false: it must not fail the pass of every run.
fn resumed_report_stands(w: &StateWriter, run: i64, since: i64) -> Result<bool> {
    let at = ms("occurred_at");
    let stands: bool = w.conn().query_row(
        &format!(
            "WITH newest AS (SELECT spawn_id FROM run_launch WHERE run_id = ?1
                             ORDER BY id DESC LIMIT 1),
                  turns AS (SELECT json_extract(payload_json, '$.spawn_id') AS spawn,
                                   json_extract(payload_json, '$.turn') AS turn
                            FROM events
                            WHERE run_id = ?1 AND kind = 'terminal_turn' AND {at} >= ?2)
             SELECT COALESCE(
               (SELECT json_extract(payload_json, '$.prompt') FROM events
                WHERE run_id = ?1 AND kind = 'worker_spawned'
                  AND json_valid(payload_json)
                  AND json_extract(payload_json, '$.spawn_id') IS (SELECT spawn_id FROM newest)
                ORDER BY id DESC LIMIT 1) IS 'resume'
               AND ((SELECT count(*) FROM turns) = 0
                    OR ((SELECT count(*) FROM turns) = 1
                        AND (SELECT spawn FROM turns) IS (SELECT spawn_id FROM newest)
                        AND (SELECT turn FROM turns) IS 1))
               AND (SELECT m.kind FROM messages m JOIN events e ON e.id = m.event_id
                    WHERE m.run_id = ?1
                      AND m.kind IN ('report_start', 'report_done', 'report_blocked')
                    ORDER BY e.id DESC LIMIT 1) IN ('report_done', 'report_blocked'),
               0)"
        ),
        params![run, since],
        |r| r.get(0),
    )?;
    Ok(stands)
}

/// The secretary's records of the generation launched at `launched`. With a launch identity
/// (`spawn`, the `spawn_id` of its `agents` row) only the records of that terminal count; a
/// generation without one (before tags) is told by role and time alone.
fn secretary_scene(w: &StateWriter, launched: i64, spawn: Option<&str>) -> Result<SecretaryScene> {
    let c = w.conn();
    let at = ms("e.occurred_at");
    let mine = if spawn.is_some() {
        "AND json_valid(e.payload_json) AND json_extract(e.payload_json, '$.spawn_id') = ?2"
    } else {
        "AND ?2 IS NULL"
    };
    // Kept until the ledger changes (Issue 2562): the statuses of every terminal there was are read
    // for it. `None` and a terminal of any name have keys of their own.
    let status_at: Option<i64> = w.kept(
        format!("anomalies: secretary status {launched} {spawn:?}"),
        || {
            c.query_row(
                &format!(
                    "SELECT MAX({at}) FROM events e WHERE kind = 'terminal_status'
                     AND json_valid(payload_json) AND json_extract(payload_json, '$.role') = 'secretary' AND {at} >= ?1 {mine}"
                ),
                params![launched, spawn],
                |r| r.get(0),
            )
        },
    )?;
    // A gone inside a renewal (under way, or done and the gone came in while it took) is no gone,
    // when it is the gone of the terminal the renewal replaces (`old` of its result, Issue 46): the
    // replacement's own end is a gone.
    let gone_at = gone_at();
    let gone: bool = c.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM events e WHERE {GONE_EVENT}
               AND json_extract(e.payload_json, '$.role') = 'secretary'
               AND {gone_at} >= ?1 {mine}
               AND NOT EXISTS (SELECT 1 FROM commands c
                 WHERE c.verb = 'renew' AND c.status IN ('accepted', 'done')
                   AND {} <= {gone_at}
                   AND (c.finished_at IS NULL OR {gone_at} <= {})
                   AND json_extract(e.payload_json, '$.spawn_id')
                       IS json_extract(c.result_json, '$.result.old')))",
            ms("c.received_at"),
            ms("c.finished_at")
        ),
        params![launched, spawn],
        |r| r.get(0),
    )?;
    Ok(SecretaryScene {
        launched,
        gone,
        status_at,
    })
}

/// The secretary's notice of an unasked question (Issue 1774): the turn, its question's first
/// line, and the two calls that settle it.
pub fn unasked_notice(key: &str, about: &Value) -> String {
    format!(
        "Anomaly unasked_question: your turn {} ended at {} with a question or a choice to the person and no \
         pending entry was added or escalated in it: \"{}\". A question reaches the person only as \
         a pending entry: add it with pending add and escalate it, with covers \"{key}\"; if an \
         entry already holds it, call pending escalate with that id and covers \"{key}\". If no \
         question to the person was meant, call pending with action not_pending, covers \
         \"{key}\" and why no_question; if it has no task, why no_task.",
        about["turn"],
        about["ended_at"].as_str().unwrap_or("an unknown time"),
        about["question"].as_str().unwrap_or(""),
    )
}

/// Record a raise: the event, the notice if the gate sends it, the run's failure for
/// `gone`. The caller wraps it in a transaction. `Ok(true)`: it failed the run (`gone`).
fn raise(
    w: &StateWriter,
    s: &Subject,
    now: &str,
    holding_after_ms: Option<i64>,
    about: Option<&Value>,
) -> Result<bool> {
    use crate::db::writer::NewEvent;
    // The gate decides whether the secretary is told; a suppressed raise is still an event.
    let gate = super::notify_gate::decide(s.rule.name());
    let mut payload = s.payload();
    if !gate.send {
        payload["suppressed"] = gate.reason.into();
    }
    // Issue 1774: what readers show of an unasked question, kept apart from the subject so that
    // a clear (which carries the subject alone) still matches the raise.
    if let Some(a) = about {
        payload["about"] = a.clone();
    }
    w.append_event(&NewEvent {
        kind: "anomaly_raised",
        actor: Some("makibad"),
        payload: Some(&payload),
        occurred_at: Some(now),
        run_task_id: s.task.as_deref(),
        ..Default::default()
    })?;
    let body = match (&s.folder, &s.turn_key, gate.send) {
        (Some(folder), _, true) => Some(format!(
            "Anomaly {}: the holding folder {folder} has not been read or listed for over {} s; \
             what a close takes out there is not removed until it can be read again.",
            s.rule.name(),
            holding_after_ms.unwrap_or(HOLDING_UNREADABLE_MS) / 1000
        )),
        (_, Some(key), true) => Some(unasked_notice(key, about.unwrap_or(&Value::Null))),
        (_, _, true) if s.rule == Rule::UnpushedHead => {
            let (task, head) = (
                s.task.as_deref().unwrap_or(""),
                s.head.as_deref().unwrap_or(""),
            );
            let held: bool = w.conn().query_row(
                "SELECT EXISTS (SELECT 1 FROM events pw JOIN runs r ON r.id = pw.run_id
                  WHERE r.task_id = ?1 AND pw.kind = 'push_waits'
                    AND json_valid(pw.payload_json)
                    AND json_extract(pw.payload_json, '$.head') = ?2)",
                params![task, head],
                |r| r.get(0),
            )?;
            Some(if held {
                format!(
                    "Anomaly unpushed_head on {task}: makibad held the push of head {head} for \
                     another task's landing, and the head is still not at origin 10 minutes after \
                     the landing released it; ask the worker or makibad's log why it did not go."
                )
            } else {
                format!(
                    "Anomaly unpushed_head on {task}: the head {head} named by its done report is \
                     not at origin after 10 minutes; push it or ask the worker why it is not \
                     pushed."
                )
            })
        }
        _ => None,
    };
    if let Some(body) = body {
        // No run: a notice of makibad's own, as behind.rs and exe.rs write theirs.
        let event = w.append_event(&NewEvent {
            kind: "message_sent",
            actor: Some("makibad"),
            occurred_at: Some(now),
            ..Default::default()
        })?;
        w.conn().execute(
            "INSERT INTO messages (event_id, sender, recipient, kind, body)
             VALUES (?1, 'makibad', ?2, 'notice', ?3)",
            params![event, AGENT_SECRETARY, body],
        )?;
        let message = w.conn().last_insert_rowid();
        w.conn().execute(
            "UPDATE events SET payload_json = ?1 WHERE id = ?2",
            params![json!({"message_id": message}).to_string(), event],
        )?;
        w.conn().execute(
            "INSERT INTO event_deliveries (source_event_id, recipient) VALUES (?1, ?2)",
            params![event, AGENT_SECRETARY],
        )?;
        return Ok(false);
    }
    let Some(task) = s.task.as_deref().filter(|_| gate.send) else {
        return Ok(false);
    };
    let failed = s.rule == Rule::Gone;
    if failed {
        w.update_run_status(
            task,
            "failed",
            Some(now),
            Some("terminal gone, no report_done"),
        )?;
    }
    // The notice (spec 5.4): the event, the message, the pending delivery with no attempt.
    let event = w.append_event(&NewEvent {
        kind: "message_sent",
        actor: Some("makibad"),
        occurred_at: Some(now),
        run_task_id: Some(task),
        ..Default::default()
    })?;
    let body = format!("Anomaly {} on {task}: {}", s.rule.name(), s.rule.text());
    w.conn().execute(
        "INSERT INTO messages (event_id, sender, recipient, kind, run_id, body)
         VALUES (?1, 'makibad', ?2, 'notice', (SELECT id FROM runs WHERE task_id = ?3), ?4)",
        params![event, AGENT_SECRETARY, task, body],
    )?;
    let message = w.conn().last_insert_rowid();
    w.conn().execute(
        "UPDATE events SET payload_json = ?1 WHERE id = ?2",
        params![json!({"message_id": message}).to_string(), event],
    )?;
    w.conn().execute(
        "INSERT INTO event_deliveries (source_event_id, recipient) VALUES (?1, ?2)",
        params![event, AGENT_SECRETARY],
    )?;
    Ok(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue 432: an open pending merge is the person's to approve; only the secretary's open
    /// entries make it still.
    #[test]
    fn an_open_pending_merge_is_no_entry_the_secretary_leaves_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        let add = |kind: &str, at: &str| {
            w.conn()
                .execute(
                    "INSERT INTO pending (kind, question, created_at) VALUES (?1, 'q', ?2)",
                    params![kind, at],
                )
                .unwrap();
        };
        add("merge", "2026-01-01T00:00:00.000Z");
        assert_eq!(open_entry_at(&w).unwrap(), None);
        add("question", "2026-01-02T00:00:00.000Z");
        let at: i64 = w
            .conn()
            .query_row(
                &format!("SELECT {}", ms("'2026-01-02T00:00:00.000Z'")),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(open_entry_at(&w).unwrap(), Some(at));
    }

    fn at_ms(w: &StateWriter, at: &str) -> i64 {
        w.conn()
            .query_row(&format!("SELECT {}", ms("?1")), [at], |r| r.get(0))
            .unwrap()
    }

    /// An `observation_lost` of kind `terminal_gone`, recorded at `recorded`, of a terminal
    /// seen gone at `observed`.
    fn lost(w: &StateWriter, task: Option<&str>, p: Value, recorded: &str) {
        use crate::db::writer::NewEvent;
        w.append_event(&NewEvent {
            kind: "observation_lost",
            actor: Some("makibad"),
            payload: Some(&p),
            occurred_at: Some(recorded),
            run_task_id: task,
            ..Default::default()
        })
        .unwrap();
    }

    /// #560: a gone the database refused is counted from its `observation_lost`, at the time it
    /// was observed: before the run's newest launch it is not that launch's gone.
    #[test]
    fn a_lost_gone_counts_for_the_launch_it_was_observed_in() {
        use crate::db::writer::RunUpsert;
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.ensure_project("p", None, None).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage,
                                         created_at)
                 VALUES (?1, 's2', 'document', 'fake', 'b', 'w', 'verified',
                         '2026-01-01T00:00:10.000Z')",
                [run],
            )
            .unwrap();
        let p = |observed: &str| {
            json!({"kind": "terminal_gone", "task_id": "t1", "role": "worker",
                "observed_at": observed, "error": "refused"})
        };
        // Observed before the launch, recorded after it: an earlier terminal's.
        lost(
            &w,
            Some("t1"),
            p("2026-01-01T00:00:05.000Z"),
            "2026-01-01T00:00:20.000Z",
        );
        assert!(!run_scene(&w, run).unwrap().gone);
        // Another kind of lost observation is no gone.
        lost(
            &w,
            Some("t1"),
            json!({"kind": "terminal_status", "task_id": "t1",
                "observed_at": "2026-01-01T00:00:15.000Z"}),
            "2026-01-01T00:00:20.000Z",
        );
        assert!(!run_scene(&w, run).unwrap().gone);
        lost(
            &w,
            Some("t1"),
            p("2026-01-01T00:00:15.000Z"),
            "2026-01-01T00:00:20.000Z",
        );
        let scene = run_scene(&w, run).unwrap();
        assert!(scene.gone);
        assert!(run_rules(&scene, at_ms(&w, "2026-01-01T00:00:20.000Z")).contains(&Rule::Gone));
    }

    /// #560: the secretary's lost gone counts, at the time it was observed, and is no gone when
    /// it was observed inside a renewal of that terminal, however late it was recorded.
    #[test]
    fn a_lost_secretary_gone_counts_unless_a_renewal_replaced_it() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        let launched = at_ms(&w, "2026-01-01T00:00:00.000Z");
        w.conn()
            .execute(
                "INSERT INTO commands (received_at, actor, verb, status, result_json, finished_at)
                 VALUES ('2026-01-01T00:00:10.000Z', 'secretary', 'renew', 'done',
                         '{\"result\": {\"old\": \"s1\"}}', '2026-01-01T00:00:20.000Z')",
                [],
            )
            .unwrap();
        let p = |spawn: &str, observed: &str| {
            json!({"kind": "terminal_gone", "role": "secretary", "spawn_id": spawn,
                "observed_at": observed, "error": "refused"})
        };
        // Observed inside the renewal of s1, recorded after it ended.
        lost(
            &w,
            None,
            p("s1", "2026-01-01T00:00:15.000Z"),
            "2026-01-01T00:00:30.000Z",
        );
        assert!(!secretary_scene(&w, launched, Some("s1")).unwrap().gone);
        // Observed after the renewal ended: a gone.
        lost(
            &w,
            None,
            p("s1", "2026-01-01T00:00:25.000Z"),
            "2026-01-01T00:00:30.000Z",
        );
        let scene = secretary_scene(&w, launched, Some("s1")).unwrap();
        assert!(scene.gone);
        assert!(secretary_rules(&scene, false, None, launched).contains(&Rule::SecretaryGone));
        // Another terminal's is not this one's.
        assert!(!secretary_scene(&w, launched, Some("s9")).unwrap().gone);
    }

    /// Issue 2975: a terminal event that is no JSON, and an `observation_lost` that names no kind,
    /// say nothing of the secretary's terminal, and its own end beside them is read, with the index
    /// of v19 and without it.
    #[test]
    fn a_terminal_event_that_is_no_json_or_names_no_kind_is_passed_over() {
        for index in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
            if !index {
                w.conn()
                    .execute_batch("DROP INDEX idx_events_spawn_id")
                    .unwrap();
            }
            w.conn()
                .execute_batch(
                    r#"PRAGMA ignore_check_constraints = ON;
                       INSERT INTO events (kind, payload_json) VALUES
                         ('terminal_gone', '{no'), ('observation_lost', '{no'),
                         ('terminal_status', '{no'),
                         ('observation_lost', '{"role": "secretary", "spawn_id": "s1"}');"#,
                )
                .unwrap();
            let gone = |spawn| secretary_scene(&w, 0, spawn).unwrap().gone;
            assert!(!gone(Some("s1")) && !gone(None), "index {index}");
            w.conn()
                .execute(
                    r#"INSERT INTO events (kind, payload_json)
                       VALUES ('terminal_gone', '{"role": "secretary", "spawn_id": "s1"}')"#,
                    [],
                )
                .unwrap();
            assert!(gone(Some("s1")) && gone(None), "index {index}");
            assert!(!gone(Some("s2")), "index {index}");
        }
    }
}
