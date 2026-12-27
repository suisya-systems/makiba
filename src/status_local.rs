//! `makiba status` run by the person (spec section 12): reads `state.db` read-only, by itself,
//! with no door, so that it works when `makibad` is dead. This is the only code of the person's
//! command that opens the database. `--json` prints `read`'s object, which the secretary's `status`
//! tool returns through the door.

use crate::pending::PendingContext;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

/// The ranges that resuming `range` replaces, from `status`'s `ranges[]`: the other active and
/// paused ranges of its project and lane kind, each with its status, active first and then by id,
/// as the door's `others_live` orders them. Read by `range resume`'s preview and by the screen's
/// card (Issue 1676).
pub fn replaced_by_resume(status: &Value, range: &Value) -> Vec<(i64, &'static str)> {
    let mut live: Vec<(bool, i64)> = status["ranges"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["project"] == range["project"] && r["id"] != range["id"])
        .filter(|r| r["lane"] == range["lane"])
        .filter(|r| r["status"] == "active" || r["status"] == "paused")
        .filter_map(|r| r["id"].as_i64().map(|n| (r["status"] != "active", n)))
        .collect();
    live.sort();
    live.into_iter()
        .map(|(paused, n)| (n, if paused { "paused" } else { "active" }))
        .collect()
}

/// A heartbeat older than this means `makibad` is not running.
pub const STALE: Duration = Duration::from_secs(30);

/// The age of the dispatcher's heartbeat in seconds, by the clock of SQLite that wrote it; `None`
/// when there is no row or no heartbeat.
pub fn heartbeat_age(conn: &Connection) -> Option<f64> {
    conn.query_row(
        "SELECT (julianday('now') - julianday(heartbeat_at)) * 86400.0 FROM dispatcher WHERE id = 1",
        [],
        |r| r.get::<_, Option<f64>>(0),
    )
    .ok()
    .flatten()
}

/// `heartbeat_age` of the `state.db` at `path`, read-only (the door's answers to the secretary,
/// Issue 563).
pub fn heartbeat_age_at(path: &Path) -> Option<f64> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    conn.busy_timeout(Duration::from_secs(2)).ok()?;
    heartbeat_age(&conn)
}

/// The `makibad` of the dispatcher row, when it stopped without recording it (Issue 563).
#[derive(Debug, Clone, PartialEq)]
pub struct Unrecorded {
    pub pid: i64,
    pub started_at: String,
    pub heartbeat_at: Option<String>,
}

/// The dispatcher row's `makibad`, when no `dispatcher_stopped` of its pid came at or after its
/// `started_at` and no `dispatcher_stop_unrecorded` names it yet. Asked only while no `makibad`
/// holds the lock: the row is then the last one that got as far as writing it.
pub fn unrecorded_stop(conn: &Connection) -> rusqlite::Result<Option<Unrecorded>> {
    conn.query_row(
        "SELECT d.pid, d.started_at, d.heartbeat_at FROM dispatcher d
         WHERE d.id = 1 AND d.pid IS NOT NULL AND d.started_at IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM events e WHERE e.kind = 'dispatcher_stopped'
                 AND json_extract(e.payload_json, '$.pid') = d.pid AND e.occurred_at >= d.started_at)
           AND NOT EXISTS (SELECT 1 FROM events e WHERE e.kind = 'dispatcher_stop_unrecorded'
                 AND json_extract(e.payload_json, '$.pid') = d.pid
                 AND json_extract(e.payload_json, '$.started_at') = d.started_at)",
        [],
        |r| {
            Ok(Unrecorded {
                pid: r.get(0)?,
                started_at: r.get(1)?,
                heartbeat_at: r.get(2)?,
            })
        },
    )
    .optional()
}

pub fn main(as_json: bool, period: Option<crate::daemon::usage::PeriodAsk>) -> ExitCode {
    let path = crate::daemon::state_dir().join("state.db");
    if as_json {
        return match read_period(&path, period.as_ref()) {
            Ok(v) => {
                println!("{v}");
                if v["makibad"]["running"] == json!(true) {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                }
            }
            Err(e) => {
                eprintln!("makiba status: {e}");
                ExitCode::FAILURE
            }
        };
    }
    match report(&path) {
        Ok((text, fresh)) => {
            print!("{text}");
            if fresh {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(e) => {
            eprintln!("makiba status: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `read` of this organization's `state.db` (the person's `range approve` shows a range from it).
pub fn read_here() -> Result<Value, String> {
    read(&crate::daemon::state_dir().join("state.db"))
}

/// Keeps the reads made while it is held from changing a ledger whose writer crashed (Issue 1747):
/// the last connection to close would write the `state.db-wal` left there into `state.db` and
/// remove it. This one closes last and does not. `None` with no such file, where the close
/// removes only what the reads themselves made (Issue 830).
pub fn leave_wal(path: &Path) -> Option<Connection> {
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    std::fs::metadata(wal).ok().filter(|m| m.len() > 0)?;
    let conn = open(path).ok()?;
    conn.set_db_config(
        rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
        true,
    )
    .ok()?;
    // A read opens the WAL, which the other connections then do not close last.
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
        r.get::<_, i64>(0)
    })
    .ok()?;
    Some(conn)
}

/// What `makiba doctor` (Issue 1747) reads besides `read`: what the `secretary:` line says, and
/// the workers' questions nobody answered, each the task and when it was asked.
pub fn doctor(path: &Path) -> Result<(String, Vec<(String, String)>), String> {
    let conn = open(path)?;
    let sql = format!(
        "SELECT r.task_id, e.occurred_at {} AND r.status IN ('in_use', 'review', 'suspended')
         ORDER BY q.id",
        crate::daemon::secretary::OPEN_QUESTIONS
    );
    let mut q = conn
        .prepare(&sql)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let questions = q
        .query_map(
            [
                crate::spec::AGENT_SECRETARY,
                crate::spec::WORKER_AGENT_PREFIX,
            ],
            |r| r.try_into(),
        )
        .and_then(Iterator::collect)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    Ok((secretary_state(&conn), questions))
}

/// The setup proposals the screen lists (Issue 1580, `daemon::door::setups`). `status` does not
/// print them.
pub fn setups(path: &Path) -> Result<Vec<Value>, String> {
    let conn = open(path)?;
    crate::daemon::door::setups(&conn).map_err(|e| format!("cannot read {}: {e}", path.display()))
}

/// The requests the screen lists (Issue 2883, `daemon::door::requests_listed`), masked. `status`
/// does not print them.
pub fn requests(path: &Path) -> Result<Vec<Value>, String> {
    let conn = open(path)?;
    let sql = |e: rusqlite::Error| format!("cannot read {}: {e}", path.display());
    let now = read_time(&conn).map_err(sql)?;
    let mut v = crate::daemon::door::requests_listed(&conn, &now)
        .map_err(sql)?
        .into();
    Mask::new(&conn).value(&mut v);
    Ok(v.as_array().cloned().unwrap_or_default())
}

/// Why a read of a pending merge entry gave no answer (Issue 1020): `state.db` could not be opened
/// or read (`Unreadable`, which `makiba merge approve` answers `unavailable`), or it was read and the
/// entry is not one to approve (`Refused`, answered `conflict`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryError {
    Unreadable(String),
    Refused(String),
}

impl std::fmt::Display for EntryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EntryError::Unreadable(e) | EntryError::Refused(e) => f.write_str(e),
        }
    }
}

/// The text of the open pending merge entry `id` in the `state.db` at `path`, read-only (Issue
/// 432): what `makiba merge approve` prints, and whose SHA-256 its approval carries.
pub fn merge_entry_text(path: &Path, id: i64) -> Result<String, EntryError> {
    merge_entry_context(path, id)?
        .text()
        .map(String::from)
        .ok_or_else(|| EntryError::Refused(format!("pending merge entry {id} holds no text")))
}

/// The acceptance approval text the open pending merge entry `id` asks the person to sign (Issue
/// 592, docs/design/acceptance-approval.md 4.2), read-only; `None` for an entry that asks none.
pub fn merge_entry_approval(path: &Path, id: i64) -> Result<Option<String>, EntryError> {
    Ok(merge_entry_context(path, id)?.approval().map(String::from))
}

/// The context of the open pending merge entry `id` in the `state.db` at `path`, read-only.
fn merge_entry_context(path: &Path, id: i64) -> Result<PendingContext, EntryError> {
    let refused = EntryError::Refused;
    let conn = open(path).map_err(EntryError::Unreadable)?;
    let row: Option<(String, String, String)> = conn
        .query_row(
            "SELECT kind, status, context_json FROM pending WHERE id = ?1",
            [id],
            |r| r.try_into(),
        )
        .optional()
        .map_err(|e| EntryError::Unreadable(format!("cannot read pending entry {id}: {e}")))?;
    let Some((kind, status, context)) = row else {
        return Err(refused(format!("no pending entry {id} in state.db")));
    };
    if kind != "merge" {
        return Err(refused(format!(
            "pending entry {id} is a {kind}, not a merge"
        )));
    }
    let parsed = PendingContext::lossy(&context);
    if parsed.hand() {
        return Err(refused(parsed.hand_refusal(id)));
    }
    if status != "open" {
        return Err(refused(format!(
            "pending merge entry {id} is {status}, not open"
        )));
    }
    PendingContext::parse(&context).map_err(|e| {
        refused(format!(
            "pending merge entry {id} holds no readable context: {e}"
        ))
    })
}

/// `merge_entry_text` of this organization's `state.db`, and the SHA-256 of that text, which
/// `makiba merge approve` sends as `shown` (Issue 432). With them, from the same read of the
/// entry, its warnings in `lang` (Issue 1603): empty when none is worded other than the English
/// the text holds.
pub fn merge_entry_here(id: i64, lang: &str) -> Result<(String, String, Vec<String>), EntryError> {
    let context = merge_entry_context(&crate::daemon::state_dir().join("state.db"), id)?;
    let text = context
        .text()
        .map(String::from)
        .ok_or_else(|| EntryError::Refused(format!("pending merge entry {id} holds no text")))?;
    let sum = crate::daemon::door::sha256_hex(&text);
    let warnings = context.warnings();
    let english: Vec<&str> = warnings.iter().map(String::as_str).collect();
    let mut lines = context.warning_parts().map_or_else(Vec::new, |parts| {
        crate::warning_words::lines(lang, &english, parts)
    });
    if lines == warnings {
        lines.clear();
    }
    Ok((text, sum, lines))
}

/// The `pass` object of the open or escalated pending entry `id` in the `state.db` at `path`,
/// read-only (Issue 948). The error says whether `state.db` could not be read (`true`) or the
/// entry is not one to pass (`false`).
pub fn pass_entry(path: &Path, id: i64) -> Result<Value, (bool, String)> {
    let conn = open(path).map_err(|e| (true, e))?;
    let row: Option<(String, PendingContext)> = conn
        .query_row(
            "SELECT status, context_json FROM pending WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get::<_, PendingContext>(1)?)),
        )
        .optional()
        .map_err(|e| (true, format!("cannot read pending entry {id}: {e}")))?;
    let Some((status, context)) = row else {
        return Err((false, format!("no pending entry {id} in state.db")));
    };
    if status != "open" && status != "escalated" {
        return Err((
            false,
            format!("pending entry {id} is {status}; nothing passed"),
        ));
    }
    context.pass().cloned().ok_or_else(|| {
        (
            false,
            format!("pending entry {id} names no case a pass lets past; nothing passed"),
        )
    })
}

/// `pass_entry` of this organization's `state.db`.
pub fn pass_entry_here(id: i64) -> Result<Value, (bool, String)> {
    pass_entry(&crate::daemon::state_dir().join("state.db"), id)
}

/// `merge_entry_approval` of this organization's `state.db` (Issue 592).
pub fn merge_approval_here(id: i64) -> Result<Option<String>, EntryError> {
    merge_entry_approval(&crate::daemon::state_dir().join("state.db"), id)
}

/// Who reads the status, which decides where `merge_approval_mode` comes from (Issue 383).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reader {
    /// The person's `makiba`: the mode the running `makibad` recorded (`recorded_mode`).
    Person,
    /// `makibad` itself, through the door: its own environment, read at each call as the gate
    /// reads it (Issue 188), which the secretary reads before every merge.
    Makibad,
}

/// The person's read (`Reader::Person`).
pub fn read(path: &Path) -> Result<Value, String> {
    read_as(path, Reader::Person)
}

/// The same read as an object, with no age in it, so two reads of one heartbeat agree:
/// `{"makibad": {"pid", "heartbeat_at", "subscribed", "running"}, "merge_approval_mode",
/// "merge_approval_mode_here", "organization"}`. `merge_approval_mode` is `makibad`'s mode as `reader` can know it
/// (null when the person's read finds no running `makibad` that recorded one);
/// `merge_approval_mode_here` is this process's environment: the person's shell, or through the
/// door `makibad`'s own. `conversation_language` is the organization's setting, else this
/// process's environment: through the door the one the secretary's launch resolves (Issue 770).
pub fn read_as(path: &Path, reader: Reader) -> Result<Value, String> {
    read_as_in(path, reader, None, true)
}

/// The person's read without `usage`, whose size and time grow with the record (Issue 2832).
pub fn read_without_usage(path: &Path) -> Result<Value, String> {
    read_as_in(path, Reader::Person, None, false)
}

/// What the screen's first answer is made from (Issue 2836), all of one state of the ledger: the
/// person's read, with
/// - `unseen_count` in place of a project's `unseen`: the landings are counted, not read;
/// - `read_at`, the time of the read;
/// - `setups`, the kept setup proposals, which `read` does not hold;
/// - `usage`, where `with_usage`: `daemon::usage::read_first` of the runs of this read and of the
///   items of its ranges, their ids taken before the mask.
pub fn read_first(path: &Path, with_usage: bool) -> Result<Value, String> {
    let sql = |e: rusqlite::Error| format!("cannot read {}: {e}", path.display());
    let (conn, mut v) = read_open(path, Reader::Person, Landings::Counted)?;
    v["read_at"] = json!(read_time(&conn).map_err(sql)?);
    v["setups"] = crate::daemon::door::setups(&conn).map_err(sql)?.into();
    let now = v["read_at"].as_str().unwrap_or_default();
    v["requests"] = crate::daemon::door::requests_listed(&conn, now)
        .map_err(sql)?
        .into();
    if with_usage {
        fn list(v: &Value) -> &[Value] {
            v.as_array().map_or(&[], Vec::as_slice)
        }
        let items = list(&v["ranges"]).iter().flat_map(|r| list(&r["items"]));
        let mut tasks: Vec<String> = list(&v["runs"])
            .iter()
            .chain(items)
            .filter_map(|t| t["task_id"].as_str().map(String::from))
            .collect();
        tasks.sort();
        tasks.dedup();
        if let Some(usage) = crate::daemon::usage::read_first(&conn, &tasks).map_err(sql)? {
            v["usage"] = usage;
        }
    }
    Mask::new(&conn).value(&mut v);
    Ok(v)
}

