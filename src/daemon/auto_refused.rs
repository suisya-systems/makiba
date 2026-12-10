//! A step that Claude Code's auto mode refused: a worker's (Issue 1473), below, or the
//! secretary's (Issue 1586), at the end of this note.
//!
//! The worker's hook `auto-refused` leaves one file per refusal under
//! `<state>/git-hooks/auto-refused/<task>/`. `AutoRefused::pass`:
//!
//! 1. takes each file in as the event `auto_mode_refused`, dated at the refusal (so a report made
//!    before this pass still comes after it), once per tool call, and removes the file;
//! 2. for each blocked report of an open run whose text begins with `REPORT` and names a refusal
//!    before it that no earlier such report took (`named`), writes one stop for the person
//!    (`belt::stop`, line `LINE`) and `auto_mode_stopped`. A run of no range gets a notice to the
//!    secretary instead. A report that names none of the run's refusals, or could mean several,
//!    asks the person nothing: the secretary gets a notice, once (Issue 1496).
//!
//! A refusal alone stops nothing (most are of steps the task does not need), and neither does the
//! worker's word alone. The step is not run again by makibad, nor anything done in its place: the
//! stop frees the slot and lets the run park with its work kept, and `HELD` keeps it parked after
//! a no. Only the person's yes sends the worker back to the same step (`door::auto_mode_refusal`),
//! and auto mode then judges it again.
//!
//! The same step refused again after that yes (Issue 1500, `again`) is not offered a third try: the
//! stop asks whether to end the task and build it again as a new one. Its yes goes to the
//! secretary, never to the worker, and the run stays held until it is closed.
//!
//! The secretary (Issue 1586) makes no report, so each of its refusals is the person's entry at
//! once (`take_secretary`): no run, nothing held, both answers sent to the secretary. The same step
//! asks once while an entry waits. The secretary may set an entry aside with a one-line reason
//! (Issue 1637, `door::set_aside`): it leaves the person's list, stays listed with the reason and
//! can still be answered or withdrawn by the person; the same step asks nothing again while it
//! stands set aside. Once the person has said yes to a step, no later entry of it
//! offers a retry, and a refusal not later than that yes, taken in after it, asks nothing.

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

/// A run `r` is held: its newest entry of line `LINE` waits for the person or was answered no, or
/// any of its entries that ask whether to end the task was answered yes (Issue 1500).
pub const HELD: &str = "(coalesce((SELECT hp.status = 'escalated'
                            OR (hp.status = 'answered' AND hp.answer = 'no')
     FROM pending hp WHERE hp.run_id = r.id
       AND json_extract(hp.context_json, '$.stop_line') = 'auto_mode'
     ORDER BY hp.id DESC LIMIT 1), 0)
   OR EXISTS (SELECT 1 FROM pending he WHERE he.run_id = r.id
       AND he.status = 'answered' AND he.answer = 'yes'
       AND json_extract(he.context_json, '$.again') = 1))";

pub struct AutoRefused {
    dir: PathBuf,
    /// The secretary's records, of no task.
    secretary: PathBuf,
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

    /// Whether `o` is a refusal of the same step.
    fn same_step(&self, o: &Refusal) -> bool {
        self.text("tool") == o.text("tool") && self.text("step") == o.text("step")
    }

    /// Whether `said` is this step, whole, to the last character (Issue 1855): a trailing escaped
    /// space or a final newline makes another step.
    fn is_step(&self, said: &str) -> bool {
        let step = self.text("step");
        said == step
            || (self.text("tool") != "Bash"
                && serde_json::from_str::<Value>(said)
                    .is_ok_and(|s| serde_json::from_str::<Value>(step).is_ok_and(|v| s == v)))
    }

    /// Whether `said` is one value of the input of a tool other than Bash.
    fn is_part(&self, said: &str) -> bool {
        self.text("tool") != "Bash"
            && serde_json::from_str::<Value>(self.text("step")).is_ok_and(|v| {
                v.as_object()
                    .is_some_and(|o| o.values().any(|x| x.as_str() == Some(said)))
            })
    }

