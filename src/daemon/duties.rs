//! The secretary's open duties (Issue 1782), derived from `state.db` on every read and never
//! stored, so the list is the same after a restart of `makibad` and after a renewal, and a duty
//! drops off when the record that ends it appears. `status` carries it as `duties`, the
//! secretary's launch task and every push to the secretary carry it as `text`.
//!
//! Only open runs (`queued`, `in_use`, `review`, `suspended`) owe anything: a closed run owes
//! nothing, and a `parked` run waits for `makibad`'s own wake. Each kind, from its writers:
//!
//! - `done_not_pushed`: the run is at `review` and its newest `worker_reported` says `done`
//!   (`door::report_saving`); ended by a later `branch_pushed` or `branch_updated` (`push`),
//!   `fix_pushed` or `pr_opened` (`prwatch::register`), or by the run leaving `review` (a message
//!   sends it back, a close ends it).
//! - `answer_not_passed`: an answered question of the run with an answer time, and no message to
//!   its worker that is the door's own answer (`Answer to pending entry <id> (`) nor any message
//!   to its worker after the answer's own record, by event order (the door's answer message, or
//!   `design_approved`; the answer time only where there is neither). An answer the door gives
//!   the secretary on purpose (a stop makibad wrote for a range, a hold) is the secretary's to act
//!   on and no duty, except the yes to a hold; an entry of a step auto mode refused never is. It
//!   needs no judgment when `makibad` answered it (its own design approval) or it is a yes to a
//!   hold.
//! - `notice_asks`: a notice of makibad to the secretary about the run whose `message_sent` carries
//!   `ask_kind` and `ask_act` (`door::notice_asking`), that is not held, with no record of the
//!   act (`ACTS`) of the run after it. A held notice asks nothing and carries no kind.
//! - `stop_unanswered`: the run's newest `worker_reported` says `blocked`, with no pending entry
//!   of the run numbered after its `pending_max` (a report written before that field: created
//!   since, by the clock) and no message to its worker since, by event order. A report written
//!   while an entry of the same stop waited for its answer (Issue 2057,
//!   `worker_reported.stop_entry`) owes nothing, also once that entry is answered or withdrawn. A
//!   report whose refused read makibad put to the person or relaunches the worker for (Issue 2043,
//!   `worker_reported.read_outcome` `asked` or `stale`; Issue 2080, `added`: makibad added its
//!   tool place itself) owes nothing.
//! - `explain_owed` (Issue 2173), read over the pending entries and not over the open runs (a
//!   parked run's entry, and one of no task, shown as `-`, count too): the person asked for more
//!   explanation of an entry still put to them (`door::takes_explain_sql`), and no
//!   `pending_explained` of it follows the newest `pending_explain_asked`.
//! - `request_open` (Issue 2882), read over the requests for new work and shown as `-` after every
//!   other duty: a request `request_end` has not ended (`door::request_verb`). It names the
//!   request's message and its questions to the person, and holds none of its text.

use rusqlite::{Connection, params};

/// The acts a notice's `ask_act` names (Issue 1800), with the record kinds that end the asking.
/// `notice_asking` takes only these.
pub const ACTS: &[(&str, &[&str])] = &[("pr", &["pr_opened", "fix_pushed"])];
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The most bytes of the block pushed to the secretary.
const TEXT_MAX: usize = 8 * 1024;
const HEAD: &str = "What the secretary owes, read from the records (state.db) now; a line drops off when the record that ends it appears:";
const CUT: &str = "[cut: call the status tool for the rest of duties]";
const JUDGMENT: &str = "Needs your judgment.";
const NO_JUDGMENT: &str =
    "Needs no judgment: makibad should do it itself; until it does, you do it.";

/// One open duty of the secretary.
#[derive(Debug, Clone, PartialEq)]
pub struct Duty {
    pub task: String,
    pub kind: &'static str,
    pub record: String,
    pub ends: &'static str,
    pub judgment: bool,
}

impl Duty {
    /// As `status` prints it.
    pub fn to_json(&self) -> Value {
        json!({"task": self.task, "kind": self.kind, "record": self.record, "ends": self.ends,
               "judgment": self.judgment})
    }

    /// Its line in the launch task and in a push to the secretary.
    pub fn line(&self) -> String {
        format!(
            "- {}: {}. Ends when you {}. {}",
            self.task,
            self.record,
            self.ends,
            if self.judgment { JUDGMENT } else { NO_JUDGMENT }
        )
    }
}