/// How a read gives the landings the person has not looked at.
#[derive(Clone, Copy, PartialEq)]
enum Landings {
    /// Each whole, in `projects[].unseen`.
    Read,
    /// Their number, in `projects[].unseen_count`.
    Counted,
}

/// The number of rows `daemon::door::phase_unseen` gives for `project`, by its rule: the landings
/// the phase let through, one per pull request, whose first one is after the person's mark. It
/// takes no path, reason or title out of SQLite, which grow with every landing, and fails as
/// `phase_unseen` does where one of them is no text.
fn count_unseen(conn: &Connection, project: &str) -> rusqlite::Result<usize> {
    let seen: i64 = crate::daemon::language::get(conn, project, "phase_seen")?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut landed = conn.prepare(
        "SELECT json_extract(a.payload_json, '$.repo'), json_extract(a.payload_json, '$.pr'), m.id,
                typeof(json_extract(a.payload_json, '$.phase_passed')) = 'text'
                  AND typeof(json_extract(m.payload_json, '$.title')) IN ('text', 'null')
                  AND typeof(json_extract(a.payload_json, '$.phase_passed_why')) IN ('text', 'null')
         FROM events m
         CROSS JOIN events a ON a.id = json_extract(m.payload_json, '$.attempt')
         JOIN runs r ON r.task_id = json_extract(a.payload_json, '$.task_id')
         JOIN projects p ON p.id = r.project_id
         WHERE m.kind = 'pr_merged' AND a.kind = 'merge_attempted' AND p.slug = ?1
           AND json_extract(a.payload_json, '$.phase_passed') IS NOT NULL
         ORDER BY m.id",
    )?;
    let mut rows = landed.query([project])?;
    let mut known = std::collections::HashSet::new();
    let mut count = 0;
    while let Some(r) = rows.next()? {
        let (repo, pr, mark, texts): (String, i64, i64, bool) = r.try_into()?;
        if !texts {
            return Err(rusqlite::Error::InvalidQuery);
        }
        if known.insert((repo, pr)) && mark > seen {
            count += 1;
        }
    }
    Ok(count)
}

/// `read(..)["conversation_language"]` (English where none is known) and the time of this read,
/// with nothing else read (Issue 2832).
pub fn language_and_now(path: &Path) -> Result<(String, String), String> {
    let conn = open(path)?;
    let sql = |e: rusqlite::Error| format!("cannot read {}: {e}", path.display());
    let lang = crate::daemon::language::conversation_language(&conn).map_err(sql)?;
    let now = read_time(&conn).map_err(sql)?;
    Ok((lang.unwrap_or_else(|| "en".into()), now))
}

fn read_time(conn: &Connection) -> rusqlite::Result<String> {
    conn.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |r| {
        r.get(0)
    })
}

/// Whether `task` has a run or a recorded call (Issue 2832): the list of tasks names both.
pub fn has_task(path: &Path, task: &str) -> Result<bool, String> {
    open(path)?
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM runs WHERE task_id = ?1)
                 OR EXISTS (SELECT 1 FROM usage_calls WHERE task_id = ?1)",
            [task],
            |r| r.get(0),
        )
        .map_err(|e| format!("cannot read {}: {e}", path.display()))
}

/// The id of the task a read shows as `shown` (Issue 2832): itself, but where a key was masked in
/// it. `None` where no task, or more than one, is shown so.
pub fn task_shown_as(path: &Path, shown: &str) -> Result<Option<String>, String> {
    if !shown.contains(MASKED) {
        return Ok(Some(shown.to_string()));
    }
    let sql = |e: rusqlite::Error| format!("cannot read {}: {e}", path.display());
    let conn = open(path)?;
    let mask = Mask::new(&conn);
    let mut ids: Vec<String> = crate::daemon::usage::newest_calls(&conn)
        .map_err(sql)?
        .into_iter()
        .map(|t| t.0)
        .collect();
    let mut q = conn.prepare("SELECT task_id FROM runs").map_err(sql)?;
    for id in q.query_map([], |r| r.get(0)).map_err(sql)? {
        ids.push(id.map_err(sql)?);
    }
    ids.sort();
    ids.dedup();
    let mut of = ids.into_iter().filter(|id| mask.text(id) == shown);
    let first = of.next();
    Ok(first.filter(|_| of.next().is_none()))
}

/// `read(..)["usage"]` alone, null when no call is recorded (Issue 2832).
pub fn usage(path: &Path) -> Result<Value, String> {
    masked(path, |conn| {
        Ok(crate::daemon::usage::read_json(conn)?.unwrap_or_default())
    })
}

/// `daemon::usage::read_tasks` of the tasks `pick` takes from `daemon::usage::newest_calls`, both
/// of one state of the ledger (Issue 2832).
pub fn usage_of(
    path: &Path,
    pick: impl FnOnce(Vec<(String, Option<String>)>) -> Vec<String>,
) -> Result<Value, String> {
    masked(path, |conn| {
        let tasks = pick(crate::daemon::usage::newest_calls(conn)?);
        crate::daemon::usage::read_tasks(conn, &tasks)
    })
}

/// `daemon::usage::read_landings` (Issue 2832).
pub fn landings(path: &Path) -> Result<Value, String> {
    masked(path, crate::daemon::usage::read_landings)
}

fn masked(
    path: &Path,
    read: impl FnOnce(&Connection) -> rusqlite::Result<Value>,
) -> Result<Value, String> {
    let conn = open(path)?;
    let mut v = read(&conn).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    Mask::new(&conn).value(&mut v);
    Ok(v)
}

/// The person's read with `usage` of the calls in a period (Issue 2506): `None` is all time.
/// An `Err` also where a bound is not a time.
pub fn read_period(
    path: &Path,
    period: Option<&crate::daemon::usage::PeriodAsk>,
) -> Result<Value, String> {
    read_as_in(path, Reader::Person, period, true)
}

fn read_as_in(
    path: &Path,
    reader: Reader,
    period: Option<&crate::daemon::usage::PeriodAsk>,
    with_usage: bool,
) -> Result<Value, String> {
    let (conn, mut v) = read_open(path, reader, Landings::Read)?;
    // Issue 2407: the tokens of each task's sessions and the overhead, absent when none.
    // Issue 2506: of a period's calls when one is asked.
    if with_usage
        && let Some(usage) =
            crate::daemon::usage::read_json_in(&conn, period).map_err(|e| match e {
                crate::daemon::usage::ReadError::Period(m) => m,
                crate::daemon::usage::ReadError::Sql(e) => {
                    format!("cannot read {}: {e}", path.display())
                }
            })?
    {
        v["usage"] = usage;
    }
    Mask::new(&conn).value(&mut v);
    Ok(v)
}

/// The status read without `usage` and not yet masked, with the connection it was read over: what
/// its caller reads there is of the same state of the ledger.
fn read_open(
    path: &Path,
    reader: Reader,
    landings: Landings,
) -> Result<(Connection, Value), String> {
    // Issue 2907: before the transaction that `open` begins, and never for `makibad`.
    let clones = match reader {
        Reader::Makibad => Clones::new(),
        Reader::Person => clones_at(path),
    };
    let conn = open(path)?;
    let row = conn.query_row(
        "SELECT pid, subscribed, heartbeat_at,
                (julianday('now') - julianday(heartbeat_at)) * 86400.0
         FROM dispatcher WHERE id = 1",
        [],
        |r| <(Option<i64>, i64, Option<String>, Option<f64>)>::try_from(r),
    );
    let (pid, subscribed, beat, age) = row.unwrap_or((None, 0, None, None));
    let running = age.is_some_and(|a| a < STALE.as_secs_f64());
    let here = mode_here();
    let mode = match reader {
        Reader::Makibad => Some(here.to_string()),
        Reader::Person => recorded_mode(&conn, running),
    };
    let organization = match reader {
        Reader::Makibad => Some(crate::daemon::base_session()),
        Reader::Person => recorded_session(&conn),
    };
    let projects: Vec<Value> = projects(&conn)
        .into_iter()
        .map(|(slug, repo, branch)| {
            let hosts = crate::daemon::hosts_of(&conn, &slug).unwrap_or_default();
            // Issue 1996: the folders under home its workers may read, as makibad kept them.
            let reads = crate::daemon::reads_of(&conn, &slug).unwrap_or_default();
            let goal = ledger(&conn, repo.as_deref());
            let checks = crate::daemon::required_checks::surface(&conn, &slug);
            let set = crate::daemon::gate::set_mode(&conn, &slug).unwrap_or_default();
            // Issue 1547: null while makibad's mode is not known, as the drafts below.
            let effective = mode.as_deref().map(|m| set.unwrap_or(m));
            let mut project = json!({"slug": slug, "repo": repo, "default_branch": branch,
                "network_hosts": hosts.join(","), "read_paths": reads.join(","),
                "goal_ledger": goal, "required_checks": checks,
                "merge_approval_mode": effective, "merge_approval_mode_set": set,
                "repository_mode": crate::daemon::language::get(
                    &conn, &slug, crate::daemon::settings::REPOSITORY_MODE_KEY).unwrap_or_default(),
                "phase": crate::daemon::door::project_phase(&conn, &slug).unwrap_or_default()});
            // Issue 1545: absent when there is nothing the person has not looked at.
            // Issue 2832: a read that failed is said, so that it is not taken for "nothing".
            let found = match landings {
                Landings::Read => crate::daemon::door::phase_unseen(&conn, &slug)
                    .map(|rows| (!rows.is_empty()).then(|| ("unseen", rows.into()))),
                Landings::Counted => count_unseen(&conn, &slug)
                    .map(|count| (count > 0).then(|| ("unseen_count", json!(count)))),
            };
            match found {
                Ok(None) => {}
                Ok(Some((key, unseen))) => project[key] = unseen,
                Err(_) => project["unseen_unread"] = json!(true),
            }
            project
        })
        .collect();
    let sql = |e: rusqlite::Error| format!("cannot read {}: {e}", path.display());
    let prs = pull_requests(&conn).map_err(sql)?;
    let pr_history = pull_request_history(&conn, &prs).map_err(sql)?;
    let mut v = json!({"makibad": {"pid": pid, "heartbeat_at": beat, "subscribed": subscribed == 1,
                          "running": running}, "merge_approval_mode": mode,
        "merge_approval_mode_here": here, "organization": organization,
        "conversation_language": crate::daemon::language::conversation_language(&conn).map_err(sql)?,
        "projects": projects,
        "runs": runs(&conn).map_err(sql)?, "terminals": terminals(&conn).map_err(sql)?,
        "anomalies": anomalies(&conn).map_err(sql)?, "pending": pending(&conn, &clones).map_err(sql)?,
        "pr_watches": pr_watches(&conn).map_err(sql)?,
        "pull_requests": prs,
        "pull_request_history": pr_history});
    // Issue 2803: what each run says of its heavy command, beside the folder of `state.db`.
    let settings = path.with_file_name("settings");
    for run in v["runs"].as_array_mut().into_iter().flatten() {
        run["build_turn"] = build_turn(&conn, &settings, run).map_err(sql)?;
    }
    // Issue 1970: the words are read once, for the statements and for `issue_words`.
    let all_words = crate::daemon::language::all_issue_words(&conn).map_err(sql)?;
    let mut ranges = crate::daemon::belt::read_ranges_with(&conn, &all_words).map_err(sql)?;
    // Issue 326: a draft shows the mode approving it now would fix, its project's (Issue 1547);
    // every other range shows none.
    for r in &mut ranges {
        r["approves_under"] = if r["status"] == "proposed" {
            v["projects"]
                .as_array()
                .and_then(|a| a.iter().find(|p| p["slug"] == r["project"]))
                .map_or_else(|| json!(mode), |p| p["merge_approval_mode"].clone())
        } else {
            Value::Null
        };
    }
    v["ranges"] = Value::Array(ranges);
    v["task_states"] = json!(task_states(&conn, &v).map_err(sql)?);
    v["review_extensions"] = json!(review_extensions(&conn, &v).map_err(sql)?);
    v["belt"] = Value::Array(crate::daemon::belt::read_belt(&conn).map_err(sql)?);
    v["next_work"] = next_work(&conn).map_err(sql)?;
    // Issue 1782: the secretary's open duties, absent when there are none.
    let duties = crate::daemon::duties::read_json(&conn).map_err(sql)?;
    if !duties.is_empty() {
        v["duties"] = json!(duties);
    }
    // Issue 2393: the task the secretary marked as under way, absent when none.
    if let Some((label, since)) = crate::daemon::secretary::standing_mark(&conn).map_err(sql)? {
        v["secretary_task"] = json!({"label": label, "since": since});
    }
    let (build, behind) = build_behind(&conn);
    v["makibad"]["build_commit"] = json!(build);
    let words = shown_issue_words(all_words, &v);
    if !words.is_empty() {
        v["issue_words"] = json!(words);
    }
    v["makibad"]["behind"] = behind.unwrap_or(Value::Null);
    let (version, can_upgrade) = recorded_upgrade(&conn);
    v["makibad"]["version"] = json!(version);
    v["makibad"]["can_upgrade"] = json!(can_upgrade);
    v["makibad"]["latest_release"] = json!(recorded_release(&conn));
    // Issue 1729: what the screen shows of the settings.
    let slugs: Vec<String> = self::projects(&conn).into_iter().map(|p| p.0).collect();
    let settings = crate::daemon::settings::read(&conn, &slugs, mode.as_deref(), running);
    v["settings"] = settings.map_err(sql)?.into();
    Ok((conn, v))
}

/// The lookup of an Issue's words (Issue 1532) for the person's command, which uses no module of
/// `makibad` that opens the database.
pub use crate::daemon::language::issue_words;

/// Issue 1532: the words of the Issues this read names, in every language written.
fn shown_issue_words(mut words: Vec<Value>, read: &Value) -> Vec<Value> {
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let projects = list(&read["projects"]);
    let repo_of = |slug: &Value| {
        projects
            .iter()
            .find(|p| p["slug"] == *slug)
            .map_or(Value::Null, |p| p["repo"].clone())
    };
    let mut named = std::collections::HashSet::new();
    let mut name = |repo: &Value, issue: &Value| {
        if let (Some(r), Some(n)) = (repo.as_str(), issue.as_i64()) {
            named.insert((r.to_lowercase(), n));
        }
    };
    for key in ["candidates", "left_out"] {
        for k in list(&read["next_work"][key]) {
            name(&k["repo"], &k["issue"]);
        }
    }
    for g in list(&read["ranges"]) {
        let repo = repo_of(&g["project"]);
        for key in ["candidates", "items"] {
            for k in list(&g[key]) {
                name(&repo, &k["issue"]);
            }
        }
    }
    for r in list(&read["runs"]) {
        name(&repo_of(&r["project"]), &r["issue"]);
    }
    for p in list(&read["pending"]) {
        name(&p["issue"]["repo"], &p["issue"]["number"]);
    }
    // Issue 2181: the words of a task with no Issue, for the runs not closed.
    let tasks: std::collections::HashSet<String> = list(&read["runs"])
        .iter()
        .filter_map(|r| r["task_id"].as_str().map(String::from))
        .collect();
    words.retain(|w| {
        if let Some(task) = w["task_id"].as_str() {
            return tasks.contains(task);
        }
        let repo = w["repo"].as_str().unwrap_or_default().to_lowercase();
        named.contains(&(repo, w["issue"].as_i64().unwrap_or_default()))
    });
    words
}