    /// `said` without the tool's name before it; its end is kept as it is.
    fn after_tool<'a>(&self, said: &'a str) -> Option<&'a str> {
        let rest = said.strip_prefix(self.text("tool"))?;
        let cut = rest.strip_prefix(':').unwrap_or(rest);
        (cut.len() < rest.len() || rest.starts_with(char::is_whitespace)).then(|| cut.trim_start())
    }
}

/// What `text` holds inside the backticks or the code fence it begins with, closed by as many
/// backticks, to the last character (a fence's body without the line ends of its own two lines);
/// all of `text` when it begins with none, without the spaces before it, unless it ends in a space
/// or a line end: that may be the step's own or not, so such a text names nothing (Issue 1855).
fn unquoted(text: &str) -> Option<&str> {
    let rest = text.trim_start_matches('`');
    let n = text.len() - rest.len();
    if n == 0 {
        return (text.trim_end().len() == text.len()).then(|| text.trim_start());
    }
    let fence = n >= 3;
    let start = match rest.find('\n') {
        // The fence's first line holds its language at most.
        Some(i) if fence && rest[..i].split_whitespace().count() <= 1 => i,
        _ if fence => return None,
        _ => 0,
    };
    let body = &rest[start..];
    let mut at = 0;
    while let Some(i) = body[at..].find('`') {
        let open = at + i;
        at = open + (body[open..].len() - body[open..].trim_start_matches('`').len());
        if at - open == n && (!fence || body[..open].ends_with('\n')) {
            let inside = &body[..open];
            return Some(if fence {
                let inside = inside.strip_prefix('\n').unwrap_or(inside);
                inside.strip_suffix('\n').unwrap_or(inside)
            } else {
                inside
            });
        }
    }
    None
}

/// The refusal that `said`, a report's text after `REPORT`, names: the newest of the one step that
/// fits it, whole, else (Bash) whole after a `cd` to `home`, the run's worktree, else (a tool other
/// than Bash) by the tool's name and one value of its input.
///
/// Claude Code takes `cd <folder> && ` out of a command when the session is in that folder, before
/// the hook is given the command; the worker reports what it typed (Issue 1724).
fn named<'a>(refusals: &[&'a Refusal], said: &str, home: Option<&str>) -> Option<&'a Refusal> {
    let said = said.trim_start();
    let after = |r: &Refusal| {
        let outside = r.after_tool(said).and_then(unquoted);
        let inside = unquoted(said).and_then(|s| r.after_tool(s));
        [outside, inside]
    };
    let whole = |r: &Refusal| {
        let [a, b] = after(r);
        [unquoted(said), a, b]
            .into_iter()
            .flatten()
            .any(|s| r.is_step(s))
    };
    let cd = home.map(|h| format!("cd {h} && "));
    let at_home = |r: &Refusal| {
        let [a, b] = after(r);
        r.text("tool") == "Bash"
            && [unquoted(said), a, b]
                .into_iter()
                .flatten()
                .filter_map(|s| s.strip_prefix(cd.as_deref()?))
                .any(|s| r.is_step(s))
    };
    let part = |r: &Refusal| after(r).into_iter().flatten().any(|s| r.is_part(s));
    let mut fit: Vec<&Refusal> = refusals.iter().copied().filter(|r| whole(r)).collect();
    if fit.is_empty() {
        fit = refusals.iter().copied().filter(|r| at_home(r)).collect();
    }
    if fit.is_empty() {
        fit = refusals.iter().copied().filter(|r| part(r)).collect();
    }
    let last = *fit.last()?;
    fit.iter().all(|r| r.same_step(last)).then_some(last)
}

impl AutoRefused {
    /// The pass of the organization whose state folder is `state`.
    pub fn new(state: &Path) -> AutoRefused {
        let hooks = state.join("git-hooks");
        AutoRefused {
            dir: hooks.join(crate::hooks::auto_refused::DIR),
            secretary: hooks.join(crate::hooks::auto_refused::SECRETARY_DIR),
            through: None,
        }
    }