/// Every open duty, by task and then kind; the open requests come last.
pub fn read(conn: &Connection) -> rusqlite::Result<Vec<Duty>> {
    let mut out = Vec::new();
    let mut runs = conn.prepare(
        "SELECT id, task_id, status FROM runs
         WHERE status IN ('queued','in_use','review','suspended') ORDER BY task_id",
    )?;
    let runs = runs
        .query_map([], |r| <(i64, String, String)>::try_from(r))?
        .collect::<Result<Vec<_>, _>>()?;
    for (run, task, status) in runs {
        let worker = format!("{}{task}", crate::spec::WORKER_AGENT_PREFIX);
        let report: Option<(i64, String, Option<String>)> = conn
            .query_row(
                "SELECT id, occurred_at, json_extract(payload_json, '$.state') FROM events
                 WHERE run_id = ?1 AND kind = 'worker_reported' ORDER BY id DESC LIMIT 1",
                [run],
                |r| r.try_into(),
            )
            .ok();
        if let Some((event, at, state)) = &report {
            // Issue 1980: a done report whose head is the base or already at origin is no push owed.
            let covered: bool = conn.query_row(
                "SELECT COALESCE(json_extract(payload_json, '$.head_covered'), 0) FROM events
                 WHERE id = ?1 AND json_valid(payload_json)",
                [event],
                |r| r.get(0),
            )?;
            match state.as_deref() {
                Some("done") if status == "review" && covered => {}
                Some("done") if status == "review" => {
                    let followed: bool = conn.query_row(
                        "SELECT EXISTS (SELECT 1 FROM events WHERE run_id = ?1 AND id > ?2
                           AND kind IN ('branch_pushed','branch_updated','fix_pushed','pr_opened'))",
                        params![run, event],
                        |r| r.get(0),
                    )?;
                    // Issue 2468: makibad holds the push itself (or runs it after the landing it
                    // waited for): the secretary owes it nothing; `unpushed_head` tells it if
                    // the push does not go.
                    let held: bool = conn.query_row(
                        "SELECT EXISTS (SELECT 1 FROM events pw
                           JOIN commands pc ON pc.status = 'accepted'
                            AND pc.id = CASE WHEN json_valid(pw.payload_json)
                                             THEN json_extract(pw.payload_json, '$.command') END
                          WHERE pw.run_id = ?1 AND pw.id > ?2 AND pw.kind = 'push_waits')",
                        params![run, event],
                        |r| r.get(0),
                    )?;
                    if !followed && !held {
                        out.push(Duty {
                            task: task.clone(),
                            kind: "done_not_pushed",
                            record: format!(
                                "done report (event {event}, {at}), with no push, pull request record or close since"
                            ),
                            ends: "push its head with the push tool, or close the task",
                            judgment: true,
                        });
                    }
                }
                Some("blocked") => {
                    // An entry numbered after the report's `pending_max` (door.rs `report_saving`);
                    // a report written before that field by the clock.
                    let met: bool = conn.query_row(
                        "SELECT EXISTS (
                                  SELECT 1 FROM pending p, events r
                                  WHERE r.id = ?4 AND p.run_id = ?1
                                    AND CASE WHEN json_extract(r.payload_json, '$.pending_max')
                                                  IS NOT NULL
                                             THEN p.id > json_extract(r.payload_json, '$.pending_max')
                                             ELSE julianday(p.created_at) >= julianday(?2) END)
                             OR EXISTS (SELECT 1 FROM messages WHERE recipient = ?3
                                          AND event_id > ?4)
                             OR EXISTS (SELECT 1 FROM events r WHERE r.id = ?4
                                          AND (json_extract(r.payload_json, '$.read_outcome')
                                                 IN ('asked', 'stale', 'added')
                                               OR json_extract(r.payload_json, '$.stop_entry')
                                                    IS NOT NULL))",
                        params![run, at, worker, event],
                        |r| r.get(0),
                    )?;
                    if !met {
                        out.push(Duty {
                            task: task.clone(),
                            kind: "stop_unanswered",
                            record: format!(
                                "blocked report (event {event}, {at}), with no pending entry and no message to the worker since"
                            ),
                            ends: "answer the worker, or add a pending entry for the person",
                            judgment: true,
                        });
                    }
                }
                _ => {}
            }
        }
        let mut asks = conn.prepare(
            "SELECT m.id, e.id, e.occurred_at, json_extract(e.payload_json, '$.ask_kind'),
                    json_extract(e.payload_json, '$.ask_act')
             FROM messages m JOIN events e ON e.id = m.event_id
             WHERE m.run_id = ?1 AND m.recipient = 'secretary' AND m.sender = 'makibad'
               AND m.kind = 'notice'
               AND json_extract(e.payload_json, '$.ask_act') IS NOT NULL
               AND json_extract(e.payload_json, '$.held') IS NULL
             ORDER BY m.id",
        )?;
        let asked = asks
            .query_map([run], |r| {
                <(i64, i64, String, Option<String>, String)>::try_from(r)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (message, event, at, ask, act) in asked {
            let Some((act, kinds)) = ACTS.iter().find(|(a, _)| *a == act) else {
                continue;
            };
            let ended: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM events e, json_each(?3) k
                                WHERE e.run_id = ?1 AND e.id > ?2 AND e.kind = k.value)",
                params![run, event, json!(kinds).to_string()],
                |r| r.get(0),
            )?;
            if !ended {
                out.push(Duty {
                    task: task.clone(),
                    kind: "notice_asks",
                    record: format!(
                        "notice {message} ({}, {at}) asks for a {act} record, with none since",
                        ask.unwrap_or_default()
                    ),
                    ends: "record it with the pr tool, or close the task",
                    judgment: true,
                });
            }
        }
        // `a.at`: the answer's own record, by event order: the door's answer message (to whoever it
        // went) or makibad's `design_approved`; the answer time only where there is neither.
        // `routed`: the door gave the answer to the secretary on purpose (door.rs `question`: a
        // stop makibad wrote for a range, a hold), so what the worker hears is the secretary's to
        // decide, except the yes to a hold, which the rules say is told to the worker. An entry of
        // a step auto mode refused is never one: the door decides what reaches its worker.
        let mut q = conn.prepare(
            "WITH a AS (
               SELECT p.*,
                      max(coalesce((SELECT max(m.event_id) FROM messages m
                                    WHERE m.body LIKE 'Answer to pending entry ' || p.id || ' (%'),
                                   0),
                          coalesce((SELECT max(e.id) FROM events e
                                    WHERE e.kind = 'design_approved' AND e.run_id = p.run_id
                                      AND json_extract(e.payload_json, '$.pending_id') = p.id),
                                   0)) AS at,
                      coalesce((json_extract(p.context_json, '$.by') = 'makibad'
                                AND json_extract(p.context_json, '$.range_id') IS NOT NULL)
                               OR json_extract(p.context_json, '$.hold') IS NOT NULL, 0) AS routed,
                      coalesce(p.answer = 'yes'
                               AND json_extract(p.context_json, '$.hold') IS NOT NULL, 0) AS hold_yes
               FROM pending p
               WHERE p.run_id = ?1 AND p.kind = 'question' AND p.status = 'answered'
                 AND p.answered_at IS NOT NULL
                 AND coalesce(json_extract(p.context_json, '$.stop_line'), '') != ?3)
             SELECT a.id, a.answer, coalesce(a.answered_by, '-'), a.answered_at,
                    coalesce(a.answered_by = 'makibad', 0) OR a.hold_yes
             FROM a
             WHERE (NOT a.routed OR a.hold_yes OR coalesce(a.answered_by = 'makibad', 0))
               AND NOT EXISTS (
                 SELECT 1 FROM messages m JOIN events e ON e.id = m.event_id
                 WHERE m.recipient = ?2
                   AND (m.body LIKE 'Answer to pending entry ' || a.id || ' (%'
                        OR (a.at > 0 AND m.event_id > a.at)
                        OR (a.at = 0
                            AND julianday(e.occurred_at) >= julianday(a.answered_at))))
             ORDER BY a.id",
        )?;
        let answers = q.query_map(params![run, worker, super::auto_refused::LINE], |r| {
            <(i64, Option<String>, String, String, Option<bool>)>::try_from(r)
        })?;
        for a in answers {
            let (id, answer, by, at, mechanical) = a?;
            out.push(Duty {
                task: task.clone(),
                kind: "answer_not_passed",
                record: format!(
                    "pending entry {id} answered {} by {by} at {at}, with no message to the worker since",
                    answer.unwrap_or_default()
                ),
                ends: "send the worker the answer",
                judgment: !mechanical.unwrap_or(false),
            });
        }
    }
    out.extend(explain_owed(conn)?);
    // By task, each task's kinds in the order they are read (a stable sort).
    out.sort_by(|a, b| a.task.cmp(&b.task));
    // Last, so that many requests push no other duty out of the block's bytes.
    out.extend(requests_open(conn)?);
    Ok(out)
}