/// The mode of this process's environment, as the gate reads it.
fn mode_here() -> &'static str {
    crate::daemon::gate::mode_of(std::env::var(crate::daemon::gate::MODE_ENV).ok().as_deref()).0
}

/// A query of `cols` from the newest event of `kind` that the `makibad` of the `dispatcher` row
/// recorded: one whose pid is that row's, written at or after that row's start, so a record of an
/// earlier `makibad` (even one with the same pid) is not read. `kind` is a literal of this file.
fn newest_of_this_start(cols: &str, kind: &str) -> String {
    format!(
        "SELECT {cols}
         FROM events e JOIN dispatcher d ON d.id = 1
         WHERE e.kind = '{kind}'
           AND json_extract(e.payload_json, '$.pid') = d.pid
           AND e.occurred_at >= d.started_at
         ORDER BY e.id DESC LIMIT 1"
    )
}

/// The mode the running `makibad` recorded in its `dispatcher_started` (Issue 383): the newest
/// such event of the pid in `dispatcher`, written at or after that row's start, so a record of an
/// earlier `makibad` (even one with the same pid) is not read. None when `makibad` is not
/// `running`, or has not recorded one (before its first Resync, or a build before Issue 383).
fn recorded_mode(conn: &Connection, running: bool) -> Option<String> {
    if !running {
        return None;
    }
    let value: Option<String> = conn
        .query_row(
            &newest_of_this_start(
                "json_extract(e.payload_json, '$.merge_approval_mode')",
                "dispatcher_started",
            ),
            [],
            |r| r.get(0),
        )
        .ok()
        .flatten();
    value.filter(|m| m == "human" || m == "acceptance")
}

/// The organization's name (Issue 411): the base session the `makibad` of the `dispatcher` row
/// recorded in its newest `dispatcher_started` at or after that row's start, whether or not it
/// runs now, so the name stays readable when `makibad` is dead. None when it has not recorded one:
/// a restart that has not subscribed (or failed) is not named after the start before it, and the
/// newest start of a build before Issue 411 has no session.
fn recorded_session(conn: &Connection) -> Option<String> {
    conn.query_row(
        &newest_of_this_start(
            "json_extract(e.payload_json, '$.base_session')",
            "dispatcher_started",
        ),
        [],
        |r| r.get(0),
    )
    .ok()
    .flatten()
}

/// The version of the `makibad` of the dispatcher row and whether its door can upgrade it (Issue
/// 1583), as its newest `dispatcher_started` at or after that row's start recorded them; none and
/// false when it recorded none (a build before this one).
fn recorded_upgrade(conn: &Connection) -> (Option<String>, bool) {
    conn.query_row(
        &newest_of_this_start(
            "json_extract(e.payload_json, '$.version'),
                coalesce(json_extract(e.payload_json, '$.can_upgrade'), 0)",
            "dispatcher_started",
        ),
        [],
        |r| r.try_into(),
    )
    .unwrap_or((None, false))
}

/// The newest release the `makibad` of the dispatcher row has read (Issue 1588), as its newest
/// `release_read` at or after that row's start recorded it; none when it recorded none, or its
/// last read gave no version.
fn recorded_release(conn: &Connection) -> Option<String> {
    conn.query_row(
        &newest_of_this_start("json_extract(e.payload_json, '$.version')", "release_read"),
        [],
        |r| r.get(0),
    )
    .unwrap_or(None)
}

/// The commit the `makibad` of the dispatcher row was built from, as its newest
/// `dispatcher_started` at or after that row's start recorded it, and its newest `build_behind`
/// of that start (Issue 735): `{project, branch, tip, landings, src_changes}`, `None` when it has
/// read none, or no single project holds the build.
fn build_behind(conn: &Connection) -> (Option<String>, Option<Value>) {
    let build: Option<String> = conn
        .query_row(
            &newest_of_this_start(
                "json_extract(e.payload_json, '$.build_commit')",
                "dispatcher_started",
            ),
            [],
            |r| r.get(0),
        )
        .ok()
        .flatten();
    let behind: Option<String> = conn
        .query_row(
            &newest_of_this_start("e.payload_json", "build_behind"),
            [],
            |r| r.get(0),
        )
        .ok();
    let behind = behind
        .and_then(|p| serde_json::from_str::<Value>(&p).ok())
        .filter(|p| p["project"].is_string() && build.is_some() && p["build"] == json!(build))
        .map(|p| {
            json!({"project": p["project"], "branch": p["branch"], "tip": p["tip"],
                   "landings": p["landings"], "src_changes": p["src_changes"]})
        });
    (build, behind)
}

/// The text's lines of the build (Issue 735): its commit and the landings after it, and the
/// line that asks for a rebuild when one of them changed `src/`.
fn build_lines(conn: &Connection) -> String {
    let (build, behind) = build_behind(conn);
    let Some(build) = build else {
        return "build: unknown (makibad has not recorded its commit)\n".to_string();
    };
    let short = crate::build::short(&build);
    let Some(b) = behind else {
        return format!("build: {short}\n");
    };
    let branch = b["branch"].as_str().unwrap_or("?");
    let src = b["src_changes"].as_i64().unwrap_or(0);
    let mut text = format!(
        "build: {short}; {branch} of {} has {} later landings\n",
        b["project"].as_str().unwrap_or("?"),
        b["landings"].as_i64().unwrap_or(0)
    );
    if src > 0 {
        text.push_str(&crate::daemon::behind::notice_line(&build, branch, src));
        text.push('\n');
    }
    text
}

/// The text's line of the merge approval mode: `makibad`'s, and this shell's when it differs or
/// `makibad`'s is unknown.
fn mode_line(makibad: Option<&str>, running: bool, here: &str) -> String {
    match makibad {
        Some(m) if m == here => format!("merge approval mode: {m} (makibad's)\n"),
        Some(m) => format!(
            "merge approval mode: {m} (makibad's); this shell says {here}, which the gate does not read\n"
        ),
        None if running => format!(
            "merge approval mode: unknown (makibad has not recorded it); this shell says {here}, which the gate does not read\n"
        ),
        None => format!(
            "merge approval mode: unknown (makibad is not running); this shell says {here}, which makiba up passes on\n"
        ),
    }
}

/// Open `state.db` read-only, in one read transaction, so every query of a read sees one state.
///
/// The connection is opened read-write, never created, and made read-only by `query_only`: a
/// read-only connection to the WAL ledger makes `state.db-wal` and `state.db-shm` when no writer
/// has them open and cannot remove them on close, while the last read-write connection's close
/// removes them (Issue 830).
fn open(path: &Path) -> Result<Connection, String> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    conn.pragma_update(None, "query_only", true)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    conn.execute_batch("BEGIN")
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    Ok(conn)
}

/// Every row of `sql` as one JSON object of its columns, by name.
fn rows(conn: &Connection, sql: &str, p: impl rusqlite::Params) -> rusqlite::Result<Vec<Value>> {
    use rusqlite::types::ValueRef;
    let mut q = conn.prepare(sql)?;
    let names: Vec<String> = q.column_names().map(String::from).collect();
    q.query_map(p, |r| {
        let mut m = serde_json::Map::new();
        for (i, n) in names.iter().enumerate() {
            let v = match r.get_ref(i)? {
                ValueRef::Integer(n) => json!(n),
                ValueRef::Real(f) => json!(f),
                ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
                ValueRef::Null | ValueRef::Blob(_) => Value::Null,
            };
            m.insert(n.clone(), v);
        }
        Ok(Value::Object(m))
    })?
    .collect()
}

/// The state key one event of a task's history changes it to (Issue 1406), from the events
/// `makiba screen history` names: a start is in progress, a pull request opened in review, a
/// stop for the person needs you, a failed launch, an anomaly or failed checks failed, a merge
/// merged. Any other event changes nothing.
fn state_of(kind: &str, payload: &Value) -> Option<&'static str> {
    match kind {
        "delegate_sent" | "belt_dispatched" => Some("in_progress"),
        "pr_opened" => Some("in_review"),
        "belt_stopped" => Some("needs_you"),
        "worker_spawn_failed" | "anomaly_raised" => Some("failed"),
        "ci_completed" if payload["status"] == "failed" => Some("failed"),
        "pr_merged" => Some("merged"),
        _ => None,
    }
}

/// Issue 2420: how often makibad extended review rounds by itself for each task this read lists
/// (in `runs[]` or in `ranges[].items[]`): its `review_round_extended` and `design_fix_unread`
/// events, as `[{"task_id", "count"}]` by task id; a task with none has no entry. The events are
/// read from their side and joined to their run by its key.
fn review_extensions(conn: &Connection, read: &Value) -> rusqlite::Result<Vec<Value>> {
    let listed = |v: &Value| -> Vec<String> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| e["task_id"].as_str().map(String::from))
            .collect()
    };
    let mut tasks = listed(&read["runs"]);
    for r in read["ranges"].as_array().into_iter().flatten() {
        tasks.extend(listed(&r["items"]));
    }
    tasks.sort();
    tasks.dedup();
    if tasks.is_empty() {
        return Ok(Vec::new());
    }
    let counts = rows(
        conn,
        "SELECT r.task_id, COUNT(*) AS count FROM events e
         JOIN runs r ON r.id = e.run_id
         WHERE e.kind IN ('review_round_extended', 'design_fix_unread')
           AND r.task_id IN (SELECT value FROM json_each(?1))
         GROUP BY r.task_id ORDER BY r.task_id",
        [json!(tasks).to_string()],
    )?;
    Ok(counts)
}

/// Issue 1406: the changes of state of each task this read lists (in `runs[]` or in
/// `ranges[].items[]`), oldest first, one key per change (equal keys in a row are one), as
/// `[{"task_id", "states"}]` by task id; a task with no such event has no entry. Ordered by
/// `occurred_at`, then `id`: the monitor writes anomalies late, so ids are not the order of
/// what happened.
fn task_states(conn: &Connection, read: &Value) -> rusqlite::Result<Vec<Value>> {
    let listed = |v: &Value| -> Vec<String> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| e["task_id"].as_str().map(String::from))
            .collect()
    };
    let mut tasks = listed(&read["runs"]);
    for r in read["ranges"].as_array().into_iter().flatten() {
        tasks.extend(listed(&r["items"]));
    }
    tasks.sort();
    tasks.dedup();
    if tasks.is_empty() {
        return Ok(Vec::new());
    }
    let events = rows(
        conn,
        "SELECT r.task_id, e.kind, e.payload_json AS payload FROM events e
         JOIN runs r ON r.id = e.run_id
         WHERE r.task_id IN (SELECT value FROM json_each(?1))
           AND e.kind IN ('delegate_sent', 'belt_dispatched', 'pr_opened', 'belt_stopped',
                          'worker_spawn_failed', 'anomaly_raised', 'ci_completed', 'pr_merged')
         ORDER BY e.occurred_at, e.id",
        [json!(tasks).to_string()],
    )?;
    let mut by_task: std::collections::BTreeMap<String, Vec<&'static str>> = Default::default();
    for e in &events {
        let (Some(task), Some(kind)) = (e["task_id"].as_str(), e["kind"].as_str()) else {
            continue;
        };
        let payload: Value = e["payload"]
            .as_str()
            .and_then(|p| serde_json::from_str(p).ok())
            .unwrap_or(Value::Null);
        let Some(state) = state_of(kind, &payload) else {
            continue;
        };
        let states = by_task.entry(task.to_string()).or_default();
        if states.last() != Some(&state) {
            states.push(state);
        }
    }
    Ok(by_task
        .into_iter()
        .map(|(task, states)| json!({"task_id": task, "states": states}))
        .collect())
}

/// The runs not closed (Issue 168): a `failed` run stays until it is closed. A run waiting for
/// the person carries `waiting`, and one woken from parking `unparked` (Issue 283). Each run
/// carries its `title`, its start (`since`, its dispatch), its `issue` and its `range_id`, null
/// for a one-off task (Issue 407), and `issue_title`, the title its Issue is given words for
/// (`language::named_titles`, Issue 1904).
fn runs(conn: &Connection) -> rusqlite::Result<Vec<Value>> {
    let mut all = rows(
        conn,
        "SELECT r.task_id, l.kind, l.model, p.slug AS project, r.status, l.stage, l.failed_reason,
                r.title, r.dispatched_at AS since, r.range_id, r.issue_refs, r.project_id,
                p.origin_url FROM runs r
         JOIN projects p ON p.id = r.project_id
         LEFT JOIN run_launch l ON l.id = (SELECT max(id) FROM run_launch WHERE run_id = r.id)
         WHERE r.status NOT IN ('completed', 'abandoned') ORDER BY r.id",
        [],
    )?;
    // The titles of one project's Issues, by project.
    let mut named = BTreeMap::new();
    for run in &mut all {
        let task = run["task_id"].as_str().unwrap_or_default().to_string();
        let status = run["status"].as_str().unwrap_or_default().to_string();
        let fields = run.as_object_mut().expect("a row is an object");
        let refs = fields.remove("issue_refs").unwrap_or_default();
        let issue = own_issue(fields["project"].as_str().unwrap_or_default(), &refs);
        fields.insert("issue".into(), json!(issue));
        let project = fields.remove("project_id").and_then(|v| v.as_i64());
        let origin = fields.remove("origin_url").unwrap_or_default();
        let repo = origin.as_str().and_then(crate::daemon::owner_repo_from_url);
        let title = match (project, repo, issue) {
            (Some(id), Some(repo), Some(n)) => {
                let titles = match named.entry(id) {
                    Entry::Occupied(e) => e.into_mut(),
                    Entry::Vacant(e) => {
                        let slug = fields["project"].as_str().unwrap_or_default();
                        e.insert(crate::daemon::language::named_titles(
                            conn, id, slug, &repo,
                        )?)
                    }
                };
                titles.get(&n).map(|(_, t)| t.clone())
            }
            _ => None,
        };
        fields.insert("issue_title".into(), json!(title));
        if let Value::Object(more) = crate::daemon::park::read_fields(conn, &task, &status)? {
            run.as_object_mut()
                .expect("a row is an object")
                .extend(more);
        }
        // Who is on it (Issue 406): the notice of a failed run's failure, and the secretary's
        // newest request about its task.
        let notice = match status.as_str() {
            "failed" => match failure_event(conn, &task)? {
                Some(source) => notice_after(conn, source)?,
                None => Value::Null,
            },
            _ => Value::Null,
        };
        let (acted_at, acted_verb) = secretary_act(conn, &task)?;
        let m = run.as_object_mut().expect("a row is an object");
        m.insert("notice".into(), notice);
        m.insert("secretary_acted_at".into(), acted_at);
        m.insert("secretary_acted_verb".into(), acted_verb);
    }
    Ok(all)
}