    pub fn pass(&mut self, w: &StateWriter) -> Result<()> {
        // Read before the records are taken in: a report up to it comes after its refusal's record.
        let newest: i64 =
            w.conn()
                .query_row("SELECT coalesce(max(id), 0) FROM messages", [], |r| {
                    r.get(0)
                })?;
        for (path, record) in records(&self.secretary) {
            match &record {
                Some(v) => w.transaction(|w| take_secretary(w, v))?,
                None => eprintln!(
                    "makibad: the refusal record {} cannot be read",
                    path.display()
                ),
            }
            remove(&path);
        }
        if self.take_in(w)? {
            self.through = None;
        }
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
            w.transaction_read_first(|w| stops(w, run, &task, range, newest))?;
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
            for (path, record) in records(&task.path()) {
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
                remove(&path);
            }
        }
        Ok(any)
    }
}

/// The record files of `dir`, each with its record when it can be read as one. A folder that is
/// not there, or cannot be read, holds none.
fn records(dir: &Path) -> Vec<(PathBuf, Option<Value>)> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|f| f.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .map(|path| {
            let record = std::fs::read(&path)
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .filter(|v| v["tool_use_id"].is_string() && v["at_ms"].is_u64());
            (path, record)
        })
        .collect()
}

fn remove(path: &Path) {
    if let Err(e) = std::fs::remove_file(path) {
        eprintln!("makibad: the refusal record {}: {e}", path.display());
    }
}

/// When the record `v` says its refusal happened, as the records' times are written.
fn happened(w: &StateWriter, v: &Value) -> Result<String> {
    Ok(w.conn().query_row(
        "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1 / 1000.0, 'unixepoch')",
        [v["at_ms"].as_i64()],
        |r| r.get(0),
    )?)
}

/// The secretary's record `v` as an event and, unless one waits or a later yes covers it, the
/// person's entry with one notice to the secretary, in the caller's transaction.
fn take_secretary(w: &StateWriter, v: &Value) -> Result<()> {
    let recorded: bool = w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'auto_mode_refused'
                          AND run_id IS NULL
                          AND json_extract(payload_json, '$.tool_use_id') = ?1)",
        [v["tool_use_id"].as_str()],
        |r| r.get(0),
    )?;
    if recorded {
        return Ok(());
    }
    let at = happened(w, v)?;
    w.append_event(&NewEvent {
        kind: "auto_mode_refused",
        actor: Some("makibad"),
        payload: Some(&json!({
            "task_id": null, "agent": crate::spec::AGENT_SECRETARY, "tool": v["tool"],
            "step": v["step"], "reason": v["reason"], "tool_use_id": v["tool_use_id"],
        })),
        occurred_at: Some(&at),
        ..Default::default()
    })?;
    let r = Refusal { at, v: v.clone() };
    let key = format!(
        "{LINE}:secretary:{}",
        super::door::sha256_hex(&format!("{}\0{}", r.text("tool"), r.text("step")))
    );
    // Of the step's entries: one waits; a yes was given at or after this refusal; a yes was given.
    let (waits, covered, said_yes): (bool, bool, bool) = w.conn().query_row(
        "SELECT coalesce(max(status IN ('open', 'escalated', 'set_aside')), 0),
                coalesce(max(status = 'answered' AND answer = 'yes' AND answered_at >= ?2), 0),
                coalesce(max(status = 'answered' AND answer = 'yes'), 0)
         FROM pending WHERE run_id IS NULL AND json_extract(context_json, '$.key') = ?1",
        params![key, r.at],
        |q| Ok((q.get(0)?, q.get(1)?, q.get(2)?)),
    )?;
    if waits || covered {
        return Ok(());
    }
    let (ask, if_yes, if_no) = if said_yes {
        (
            "It is not tried again. Will you do it yourself?",
            "The secretary leaves it to you and does not run it. No permission changes.",
            "The step is not done.",
        )
    } else {
        (
            "Should the secretary try the same step once more?",
            "The secretary runs the same step once; auto mode judges it again and may refuse it again.",
            "The secretary does not run it.",
        )
    };
    let question = question("the secretary", &r, said_yes, ask);
    // The owner's decision: the door refuses every other answer (`door::auto_mode_refusal`).
    let mut context = json!({
        "by": "makibad", "stop_line": LINE, "subject": "secretary", "key": key, "owner": true,
        "background": format!(
            "Claude Code's auto mode refused it with the reason {}; makiba does not know more. Nothing waits for this answer.",
            r.text("reason")
        ),
        "if_yes": if_yes, "if_no": if_no,
        "recommend": RECOMMEND, "why": WHY, "recommend_answer": "none",
    });
    if said_yes {
        context["again"] = json!(true);
    }
    w.conn().execute(
        "INSERT INTO pending (run_id, kind, question, context_json, status)
         VALUES (NULL, 'question', ?1, ?2, 'escalated')",
        params![question, context.to_string()],
    )?;
    let id = w.conn().last_insert_rowid();
    let never = if said_yes {
        " Never run it, whatever the answer."
    } else {
        ""
    };
    let body = format!(
        "Auto mode refused a step of yours; pending entry {id}: {} Do not run it again in any form and have nothing else run it. Put the entry to the person; the answer comes back to you. If nothing needed the step, you may set the entry aside with pending, action set_aside, the entry's id and a one-line reason; it then leaves their list.{never}",
        question.lines().next().unwrap_or_default()
    );
    super::door::notice_untasked(w, crate::spec::AGENT_SECRETARY, &body)?;
    Ok(())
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
    let at = happened(w, v)?;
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