/// Issue 2882: `request_open`, each request for new work not ended, oldest first, with every
/// question asked about it that was not withdrawn. `makiba status` may read a ledger not migrated
/// yet, which has no requests.
fn requests_open(conn: &Connection) -> rusqlite::Result<Vec<Duty>> {
    let there: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master
                        WHERE type = 'table' AND name = 'person_requests')",
        [],
        |r| r.get(0),
    )?;
    if !there {
        return Ok(Vec::new());
    }
    let mut st = conn.prepare(
        "SELECT id, source, received_at, message_id FROM person_requests
         WHERE ended_at IS NULL ORDER BY id",
    )?;
    let open = st
        .query_map([], |r| <(i64, String, String, i64)>::try_from(r))?
        .collect::<Result<Vec<_>, _>>()?;
    if open.is_empty() {
        return Ok(Vec::new());
    }
    // One walk over the entries, however many requests are open.
    let mut entries = conn.prepare(
        "SELECT json_extract(context_json, '$.request'), id, status,
                json_extract(context_json, '$.answer_message')
         FROM pending
         WHERE status <> 'withdrawn'
           AND CASE WHEN json_valid(context_json)
                    THEN json_type(context_json, '$.request') END = 'integer'
         ORDER BY id",
    )?;
    let mut asked: BTreeMap<i64, Vec<(i64, String, Option<i64>)>> = BTreeMap::new();
    for row in entries.query_map([], |r| <(i64, i64, String, Option<i64>)>::try_from(r))? {
        let (request, entry, status, answer) = row?;
        asked
            .entry(request)
            .or_default()
            .push((entry, status, answer));
    }
    let mut out = Vec::new();
    for (id, source, at, message) in open {
        let mut record = format!(
            "request {id} (from {source}, received {at}; read it with show, id {message}) is not ended"
        );
        for (entry, status, answer) in asked.remove(&id).unwrap_or_default() {
            record.push_str(&match (status.as_str(), answer) {
                ("answered", Some(m)) => format!("; entry {entry} answered: show, id {m}"),
                ("open", _) => format!("; entry {entry} is not put to the person yet"),
                ("escalated", _) => format!("; entry {entry} waits for the person"),
                (other, _) => format!("; entry {entry} is {other}"),
            });
        }
        out.push(Duty {
            task: "-".into(),
            kind: "request_open",
            record,
            ends: "end it with request_end",
            judgment: true,
        });
    }
    Ok(out)
}