/// Issue 2803: whether a heavy command of `run` waits for a place or holds one, and since when;
/// null when neither. Read from the run's own git folder at the moment of this read: the worker's
/// own word, which is shown and decides nothing.
fn build_turn(conn: &Connection, settings: &Path, run: &Value) -> rusqlite::Result<Value> {
    if matches!(run["status"].as_str(), Some("failed" | "suspended")) {
        return Ok(Value::Null);
    }
    let task = run["task_id"].as_str().unwrap_or_default();
    let git = crate::daemon::run_repo::dir(settings, task);
    let Some(said) = crate::agents::turn_state::read(&git) else {
        return Ok(Value::Null);
    };
    let since: String = conn.query_row(
        "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1 / 1000.0, 'unixepoch')",
        [said.since],
        |r| r.get(0),
    )?;
    Ok(json!({"state": said.kind.name(), "since": since, "places": said.places}))
}

/// The event that failed the run of `task` (Issue 406): the newest of its `worker_spawn_failed`
/// and its `gone` raise told to the secretary, the only two records that fail a run.
fn failure_event(conn: &Connection, task: &str) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT max(e.id) FROM events e
         WHERE e.run_id = (SELECT id FROM runs WHERE task_id = ?1)
           AND (e.kind = 'worker_spawn_failed'
                OR (e.kind = 'anomaly_raised'
                    AND json_extract(e.payload_json, '$.rule') = 'gone'
                    AND json_extract(e.payload_json, '$.suppressed') IS NULL))",
        [task],
        |r| r.get(0),
    )
}

/// The notice that told the secretary of the event `source` (Issue 406): the first `message_sent`
/// of `makibad` after it, about the same run (or none), whose message is a `notice` to the
/// secretary, with no other raise or launch failure of that run between them. Every writer of
/// such an event writes its notice in the same transaction. Null when there is none.
/// `{"to", "state": "queued"|"delivered", "written_at", "delivered_at"}`; never the body.
fn notice_after(conn: &Connection, source: i64) -> rusqlite::Result<Value> {
    let found = rows(
        conn,
        "SELECT m.recipient AS \"to\", e.occurred_at AS written_at,
                CASE WHEN d.status = 'delivered' THEN 'delivered' ELSE 'queued' END AS state,
                CASE WHEN d.status = 'delivered' THEN d.delivered_at END AS delivered_at
         FROM events s
         JOIN events e ON e.id > s.id AND e.kind = 'message_sent' AND e.actor = 'makibad'
                      AND e.run_id IS s.run_id
         JOIN messages m ON m.event_id = e.id AND m.kind = 'notice' AND m.recipient = 'secretary'
         LEFT JOIN event_deliveries d ON d.source_event_id = e.id AND d.recipient = m.recipient
         WHERE s.id = ?1
           AND NOT EXISTS (SELECT 1 FROM events x WHERE x.id > s.id AND x.id < e.id
                             AND x.kind IN ('anomaly_raised', 'worker_spawn_failed')
                             AND x.run_id IS s.run_id)
         ORDER BY e.id LIMIT 1",
        [source],
    )?;
    Ok(found.into_iter().next().unwrap_or(Value::Null))
}

/// The secretary's verbs that name a task by `task_id` (Issue 406).
const ACT_BY_TASK_ID: &[&str] = &["dispatch", "close", "peek"];
/// The secretary's verbs that name a task by `task` (`update` reads it through `push`); `pending`
/// does with `action` `add` only.
const ACT_BY_TASK: &[&str] = &["pr", "note", "push", "update", "review"];