/// The stop of each report of run `run`, up to message `newest`, that names a refusal, in the
/// caller's transaction.
fn stops(w: &StateWriter, run: i64, task: &str, range: Option<i64>, newest: i64) -> Result<()> {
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
               AND m.id <= ?4
             ORDER BY m.id",
        )?
        .query_map(
            params![
                run,
                crate::spec::worker_agent_id(task),
                last.unwrap_or(0),
                newest
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?
        .collect::<std::result::Result<_, _>>()?;
    let home: Option<String> = w
        .conn()
        .query_row(
            "SELECT worktree FROM run_launch WHERE run_id = ?1 ORDER BY id DESC LIMIT 1",
            [run],
            |r| r.get(0),
        )
        .optional()?;
    for (message, body, at) in reports {
        let Some(said) = body.trim_start().strip_prefix(REPORT) else {
            continue;
        };
        let mine: Vec<&Refusal> = refusals.iter().filter(|r| r.at <= at).collect();
        if mine.is_empty() {
            continue;
        }
        let Some(r) = named(&mine, said, home.as_deref()) else {
            let body = format!(
                "{} The step it reports matches no one refusal makibad recorded, so the person was not asked: have the worker report it again, whole and word for word in a code fence (a tool other than Bash: its name and its input as JSON), without running it.",
                kept(task)
            );
            super::door::notice(w, crate::spec::AGENT_SECRETARY, task, &body)?;
            stopped_event(w, task, message, &Value::Null, None)?;
            continue;
        };
        // One that an earlier report took is not asked again.
        if taken.contains(&r.v["tool_use_id"]) {
            continue;
        }
        let pending = match range {
            Some(range) => {
                let again = again(w, &refusals, &stopped, r)?;
                Some(write_stop(w, range, task, message, r, again)?)
            }
            None => {
                super::door::notice(w, crate::spec::AGENT_SECRETARY, task, &kept(task))?;
                None
            }
        };
        stopped_event(w, task, message, &r.v["tool_use_id"], pending)?;
        taken.push(r.v["tool_use_id"].clone());
    }
    Ok(())
}

/// The notice to the secretary of a report that writes no entry.
fn kept(task: &str) -> String {
    format!(
        "Auto mode refused a step of task {task} and its worker reported blocked. Keep the task and its work as they are; do not retry it and do not type."
    )
}

/// Report `message` is dealt with: it took the refusal `tool_use_id`, or none (null).
fn stopped_event(
    w: &StateWriter,
    task: &str,
    message: i64,
    tool_use_id: &Value,
    pending: Option<i64>,
) -> Result<()> {
    w.append_event(&NewEvent {
        kind: "auto_mode_stopped",
        actor: Some("makibad"),
        payload: Some(&json!({
            "task_id": task, "message_id": message,
            "tool_use_id": tool_use_id, "pending_id": pending,
        })),
        run_task_id: Some(task),
        ..Default::default()
    })?;
    Ok(())
}

/// The two parts of an entry that are the same whoever was refused.
const RECOMMEND: &str = "None: makiba cannot tell why it was refused.";
const WHY: &str = "The refusal names only its kind.";

/// The mark right after the last character of a step that starts or ends in whitespace.
const END: &str = "[end of step]";

/// The question, which asks `ask` of a step of `whose` refused, or refused `again`, with the whole
/// step in front of the person, to the last character: in it, or below it when it has more lines
/// than one. A step that starts or ends in whitespace is shown below it, with `END` right after its
/// last character, so that a trailing space or newline is seen (Issue 1861). A control character
/// is shown escaped, so that a terminal hides nothing.
fn question(whose: &str, r: &Refusal, again: bool, ask: &str) -> String {
    let mut step = String::new();
    for c in r.text("step").chars() {
        if c.is_control() && c != '\n' && c != '\t' {
            step.extend(c.escape_default());
        } else {
            step.push(c);
        }
    }
    let (shown, below) = if step.trim() != step {
        (
            format!("the whole step is below, up to the mark {END}"),
            format!("\n\n{step}{END}\n"),
        )
    } else if step.contains('\n') {
        ("the whole step is below".into(), format!("\n\n{step}\n"))
    } else {
        (step.clone(), String::new())
    };
    let after = if again { " again after your yes" } else { "" };
    format!(
        "Auto mode refused a step of {whose}{after}: {}: {shown}. {ask}{below}",
        r.text("tool")
    )
}

/// Whether `r` refuses a step again (Issue 1500): the step of a refusal whose stop, one of
/// `stopped`, the person answered yes before `r`.
fn again(w: &StateWriter, refusals: &[Refusal], stopped: &[Value], r: &Refusal) -> Result<bool> {
    for s in stopped {
        let same = refusals
            .iter()
            .any(|o| o.v["tool_use_id"] == s["tool_use_id"] && o.same_step(r));
        let Some(pending) = s["pending_id"].as_i64().filter(|_| same) else {
            continue;
        };
        let yes: bool = w.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM pending WHERE id = ?1 AND status = 'answered'
                              AND answer = 'yes' AND answered_at < ?2)",
            params![pending, r.at],
            |q| q.get(0),
        )?;
        if yes {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a design of `task` was answered yes.
fn design_approved(w: &StateWriter, task: &str) -> Result<bool> {
    Ok(w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM pending p JOIN runs r ON r.id = p.run_id
                        WHERE r.task_id = ?1 AND p.status = 'answered' AND p.answer = 'yes'
                          AND json_extract(p.context_json, '$.kind') = 'design')",
        [task],
        |q| q.get(0),
    )?)
}

