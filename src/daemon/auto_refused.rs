//! A step of a worker that Claude Code's auto mode refused (Issue 1473).
//!
//! The worker's hook `auto-refused` leaves one file per refusal under
//! `<state>/git-hooks/auto-refused/<task>/`. `AutoRefused::pass`:
//!
//! 1. takes each file in as the event `auto_mode_refused`, dated at the refusal (so a report made
//!    before this pass still comes after it), once per tool call, and removes the file;
//! 2. for each blocked report of an open run whose text begins with `REPORT`, with a refusal before
//!    it that no earlier such report took, writes one stop for the person (`belt::stop`, line
//!    `LINE`) and `auto_mode_stopped`. A run of no range gets a notice to the secretary instead.
//!
//! A refusal alone stops nothing (most are of steps the task does not need), and neither does the
//! worker's word alone. The step is not run again by makibad, nor anything done in its place: the
//! stop frees the slot and lets the run park with its work kept, and `HELD` keeps it parked after
//! a no. Only the person's yes sends the worker back to the same step (`door::auto_mode_refusal`),
//! and auto mode then judges it again.

use super::belt::{Stop, stop};
use crate::db::Result;
use crate::db::writer::{NewEvent, StateWriter};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The first words of the report of a worker whose step was refused (roles/worker/rules.md).
pub const REPORT: &str = "Auto mode refused:";

/// The stop's line (`pending.context_json` `stop_line`).
pub const LINE: &str = "auto_mode";

/// A run `r` is held: its newest entry of line `LINE` waits for the person, or was answered no.
pub const HELD: &str = "coalesce((SELECT hp.status = 'escalated'
                            OR (hp.status = 'answered' AND hp.answer = 'no')
     FROM pending hp WHERE hp.run_id = r.id
       AND json_extract(hp.context_json, '$.stop_line') = 'auto_mode'
     ORDER BY hp.id DESC LIMIT 1), 0)";

/// The most characters of the step the question shows.
const SHOWN: usize = 120;

pub struct AutoRefused {
    dir: PathBuf,
    /// The newest message the stops were read through: with none newer and no refusal taken in
    /// since, there is nothing to read.
    through: Option<i64>,
}

/// One refusal of a run, from its event.
struct Refusal {
    at: String,
    v: Value,
}

impl Refusal {
    fn text(&self, field: &str) -> &str {
        self.v[field].as_str().unwrap_or_default()
    }

    fn first_line(&self) -> &str {
        self.text("step").trim().lines().next().unwrap_or_default()
    }
}

impl AutoRefused {
    /// The pass of the organization whose state folder is `state`.
    pub fn new(state: &Path) -> AutoRefused {
        AutoRefused {
            dir: state
                .join("git-hooks")
                .join(crate::hooks::auto_refused::DIR),
            through: None,
        }
    }

    pub fn pass(&mut self, w: &StateWriter) -> Result<()> {
        if self.take_in(w)? {
            self.through = None;
        }
        let newest: i64 =
            w.conn()
                .query_row("SELECT coalesce(max(id), 0) FROM messages", [], |r| {
                    r.get(0)
                })?;
        if self.through == Some(newest) {
            return Ok(());
        }
        let runs: Vec<(i64, String, Option<i64>)> = w
            .conn()
            .prepare(
                "SELECT DISTINCT r.id, r.task_id, r.range_id FROM events e
                 JOIN runs r ON r.id = e.run_id WHERE e.kind = 'auto_mode_refused'
                   AND r.status NOT IN ('completed', 'abandoned', 'failed') ORDER BY r.id",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<std::result::Result<_, _>>()?;
        for (run, task, range) in runs {
            w.transaction_read_first(|w| stops(w, run, &task, range))?;
        }
        self.through = Some(newest);
        Ok(())
    }

    /// Every record file taken in as an event and removed; whether there was one.
    fn take_in(&self, w: &StateWriter) -> Result<bool> {
        let mut any = false;
        // A folder that is not there, or cannot be read, holds nothing to take in.
        for task in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let name = task.file_name().to_string_lossy().into_owned();
            for f in std::fs::read_dir(task.path())
                .into_iter()
                .flatten()
                .flatten()
            {
                let path = f.path();
                if path.extension().is_none_or(|x| x != "json") {
                    continue;
                }
                let record = std::fs::read(&path)
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                    .filter(|v| v["tool_use_id"].is_string() && v["at_ms"].is_u64());
                let known = match &record {
                    Some(v) => w.transaction(|w| take(w, &name, v))?,
                    None => false,
                };
                if !known {
                    eprintln!(
                        "makibad: the refusal record {} is of no known task or cannot be read",
                        path.display()
                    );
                }
                any = true;
                if let Err(e) = std::fs::remove_file(&path) {
                    eprintln!("makibad: the refusal record {}: {e}", path.display());
                }
            }
        }
        Ok(any)
    }
}