/// Issue 2173: `explain_owed`, read over the entries and not over the open runs, so that a parked
/// run's entry and an entry of no task (shown as `-`) count too: an entry that still takes the
/// person's explain (`door::takes_explain_sql`) whose newest `pending_explain_asked` has no later
/// `pending_explained`. It drops off when the secretary records `pending explained`, or when the
/// entry is answered or withdrawn.
fn explain_owed(conn: &Connection) -> rusqlite::Result<Vec<Duty>> {
    let sql = format!(
        "SELECT p.id, coalesce(r.task_id, '-'), a.occurred_at
         FROM pending p LEFT JOIN runs r ON r.id = p.run_id
         JOIN events a ON a.id = (SELECT max(e.id) FROM events e
                                   WHERE e.kind = 'pending_explain_asked'
                                     AND json_extract(e.payload_json, '$.pending_id') = p.id)
         WHERE {}
           AND NOT EXISTS (SELECT 1 FROM events x WHERE x.kind = 'pending_explained' AND x.id > a.id
                             AND json_extract(x.payload_json, '$.pending_id') = p.id)
         ORDER BY p.id",
        super::door::takes_explain_sql("p")
    );
    let mut st = conn.prepare(&sql)?;
    let rows = st.query_map([], |r| <(i64, String, String)>::try_from(r))?;
    rows.map(|row| {
        let (id, task, at) = row?;
        Ok(Duty {
            task,
            kind: "explain_owed",
            record: format!(
                "the person asked for more explanation of pending entry {id} at {at}, with none recorded since"
            ),
            ends: "explain it to the person and record it with pending, action explained",
            judgment: true,
        })
    })
    .collect()
}

/// `read` as `status` prints it.
pub fn read_json(conn: &Connection) -> rusqlite::Result<Vec<Value>> {
    Ok(read(conn)?.iter().map(Duty::to_json).collect())
}

/// The head and one line per duty, at most `TEXT_MAX` bytes; `None` when there is none.
pub fn text(conn: &Connection) -> rusqlite::Result<Option<String>> {
    let duties = read(conn)?;
    if duties.is_empty() {
        return Ok(None);
    }
    let mut text = HEAD.to_string();
    for d in &duties {
        let line = d.line();
        if text.len() + 1 + line.len() + 1 + CUT.len() > TEXT_MAX {
            text.push('\n');
            text.push_str(CUT);
            break;
        }
        text.push('\n');
        text.push_str(&line);
    }
    Ok(Some(text))
}

/// The block pushed to the secretary after a batch, with no message id: it is read from the
/// records at each push, not a message.
pub fn wrapped(conn: &Connection) -> rusqlite::Result<Option<String>> {
    Ok(text(conn)?.map(|t| format!("<makiba from=\"makibad\" kind=\"duties\">\n{t}\n</makiba>")))
}