/// The secretary's newest request about `task` (Issue 406): `received_at` and `verb` of the newest
/// `commands` row of `secretary` whose verb reads the task from its arguments (`ACT_BY_TASK_ID`,
/// `ACT_BY_TASK`, `pending add`, `send` to its worker, `answer` and `pending escalate|withdraw`
/// of one of its entries), whatever its status. An argument a verb does not read never counts.
fn secretary_act(conn: &Connection, task: &str) -> rusqlite::Result<(Value, Value)> {
    let list = |verbs: &[&str]| {
        verbs
            .iter()
            .map(|v| format!("'{v}'"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let sql = format!(
        "SELECT c.received_at, c.verb FROM commands c
         WHERE c.actor = ?1
           AND ((c.verb IN ({by_id}) AND json_extract(c.args_json, '$.task_id') = ?2)
             OR ((c.verb IN ({by_task})
                  OR (c.verb = 'pending' AND json_extract(c.args_json, '$.action') = 'add'))
                 AND json_extract(c.args_json, '$.task') = ?2)
             OR (c.verb = 'send' AND json_extract(c.args_json, '$.to') = ?3)
             OR ((c.verb = 'answer'
                  OR (c.verb = 'pending'
                      AND json_extract(c.args_json, '$.action') IN ('escalate', 'withdraw')))
                 AND json_extract(c.args_json, '$.id') IN
                     (SELECT p.id FROM pending p JOIN runs r ON r.id = p.run_id
                      WHERE r.task_id = ?2)))
         ORDER BY c.id DESC LIMIT 1",
        by_id = list(ACT_BY_TASK_ID),
        by_task = list(ACT_BY_TASK),
    );
    let worker = crate::spec::worker_agent_id(task);
    let found = rows(
        conn,
        &sql,
        rusqlite::params![crate::spec::AGENT_SECRETARY, task, worker],
    )?;
    Ok(match found.into_iter().next() {
        Some(r) => (r["received_at"].clone(), r["verb"].clone()),
        None => (Value::Null, Value::Null),
    })
}

/// The Issue a run works on: the number of the first `<project>#<N>` of its `issue_refs`, as
/// `belt::issue_ref` writes it. None when the refs are not a JSON array of strings, or name no
/// Issue of the run's own project.
pub(crate) fn own_issue(project: &str, refs: &Value) -> Option<i64> {
    let refs: Value = serde_json::from_str(refs.as_str()?).ok()?;
    refs.as_array()?.iter().find_map(|r| {
        let (slug, n) = r.as_str()?.rsplit_once('#')?;
        if slug == project {
            n.parse().ok()
        } else {
            None
        }
    })
}

/// The live terminals: the newest launch of each role and run whose key is not revoked (a key
/// dies with its terminal, and `down` revokes the keys of what it ends), unless its newest
/// record is a `terminal_gone`. `state` is its newest status (null before the first), `since`
/// when that state began (the launch, before the first status).
fn terminals(conn: &Connection) -> rusqlite::Result<Vec<Value>> {
    let launches = rows(
        conn,
        "SELECT l.role, r.task_id, l.spawn_id, l.created_at FROM run_launch l
         LEFT JOIN runs r ON r.id = l.run_id
         WHERE l.id IN (SELECT max(id) FROM run_launch GROUP BY role, run_id)
           AND EXISTS (SELECT 1 FROM agents a WHERE a.spawn_id = l.spawn_id
                         AND a.revoked_at IS NULL)
         ORDER BY l.id",
        [],
    )?;
    let mut out = Vec::new();
    for l in launches {
        let records = rows(
            conn,
            "SELECT kind, json_extract(payload_json, '$.state') AS state, occurred_at FROM events
             WHERE kind IN ('terminal_status', 'terminal_gone')
               AND json_extract(payload_json, '$.spawn_id') = ?1 ORDER BY id",
            [l["spawn_id"].as_str().unwrap_or_default()],
        )?;
        if records.last().is_some_and(|r| r["kind"] == "terminal_gone") {
            continue;
        }
        let (mut state, mut since) = (Value::Null, l["created_at"].clone());
        for (i, r) in records.iter().enumerate() {
            if i == 0 || r["state"] != state {
                (state, since) = (r["state"].clone(), r["occurred_at"].clone());
            }
        }
        let role = l["role"].as_str().unwrap_or_default();
        let name = match l["task_id"].as_str() {
            Some(task) if role == "worker" => crate::spec::worker_agent_id(task),
            _ => role.to_string(),
        };
        out.push(json!({"role": role, "name": name, "state": state, "since": since}));
    }
    Ok(out)
}

/// The open anomalies: each raise with no later clear of the same subject (its payload without
/// `suppressed`), in the order they were raised.
fn anomalies(conn: &Connection) -> rusqlite::Result<Vec<Value>> {
    // Each open subject, its entry, and its raise when that raise told the secretary (Issue 406).
    let mut open: Vec<(Value, Value, Option<i64>)> = Vec::new();
    for e in rows(
        conn,
        "SELECT id, kind, payload_json, occurred_at FROM events
         WHERE kind IN ('anomaly_raised', 'anomaly_cleared') ORDER BY id",
        [],
    )? {
        let mut subject: Value =
            serde_json::from_str(e["payload_json"].as_str().unwrap_or("{}")).unwrap_or_default();
        let suppressed = subject
            .as_object_mut()
            .and_then(|m| m.remove("suppressed"))
            .is_some();
        // Issue 1774: what an unasked question shows is no part of its subject.
        let about = subject
            .as_object_mut()
            .and_then(|m| m.remove("about"))
            .unwrap_or_default();
        open.retain(|(s, _, _)| *s != subject);
        if e["kind"] == "anomaly_raised" {
            let entry = json!({"task_id": subject["task_id"], "rule": subject["rule"],
                               "since": e["occurred_at"], "turn": about["turn"],
                               "turn_ended_at": about["ended_at"],
                               "question": about["question"], "head": subject["head"]});
            let told = e["id"].as_i64().filter(|_| !suppressed);
            open.push((subject, entry, told));
        }
    }
    let mut out = Vec::new();
    for (_, mut entry, told) in open {
        entry["notice"] = match told {
            Some(raise) => notice_after(conn, raise)?,
            None => Value::Null,
        };
        out.push(entry);
    }
    Ok(out)
}

/// `OWNER/NAME` of a GitHub URL, in the letter case `projects[].repo` prints where it can; None
/// for another URL.
fn owner_name(url: &str) -> Option<String> {
    let read = crate::daemon::owner_repo_from_url(url)?;
    Some(
        url.strip_prefix("https://github.com/")
            .filter(|r| r.eq_ignore_ascii_case(&read))
            .map_or(read, str::to_string),
    )
}

/// The time the clones may take in one read, all together (`ask_clones`).
const CLONES_TIME: Duration = Duration::from_secs(2);
/// The part of it kept for starting git and for ending one whose time is over: `gh::run_bounded`
/// counts from after the start, and looks at its deadline and waits for the end in steps of 20 ms.
const CLONES_END: Duration = Duration::from_millis(200);

/// The repository each project's clone named, by the project's slug.
type Clones = BTreeMap<String, String>;

/// Issue 2907: the projects of the pending entries that name an Issue, whose recorded URL gives no
/// repository; none while no request is held.
fn unnamed_projects(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut q = conn.prepare(
        "SELECT DISTINCT j.slug, j.origin_url, r.issue_refs
         FROM pending p JOIN runs r ON r.id = p.run_id JOIN projects j ON j.id = r.project_id
         WHERE p.status IN ('open', 'escalated') AND r.issue_refs IS NOT NULL",
    )?;
    let mut out = std::collections::BTreeSet::new();
    for row in q.query_map([], |r| <(String, Option<String>, String)>::try_from(r))? {
        let (slug, origin, refs) = row?;
        if origin.as_deref().and_then(owner_name).is_none()
            && own_issue(&slug, &json!(refs)).is_some()
        {
            out.insert(slug);
        }
    }
    if out.is_empty() || !crate::daemon::request_mark::Origins::load(conn)?.asks() {
        return Ok(Vec::new());
    }
    Ok(out.into_iter().collect())
}

/// The repositories the clones of `projects` in the folder `repos` name, as a dispatch finds them.
/// Only for the person's own read, and never while it holds a transaction: `makibad` reads the
/// status under the door's lock and in a write transaction, where no program is started.
///
/// The clones are asked on a thread of their own, and what has not come when `CLONES_TIME` is over
/// is not waited for, however long git takes to start or to end. None is asked while the caller's
/// environment names a repository, which git would read in place of the clone.
fn ask_clones(projects: Vec<String>, repos: &Path) -> Clones {
    let named = |v: &str| std::env::var_os(v).is_some();
    if projects.is_empty() || named("GIT_DIR") || named("GIT_COMMON_DIR") {
        return Clones::new();
    }
    let until = Instant::now() + CLONES_TIME;
    let left = move || until.saturating_duration_since(Instant::now());
    let repos = repos.to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for slug in projects {
            let time = left().saturating_sub(CLONES_END);
            if time.is_zero() {
                break;
            }
            if let Some(repo) = crate::daemon::triage::repo_of_within(&slug, None, &repos, time)
                && tx.send((slug, repo)).is_err()
            {
                break;
            }
        }
    });
    let mut out = Clones::new();
    while let Ok((slug, repo)) = rx.recv_timeout(left()) {
        out.insert(slug, repo);
    }
    out
}

/// What the clones name for one read of the `state.db` at `path`: asked over a connection of its
/// own, closed before git is started, so that the read's own transaction begins after it. Nothing
/// when `path` cannot be read, which the read itself then says.
fn clones_at(path: &Path) -> Clones {
    let projects = open(path).ok().and_then(|c| unnamed_projects(&c).ok());
    ask_clones(
        projects.unwrap_or_default(),
        &crate::daemon::prepare::repos_from_env(),
    )
}

/// `{request, source}` of each request Issue `n` of `project` came from; none where that is not
/// known, or where the project's repository is not. `origin` is the project's recorded URL.
fn requests_of(
    origins: &crate::daemon::request_mark::Origins,
    clones: &Clones,
    project: &str,
    origin: Option<&str>,
    n: i64,
) -> Vec<Value> {
    if !origins.asks() {
        return Vec::new();
    }
    let Some(repo) = origin
        .and_then(owner_name)
        .or_else(|| clones.get(project).cloned())
    else {
        return Vec::new();
    };
    match origins.evidence(&origins.mark(&repo, n), n)["requests"].take() {
        Value::Array(requests) => requests,
        _ => Vec::new(),
    }
}

/// The open and escalated entries. An entry made from a screen (`prompt_text`) shows the first
/// line of its question only: the screen may hold a message between two agents. A hand-merge
/// request whose pull request is with GitHub is left out (Issue 1585, `door::with_github`).
/// `clones` is what `ask_clones` answered before.
fn pending(conn: &Connection, clones: &Clones) -> rusqlite::Result<Vec<Value>> {
    // Issue 1414: the payload of the `acceptance_gate` event a merge entry's context names
    // (`gate_event`); `context_json` has no CHECK, so it is read only when it is valid JSON.
    let held = json!(crate::daemon::door::with_github(conn)?).to_string();
    // Issue 2174: whether the entry takes the person's explain, as the door decides it
    // (`door::takes_explain_sql`), and the newest request for more explanation of it and the
    // newest explanation recorded, as `door::explain` and `door::explained` write them.
    let mut out = rows(
        conn,
        &format!(
            "SELECT p.id, r.task_id, p.kind, p.question, p.status, p.created_at,
                p.prompt_text IS NOT NULL AS screen, p.context_json,
                CASE WHEN p.kind = 'merge' AND json_valid(p.context_json) THEN
                  (SELECT e.payload_json FROM events e
                   WHERE e.id = json_extract(p.context_json, '$.gate_event'))
                END AS gate,
                j.slug AS issue_project, j.origin_url AS issue_origin, r.issue_refs,
                CASE WHEN r.range_id IS NOT NULL THEN r.title ELSE
                  (SELECT json_extract(e.payload_json, '$.issue_title') FROM events e
                   WHERE e.run_id = r.id AND e.kind = 'delegate_sent' ORDER BY e.id LIMIT 1)
                END AS issue_title,
                {takes} AS takes_explain,
                (SELECT json_object('id', e.id, 'at', e.occurred_at, 'payload', e.payload_json)
                 FROM events e WHERE e.kind = 'pending_explain_asked'
                   AND json_extract(e.payload_json, '$.pending_id') = p.id
                 ORDER BY e.id DESC LIMIT 1) AS explain_asked,
                (SELECT json_object('id', e.id, 'at', e.occurred_at, 'payload', e.payload_json)
                 FROM events e WHERE e.kind = 'pending_explained'
                   AND json_extract(e.payload_json, '$.pending_id') = p.id
                 ORDER BY e.id DESC LIMIT 1) AS explained
         FROM pending p LEFT JOIN runs r ON r.id = p.run_id
         LEFT JOIN projects j ON j.id = r.project_id
         WHERE p.status IN ('open', 'escalated')
           AND p.id NOT IN (SELECT value FROM json_each(?1))
         ORDER BY p.id",
            takes = crate::daemon::door::takes_explain_sql("p")
        ),
        [held],
    )?;
    // Issue 1533: the words of the questions makibad wrote itself, in the person's language.
    let language = crate::daemon::language::conversation_language(conn)?;
    let words = crate::screen::Words::new(language.as_deref().unwrap_or("en"));
    // Issue 2907: read once for all entries, and only when one may name an Issue.
    let origins = if out.iter().any(|p| p["issue_refs"].is_string()) {
        crate::daemon::request_mark::Origins::load(conn)?
    } else {
        Default::default()
    };
    for p in &mut out {
        let m = p.as_object_mut().expect("a row is an object");
        let screen = m.remove("screen") == Some(json!(1));
        let stored = m.remove("context_json").unwrap_or_default();
        // Issue 2390: the version `makiba answer --shown` names, from the stored row as the door
        // reads it, so before the question of an entry made from a screen is cut below.
        let parsed = PendingContext::lossy(stored.as_str().unwrap_or("{}"));
        let version = parsed.version(m["question"].as_str().unwrap_or_default());
        m.insert("version".into(), json!(version));
        if screen {
            let first = m["question"].as_str().unwrap_or_default();
            m["question"] = json!(first.lines().next().unwrap_or_default());
        }
        let gate = m.remove("gate").unwrap_or_default();
        let explain = explain_state(
            m.remove("takes_explain") == Some(json!(1)),
            m.remove("explain_asked").unwrap_or_default(),
            m.remove("explained").unwrap_or_default(),
        );
        m.insert("explain".into(), explain);
        // Issue 1437: the Issue of the entry's task. Its title is a range's task's own (the belt
        // dispatches under it), else the one the dispatch read.
        let [project, origin, refs, title] =
            ["issue_project", "issue_origin", "issue_refs", "issue_title"]
                .map(|key| m.remove(key).unwrap_or_default());
        let project = project.as_str().unwrap_or_default();
        let number = own_issue(project, &refs);
        let issue = match number {
            Some(number) => json!({"repo": origin.as_str().and_then(owner_name),
                                   "number": number, "title": title}),
            None => Value::Null,
        };
        m.insert("issue".into(), issue);
        // Issue 2907: the requests that Issue came from, each with its sentence; empty for any
        // other entry.
        let mut requests = number.map_or_else(Vec::new, |n| {
            requests_of(&origins, clones, project, origin.as_str(), n)
        });
        for r in &mut requests {
            let source = r["source"].as_str().unwrap_or("-").to_string();
            r["words"] = json!(words.fill("range.from_request", &[("source", source)]));
        }
        m.insert("from_requests".into(), json!(requests));
        m.insert("context".into(), context(&parsed, screen));
        // Issue 1754: the hold whose question for the person this entry is; null for any other.
        m.insert("hold".into(), json!(parsed.hold()));
        // Issue 2882: the request for new work the entry asks about; null for any other.
        m.insert("request".into(), json!(parsed.request()));
        // Issue 2139: what a transfer entry asks to copy, in fields of their own; null for any
        // other entry.
        let transfer = match parsed.transfer() {
            Some(t) => json!({"task": t["task"], "name": t["name"], "size": t["size"],
                              "sha256": t["sha256"]}),
            None => Value::Null,
        };
        m.insert("transfer".into(), transfer);
        // Issue 2176: the step a shell step's entry asks the person to run in their own shell;
        // null for any other entry.
        let shell = parsed
            .shell()
            .map_or(Value::Null, crate::daemon::shell_step::shown);
        m.insert("shell".into(), shell);
        // Issue 1529: the question in plain words. Issue 1533: of an entry makibad wrote itself,
        // from the fixed words of its case. Issue 1553: so is an entry made from a screen, a
        // worker's prompt, recognized (kind `prompt`) or not; nothing of its screen goes in.
        let fixed = if screen {
            let case = if m["kind"] == "prompt" {
                "permission"
            } else {
                "permission_unknown"
            };
            m["task_id"].as_str().map(
                |task| json!({"fixed": {"case": case, "task": task}, "tests": [], "shown": []}),
            )
        } else {
            parsed.own(
                m["id"].as_i64().unwrap_or_default(),
                m["kind"].as_str().unwrap_or_default(),
                m["question"].as_str().unwrap_or_default(),
            )
        };
        let plain = match fixed {
            Some(mut fixed) => {
                // Issue 2138: its words name the task, which its context does not keep.
                if fixed["fixed"]["case"] == "tracked_write" {
                    fixed["fixed"]["task"] = m["task_id"].clone();
                }
                crate::screen::own_words(&words, &mut fixed);
                Some(fixed)
            }
            // Issue 2122: words in a language the person has left are not shown.
            None => {
                let created_at = m["created_at"].as_str().unwrap_or_default();
                let stale = crate::daemon::language::stale_plain(conn, &parsed, created_at)?;
                parsed.plain().filter(|_| !screen && !stale)
            }
        };
        m.insert("plain".into(), plain.unwrap_or(Value::Null));
        // Issue 1414: what `makiba merge approve` prints of a merge entry, read from its own
        // context as the door stored it; null for every other kind.
        let mut merge = if m["kind"] == "merge" {
            let mut merge = json!({"repo": parsed.repo(), "pr": parsed.pr(),
                   "head": parsed.head(), "method": parsed.method(),
                   "reason": parsed.reason(),
                   "warnings": parsed.warnings(), "approval": parsed.approval()});
            // Issue 1603: what the screen words the warnings from; no key when none is kept.
            if let Some(parts) = parsed.warning_parts() {
                merge["warning_parts"] = parts.clone();
            }
            merge_gate(conn, &parsed, &gate, &mut merge)?;
            merge
        } else {
            Value::Null
        };
        // Issue 1447: a hand-merge request, and its cause.
        if merge.is_object() && parsed.hand() {
            merge["hand"] = json!(true);
            merge["cause"] = json!(parsed.cause());
            // Issue 1574: what has to go first, as it stands now; no key when nothing does.
            let after = hand_after(conn, &parsed, &words)?;
            if !after.is_empty() {
                merge["after"] = json!(after);
            }
        }
        // Issue 1552: what stays in view of a merge entry in plain words.
        if merge.is_object()
            && let Some(plain) = m.get_mut("plain").filter(|p| p["fixed"].is_object())
        {
            let asks = plain["fixed"]["case"] == "hand_pass_asks";
            plain["shown"] = json!(merge_shown(&words, &merge, asks));
        }
        m.insert("merge".into(), merge);
        // The stop it is (belt.md 7): words `makibad` writes, never a screen's, so also printed
        // for an entry made from a screen.
        for key in ["stop_line", "range_id", "to"] {
            m.insert(
                key.into(),
                parsed.shown(key).cloned().unwrap_or(Value::Null),
            );
        }
        // Issue 1416: the recommendation as an answer, of any entry that holds one, not only a
        // range's stop.
        m.insert(
            "recommend_answer".into(),
            parsed.recommend_answer().map_or(Value::Null, |a| json!(a)),
        );
    }
    Ok(out)
}

/// Issue 2174: an entry's `explain`, null when the entry takes no explain from the person (only
/// a question or merge put to the person does, `door::takes_explain_sql`). Else `asked` (`at`,
/// `note`) of the newest `pending_explain_asked` and `explained` (`at`, `text`, `language`) of
/// the newest `pending_explained`, each null when none is recorded, and `waiting`: the person
/// asked and no explanation is recorded after that request. `asked_json` and `explained_json` are
/// the objects the read's query built (the event's `id`, `at` and `payload`, as text).
fn explain_state(takes: bool, asked_json: Value, explained_json: Value) -> Value {
    if !takes {
        return Value::Null;
    }
    let parse = |v: &Value| -> Value {
        v.as_str()
            .and_then(|t| serde_json::from_str(t).ok())
            .unwrap_or(Value::Null)
    };
    let (asked, explained) = (parse(&asked_json), parse(&explained_json));
    let waiting = match (asked["id"].as_i64(), explained["id"].as_i64()) {
        (Some(a), Some(e)) => a > e,
        (Some(_), None) => true,
        _ => false,
    };
    let asked = match asked.is_object() {
        true => {
            let payload = parse(&asked["payload"]);
            json!({"at": asked["at"], "note": payload["note"]})
        }
        false => Value::Null,
    };
    let explained = match explained.is_object() {
        true => {
            let payload = parse(&explained["payload"]);
            json!({"at": explained["at"], "text": payload["text"],
                   "language": payload["language"]})
        }
        false => Value::Null,
    };
    json!({"asked": asked, "explained": explained, "waiting": waiting})
}

/// What has to go before the pull request of a hand-merge request, each once, with the screen's
/// words for a merge order: the pull requests it waited for that are still open, as the gate reads
/// them (`door::open_other_numbers`), and the person's orders that have not landed.
fn hand_after(
    conn: &Connection,
    entry: &PendingContext,
    words: &crate::screen::Words,
) -> rusqlite::Result<Vec<Value>> {
    let (Some(repo), Some(pr)) = (entry.repo(), entry.pr()) else {
        return Ok(Vec::new());
    };
    let mut named: Vec<(String, i64)> = Vec::new();
    let waited = entry.after_prs();
    if !waited.is_empty() {
        let open = crate::daemon::door::open_other_numbers(conn, repo, pr)?;
        named.extend(
            waited
                .into_iter()
                .filter(|n| open.contains(n))
                .map(|n| ("pr".to_string(), n)),
        );
    }
    for order in crate::daemon::gate::person_orders(conn, repo, pr)? {
        let one = (order.after, order.number);
        if !order.landed && !named.contains(&one) {
            named.push(one);
        }
    }
    Ok(named
        .into_iter()
        .map(|(after, number)| {
            let key = if after == "issue" {
                "pr.order.issue"
            } else {
                "pr.order.pr"
            };
            let text = words.fill(key, &[("n", number.to_string())]);
            json!({"after": after, "number": number, "words": text})
        })
        .collect())
}

/// The lines a merge entry's plain words keep in view (Issue 1552), from its `merge` object: the
/// pull request's title when one is recorded; then why it must be merged by hand (the secretary's
/// own line for `told`), or else how many warnings there are, when there are any, and the build
/// manifests its test commit declares (Issue 2401), when it declares any. `asks` as
/// `screen::hand_cause` takes it.
fn merge_shown(words: &crate::screen::Words, merge: &Value, asks: bool) -> Vec<String> {
    let mut lines: Vec<String> = merge["title"]
        .as_str()
        .map(String::from)
        .into_iter()
        .collect();
    if merge["hand"] == true {
        match merge["cause"].as_str() {
            Some("told") => lines.extend(merge["reason"].as_str().map(String::from)),
            Some(cause) => lines.push(crate::screen::hand_cause(words, cause, asks)),
            None => {}
        }
        return lines;
    }
    let count = merge["warnings"].as_array().map_or(0, Vec::len);
    if count > 0 {
        let form = if count == 1 { "one" } else { "many" };
        lines.push(words.fill(
            &format!("merge.warnings.{form}"),
            &[("n", count.to_string())],
        ));
    }
    // Issue 2401: the build manifests its test commit declares, which hold nothing.
    let build: Vec<&str> = merge["build_declared"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if !build.is_empty() {
        lines.push(words.fill("merge.build", &[("files", build.join(", "))]));
    }
    lines
}

/// What a merge entry's `merge` object holds beside its context: `verdict` (Issue 1414) of the
/// entry's own gate event, whose payload's text is `gate`; and what its card says (Issue 1469):
/// `title` (the pull request's newest recorded one); `test_commit` and `review` (its `state` and
/// `findings`) of that event; and the CI there and at the entry's head,
/// `ci_test_commit` (`failed` when a failed run is recorded, as the merge gate reads it) and
/// `ci_head`; and `build_declared` (Issue 2401), the build manifests the test commit declares.
/// Each is null when not recorded.
fn merge_gate(
    conn: &Connection,
    entry: &PendingContext,
    gate: &Value,
    merge: &mut Value,
) -> rusqlite::Result<()> {
    use crate::daemon::{belt::pr_ci, door::failed_heads};
    let gate: Value = gate
        .as_str()
        .and_then(|t| serde_json::from_str(t).ok())
        .unwrap_or_default();
    merge["verdict"] = gate["verdict"].clone();
    let test_commit = gate["manifest_commit"].as_str();
    let (mut title, mut at_test, mut at_head) = (Value::Null, None, None);
    if let (Some(repo), Some(pr)) = (entry.repo(), entry.pr()) {
        title = pr_title(conn, repo, pr)?;
        if let Some(t) = test_commit {
            at_test = if failed_heads(conn, repo, pr)?.contains(t) {
                Some("failed".to_string())
            } else {
                pr_ci(conn, repo, pr, t)?
            };
        }
        if let Some(h) = entry.head() {
            at_head = pr_ci(conn, repo, pr, h)?;
        }
    }
    merge["title"] = title;
    merge["test_commit"] = json!(test_commit);
    // Issue 2401: the build manifests the test commit declares, as the gate recorded them.
    merge["build_declared"] = gate["build_declared"].clone();
    merge["ci_test_commit"] = json!(at_test);
    merge["ci_head"] = json!(at_head);
    merge["review"] = match &gate["review"] {
        r @ Value::Object(_) => json!({"state": r["state"], "findings": r["findings"]}),
        _ => Value::Null,
    };
    Ok(())
}

/// The newest recorded title of `repo#pr`, null when none is.
fn pr_title(conn: &Connection, repo: &str, pr: i64) -> rusqlite::Result<Value> {
    let payload: Option<String> = conn
        .query_row(
            "SELECT payload_json FROM events WHERE kind IN ('pr_read', 'pr_closed', 'pr_merged')
               AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
               AND json_extract(payload_json, '$.pr') = ?2
             ORDER BY id DESC LIMIT 1",
            params![repo, pr],
            |r| r.get(0),
        )
        .optional()?;
    Ok(payload
        .and_then(|p| serde_json::from_str::<Value>(&p).ok())
        .map_or(Value::Null, |p| p["title"].clone()))
}

/// The context of a pending entry (Issue 255): each of its five parts, null when not set, and
/// all null for an entry made from a screen, which shows its first line only.
fn context(stored: &PendingContext, screen: bool) -> Value {
    let parts = crate::daemon::door::CONTEXT_PARTS.map(|part| {
        let v = match stored.part(part) {
            Some(t) if !screen => json!(t),
            _ => Value::Null,
        };
        (part.to_string(), v)
    });
    Value::Object(parts.into_iter().collect())
}

/// Issue 2907: that the work of a row of `pending` came from a request, one line for each program
/// that handed one over; none for any other row. No part of what the entry stores.
pub fn request_lines(p: &Value) -> std::collections::BTreeSet<&str> {
    p["from_requests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["words"].as_str())
        .collect()
}

/// The lines `makiba status` prints for one row of `pending` (Issue 255), unmasked: the caller
/// masks them. Also what `makiba answer` with no arguments shows of an entry (Issue 1764).
pub fn pending_entry_lines(p: &Value) -> String {
    let first = |v: &Value| {
        v.as_str()
            .unwrap_or("-")
            .lines()
            .next()
            .unwrap_or("")
            .to_string()
    };
    let mut text = String::new();
    text.push_str(&format!(
        "  #{} {} (task {}): {}\n",
        p["id"],
        first(&p["status"]),
        first(&p["task_id"]),
        first(match &p["plain"] {
            Value::Null => &p["question"],
            plain => &plain["question"],
        })
    ));
    for line in request_lines(p) {
        text.push_str(&format!("    {line}\n"));
    }
    // Issue 1574: what a hand-merge request waits for, on one line.
    let after: Vec<&str> = p["merge"]["after"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a["words"].as_str())
        .collect();
    if !after.is_empty() {
        text.push_str(&format!("    {}\n", after.join(", ")));
    }
    // Issue 1529: the plain words, the files a yes lets be edited, and the question as it was
    // asked where the background is. Issue 1533: of makibad's own entry, also the other lines
    // a yes is about, and its own background stays below the question as it was asked.
    let mut c = p["context"].clone();
    let own = p["plain"]["fixed"].is_object();
    if let Some(plain) = p["plain"].as_object() {
        let tests: Vec<&str> = plain["tests"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if !tests.is_empty() {
            text.push_str(&format!("    {}\n", tests.join(", ")));
        }
        for part in ["if_yes", "if_no", "recommend", "why"] {
            c[part] = plain[part].clone();
        }
        let shown: Vec<&str> = plain
            .get("shown")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        for line in &shown {
            text.push_str(&format!("    {line}\n"));
        }
        if !own {
            c["background"] = p["question"].clone();
        } else if shown.first() != Some(&first(&p["question"]).as_str()) {
            text.push_str(&format!("    background: {}\n", first(&p["question"])));
        }
    }
    // Issue 1496: a step auto mode refused is read whole before it is answered (makibad's own
    // words keep it whole in `shown`).
    if p["stop_line"] == crate::daemon::auto_refused::LINE && !own {
        for line in p["question"].as_str().unwrap_or_default().lines().skip(1) {
            text.push_str(&format!("    {line}\n"));
        }
    }
    for (part, label) in [
        ("background", "background"),
        ("if_yes", "if yes"),
        ("if_no", "if no"),
    ] {
        if !c[part].is_null() {
            text.push_str(&format!("    {label}: {}\n", first(&c[part])));
        }
    }
    if !c["recommend"].is_null() || !c["why"].is_null() {
        text.push_str(&format!(
            "    recommend: {} - {}\n",
            first(&c["recommend"]),
            first(&c["why"])
        ));
    }
    text
}

/// The text lines of the open and escalated entries (Issue 255): each with its context in short
/// form, the first line of each part, masked as `--json` is.
fn pending_text(conn: &Connection) -> String {
    // Issue 2907: `report`'s connection begins no transaction, so none is held here.
    let clones = ask_clones(
        unnamed_projects(conn).unwrap_or_default(),
        &crate::daemon::prepare::repos_from_env(),
    );
    let rows = pending(conn, &clones).unwrap_or_default();
    let mut text = if rows.is_empty() {
        String::from("pending: none\n")
    } else {
        String::from("pending:\n")
    };
    for p in &rows {
        text.push_str(&pending_entry_lines(p));
    }
    text.push_str(&set_aside_lines(conn));
    Mask::new(conn).text(&text)
}

/// Issue 1637: the entries the secretary set aside, each with its reason: not waiting for an
/// answer, and the person may still answer or withdraw each. Empty when there is none.
fn set_aside_lines(conn: &Connection) -> String {
    let aside = crate::daemon::door::set_aside_entries(conn).unwrap_or_default();
    if aside.is_empty() {
        return String::new();
    }
    let mut text = String::from("set aside by the secretary (not waiting for you):\n");
    for (id, question, reason) in aside {
        let first = question.lines().next().unwrap_or_default();
        text.push_str(&format!("  #{id} {first}\n    reason: {reason}\n"));
    }
    text
}

/// The CI watches under way.
fn pr_watches(conn: &Connection) -> rusqlite::Result<Vec<Value>> {
    rows(
        conn,
        "SELECT w.repo, w.pr, w.head_oid, r.task_id, w.started_at FROM pr_watches w
         LEFT JOIN runs r ON r.id = w.run_id WHERE w.status = 'watching' ORDER BY w.id",
        [],
    )
}

/// The pull requests (Issue 405): the current one of each run not closed, in run order, then each
/// merged today (local time) not listed yet, in the order of their merges. Folded from the
/// ledger and `pr_watches`; see `pull_request` for the fields. A pull request's merge is read
/// from any run's `pr_merged`, so that a run not closed which still names a pull request another
/// run merged does not list it as open and hide the merge; such an entry has the task of the
/// merge's run (else the merge's `task_id`), as one listed from the merges of today has. Its
/// close is read from any run too (Issue 491), in `pull_request`.
fn pull_requests(conn: &Connection) -> rusqlite::Result<Vec<Value>> {
    use crate::daemon::belt::current_pr_sql;
    let open = rows(
        conn,
        &format!(
            "SELECT o.id,
                    CASE WHEN m.id IS NULL THEN o.task_id
                         ELSE coalesce(mr.task_id, json_extract(m.payload_json, '$.task_id'),
                                       o.task_id) END AS task_id,
                    o.repo, o.pr, m.payload_json AS merged
             FROM (SELECT r.id, r.task_id, {repo} AS repo, {pr} AS pr,
                          (SELECT e.id FROM events e WHERE e.kind = 'pr_merged'
                             AND lower(json_extract(e.payload_json, '$.repo')) = lower({repo})
                             AND json_extract(e.payload_json, '$.pr') = {pr}
                           ORDER BY e.id DESC LIMIT 1) AS merged_id
                   FROM runs r
                   WHERE r.status NOT IN ('completed', 'abandoned')
                     AND {repo} IS NOT NULL AND {pr} IS NOT NULL) o
             LEFT JOIN events m ON m.id = o.merged_id
             LEFT JOIN runs mr ON mr.id = m.run_id
             ORDER BY o.id",
            repo = current_pr_sql("r", "repo"),
            pr = current_pr_sql("r", "pr"),
        ),
        [],
    )?;
    let today = rows(
        conn,
        "SELECT e.run_id AS id, coalesce(r.task_id, json_extract(e.payload_json, '$.task_id'))
                AS task_id, json_extract(e.payload_json, '$.repo') AS repo,
                json_extract(e.payload_json, '$.pr') AS pr,
                e.payload_json AS merged
         FROM events e LEFT JOIN runs r ON r.id = e.run_id
         WHERE e.kind = 'pr_merged'
           AND julianday(coalesce(json_extract(e.payload_json, '$.merged_at'), e.occurred_at))
               >= julianday('now', 'localtime', 'start of day', 'utc')
         ORDER BY e.id",
        [],
    )?;
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for row in open.iter().chain(&today) {
        let (Some(repo), Some(pr)) = (row["repo"].as_str(), row["pr"].as_i64()) else {
            continue;
        };
        if !seen.insert((repo.to_lowercase(), pr)) {
            continue;
        }
        out.push(pull_request(conn, row, repo, pr)?);
    }
    add_waiting(conn, &mut out)?;
    add_holds(conn, &mut out)?;
    Ok(out)
}

/// Issue 1985: `hold` of each open pull request, the hold that stands on it
/// (`auto_merge::holds`); null on any other, and where none stands.
fn add_holds(conn: &Connection, prs: &mut [Value]) -> rusqlite::Result<()> {
    let (at, open): (Vec<usize>, Vec<(String, i64)>) = prs
        .iter()
        .enumerate()
        .filter(|(_, p)| p["state"] == "open")
        .filter_map(|(i, p)| Some((i, (p["repo"].as_str()?.to_string(), p["pr"].as_i64()?))))
        .unzip();
    let open: Vec<(&str, i64)> = open.iter().map(|(r, n)| (r.as_str(), *n)).collect();
    let holds = crate::daemon::auto_merge::holds(conn, &open)
        .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?;
    for (i, hold) in at.into_iter().zip(holds) {
        if let Some(hold) = hold {
            prs[i]["hold"] = hold;
        }
    }
    Ok(())
}

/// Issue 1587: `waiting` on each open pull request whose CI passed and that nothing moves
/// (`auto_merge::stalled`): `words`, and `for`, what it waits for where known, each with its own
/// `words`, in the conversation language. No key on any other.
fn add_waiting(conn: &Connection, prs: &mut [Value]) -> rusqlite::Result<()> {
    let (at, passed): (Vec<usize>, Vec<(String, i64, String)>) = prs
        .iter()
        .enumerate()
        .filter(|(_, p)| p["state"] == "open" && p["ci"] == "passed")
        .filter_map(|(i, p)| {
            let repo = p["repo"].as_str()?.to_string();
            let head = p["head_oid"].as_str()?.to_string();
            Some((i, (repo, p["pr"].as_i64()?, head)))
        })
        .unzip();
    let passed: Vec<(&str, i64, &str)> = passed
        .iter()
        .map(|(repo, pr, head)| (repo.as_str(), *pr, head.as_str()))
        .collect();
    let stalled = crate::daemon::auto_merge::stalled(conn, &passed)
        .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?;
    let language = crate::daemon::language::conversation_language(conn)?;
    let words = crate::screen::Words::new(language.as_deref().unwrap_or("en"));
    for (i, waits) in at.into_iter().zip(stalled) {
        let Some(mut waits) = waits else {
            continue;
        };
        for w in &mut waits {
            w["words"] = json!(crate::screen::waiting_words(&words, w));
        }
        prs[i]["waiting"] = json!({"words": words.get("pr.waiting"), "for": waits});
    }
    Ok(())
}

/// Issue 1587: the pull requests that wait with nothing moving them, one line each; empty when
/// there is none.
fn waiting_text(conn: &Connection) -> String {
    let prs = pull_requests(conn).unwrap_or_default();
    let mut lines = String::new();
    for p in prs.iter().filter(|p| p["waiting"].is_object()) {
        let mut said = vec![p["waiting"]["words"].as_str().unwrap_or_default()];
        said.extend(
            p["waiting"]["for"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| f["words"].as_str()),
        );
        lines.push_str(&format!(
            "  {}#{} (task {}): {}\n",
            p["repo"].as_str().unwrap_or_default(),
            p["pr"],
            p["task_id"].as_str().unwrap_or("-"),
            said.join(", ")
        ));
    }
    if lines.is_empty() {
        return lines;
    }
    let language = crate::daemon::language::conversation_language(conn)
        .ok()
        .flatten();
    let words = crate::screen::Words::new(language.as_deref().unwrap_or("en"));
    Mask::new(conn).text(&format!("{}:\n{lines}", words.get("tab.prs")))
}

/// One entry of `pull_requests[]`: `repo`, `pr`, `task_id`; `title` (the newest recorded one);
/// `head_oid` (the merged head, else the newest recorded head of this pull request by any run,
/// Issue 569, else the run's newest watch of it);
/// `ci` (`running` while a watch of the head is under way, else the newest result of that
/// repository, number and head after the newest `pr_closed` unless the head was recorded again
/// since, else null); `state` (`merged`, `closed` or `open`); `merged_via`, `merged_by`; and
/// `merge_state` (of an open pull request, the newest `pr_read` when it is of `head_oid`); and
/// `at_test_commit` (Issue 1206: `head_oid` was pushed as its branch's test commit alone); and
/// `hold`, null here, filled by `add_holds` (Issue 1985).
fn pull_request(conn: &Connection, row: &Value, repo: &str, pr: i64) -> rusqlite::Result<Value> {
    let merged: Option<Value> = row["merged"]
        .as_str()
        .and_then(|p| serde_json::from_str(p).ok());
    // The newest event of `kinds` of this pull request, its id and payload.
    let newest = |kinds: &str| -> rusqlite::Result<Option<(i64, Value)>> {
        conn.query_row(
            &format!(
                "SELECT id, payload_json FROM events WHERE kind IN ({kinds})
                   AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
                   AND json_extract(payload_json, '$.pr') = ?2
                 ORDER BY id DESC LIMIT 1"
            ),
            params![repo, pr],
            |r| {
                let p: String = r.get(1)?;
                Ok((r.get(0)?, serde_json::from_str(&p).unwrap_or_default()))
            },
        )
        .optional()
    };
    let title = pr_title(conn, repo, pr)?;
    let head: Option<String> = match merged.as_ref().and_then(|m| m["head_oid"].as_str()) {
        Some(h) => Some(h.to_string()),
        None => conn
            .query_row(
                &format!(
                    "SELECT coalesce({},
                       (SELECT head_oid FROM pr_watches
                        WHERE lower(repo) = lower(?1) AND pr = ?2
                        ORDER BY id DESC LIMIT 1))",
                    crate::daemon::belt::pr_head_sql("?1", "?2")
                ),
                params![repo, pr],
                |r| r.get(0),
            )
            .optional()?
            .flatten(),
    };
    // Closed when the newest close, reopen or registration of this pull request, of any run, is
    // a close (Issue 491): a close one run recorded is not hidden by another run listed first.
    let closed = newest("'pr_closed', 'pr_reopened', 'pr_opened', 'fix_pushed'")?
        .zip(newest("'pr_closed'")?)
        .is_some_and(|((last, _), (close, _))| last == close);
    let state = if merged.is_some() {
        "merged"
    } else if closed {
        "closed"
    } else {
        "open"
    };
    let ci = match &head {
        None => Value::Null,
        Some(h) => crate::daemon::belt::pr_ci(conn, repo, pr, h)?.map_or(Value::Null, Value::from),
    };
    let merge_state = match (&head, state) {
        (Some(h), "open") => newest("'pr_read'")?
            .filter(|(_, p)| {
                p["head_oid"]
                    .as_str()
                    .is_some_and(|x| x.eq_ignore_ascii_case(h))
            })
            .map_or(Value::Null, |(_, p)| p["merge_state"].clone()),
        _ => Value::Null,
    };
    // Issue 1206: whether the head is its branch's declared test commit, as the push that sent it
    // alone recorded (`branch_pushed` `test_commit`, push.rs), by any run.
    let at_test_commit = match &head {
        None => false,
        Some(h) => conn
            .query_row(
                "SELECT 1 FROM events WHERE kind = 'branch_pushed'
                   AND json_extract(payload_json, '$.test_commit') = 1
                   AND lower(json_extract(payload_json, '$.head')) = lower(?1)
                 LIMIT 1",
                params![h],
                |_| Ok(()),
            )
            .optional()?
            .is_some(),
    };
    let of_merge = |k: &str| merged.as_ref().map_or(Value::Null, |m| m[k].clone());
    // Issue 338: the merge orders the person set on it, each with whether it has landed.
    let merge_order: Vec<Value> = crate::daemon::gate::person_orders(conn, repo, pr)?
        .into_iter()
        .map(|o| {
            json!({"event_id": o.event_id, "after": o.after, "number": o.number,
                   "reason": o.reason, "by": o.by, "landed": o.landed})
        })
        .collect();
    Ok(
        json!({"repo": repo, "pr": pr, "task_id": row["task_id"], "title": title,
              "head_oid": head, "ci": ci, "state": state, "merged_via": of_merge("merged_via"),
              "merged_by": of_merge("merged_by"), "merge_state": merge_state,
              "merge_order": merge_order, "at_test_commit": at_test_commit, "hold": null}),
    )
}

/// Issue 1407: for each entry of `prs` (`pull_requests[]`, in its order), `repo`, `pr` and
/// `changes`: what the ledger recorded of its checks and state, oldest first by `occurred_at`
/// (then id, the order of one writer): `running` (a `ci_watch_started`), `passed` or `failed` (a
/// `ci_completed` of that status; any other status is left out), `merged` (`pr_merged`), `closed`
/// (`pr_closed`) and `open` (`pr_reopened`). Null when none is recorded.
fn pull_request_history(conn: &Connection, prs: &[Value]) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = conn.prepare(
        "SELECT kind,
                CASE WHEN json_type(payload_json, '$.status') = 'text'
                     THEN json_extract(payload_json, '$.status') END
         FROM events
         WHERE kind IN ('ci_watch_started', 'ci_completed', 'pr_merged', 'pr_closed',
                        'pr_reopened')
           AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
           AND json_extract(payload_json, '$.pr') = ?2
         ORDER BY julianday(occurred_at), id",
    )?;
    let mut out = Vec::new();
    for p in prs {
        let (Some(repo), Some(pr)) = (p["repo"].as_str(), p["pr"].as_i64()) else {
            continue;
        };
        let rows = stmt.query_map(params![repo, pr], |r| {
            <(String, Option<String>)>::try_from(r)
        })?;
        let mut changes = Vec::new();
        for row in rows {
            let (kind, status) = row?;
            let change = match (kind.as_str(), status.as_deref()) {
                ("ci_watch_started", _) => "running",
                ("ci_completed", Some("passed")) => "passed",
                ("ci_completed", Some("failed")) => "failed",
                ("pr_merged", _) => "merged",
                ("pr_closed", _) => "closed",
                ("pr_reopened", _) => "open",
                _ => continue,
            };
            changes.push(change);
        }
        let changes = if changes.is_empty() {
            Value::Null
        } else {
            json!(changes)
        };
        out.push(json!({"repo": repo, "pr": pr, "changes": changes}));
    }
    Ok(out)
}

/// The newest triage scan (Issue 256), null before the first: what the secretary would propose
/// next outside any range. A scan recorded before Issue 256 has null `candidates` and `left_out`.
fn next_work(conn: &Connection) -> rusqlite::Result<Value> {
    let Some(e) = rows(
        conn,
        "SELECT id, occurred_at, payload_json FROM events
         WHERE kind = 'work_discovery_scanned' ORDER BY id DESC LIMIT 1",
        [],
    )?
    .pop() else {
        return Ok(Value::Null);
    };
    let p: Value =
        serde_json::from_str(e["payload_json"].as_str().unwrap_or("{}")).unwrap_or_default();
    // Every candidate found ready: those the notice listed and those its cut left.
    let all =
        p["candidate_count"].as_i64().unwrap_or(0) + p["truncated_count"].as_i64().unwrap_or(0);
    let mut v = json!({"scan_id": e["id"], "scanned_at": e["occurred_at"], "candidate_count": all});
    for k in [
        "trigger",
        "status",
        "error",
        "input_truncated",
        "candidates",
        "candidates_not_recorded",
        "left_out",
        "left_out_not_recorded",
    ] {
        v[k] = p[k].clone();
    }
    Ok(v)
}

/// The `next work:` line of the text, from the masked `next_work`, and a second line with the
/// reasons when there is no candidate.
fn next_text(conn: &Connection) -> String {
    let mut v = next_work(conn).unwrap_or_default();
    Mask::new(conn).value(&mut v);
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    if v.is_null() {
        return "next work: no scan yet (makibad scans after a run is closed, and at its interval)\n".into();
    }
    let at = s(&v["scanned_at"]);
    if v["status"] == "error" {
        return format!("next work: the scan of {at} failed: {}\n", s(&v["error"]));
    }
    let n = v["candidate_count"].as_u64().unwrap_or(0);
    let mut line = match n {
        0 => format!("next work: no candidates (scan of {at})"),
        1 => format!("next work: 1 candidate (scan of {at})"),
        n => format!("next work: {n} candidates (scan of {at})"),
    };
    let forwarded = v["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["forwarded"] == json!(true))
        .count();
    if n > 0 && v["candidates"].is_array() {
        line.push_str(&format!(", {forwarded} forwarded to the secretary"));
    }
    if !s(&v["input_truncated"]).is_empty() {
        line.push_str(&format!(", input truncated: {}", s(&v["input_truncated"])));
    }
    let Some(candidates) = v["candidates"].as_array() else {
        return format!("{line}; details not recorded by this makibad\n");
    };
    if let Some(c) = candidates.iter().find(|c| c["recommended"] == json!(true)) {
        let clause = match c["clause_id"].as_str() {
            Some(id) => format!("{id} {}", s(&c["clause_heading"])),
            None => "names no clause".into(),
        };
        // Issue 1532: the person's own title of it, when there is one.
        let mut words = json!(crate::daemon::language::all_issue_words(conn).unwrap_or_default());
        Mask::new(conn).value(&mut words);
        let language = crate::daemon::language::conversation_language(conn)
            .ok()
            .flatten()
            .unwrap_or_default();
        let title = crate::daemon::language::issue_words(
            words.as_array().map_or(&[], Vec::as_slice),
            &language,
            &s(&c["repo"]),
            c["issue"].as_i64().unwrap_or_default(),
            &s(&c["title"]),
        )
        .map_or(&c["title"], |w| &w["title"]);
        line.push_str(&format!(
            "; recommended {}#{} {} ({clause})",
            s(&c["repo"]),
            c["issue"],
            s(title)
        ));
    }
    line.push('\n');
    if n == 0 {
        let why: Vec<String> = v["left_out"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|l| {
                let at = match (l["project"].as_str(), l["issue"].as_i64()) {
                    (Some(p), Some(i)) => format!("project {p} #{i}"),
                    (Some(p), None) => format!("project {p}"),
                    (None, Some(i)) => format!("{}#{i}", s(&l["repo"])),
                    (None, None) => s(&l["repo"]),
                };
                format!("{at}: {}", s(&l["reason"]))
            })
            .collect();
        line.push_str(&match why.len() {
            0 => "  why: no open Issue is ready\n".to_string(),
            1..=3 => format!("  why: {}\n", why.join("; ")),
            k => format!("  why: {}; +{} more\n", why[..3].join("; "), k - 3),
        });
    }
    line
}

/// `text` as the time events are stamped with, `None` when it is no date or date and time (UTC
/// unless it says), as `pending count` reads its bounds.
pub fn period_bound(path: &Path, text: &str) -> Result<Option<String>, String> {
    open(path)?
        .query_row(
            "SELECT CASE WHEN ?1 GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]*'
               THEN strftime('%Y-%m-%dT%H:%M:%fZ', ?1) END",
            [text],
            |r| r.get(0),
        )
        .map_err(|e| format!("cannot read {}: {e}", path.display()))
}

/// What each pending entry of `ids` was answered: its answer, `withdrawn`, or `waiting`.
pub fn stop_answers(path: &Path, ids: &[i64]) -> Result<BTreeMap<i64, String>, String> {
    let conn = open(path)?;
    let read = || -> rusqlite::Result<BTreeMap<i64, String>> {
        conn.prepare(
            "SELECT id, CASE status WHEN 'answered' THEN coalesce(answer, '-')
                          WHEN 'withdrawn' THEN 'withdrawn' ELSE 'waiting' END
             FROM pending WHERE id IN (SELECT value FROM json_each(?1))",
        )?
        .query_map([json!(ids).to_string()], |r| r.try_into())?
        .collect()
    };
    read().map_err(|e| format!("cannot read {}: {e}", path.display()))
}

/// How many events `events` returns when not told, and at most.
const EVENTS_LIMIT: u32 = 100;
const EVENTS_MAX: u32 = 1000;

/// The events after `after`, in order, at most `limit` (Issue 168): `{"events": [{"id",
/// "occurred_at", "actor", "kind", "task_id", "payload"}]}`. A launch's screen is not shown.
/// With `task`, only the events whose `task_id` is that task, the limit counting those (Issue 413).
pub fn events(
    path: &Path,
    after: i64,
    limit: Option<u32>,
    task: Option<&str>,
) -> Result<Value, String> {
    let conn = open(path)?;
    let limit = limit.unwrap_or(EVENTS_LIMIT).min(EVENTS_MAX);
    let mut events = rows(
        &conn,
        "SELECT e.id, e.occurred_at, e.actor, e.kind, r.task_id, e.payload_json AS payload
         FROM events e LEFT JOIN runs r ON r.id = e.run_id
         WHERE e.id > ?1 AND (?3 IS NULL OR r.task_id = ?3) ORDER BY e.id LIMIT ?2",
        rusqlite::params![after, limit, task],
    )
    .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    for e in &mut events {
        let mut p: Value =
            serde_json::from_str(e["payload"].as_str().unwrap_or("{}")).unwrap_or_default();
        if let Some(screen) = p.get_mut("screen") {
            *screen = json!("<screen>");
        }
        e["payload"] = p;
    }
    let mut v = json!({"events": events});
    Mask::new(&conn).value(&mut v);
    Ok(v)
}

/// `makiba events`: the read above, as one object (`--json`) or one line per event.
pub fn events_main(after: i64, limit: Option<u32>, task: Option<&str>, as_json: bool) -> ExitCode {
    let path = crate::daemon::state_dir().join("state.db");
    match events(&path, after, limit, task) {
        Ok(v) if as_json => println!("{v}"),
        Ok(v) => {
            for e in v["events"].as_array().into_iter().flatten() {
                let text = |k: &str| e[k].as_str().unwrap_or("-").to_string();
                println!(
                    "{} {} {} {} {} {}",
                    e["id"],
                    text("occurred_at"),
                    text("kind"),
                    text("actor"),
                    text("task_id"),
                    e["payload"]
                );
            }
        }
        Err(e) => {
            eprintln!("makiba events: {e}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

/// What stands in the place of a masked key.
const MASKED: &str = "<key>";

/// What no output of the read surface shows: the person key, the merge gate's key, the operator
/// key and the Claude reader's token (Issue 1748), as their files hold them, the approval key and each of its lines (Issue 590), and every run of 64 hex characters that is a key whose SHA-256 `agents`
/// stores. Each becomes `<key>`.
pub(crate) struct Mask {
    literals: Vec<String>,
    hashes: std::collections::HashSet<String>,
}

impl Mask {
    pub(crate) fn new(conn: &Connection) -> Mask {
        let literals = [
            crate::cli::person_key_path(),
            crate::cli::gate_key_path(),
            crate::cli::operator_key_path(),
            crate::cli::reader_token_path(),
        ]
        .iter()
        .filter_map(|f| std::fs::read_to_string(f).ok())
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
        // The approval key (Issue 590): its whole content first, then each of its lines.
        .chain(crate::daemon::person_key::approval_key_literals())
        .collect();
        let hashes = conn
            .prepare("SELECT key_sha256 FROM agents")
            .and_then(|mut q| q.query_map([], |r| r.get(0))?.collect())
            .unwrap_or_default();
        Mask { literals, hashes }
    }

    pub(crate) fn text(&self, s: &str) -> String {
        let mut s = s.to_string();
        for k in &self.literals {
            s = s.replace(k.as_str(), MASKED);
        }
        let b = s.as_bytes();
        let mut out = String::new();
        let (mut i, mut done) = (0, 0);
        while i < b.len() {
            let n = b[i..].iter().take_while(|c| c.is_ascii_hexdigit()).count();
            // Every 64-character window of the run: a key may touch other hex characters.
            let (end, mut j) = (i + n, i);
            while j + 64 <= end {
                if self
                    .hashes
                    .contains(&crate::daemon::door::sha256_hex(&s[j..j + 64]))
                {
                    out.push_str(&s[done..j]);
                    out.push_str(MASKED);
                    j += 64;
                    done = j;
                } else {
                    j += 1;
                }
            }
            i = end.max(i + 1);
        }
        out.push_str(&s[done..]);
        out
    }

    fn value(&self, v: &mut Value) {
        match v {
            Value::String(s) => *s = self.text(s),
            Value::Array(a) => a.iter_mut().for_each(|x| self.value(x)),
            Value::Object(m) => {
                m.values_mut().for_each(|x| self.value(x));
                // A key of the map may be of the record too, as a task's id is.
                if m.keys().any(|k| self.text(k) != *k) {
                    *m = std::mem::take(m)
                        .into_iter()
                        .map(|(k, x)| (self.text(&k), x))
                        .collect();
                }
            }
            _ => {}
        }
    }
}

/// The active projects by slug (Issue 227): slug, `OWNER/NAME` (`None` when no `origin_url` is
/// recorded; another URL as it is) and the branch a dispatch starts from. A database without the
/// table reads as no project.
fn projects(conn: &Connection) -> Vec<(String, Option<String>, String)> {
    let Ok(mut q) = conn.prepare(
        "SELECT slug, origin_url, COALESCE(default_branch, 'main') FROM projects
         WHERE status = 'active' ORDER BY slug",
    ) else {
        return Vec::new();
    };
    q.query_map([], |r| {
        let url: Option<String> = r.get(1)?;
        let repo = url.map(|u| {
            u.strip_prefix("https://github.com/")
                .map_or(u.clone(), str::to_string)
        });
        Ok((r.get(0)?, repo, r.get(2)?))
    })
    .map(|rows| rows.filter_map(|r| r.ok()).collect())
    .unwrap_or_default()
}

/// A project's goal ledger as the scan would read it (`docs/goals.md`), and the newest placement
/// through the verb `goal` (Issue 271): `state` is `none`, `ok` or `error`; `clauses` the number of
/// clauses when `ok`; `placed_at` and `placed_by` null when no placement was recorded.
fn ledger(conn: &Connection, repo: Option<&str>) -> Value {
    use crate::work_discovery::goals::{GoalStatus, load_goals};
    let Some(repo) = repo else {
        return json!({"state": "none", "clauses": null, "placed_at": null, "placed_by": null});
    };
    let g = load_goals(&crate::cli::goals_dir(), repo);
    let (state, clauses) = match g.status {
        GoalStatus::Ok => ("ok", json!(g.clauses.len())),
        GoalStatus::Unset => ("none", Value::Null),
        GoalStatus::Error => ("error", Value::Null),
    };
    let placed: Option<(String, String)> = conn
        .query_row(
            "SELECT occurred_at, actor FROM events WHERE kind = 'goal_ledger_placed'
             AND json_extract(payload_json, '$.repo') = ?1 ORDER BY id DESC LIMIT 1",
            [repo.to_lowercase()],
            |r| r.try_into(),
        )
        .ok();
    json!({"state": state, "clauses": clauses,
           "placed_at": placed.as_ref().map(|p| &p.0), "placed_by": placed.as_ref().map(|p| &p.1)})
}

/// The ledger's words for a project's text line.
fn ledger_text(l: &Value) -> String {
    let when = match (l["placed_at"].as_str(), l["placed_by"].as_str()) {
        (Some(at), Some(by)) => format!(", placed {at} by {by}"),
        _ => String::new(),
    };
    match l["state"].as_str() {
        Some("ok") => format!("goal ledger: ok, {} clauses{when}", l["clauses"]),
        Some("error") => format!("goal ledger: cannot be read{when}"),
        _ => "goal ledger: none".into(),
    }
}

/// The text lines of the projects: one line when there is none.
fn projects_text(conn: &Connection) -> String {
    let rows = projects(conn);
    if rows.is_empty() {
        return "projects: none registered\n".into();
    }
    let mut text = String::from("projects:\n");
    for (slug, repo, branch) in rows {
        let hosts = crate::daemon::hosts_of(conn, &slug).unwrap_or_default();
        let hosts = if hosts.is_empty() {
            "none".to_string()
        } else {
            hosts.join(", ")
        };
        let goal = ledger_text(&ledger(conn, repo.as_deref()));
        match repo {
            Some(repo) => text.push_str(&format!(
                "  {slug}: {repo} (default branch {branch}; network hosts: {hosts}; {goal})\n"
            )),
            None => text.push_str(&format!(
                "  {slug}: repository not recorded (network hosts: {hosts}; {goal})\n"
            )),
        }
        // Issue 1547: only for a project the person set.
        if let Ok(Some(m)) = crate::daemon::gate::set_mode(conn, &slug) {
            text.push_str(&format!(
                "    merge approval mode: {m} (the project's setting)\n"
            ));
        }
        // Issue 2327: always; unset says the choice is missing (G12 is not met until it is made).
        match crate::daemon::language::get(
            conn,
            &slug,
            crate::daemon::settings::REPOSITORY_MODE_KEY,
        )
        .unwrap_or_default()
        {
            Some(m) => text.push_str(&format!("    repository mode: {m}\n")),
            None => text.push_str(
                "    repository mode: unset (adapt or limits; not chosen, so makiba setup asks; set with makiba config set repository_mode --project <slug>)\n",
            ),
        }
        // Issue 621: only when the branch's required checks differ from the expected set.
        let checks = crate::daemon::required_checks::surface(conn, &slug);
        if let Some(line) = crate::daemon::required_checks::surface_line(&checks) {
            text.push_str(&format!("    {line}\n"));
        }
        // Issue 242: only while the default branch lacks a history rule of a ruleset.
        if let Some(line) = crate::daemon::required_checks::history_line(conn, &slug) {
            text.push_str(&format!("    {line}\n"));
        }
    }
    text
}

/// The text to print and whether the heartbeat is fresh.
fn report(path: &std::path::Path) -> Result<(String, bool), String> {
    let conn =
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| {
            format!(
                "cannot open {}: {e}; makibad has never run here",
                path.display()
            )
        })?;
    // The age is worked out by SQLite, from the same clock that wrote the heartbeat.
    let row = conn.query_row(
        "SELECT pid, subscribed, heartbeat_at,
                (julianday('now') - julianday(heartbeat_at)) * 86400.0
         FROM dispatcher WHERE id = 1",
        [],
        |r| <(Option<i64>, i64, Option<String>, Option<f64>)>::try_from(r),
    );
    let (pid, subscribed, beat, age) = row.unwrap_or((None, 0, None, None));
    let (Some(beat), Some(age)) = (beat, age) else {
        return Ok((
            format!(
                "makibad: no heartbeat has ever been written\n{}{}{}{}{}",
                mode_line(None, false, mode_here()),
                projects_text(&conn),
                pending_text(&conn),
                waiting_text(&conn),
                next_text(&conn)
            ),
            false,
        ));
    };
    let fresh = age < STALE.as_secs_f64();
    let pid = pid.map_or("unknown".to_string(), |p| p.to_string());
    // A stale heartbeat is the first thing the person reads (Issue 563).
    let mut text = if fresh {
        String::new()
    } else {
        "makibad is not running: the heartbeat is older than 30 s\n".to_string()
    };
    text.push_str(&format!(
        "makibad: pid {pid}\nheartbeat: {beat} ({age:.0} s ago)\nsubscribed: {}\n",
        if subscribed == 1 { "yes" } else { "no" }
    ));
    text.push_str(&mode_line(
        recorded_mode(&conn, fresh).as_deref(),
        fresh,
        mode_here(),
    ));
    text.push_str(&build_lines(&conn));
    // The secretary (Issue 43): its newest launch, and how the person attaches to it.
    let session = std::env::var("MAKIBA_BASE_SESSION").unwrap_or_else(|_| "makiba".into());
    let secretary = secretary_state(&conn);
    text.push_str(&format!(
        "secretary: {secretary}; attach with {}\n",
        crate::base::attach_command(&session, crate::spec::AGENT_SECRETARY)
    ));
    // Issue 1459: why it is gone, when this host lacks what its sandbox needs.
    if secretary.starts_with("gone")
        && let Some(line) = crate::agents::sandbox_missing()
    {
        text.push_str(&format!("{line}\n"));
    }
    text.push_str(&projects_text(&conn));
    text.push_str(&pending_text(&conn));
    text.push_str(&waiting_text(&conn));
    text.push_str(&next_text(&conn));
    Ok((text, fresh))
}

/// What the `secretary:` line says (Issue 46): a renewal under way, a secretary that is gone (and
/// whether `makibad` still relaunches it), the last renewal's failure, or the newest launch's stage.
fn secretary_state(conn: &Connection) -> String {
    let stage: Option<String> = conn
        .query_row(
            "SELECT stage FROM run_launch WHERE role = 'secretary' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .ok();
    let stage = stage.as_deref();
    let one = |sql: &str| -> Option<String> { conn.query_row(sql, [], |r| r.get(0)).ok() };
    if one("SELECT 'y' FROM commands WHERE verb = 'renew' AND status = 'accepted' LIMIT 1")
        .is_some()
    {
        return format!("renewing (newest launch {})", stage.unwrap_or("none"));
    }
    // The same reads as makibad's secretary pass (`daemon::secretary::stopped`, `down`).
    if one("SELECT 'y' FROM commands c
         WHERE c.actor = 'makibad' AND c.verb = 'renew' AND c.status = 'rejected'
           AND NOT EXISTS (SELECT 1 FROM run_launch l WHERE l.role = 'secretary'
                             AND julianday(l.created_at) > julianday(c.received_at))")
    .is_some()
    {
        return "gone: relaunched twice in 10 minutes and stopped; run makiba up".into();
    }
    let gone = one(
        "SELECT kind FROM events WHERE kind IN ('anomaly_raised', 'anomaly_cleared')
           AND json_extract(payload_json, '$.rule') = 'secretary_gone'
           AND json_extract(payload_json, '$.generation') =
               (SELECT max(id) FROM agents WHERE agent_id = 'secretary')
         ORDER BY id DESC LIMIT 1",
    );
    // The newest renewal's failure, while no secretary was launched after it.
    let failed = one(
        "SELECT json_extract(c.result_json, '$.error.message') FROM commands c
         WHERE c.id = (SELECT max(id) FROM commands WHERE verb = 'renew')
           AND c.status = 'failed'
           AND NOT EXISTS (SELECT 1 FROM run_launch l WHERE l.role = 'secretary'
                             AND julianday(l.created_at) > julianday(c.finished_at))",
    );
    let failed = failed.map_or_else(String::new, |why| format!(" (last renewal failed: {why})"));
    // As makibad's `down`: a launch `makiba up` failed after a stop of the base is not relaunched.
    let failed_launch = one("SELECT 'y' FROM run_launch
         WHERE id = (SELECT max(id) FROM run_launch WHERE role = 'secretary')
           AND stage = 'failed' AND failed_reason IS NOT 'the base was stopped'");
    if gone.as_deref() == Some("anomaly_raised") || failed_launch.is_some() {
        return format!("gone{failed}; makibad relaunches it");
    }
    format!("{}{failed}", stage.unwrap_or("not launched"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key is masked alone, inside a longer run of hex and twice; other hex stays.
    #[test]
    fn a_key_is_masked_wherever_it_sits_in_hex() {
        let key = "ab".repeat(32);
        let m = Mask {
            literals: vec!["lit-key-123".into()],
            hashes: [crate::daemon::door::sha256_hex(&key)].into(),
        };
        let other = "cd".repeat(32);
        assert_eq!(m.text(&format!("a{key}f {key}")), "a<key>f <key>");
        assert_eq!(m.text(&format!("{key}{key}")), "<key><key>");
        assert_eq!(m.text(&other), other);
        assert_eq!(m.text("x lit-key-123 y"), "x <key> y");
    }

    /// Issue 2907: the clones share one time. One whose git never answers (its configuration is a
    /// pipe nobody writes to) uses it up, and the next, which would answer, is not asked.
    #[test]
    fn a_clone_that_never_answers_uses_up_the_time_of_all() {
        let tmp = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let mut c = std::process::Command::new("git");
            // A repository the environment names would be written to in place of these.
            c.env_remove("GIT_DIR").env_remove("GIT_COMMON_DIR");
            let out = c.current_dir(tmp.path()).args(args).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        for slug in ["a-stalled", "b-answers"] {
            git(&["init", "-q", slug]);
            let url = "https://github.com/example-org/page.git";
            git(&["-C", slug, "config", "remote.origin.url", url]);
        }
        let config = tmp.path().join("a-stalled/.git/config");
        std::fs::remove_file(&config).unwrap();
        let name = std::ffi::CString::new(config.to_str().unwrap()).unwrap();
        // SAFETY: a call with a path that lives through it.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);

        let ask = |slugs: &[&str]| {
            let slugs = slugs.iter().map(|s| s.to_string()).collect();
            ask_clones(slugs, tmp.path())
        };
        let named = Clones::from([("b-answers".to_string(), "example-org/page".to_string())]);
        assert_eq!(ask(&["b-answers"]), named);
        assert_eq!(ask(&["b-answers", "a-stalled"]), named);
        assert_eq!(ask(&["a-stalled", "b-answers"]), Clones::new());
    }

    /// A pull request an open run still names but another run merged is listed once, with the
    /// task of the merge's run (Issue 405, section 12: of a merge, the run of its event).
    #[test]
    fn a_merge_by_another_run_is_listed_with_that_run_s_task() {
        use crate::db::writer::{NewEvent, StateWriter};
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let project = w
            .ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        for (task, status) in [("tm", "completed"), ("to", "review")] {
            w.conn()
                .execute(
                    "INSERT INTO runs (task_id, project_id, pattern, title, status)
                     VALUES (?1, ?2, 'B', ?1, ?3)",
                    params![task, project, status],
                )
                .unwrap();
        }
        let head = "a".repeat(40);
        let event = |kind: &str, task: &str, payload: Value| {
            w.append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some(task),
                ..Default::default()
            })
            .unwrap();
        };
        for task in ["tm", "to"] {
            event(
                "pr_opened",
                task,
                json!({"repo": "o/q", "pr": 9, "head_oid": head}),
            );
        }
        let now: String = w
            .conn()
            .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%SZ', 'now')", [], |r| {
                r.get(0)
            })
            .unwrap();
        event(
            "pr_merged",
            "tm",
            json!({"repo": "o/q", "pr": 9, "title": "T", "merged_at": now,
                   "merge_commit": "m", "task_id": "tm", "merged_by": "owner",
                   "head_oid": head, "merged_via": "hand"}),
        );
        let v = read(&db).unwrap();
        let listed: Vec<&Value> = v["pull_requests"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["repo"] == json!("o/q") && e["pr"] == json!(9))
            .collect();
        assert_eq!(listed.len(), 1, "{}", v["pull_requests"]);
        assert_eq!(listed[0]["state"], json!("merged"), "{}", listed[0]);
        assert_eq!(listed[0]["task_id"], json!("tm"), "{}", listed[0]);
    }

    /// Issue 1206: a pull request whose head was pushed as its branch's test commit alone says so
    /// (`at_test_commit`), in any case of the head; once a later head is recorded, it does not.
    #[test]
    fn a_head_pushed_as_the_test_commit_alone_is_marked() {
        use crate::db::writer::{NewEvent, StateWriter};
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let project = w
            .ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO runs (task_id, project_id, pattern, title, status)
                 VALUES ('t', ?1, 'B', 't', 'review')",
                params![project],
            )
            .unwrap();
        let event = |kind: &str, payload: Value| {
            w.append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some("t"),
                ..Default::default()
            })
            .unwrap();
        };
        let (test, fix, other) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
        let at = || -> Value {
            let v = read(&db).unwrap();
            let e = v["pull_requests"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["repo"] == json!("o/q") && e["pr"] == json!(9))
                .cloned()
                .unwrap_or_else(|| panic!("{}", v["pull_requests"]));
            e["at_test_commit"].clone()
        };
        // A push of another head as the test commit, and of this one not alone: neither marks it.
        event(
            "branch_pushed",
            json!({"task_id": "t", "branch": "b", "head": other, "test_commit": true}),
        );
        event(
            "branch_pushed",
            json!({"task_id": "t", "branch": "b", "head": test, "test_commit": false}),
        );
        event(
            "pr_opened",
            json!({"repo": "o/q", "pr": 9, "head_oid": test}),
        );
        assert_eq!(at(), json!(false));
        event(
            "branch_pushed",
            json!({"task_id": "t", "branch": "b", "head": test.to_uppercase(),
                   "test_commit": true}),
        );
        assert_eq!(at(), json!(true));
        event(
            "fix_pushed",
            json!({"repo": "o/q", "pr": 9, "head_oid": fix}),
        );
        assert_eq!(at(), json!(false));
    }
}