/// The refusals of run `run`, oldest first.
fn refusals(w: &StateWriter, run: i64) -> Result<Vec<Refusal>> {
    let rows: Vec<(String, String)> = w
        .conn()
        .prepare(
            "SELECT occurred_at, payload_json FROM events
             WHERE run_id = ?1 AND kind = 'auto_mode_refused' ORDER BY occurred_at, id",
        )?
        .query_map([run], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(rows
        .into_iter()
        .map(|(at, p)| Refusal {
            at,
            v: serde_json::from_str(&p).unwrap_or_default(),
        })
        .collect())
}

/// The record `v` as an event of `task`, unless its tool call is recorded; whether the task is known.
fn take(w: &StateWriter, task: &str, v: &Value) -> Result<bool> {
    let run: Option<i64> = w
        .conn()
        .query_row("SELECT id FROM runs WHERE task_id = ?1", [task], |r| {
            r.get(0)
        })
        .optional()?;
    let Some(run) = run else { return Ok(false) };
    if refusals(w, run)?
        .iter()
        .any(|r| r.v["tool_use_id"] == v["tool_use_id"])
    {
        return Ok(true);
    }
    let at: String = w.conn().query_row(
        "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1 / 1000.0, 'unixepoch')",
        [v["at_ms"].as_i64()],
        |r| r.get(0),
    )?;
    w.append_event(&NewEvent {
        kind: "auto_mode_refused",
        actor: Some("makibad"),
        payload: Some(&json!({
            "task_id": task, "tool": v["tool"], "step": v["step"], "reason": v["reason"],
            "tool_use_id": v["tool_use_id"],
        })),
        occurred_at: Some(&at),
        run_task_id: Some(task),
        ..Default::default()
    })?;
    Ok(true)
}

/// The stop of each report of run `run` that names a refusal, in the caller's transaction.
fn stops(w: &StateWriter, run: i64, task: &str, range: Option<i64>) -> Result<()> {
    let refusals = refusals(w, run)?;
    let stopped: Vec<Value> = w
        .conn()
        .prepare(
            "SELECT payload_json FROM events WHERE run_id = ?1 AND kind = 'auto_mode_stopped'
             ORDER BY id",
        )?
        .query_map([run], |r| r.get::<_, String>(0))?
        .map(|p| p.map(|p| serde_json::from_str(&p).unwrap_or_default()))
        .collect::<std::result::Result<_, _>>()?;
    let last = stopped.last().and_then(|v| v["message_id"].as_i64());
    let mut taken: Vec<Value> = stopped.iter().map(|v| v["tool_use_id"].clone()).collect();
    let reports: Vec<(i64, String, String)> = w
        .conn()
        .prepare(
            "SELECT m.id, m.body, e.occurred_at FROM messages m JOIN events e ON e.id = m.event_id
             WHERE m.run_id = ?1 AND m.kind = 'report_blocked' AND m.sender = ?2 AND m.id > ?3
             ORDER BY m.id",
        )?
        .query_map(
            params![run, crate::spec::worker_agent_id(task), last.unwrap_or(0)],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?
        .collect::<std::result::Result<_, _>>()?;
    for (message, body, at) in reports {
        let Some(named) = body.trim_start().strip_prefix(REPORT) else {
            continue;
        };
        let named = named.lines().next().unwrap_or_default();
        let named = named.trim_matches(|c: char| c.is_whitespace() || c == '`');
        // Of the refusals before this report, the newest it names (whole, else in part), else the newest; one that an
        // earlier report took is not asked again.
        let mine: Vec<&Refusal> = refusals.iter().filter(|r| r.at <= at).collect();
        let is_named = |r: &&&Refusal| {
            let line = r.first_line();
            !named.is_empty() && (line.starts_with(named) || named.starts_with(line))
        };
        let exact = mine.iter().rev().find(|r| r.first_line() == named);
        let Some(r) = exact
            .or_else(|| mine.iter().rev().find(is_named))
            .or(mine.last())
        else {
            continue;
        };
        if taken.contains(&r.v["tool_use_id"]) {
            continue;
        }
        let pending = match range {
            Some(range) => Some(write_stop(w, range, task, message, r)?),
            None => {
                let body = format!(
                    "Auto mode refused a step of task {task} and its worker reported blocked. Keep the task and its work as they are; do not retry it and do not type."
                );
                super::door::notice(w, crate::spec::AGENT_SECRETARY, task, &body)?;
                None
            }
        };
        w.append_event(&NewEvent {
            kind: "auto_mode_stopped",
            actor: Some("makibad"),
            payload: Some(&json!({
                "task_id": task, "message_id": message,
                "tool_use_id": r.v["tool_use_id"], "pending_id": pending,
            })),
            run_task_id: Some(task),
            ..Default::default()
        })?;
        taken.push(r.v["tool_use_id"].clone());
    }
    Ok(())
}

fn write_stop(w: &StateWriter, range: i64, task: &str, message: i64, r: &Refusal) -> Result<i64> {
    let line = r.first_line();
    let mut step: String = line.chars().take(SHOWN).collect();
    if step.len() < line.len() {
        step.push_str("...");
    }
    let (id, _) = stop(
        w,
        &Stop {
            range,
            task: Some(task),
            line: LINE,
            key: format!("{LINE}:{task}:{message}"),
            question: format!(
                "Auto mode refused a step of task {task}: {}: {step}. Should the worker try the same step once more?",
                r.text("tool")
            ),
            background: format!(
                "Claude Code's auto mode refused it with the reason {}; makiba does not know more. The work is kept as it is and the rest of the range goes on.",
                r.text("reason")
            ),
            if_yes: "The worker runs the same step once; auto mode judges it again and may refuse it again.".into(),
            if_no: "The task stays held with its work kept.".into(),
            recommend: "None: makiba cannot tell why it was refused.",
            why: "The refusal names only its kind.",
            recommend_answer: "none",
            // The owner's decision: the door refuses the operator's answer (Issue 1201).
            more: json!({"owner": true}),
        },
    )?;
    Ok(id)
}