fn write_stop(
    w: &StateWriter,
    range: i64,
    task: &str,
    message: i64,
    r: &Refusal,
    again: bool,
) -> Result<i64> {
    // The owner's decision: the door refuses the operator's answer (Issue 1201).
    let mut more = json!({"owner": true});
    let (ask, if_yes) = if again {
        more["again"] = json!(true);
        let (end, what) = if design_approved(w, task)? {
            ("build the approved design again", "the approved design")
        } else {
            ("start its work again", "the same work")
        };
        (
            format!("End this task and {end} as a new task?"),
            format!(
                "The secretary starts a new task for {what} and closes this one; its kept work is removed. No permission changes: auto mode judges the new task afresh and may refuse it too. It is not started a third time by itself."
            ),
        )
    } else {
        (
            "Should the worker try the same step once more?".into(),
            "The worker runs the same step once; auto mode judges it again and may refuse it again."
                .into(),
        )
    };
    let (id, _) = stop(
        w,
        &Stop {
            range,
            task: Some(task),
            line: LINE,
            key: format!("{LINE}:{task}:{message}"),
            question: question(&format!("task {task}"), r, again, &ask),
            background: format!(
                "Claude Code's auto mode refused it with the reason {}; makiba does not know more. The work is kept as it is and the rest of the range goes on.",
                r.text("reason")
            ),
            if_yes,
            if_no: "The task stays held with its work kept.".into(),
            recommend: RECOMMEND,
            why: WHY,
            recommend_answer: "none",
            more,
        },
    )?;
    Ok(id)
}
