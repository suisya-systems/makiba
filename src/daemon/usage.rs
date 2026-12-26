//! The tokens of each launched session (Issue 2407): one writer of `usage_calls`, `usage_folders`
//! and `usage_reads` (`src/db/schema_v15.sql`). `record` is the one upsert of `usage_calls`; the
//! door also calls it at a review round's end with the calls of the round's readers, under no
//! launch (Issue 2481, `src/db/schema_v16.sql`).
//!
//! Each launch's folder (`run_launch.worktree`) is read through the launch's agent: the agent says
//! which files hold the model calls of the conversations run there (`Agent::usage_files`) and
//! which calls whole lines of them show (`Agent::usage_calls`). This pass names no agent's format.
//! An agent with no usage reader records nothing, and makibad says so once per agent.
//!
//! A call is recorded once by its id: shown again (another line, another file), each of its
//! counts keeps the larger value, a missing count giving way to a reported one. A folder is taken
//! in when the pass first sees a launch of it (`run_launch` past the newest launch folded in), is
//! outstanding until it is settled, and is outstanding again when it is launched again. A worker's
//! folder settles once its run is completed or abandoned, every file is read to its end and none
//! changed for the quiet time; the secretary's and the curator's never settle. Files are read
//! as lines that only grow, from where the last read stopped, within a budget per file and per
//! pass; a line longer than the line cap is passed over in chunks, not held.

use crate::agents::{self, Agent, UsageCall};
use crate::db::Result;
use crate::db::writer::StateWriter;
use rusqlite::{OptionalExtension, params};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

/// How often the pass looks.
const EVERY: Duration = Duration::from_secs(60);
/// How long a closed run's files must be unchanged before its folder settles: a closing session
/// may still write its last lines.
const QUIET: Duration = Duration::from_secs(600);
/// A line longer than this is not held: far above any line that shows one model call.
const LINE_CAP: usize = 8 << 20;
/// At most this much of one file is read in one pass: above the line cap, so every read gets
/// past a line or into a skip.
const FILE_BUDGET: usize = 16 << 20;
/// At most this much is read in one pass in all.
const PASS_BUDGET: usize = 64 << 20;

pub struct Pass {
    every: Duration,
    quiet: Duration,
    line_cap: usize,
    file_budget: usize,
    pass_budget: usize,
    next_look: Instant,
    /// What was said once already: an agent with no reader, a file that could not be read, a
    /// file with an over-long line.
    said: HashSet<String>,
}

impl Default for Pass {
    fn default() -> Self {
        Self::new()
    }
}

/// An outstanding folder, as the ledger holds it.
struct Folder {
    worktree: String,
    launch_id: i64,
    task_id: Option<String>,
    role: String,
    agent: String,
    /// Whether its run is completed or abandoned; true for a worker folder with no run.
    closed: bool,
}

/// How far one file is read.
#[derive(Clone, Copy, Default)]
struct Cursor {
    offset: u64,
    skipping: bool,
    /// How far the last read looked.
    seen: u64,
    skipped: i64,
}

/// What one turn left.
#[derive(Default)]
struct Left {
    /// Whether a file was read further.
    moved: bool,
    /// The files not read to their end: a budget ended before them.
    behind: Vec<String>,
    /// The folders that could not be listed and the files that could not be read, with the error.
    unread: Vec<String>,
}

impl Pass {
    pub fn new() -> Pass {
        Pass {
            every: EVERY,
            quiet: QUIET,
            line_cap: LINE_CAP,
            file_budget: FILE_BUDGET,
            pass_budget: PASS_BUDGET,
            next_look: Instant::now(),
            said: HashSet::new(),
        }
    }

    /// Look at every pass, with no quiet time before a folder settles (for a test).
    #[doc(hidden)]
    pub fn every_zero(mut self) -> Pass {
        (self.every, self.quiet) = (Duration::ZERO, Duration::ZERO);
        self
    }

    /// Other caps (for a test): the line cap, the budget per file and per pass. The budget per
    /// file is kept above the line cap, so a read always gets past a line it does not skip.
    #[doc(hidden)]
    pub fn caps(mut self, line_cap: usize, file_budget: usize, pass_budget: usize) -> Pass {
        self.line_cap = line_cap.max(1);
        self.file_budget = file_budget.max(self.line_cap + 1);
        self.pass_budget = pass_budget.max(self.line_cap);
        self
    }

    fn say(&mut self, key: String, line: impl FnOnce() -> String) {
        if self.said.insert(key) {
            eprintln!("makibad: usage: {}", line());
        }
    }

    /// One turn: take in new launches, read what grew in the outstanding folders, record it,
    /// settle what is read for good.
    pub fn run(&mut self, w: &StateWriter) -> Result<()> {
        let now = Instant::now();
        if now < self.next_look {
            return Ok(());
        }
        self.next_look = now + self.every;
        self.turn(w, false).map(|_| ())
    }

    /// Turns with no wait between them until every file of every outstanding folder was read to
    /// its end (Issue 2614: `makiba move out`, with every session ended). `Err` names what could
    /// not be read; a folder whose agent has no reader is said and passed over, as in `run`.
    pub fn catch_up(&mut self, w: &StateWriter) -> Result<std::result::Result<(), Vec<String>>> {
        loop {
            let left = self.turn(w, true)?;
            if !left.unread.is_empty() {
                return Ok(Err(left.unread));
            }
            if left.behind.is_empty() {
                return Ok(Ok(()));
            }
            if !left.moved {
                return Ok(Err(left.behind));
            }
        }
    }

    /// One turn over the outstanding folders. `ended`: every session ended, so a last line with no
    /// newline is whole or cut for good, and is not waited for.
    fn turn(&mut self, w: &StateWriter, ended: bool) -> Result<Left> {
        let mut left = Left::default();
        w.transaction(take_in_launches)?;
        let folders = outstanding(w)?;
        let mut agents: HashMap<String, Option<Box<dyn Agent>>> = HashMap::new();
        let mut budget = self.pass_budget;
        let mut calls: Vec<(usize, UsageCall)> = Vec::new();
        let mut reads: Vec<(usize, String, Cursor)> = Vec::new();
        let mut settle: Vec<usize> = Vec::new();
        for (i, f) in folders.iter().enumerate() {
            let agent = agents
                .entry(f.agent.clone())
                .or_insert_with(|| agents::by_name(&f.agent));
            let files = match agent
                .as_ref()
                .map(|a| a.usage_files(Path::new(&f.worktree)))
            {
                Some(Some(Ok(files))) => files,
                Some(Some(Err(e))) => {
                    // Not listed is not empty: the folder stays outstanding.
                    let at = f.worktree.clone();
                    let line = format!("cannot list the sessions of {at}: {e}");
                    left.unread.push(line.clone());
                    self.say(format!("folder {at}"), || line);
                    continue;
                }
                _ => {
                    let name = f.agent.clone();
                    self.say(format!("agent {name}"), || {
                        format!(
                            "the agent {name} has no usage reader: its sessions are not recorded"
                        )
                    });
                    if f.closed && f.role == "worker" {
                        settle.push(i);
                    }
                    continue;
                }
            };
            let agent = agent.as_ref().expect("an agent with files");
            let mut done = true;
            for path in files {
                let key = path.display().to_string();
                let was = read_of(w, &key)?.unwrap_or_default();
                let meta = match std::fs::metadata(&path) {
                    Ok(m) => m,
                    Err(e) => {
                        let line = format!("cannot read {key}: {e}");
                        left.unread.push(line.clone());
                        self.say(format!("file {key}"), || line);
                        done = false;
                        continue;
                    }
                };
                let size = meta.len();
                let quiet = meta
                    .modified()
                    .ok()
                    .and_then(|m| SystemTime::now().duration_since(m).ok())
                    .is_none_or(|age| age >= self.quiet);
                let mut now_read = was;
                if size < was.offset {
                    // Replaced: read again from the start; the calls are deduplicated by id.
                    now_read = Cursor::default();
                }
                let looked = now_read.seen >= size && now_read.offset <= size;
                // A read of at least the line cap always moves on (a line, or into a skip); with
                // less of the pass's budget left, the file waits for the next pass.
                if now_read.offset < size && !looked && budget >= self.line_cap {
                    let want = self.file_budget.min(budget);
                    match self.read_file(&path, now_read, want) {
                        Ok((next, text, used)) => {
                            budget -= used.min(budget);
                            if next.skipping && !was.skipping {
                                self.say(format!("long {key}"), || {
                                    format!("{key} has a line over the line cap; it is passed over")
                                });
                            }
                            calls.extend(agent.usage_calls(&text).into_iter().map(|c| (i, c)));
                            now_read = next;
                        }
                        Err(e) => {
                            let line = format!("cannot read {key}: {e}");
                            left.unread.push(line.clone());
                            self.say(format!("file {key}"), || line);
                            done = false;
                            continue;
                        }
                    }
                }
                // The last line, with no newline after it, of a file that grows no more: taken as a
                // line. One cut short is no call. It is shorter than the line cap (`read_file`).
                if ended
                    && now_read.seen >= size
                    && now_read.offset < size
                    && budget >= self.line_cap
                {
                    match last_line(&path, now_read.offset, self.line_cap) {
                        Ok(tail) => {
                            budget -= tail.len().min(budget);
                            let text = String::from_utf8_lossy(&tail);
                            calls.extend(agent.usage_calls(&text).into_iter().map(|c| (i, c)));
                            now_read.offset += tail.len() as u64;
                        }
                        Err(e) => {
                            left.unread.push(format!("cannot read {key}: {e}"));
                            done = false;
                            continue;
                        }
                    }
                }
                if now_read.seen < size || (ended && now_read.offset < size) {
                    left.behind.push(format!("{key} was not read to its end"));
                }
                if now_read.offset != was.offset
                    || now_read.skipping != was.skipping
                    || now_read.seen != was.seen
                    || now_read.skipped != was.skipped
                {
                    reads.push((i, key, now_read));
                }
                if now_read.offset != size || now_read.skipping || !quiet {
                    done = false;
                }
            }
            if done && f.closed && f.role == "worker" {
                settle.push(i);
            }
        }
        if calls.is_empty() && reads.is_empty() && settle.is_empty() {
            return Ok(left);
        }
        left.moved = !reads.is_empty();
        w.transaction(|w| {
            let c = w.conn();
            for (i, call) in &calls {
                let f = &folders[*i];
                record(
                    w,
                    Some(f.launch_id),
                    f.task_id.as_deref(),
                    &f.role,
                    std::slice::from_ref(call),
                )?;
            }
            let mut store = c.prepare_cached(
                "INSERT INTO usage_reads (path, worktree, offset, skipping, seen_size, skipped)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(path) DO UPDATE SET offset = excluded.offset,
                   skipping = excluded.skipping, seen_size = excluded.seen_size,
                   skipped = excluded.skipped",
            )?;
            for (i, path, r) in &reads {
                store.execute(params![
                    path,
                    folders[*i].worktree,
                    r.offset as i64,
                    r.skipping,
                    r.seen as i64,
                    r.skipped,
                ])?;
            }
            for i in &settle {
                let f = &folders[*i];
                // Only the launch it was judged for: a launch taken in since keeps it open.
                c.execute(
                    "UPDATE usage_folders SET settled_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                     WHERE worktree = ?1 AND launch_id = ?2 AND settled_at IS NULL",
                    params![f.worktree, f.launch_id],
                )?;
            }
            Ok(())
        })?;
        Ok(left)
    }

    /// Read `path` from `at` for at most `want` bytes: the next state, the whole lines read (as
    /// text), and how many bytes were read.
    fn read_file(
        &self,
        path: &Path,
        at: Cursor,
        want: usize,
    ) -> std::io::Result<(Cursor, String, usize)> {
        let mut file = std::fs::File::open(path)?;
        file.seek(SeekFrom::Start(at.offset))?;
        let mut buf = Vec::new();
        file.take(want as u64).read_to_end(&mut buf)?;
        let used = buf.len();
        let end = at.offset + used as u64;
        let mut next = Cursor { seen: end, ..at };
        let mut start = 0usize;
        if at.skipping {
            match buf.iter().position(|b| *b == b'\n') {
                Some(n) => {
                    start = n + 1;
                    next.skipping = false;
                    next.skipped += 1;
                }
                None => {
                    next.offset = end;
                    return Ok((next, String::new(), used));
                }
            }
        }
        let rest = &buf[start..];
        let whole = rest.iter().rposition(|b| *b == b'\n').map_or(0, |n| n + 1);
        let text = String::from_utf8_lossy(&rest[..whole]).into_owned();
        let tail = rest.len() - whole;
        if tail >= self.line_cap {
            // The start of a line longer than the cap: passed over, chunk by chunk.
            next.offset = end;
            next.skipping = true;
        } else {
            next.offset = at.offset + (start + whole) as u64;
        }
        Ok((next, text, used))
    }
}

/// What `path` holds from `offset` on, at most `cap` bytes.
fn last_line(path: &Path, offset: u64, cap: usize) -> std::io::Result<Vec<u8>> {
    let mut file = std::fs::File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = Vec::new();
    file.take(cap as u64).read_to_end(&mut buf)?;
    Ok(buf)
}

/// The head of the call id of a review round's reader (Issue 2481), before the round's start event.
const ROUND_CALL: &str = "review:";

/// The id under which `call`, of a reader of the round whose start is event `started`, is recorded.
pub fn round_call_id(started: i64, call: &str) -> String {
    format!("{ROUND_CALL}{started}:{call}")
}

/// The start of the round a reader's call id names, `None` for a call of no round.
fn round_of(call_id: &str) -> Option<i64> {
    let (started, _) = call_id.strip_prefix(ROUND_CALL)?.split_once(':')?;
    started.parse().ok()
}

/// Record `calls` in `usage_calls` (Issue 2481: the one upsert of every writer): under `launch`
/// (none: a call of no launched session, such as a review round's reader), `task` (none:
/// overhead) and `role`. A call already recorded by its id keeps, for each count, the larger of
/// the two, a missing count giving way to a reported one. An empty `at` is the time of this
/// record. It writes in the caller's transaction, or in none.
pub fn record(
    w: &StateWriter,
    launch: Option<i64>,
    task: Option<&str>,
    role: &str,
    calls: &[UsageCall],
) -> Result<()> {
    let mut upsert = w.conn().prepare_cached(
        "INSERT INTO usage_calls (call_id, launch_id, task_id, role, model, input, output,
                                  cache_write, cache_read, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9,
                 COALESCE(NULLIF(?10, ''), strftime('%Y-%m-%dT%H:%M:%fZ','now')))
         ON CONFLICT(call_id) DO UPDATE SET
           input = COALESCE(MAX(input, excluded.input), input, excluded.input),
           output = COALESCE(MAX(output, excluded.output), output, excluded.output),
           cache_write = COALESCE(MAX(cache_write, excluded.cache_write), cache_write,
                                  excluded.cache_write),
           cache_read = COALESCE(MAX(cache_read, excluded.cache_read), cache_read,
                                 excluded.cache_read)",
    )?;
    for call in calls {
        upsert.execute(params![
            call.id,
            launch,
            task,
            role,
            call.model,
            call.input,
            call.output,
            call.cache_write,
            call.cache_read,
            call.at,
        ])?;
    }
    Ok(())
}

/// Fold the launches made since the newest one taken in into `usage_folders`: a new folder is
/// outstanding, and a folder launched again is outstanding again with its newest launch.
fn take_in_launches(w: &StateWriter) -> Result<()> {
    let c = w.conn();
    let mut new = c.prepare_cached(
        "SELECT l.id, l.worktree, l.role, r.task_id FROM run_launch l
         LEFT JOIN runs r ON r.id = l.run_id
         WHERE l.id > (SELECT COALESCE(MAX(launch_id), 0) FROM usage_folders)
         ORDER BY l.id",
    )?;
    let launches: Vec<(i64, String, String, Option<String>)> = new
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut fold = c.prepare_cached(
        "INSERT INTO usage_folders (worktree, launch_id, task_id, role) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(worktree) DO UPDATE SET launch_id = excluded.launch_id,
           task_id = excluded.task_id, role = excluded.role, settled_at = NULL",
    )?;
    for (id, worktree, role, task) in launches {
        fold.execute(params![worktree, id, task, role])?;
    }
    Ok(())
}

/// The outstanding folders, those of runs still open first.
fn outstanding(w: &StateWriter) -> Result<Vec<Folder>> {
    let mut q = w.conn().prepare_cached(
        "SELECT f.worktree, f.launch_id, f.task_id, f.role, l.agent,
                COALESCE(r.status IN ('completed', 'abandoned'), 1)
         FROM usage_folders f
         JOIN run_launch l ON l.id = f.launch_id
         LEFT JOIN runs r ON r.task_id = f.task_id
         WHERE f.settled_at IS NULL
         ORDER BY 6, f.worktree",
    )?;
    let rows = q
        .query_map([], |r| {
            Ok(Folder {
                worktree: r.get(0)?,
                launch_id: r.get(1)?,
                task_id: r.get(2)?,
                role: r.get(3)?,
                agent: r.get(4)?,
                closed: r.get::<_, i64>(5)? != 0,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// The kinds a sum names, in the order they are shown.
pub const KINDS: [&str; 4] = ["input", "output", "cache_write", "cache_read"];

/// The key of the person's price table (`config`, the organization's; Issue 2482).
pub const PRICES_KEY: &str = "usage_prices";

/// The price table a `config set usage_prices` value spells, as one line of JSON: an object of
/// models, each an object with a price per million tokens (a number, not negative) for each of
/// the four kinds and no other key. An empty value clears the table. The `Err` is the reason.
pub fn prices_value(text: &str) -> std::result::Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(String::new());
    }
    let v: serde_json::Value = serde_json::from_str(text)
        .map_err(|e| format!("{PRICES_KEY} is JSON: an object of models ({e})"))?;
    let models = v
        .as_object()
        .ok_or_else(|| format!("{PRICES_KEY} is a JSON object of models, not {text}"))?;
    for (model, prices) in models {
        let kinds = prices.as_object().ok_or_else(|| {
            format!("{PRICES_KEY}: model {model:?} is an object with a price for each of {KINDS:?}")
        })?;
        for k in kinds.keys() {
            if !KINDS.contains(&k.as_str()) {
                return Err(format!(
                    "{PRICES_KEY}: model {model:?} has the key {k:?}; the kinds are {KINDS:?}"
                ));
            }
        }
        for k in KINDS {
            match kinds.get(k).and_then(serde_json::Value::as_f64) {
                Some(n) if n.is_finite() && n >= 0.0 => {}
                _ => {
                    return Err(format!(
                        "{PRICES_KEY}: model {model:?} needs {k:?}, a number of 0 or more \
                         (the price per million tokens)"
                    ));
                }
            }
        }
    }
    Ok(v.to_string())
}

/// The price table the person set, `null` when none.
pub fn prices(c: &rusqlite::Connection) -> rusqlite::Result<serde_json::Value> {
    let v = crate::daemon::language::get(c, "", PRICES_KEY)?.unwrap_or_default();
    Ok(serde_json::from_str(&v).unwrap_or(serde_json::Value::Null))
}

/// The calls of one day and model: all of them, and by role (Issue 2789).
#[derive(Default)]
struct DayPart {
    all: Tally,
    by_role: std::collections::BTreeMap<String, Tally>,
}

/// Keyed by `(the day is unknown, the day, model)`, so the unknown day sorts last.
type Days = std::collections::BTreeMap<(bool, Option<String>, String), DayPart>;

/// `usage.days` of the status read: the sums of the recorded calls by the day of their time in the
/// host's local time zone and their model, `{day, model, input, output, cache_write, cache_read,
/// calls, unknown, newest_at, by_role}`, each `by_role` entry the same counts of one role; `day` is
/// null for a time SQLite cannot read.
fn day_rows(days: &Days) -> Vec<serde_json::Value> {
    days.iter()
        .map(|((_, day, model), p)| {
            let mut v = p.all.row(model);
            v["day"] = serde_json::json!(day);
            v["by_role"] = p
                .by_role
                .iter()
                .map(|(role, t)| {
                    let mut row = t.row(model);
                    row["role"] = serde_json::json!(role);
                    row
                })
                .collect();
            v
        })
        .collect()
}

/// The counts of some calls: how many, their sums, how many reported each kind, and the time of
/// the newest one.
#[derive(Default)]
struct Tally {
    calls: i64,
    sums: [i64; 4],
    reported: [i64; 4],
    /// The newest call's time as `julianday` reads it, and in the one form (`STAMP`) that sorts
    /// as its time does; none for a time SQLite cannot read.
    newest: Option<(f64, String)>,
}

impl Tally {
    fn add(&mut self, counts: &[Option<i64>; 4], stamp: Option<&str>, day: Option<f64>) {
        self.calls += 1;
        for (k, n) in counts.iter().enumerate() {
            if let Some(n) = n {
                self.sums[k] += n;
                self.reported[k] += 1;
            }
        }
        if let Some((d, stamp)) = day.zip(stamp)
            && self.newest.as_ref().is_none_or(|(n, _)| d > *n)
        {
            self.newest = Some((d, stamp.to_string()));
        }
    }

    fn unknown(&self) -> [bool; 4] {
        std::array::from_fn(|k| self.reported[k] < self.calls)
    }

    /// The row of these calls: `{model, input, output, cache_write, cache_read, calls, unknown,
    /// newest_at}`.
    fn row(&self, model: &str) -> serde_json::Value {
        serde_json::json!({
            "model": model,
            "input": self.sums[0], "output": self.sums[1],
            "cache_write": self.sums[2], "cache_read": self.sums[3],
            "calls": self.calls, "unknown": kind_names(self.unknown()),
            "newest_at": self.newest.as_ref().map(|(_, at)| at),
        })
    }
}

fn kind_names(set: [bool; 4]) -> Vec<&'static str> {
    KINDS
        .iter()
        .zip(set)
        .filter(|(_, s)| *s)
        .map(|(k, _)| *k)
        .collect()
}

type ByModel = std::collections::BTreeMap<String, Tally>;

fn model_rows(by: &ByModel) -> Vec<serde_json::Value> {
    by.iter().map(|(model, t)| t.row(model)).collect()
}

/// One review round of a task (Issue 2788) and the calls counted to it.
struct Round {
    started: i64,
    /// The start's time, as `julianday` reads it.
    at: f64,
    mode: String,
    round: Option<i64>,
    verdict: Option<String>,
    running: bool,
    /// Whether it started in the period asked (always, for all time).
    in_period: bool,
    /// The worker's calls since the start of the round before, up to this one's.
    worker: ByModel,
    reviewer: ByModel,
}

/// When the `makibad` of the `dispatcher` row started, while it still runs: it recorded no stop
/// and its process is there (a crash records nothing). `None` otherwise.
///
/// A known limit, weighed in Issue 2788's reviews: after a crash with no restart, another process
/// given the same pid makes an unfinished round read running, beside a `makibad` that status shows
/// stopped. A read does not probe the daemon lock (a `makibad` starting at that moment would take
/// the reader for another one), and the heartbeat alone would show a stalled `makibad`'s round as
/// not running. Each fix of the limit drew a worse fault.
fn serving_since(c: &rusqlite::Connection) -> rusqlite::Result<Option<String>> {
    let row: Option<(Option<i64>, Option<String>)> = c
        .query_row(
            "SELECT d.pid, d.started_at FROM dispatcher d
             WHERE d.id = 1 AND NOT EXISTS (
                 SELECT 1 FROM events e WHERE e.kind = 'dispatcher_stopped'
                   AND json_extract(e.payload_json, '$.pid') = d.pid
                   AND e.occurred_at >= d.started_at)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.and_then(|(pid, started)| started.filter(|_| pid.is_some_and(process_is_there))))
}

/// Whether a process of this id exists, another user's too.
fn process_is_there(pid: i64) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // Signal 0 sends nothing: it only says whether the process could be signalled.
    pid > 0
        && (unsafe { libc::kill(pid, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH))
}

/// The review rounds of every task, each task's in the order they started. Two reads of the events
/// of the round kinds, whatever the number of tasks. A round is running while nothing ended it, its
/// run is not closed and the `makibad` that started it still serves: a stop cuts a round off
/// without a record until the task's next one.
fn rounds(c: &rusqlite::Connection, p: &Bounds) -> rusqlite::Result<HashMap<String, Vec<Round>>> {
    rounds_of(c, p, None)
}

/// `rounds` of the tasks `only` names, a JSON list; `None` is every task.
fn rounds_of(
    c: &rusqlite::Connection,
    p: &Bounds,
    only: Option<&str>,
) -> rusqlite::Result<HashMap<String, Vec<Round>>> {
    let serving = serving_since(c)?;
    let mut ends: HashMap<i64, Option<String>> = HashMap::new();
    let mut q = c.prepare(
        "SELECT json_extract(payload_json, '$.started'), json_extract(payload_json, '$.verdict')
         FROM events WHERE kind IN ('codex_round_ended', 'codex_round_unavailable') ORDER BY id",
    )?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let Some(started) = r.get::<_, Option<i64>>(0)? else {
            continue;
        };
        // The round's `codex_round_unavailable` carries no verdict; its end, written after, does.
        let verdict: Option<String> = r.get(1)?;
        let end = ends.entry(started).or_default();
        *end = verdict.or(end.take());
    }
    let mut q = c.prepare(
        "SELECT e.id, json_extract(e.payload_json, '$.task'),
                COALESCE(json_extract(e.payload_json, '$.mode'), 'diff'),
                json_extract(e.payload_json, '$.round'), julianday(e.occurred_at),
                COALESCE(json_extract(e.payload_json, '$.ended_recorded'), 0) = 1
                  AND COALESCE(r.status NOT IN ('completed', 'failed', 'abandoned'), 1)
                  AND COALESCE(julianday(e.occurred_at) >= julianday(?3), 0),
                ?1 IS NULL OR (julianday(e.occurred_at) >= julianday(?1)
                               AND julianday(e.occurred_at) < julianday(?2))
         FROM events e LEFT JOIN runs r ON r.task_id = json_extract(e.payload_json, '$.task')
         WHERE e.kind = 'codex_round_started'
           AND (?4 IS NULL
                OR json_extract(e.payload_json, '$.task') IN (SELECT value FROM json_each(?4)))
         ORDER BY e.id",
    )?;
    let mut tasks: HashMap<String, Vec<Round>> = HashMap::new();
    let mut rows = q.query(params![p.0, p.1, serving, only])?;
    while let Some(r) = rows.next()? {
        let (Some(task), Some(at)) = (r.get::<_, Option<String>>(1)?, r.get(4)?) else {
            continue;
        };
        let started: i64 = r.get(0)?;
        let open: bool = r.get(5)?;
        tasks.entry(task).or_default().push(Round {
            started,
            at,
            mode: r.get(2)?,
            round: r.get(3)?,
            verdict: ends.get(&started).cloned().flatten(),
            running: open && !ends.contains_key(&started),
            in_period: r.get(6)?,
            worker: ByModel::new(),
            reviewer: ByModel::new(),
        });
    }
    Ok(tasks)
}

/// `usage` of `makiba status --json` (Issue 2407): `{tasks: [{task_id, by_role, input, output,
/// cache_write, cache_read, calls, unknown}], overhead: {by_role, input, ..., unknown}}`, each
/// `by_role` entry `{role, model, input, output, cache_write, cache_read, calls, unknown,
/// newest_at}`. A sum adds the counts calls reported; `unknown` names the kinds some summed call
/// did not report. A task with review rounds (Issue 2788) also has `rounds`, each `{mode, round,
/// verdict, running, worker, reviewer}` with rows by model, and `since_rounds`, the worker's rows
/// after the last round's start.
/// `None` when no call is recorded, or the ledger is older than the record (not yet migrated).
pub fn read_json(c: &rusqlite::Connection) -> rusqlite::Result<Option<serde_json::Value>> {
    match read_json_in(c, None) {
        Ok(v) => Ok(v),
        Err(ReadError::Sql(e)) => Err(e),
        Err(ReadError::Period(_)) => unreachable!("no period was asked"),
    }
}

/// A period of usage as asked (Issue 2506): the calls whose time is at or after `from` and before
/// `to`, each a time SQLite reads (such as `2026-12-14T00:00:00Z`). An absent `to` is now, an
/// absent `from` is a week before `to`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PeriodAsk {
    pub from: Option<String>,
    pub to: Option<String>,
}

/// Why `read_json_in` failed: a bound that is no time (the reason), or the ledger.
#[derive(Debug)]
pub enum ReadError {
    Period(String),
    Sql(rusqlite::Error),
}

impl From<rusqlite::Error> for ReadError {
    fn from(e: rusqlite::Error) -> Self {
        ReadError::Sql(e)
    }
}

/// The bounds of a period as the queries bind them, both `None` for all time.
struct Bounds(Option<String>, Option<String>);

const STAMP: &str = "%Y-%m-%dT%H:%M:%fZ";

/// The period asked, as two times in one form (`[from, to)`), or all time.
fn resolve(
    c: &rusqlite::Connection,
    ask: Option<&PeriodAsk>,
) -> std::result::Result<Bounds, ReadError> {
    let Some(ask) = ask else {
        return Ok(Bounds(None, None));
    };
    let bad = |what: &str, v: &Option<String>| {
        ReadError::Period(format!(
            "the {what} of the period is not a time: {:?} (as 2026-12-14T00:00:00Z)",
            v.as_deref().unwrap_or("")
        ))
    };
    let to: Option<String> = c.query_row(
        &format!("SELECT strftime('{STAMP}', COALESCE(?1, 'now'))"),
        [&ask.to],
        |r| r.get(0),
    )?;
    let to = to.ok_or_else(|| bad("end", &ask.to))?;
    let from: Option<String> = c.query_row(
        &format!("SELECT strftime('{STAMP}', COALESCE(?1, datetime(?2, '-7 days')))"),
        params![ask.from, to],
        |r| r.get(0),
    )?;
    let from = from.ok_or_else(|| bad("start", &ask.from))?;
    if from >= to {
        return Err(ReadError::Period(format!(
            "the period starts at {from}, not before its end {to}"
        )));
    }
    Ok(Bounds(Some(from), Some(to)))
}

/// `read_json` of the calls in `period` only (Issue 2506), with `period: {from, to}` in it;
/// `None` is all time and `period` is null. A task whose calls fall on both sides of a bound is
/// split by the calls' times. `task_clauses`, `task_projects` and `landed` keep only the tasks
/// that have a call in the period.
pub fn read_json_in(
    c: &rusqlite::Connection,
    period: Option<&PeriodAsk>,
) -> std::result::Result<Option<serde_json::Value>, ReadError> {
    read_calls(c, period, Of::All)
}

/// Whether this ledger records calls at all: an older one has no table for them.
fn recorded(c: &rusqlite::Connection) -> rusqlite::Result<bool> {
    let has: i64 = c.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'usage_calls'",
        [],
        |r| r.get(0),
    )?;
    Ok(has > 0)
}

/// Every task with a recorded call and the time of its newest one, in the form (`STAMP`) that
/// sorts as its time does; `None` where no call's time can be read (Issue 2832).
pub fn newest_calls(c: &rusqlite::Connection) -> rusqlite::Result<Vec<(String, Option<String>)>> {
    if !recorded(c)? {
        return Ok(Vec::new());
    }
    c.prepare(&format!(
        "SELECT task_id, max(strftime('{STAMP}', at)) FROM usage_calls
         WHERE task_id IS NOT NULL GROUP BY task_id"
    ))?
    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
    .collect()
}

/// `tasks` and `prices` of `read_json` for the tasks `only`, in that order, reading no other task's
/// calls (Issue 2832). Each round also has `started`, the id of the event that started it.
pub fn read_tasks(
    c: &rusqlite::Connection,
    only: &[String],
) -> rusqlite::Result<serde_json::Value> {
    let mut v = match read_calls(c, None, Of::Tasks(only)) {
        Ok(v) => v.unwrap_or_default(),
        Err(ReadError::Sql(e)) => return Err(e),
        Err(ReadError::Period(_)) => unreachable!("no period was asked"),
    };
    // In the order asked, so that a reader needs no id to tell them apart: an id may be masked.
    if let Some(tasks) = v["tasks"].as_array_mut() {
        tasks.sort_by_cached_key(|t| only.iter().position(|o| t["task_id"] == o.as_str()));
    }
    Ok(v)
}

/// `task_clauses`, `task_projects` and `landed` of `read_json`, reading no call (Issue 2832). Each
/// entry of `landed` also has `id`, that of its `pr_merged` event.
pub fn read_landings(c: &rusqlite::Connection) -> rusqlite::Result<serde_json::Value> {
    let (task_clauses, landed) = clause_parts(c, true)?;
    Ok(
        serde_json::json!({"task_clauses": task_clauses, "task_projects": task_projects(c)?,
                              "landed": landed}),
    )
}

/// `tasks` (those of `open` with a recorded call, without their review rounds), `overhead`,
/// `prices` and `tasks_total`, the number of tasks with a recorded call, for the screen's first
/// answer (Issue 2836): it reads no call of another task. `None` where no call is recorded.
pub fn read_first(
    c: &rusqlite::Connection,
    open: &[String],
) -> rusqlite::Result<Option<serde_json::Value>> {
    use serde_json::json;
    if !recorded(c)? {
        return Ok(None);
    }
    let total: i64 = c.query_row("SELECT count(DISTINCT task_id) FROM usage_calls", [], |r| {
        r.get(0)
    })?;
    let read = match read_calls(c, None, Of::First(open)) {
        Ok(v) => v,
        Err(ReadError::Sql(e)) => return Err(e),
        Err(ReadError::Period(_)) => unreachable!("no period was asked"),
    };
    let mut v = match read {
        Some(v) => v,
        None if total == 0 => return Ok(None),
        None => json!({"tasks": [], "overhead": null, "prices": prices(c)?}),
    };
    v["tasks_total"] = json!(total);
    Ok(Some(v))
}

/// Whose calls `read_calls` reads.
#[derive(Clone, Copy)]
enum Of<'a> {
    All,
    /// These tasks', for `read_tasks`.
    Tasks(&'a [String]),
    /// These tasks' and those of no task, for `read_first`, with no review round.
    First(&'a [String]),
}

/// `read_json_in`, or what `read_tasks` and `read_first` say.
fn read_calls(
    c: &rusqlite::Connection,
    period: Option<&PeriodAsk>,
    of: Of,
) -> std::result::Result<Option<serde_json::Value>, ReadError> {
    use serde_json::{Value, json};
    if !recorded(c)? {
        return Ok(None);
    }
    let bounds = resolve(c, period)?;
    let named = match of {
        Of::All => None,
        Of::Tasks(tasks) | Of::First(tasks) => Some(json!(tasks).to_string()),
    };
    let mut by_task = match (of, &named) {
        (Of::First(_), _) => HashMap::new(),
        (_, None) => rounds(c, &bounds)?,
        (_, Some(tasks)) => rounds_of(c, &bounds, Some(tasks))?,
    };
    // One pass over the calls: each is counted to its task's role and model, and, where the task
    // has review rounds, to a round (a reader's by its id, the worker's by its time).
    // With tasks named, the condition stands alone, so that the index of the tasks answers it.
    let whose = match of {
        Of::All => "?3 IS NULL",
        Of::Tasks(_) => "task_id IN (SELECT value FROM json_each(?3))",
        Of::First(_) => "(task_id IN (SELECT value FROM json_each(?3)) OR task_id IS NULL)",
    };
    let mut q = c.prepare(&format!(
        "SELECT task_id, role, model, input, output, cache_write, cache_read,
                strftime('%Y-%m-%dT%H:%M:%fZ', at), julianday(at), call_id,
                date(at, 'localtime')
         FROM usage_calls
         WHERE {whose}
           AND (?1 IS NULL OR (julianday(at) >= julianday(?1) AND julianday(at) < julianday(?2)))",
    ))?;
    // Per task (None: overhead).
    #[derive(Default)]
    struct Part {
        by_role: std::collections::BTreeMap<(String, String), Tally>,
        all: Tally,
        since_rounds: ByModel,
    }
    let mut parts: std::collections::BTreeMap<Option<String>, Part> = Default::default();
    let mut days = Days::new();
    let mut rows = q.query(params![bounds.0, bounds.1, named])?;
    while let Some(r) = rows.next()? {
        let task: Option<String> = r.get(0)?;
        let role: String = r.get(1)?;
        let model: String = r.get(2)?;
        let counts: [Option<i64>; 4] = [r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?];
        let stamp: Option<String> = r.get(7)?;
        let stamp = stamp.as_deref();
        let day: Option<f64> = r.get(8)?;
        let date: Option<String> = r.get(10)?;
        let of_day = days
            .entry((date.is_none(), date, model.clone()))
            .or_default();
        of_day.all.add(&counts, stamp, day);
        of_day
            .by_role
            .entry(role.clone())
            .or_default()
            .add(&counts, stamp, day);
        let rounds = task.as_ref().and_then(|t| by_task.get_mut(t));
        let part = parts.entry(task).or_default();
        if let Some(rounds) = rounds {
            let bucket = match role.as_str() {
                "worker" => {
                    // Before the first round that started after the call, else after the last one.
                    // A call whose time cannot be read is of no interval: only the sums by role
                    // count it.
                    day.map(|d| {
                        let next = rounds.iter_mut().find(|round| round.at > d);
                        next.map_or(&mut part.since_rounds, |round| &mut round.worker)
                    })
                }
                "reviewer" => {
                    let started = round_of(&r.get::<_, String>(9)?);
                    rounds
                        .iter_mut()
                        .find(|round| Some(round.started) == started)
                        .map(|round| &mut round.reviewer)
                }
                _ => None,
            };
            if let Some(bucket) = bucket {
                bucket
                    .entry(model.clone())
                    .or_default()
                    .add(&counts, stamp, day);
            }
        }
        part.all.add(&counts, stamp, day);
        part.by_role
            .entry((role, model))
            .or_default()
            .add(&counts, stamp, day);
    }
    // A period with no call still says so (its week was quiet), where all time has nothing to show.
    if parts.is_empty() && period.is_none() {
        return Ok(None);
    }
    let mut tasks = Vec::new();
    let mut overhead = Value::Null;
    for (task, p) in parts {
        let by_role: Vec<Value> = p
            .by_role
            .iter()
            .map(|((role, model), t)| {
                let mut row = t.row(model);
                row["role"] = json!(role);
                row
            })
            .collect();
        let mut v = json!({
            "by_role": by_role,
            "input": p.all.sums[0], "output": p.all.sums[1],
            "cache_write": p.all.sums[2], "cache_read": p.all.sums[3],
            "calls": p.all.calls,
            "unknown": kind_names(p.all.unknown()),
        });
        let Some(t) = task else {
            overhead = v;
            continue;
        };
        // In a period, a round is listed when it started in it or counts a call of it.
        let listed: Vec<Value> = by_task
            .get(&t)
            .into_iter()
            .flatten()
            .filter(|r| r.in_period || !r.worker.is_empty() || !r.reviewer.is_empty())
            .map(|r| {
                let mut v = json!({"mode": r.mode, "round": r.round, "verdict": r.verdict,
                       "running": r.running, "worker": model_rows(&r.worker),
                       "reviewer": model_rows(&r.reviewer)});
                if named.is_some() {
                    v["started"] = json!(r.started);
                }
                v
            })
            .collect();
        if !listed.is_empty() {
            v["rounds"] = json!(listed);
            v["since_rounds"] = json!(model_rows(&p.since_rounds));
        }
        v["task_id"] = json!(t);
        tasks.push(v);
    }
    match of {
        Of::All => {}
        Of::Tasks(_) => return Ok(Some(json!({"tasks": tasks, "prices": prices(c)?}))),
        Of::First(_) => {
            return Ok(Some(
                json!({"tasks": tasks, "overhead": overhead, "prices": prices(c)?}),
            ));
        }
    }
    // Issue 2482: the person's prices and the calls by day, for the screen's cost.
    // Issue 2483: the clause each task's Issue named at dispatch and the pull requests that landed.
    let (mut task_clauses, mut landed) = clause_parts(c, false)?;
    let mut task_projects = task_projects(c)?;
    if period.is_some() {
        // Only the tasks with a call in the period: the clauses and pull requests of a quiet
        // task are not this period's.
        let here: HashSet<&str> = tasks.iter().filter_map(|t| t["task_id"].as_str()).collect();
        for m in [&mut task_clauses, &mut task_projects] {
            if let Some(o) = m.as_object_mut() {
                o.retain(|k, _| here.contains(k.as_str()));
            }
        }
        landed.retain(|p| p["task_id"].as_str().is_some_and(|t| here.contains(t)));
    }
    Ok(Some(json!({"tasks": tasks, "overhead": overhead,
                   "prices": prices(c)?, "days": day_rows(&days),
                   "period": bounds.0.as_ref().map(|f| json!({"from": f, "to": bounds.1})),
                   "task_clauses": task_clauses, "task_projects": task_projects,
                   "landed": landed})))
}

/// `usage.task_projects` (`{task_id: project slug}`): a goal clause is a clause of one project's
/// ledger, so the screen sums a clause per project (Issue 2483).
fn task_projects(c: &rusqlite::Connection) -> rusqlite::Result<serde_json::Value> {
    let mut m = serde_json::Map::new();
    let mut q =
        c.prepare("SELECT r.task_id, p.slug FROM runs r JOIN projects p ON p.id = r.project_id")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        m.insert(
            r.get::<_, String>(0)?,
            serde_json::json!(r.get::<_, String>(1)?),
        );
    }
    Ok(serde_json::Value::Object(m))
}

/// `usage.task_clauses` (`{task_id: clause}` of each task whose `delegate_sent` records a goal
/// clause) and `usage.landed` (`[{task_id, repo, pr}]`, each merged pull request once per task, oldest
/// first) of the status read (Issue 2483). With `ids`, each of `landed` also names its event's `id`.
fn clause_parts(
    c: &rusqlite::Connection,
    ids: bool,
) -> rusqlite::Result<(serde_json::Value, Vec<serde_json::Value>)> {
    let mut clauses = serde_json::Map::new();
    let mut q = c.prepare(
        "SELECT r.task_id, json_extract(e.payload_json, '$.goal_clause')
         FROM events e JOIN runs r ON r.id = e.run_id
         WHERE e.kind = 'delegate_sent'
           AND json_type(e.payload_json, '$.goal_clause') = 'integer'
         ORDER BY e.id",
    )?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        clauses.insert(
            r.get::<_, String>(0)?,
            serde_json::json!(r.get::<_, i64>(1)?),
        );
    }
    let mut landed = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut q = c.prepare(
        "SELECT coalesce(r.task_id, json_extract(e.payload_json, '$.task_id')),
                json_extract(e.payload_json, '$.repo'), json_extract(e.payload_json, '$.pr'),
                e.id
         FROM events e LEFT JOIN runs r ON r.id = e.run_id
         WHERE e.kind = 'pr_merged' ORDER BY e.id",
    )?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let (task, repo, pr): (Option<String>, Option<String>, Option<i64>) =
            (r.get(0)?, r.get(1)?, r.get(2)?);
        let (Some(task), Some(repo), Some(pr)) = (task, repo, pr) else {
            continue;
        };
        // Once per task: a pull request several runs merged under belongs to each of their clauses.
        if seen.insert((repo.to_lowercase(), pr, task.clone())) {
            let mut landing = serde_json::json!({"task_id": task, "repo": repo, "pr": pr});
            if ids {
                landing["id"] = serde_json::json!(r.get::<_, i64>(3)?);
            }
            landed.push(landing);
        }
    }
    Ok((serde_json::Value::Object(clauses), landed))
}

fn read_of(w: &StateWriter, path: &str) -> Result<Option<Cursor>> {
    Ok(w.conn()
        .prepare_cached(
            "SELECT offset, skipping, seen_size, skipped FROM usage_reads WHERE path = ?1",
        )?
        .query_row([path], |r| {
            Ok(Cursor {
                offset: r.get::<_, i64>(0)? as u64,
                skipping: r.get::<_, i64>(1)? != 0,
                seen: r.get::<_, i64>(2)? as u64,
                skipped: r.get(3)?,
            })
        })
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue 2407, diff review round 1: with the budget per file equal to the line cap (as the
    /// defaults were), a line longer than the cap must still move the read on.
    #[test]
    fn a_read_as_long_as_the_line_cap_moves_on_past_an_over_long_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.jsonl");
        std::fs::write(&path, format!("{}\nnext\n", "x".repeat(40))).unwrap();
        let mut pass = Pass::new();
        (pass.line_cap, pass.file_budget) = (10, 10);
        let mut at = Cursor::default();
        for _ in 0..10 {
            let (next, _, _) = pass.read_file(&path, at, pass.file_budget).unwrap();
            at = next;
        }
        assert_eq!(at.offset, 46, "every byte is passed: {}", at.offset);
        assert_eq!(at.skipped, 1);
        assert!(!at.skipping);
    }

    /// Issue 2407, diff review round 1: a folder whose files cannot be listed is not taken for an
    /// empty one: a closed worker's folder does not settle, and settles once it can be read.
    #[test]
    fn a_folder_that_cannot_be_listed_does_not_settle() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        let folder = dir.path().join("w1");
        let usage = folder.join(".fake-usage");
        std::fs::create_dir_all(&usage).unwrap();
        std::fs::write(usage.join("s.jsonl"), "").unwrap();
        w.conn()
            .execute_batch(&format!(
                "INSERT INTO projects (id, slug, display_name) VALUES (1, 'p', 'p');
                 INSERT INTO runs (id, task_id, project_id, pattern, title, status)
                 VALUES (1, 't1', 1, 'B', 't1', 'completed');
                 INSERT INTO run_launch (run_id, role, spawn_id, agent, brief, worktree, stage)
                 VALUES (1, 'worker', 's1', 'fake', 'b', '{}', 'verified');",
                folder.display()
            ))
            .unwrap();
        let settled = || -> bool {
            w.conn()
                .query_row(
                    "SELECT settled_at IS NOT NULL FROM usage_folders",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
        };
        std::fs::set_permissions(&usage, std::fs::Permissions::from_mode(0o000)).unwrap();
        let listed = std::fs::read_dir(&usage).is_ok();
        let mut pass = Pass::new().every_zero();
        pass.run(&w).unwrap();
        let before = settled();
        std::fs::set_permissions(&usage, std::fs::Permissions::from_mode(0o755)).unwrap();
        if listed {
            // Run as a user the mode does not stop (root): nothing to show here.
            return;
        }
        assert!(!before, "settled while its files could not be listed");
        pass.run(&w).unwrap();
        assert!(settled());
    }

    /// Issue 2506, diff review round 1: a period read keeps the clause and landed pull requests of
    /// the tasks with a call in it only; an empty period still says so.
    #[test]
    fn a_period_read_keeps_the_clauses_of_tasks_with_calls_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.conn()
            .execute_batch(
                "INSERT INTO projects (id, slug, display_name) VALUES (1, 'p', 'p');
                 INSERT INTO runs (id, task_id, project_id, pattern, title, status)
                 VALUES (1, 'old', 1, 'B', 't', 'completed'), (2, 'new', 1, 'B', 't', 'completed');
                 INSERT INTO events (kind, actor, run_id, payload_json) VALUES
                   ('delegate_sent', 'makibad', 1, '{\"goal_clause\":5}'),
                   ('delegate_sent', 'makibad', 2, '{\"goal_clause\":6}'),
                   ('pr_merged', 'makibad', 1, '{\"repo\":\"o/p\",\"pr\":1,\"task_id\":\"old\"}'),
                   ('pr_merged', 'makibad', 2, '{\"repo\":\"o/p\",\"pr\":2,\"task_id\":\"new\"}');
                 INSERT INTO usage_calls (call_id, task_id, role, model, input, output,
                                          cache_write, cache_read, at) VALUES
                   ('a', 'old', 'worker', 'm', 1, 1, 1, 1, '2026-12-01T00:00:00.000Z'),
                   ('b', 'new', 'worker', 'm', 1, 1, 1, 1, '2026-12-18T00:00:00.000Z');",
            )
            .unwrap();
        let ask = |from: &str, to: &str| PeriodAsk {
            from: Some(from.into()),
            to: Some(to.into()),
        };
        let u = read_json_in(
            w.conn(),
            Some(&ask("2026-12-14T00:00:00Z", "2026-12-21T00:00:00Z")),
        )
        .unwrap()
        .unwrap();
        assert_eq!(u["task_clauses"], serde_json::json!({"new": 6}), "{u}");
        assert_eq!(u["task_projects"], serde_json::json!({"new": "p"}), "{u}");
        assert_eq!(u["landed"].as_array().unwrap().len(), 1, "{u}");
        let empty = read_json_in(
            w.conn(),
            Some(&ask("2026-11-01T00:00:00Z", "2026-11-08T00:00:00Z")),
        )
        .unwrap()
        .unwrap();
        assert_eq!(empty["tasks"], serde_json::json!([]), "{empty}");
        assert_eq!(empty["task_clauses"], serde_json::json!({}), "{empty}");
        assert_eq!(empty["landed"], serde_json::json!([]), "{empty}");
        let all = read_json_in(w.conn(), None).unwrap().unwrap();
        assert_eq!(all["task_clauses"].as_object().unwrap().len(), 2, "{all}");
    }

    /// Issue 2788, diff review round 1: a round with no end is running only while the `makibad`
    /// that started it serves: not after its recorded stop, nor once its process is gone.
    #[test]
    fn a_round_of_a_makibad_that_no_longer_serves_is_not_running() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        let me = std::process::id();
        w.conn()
            .execute_batch(&format!(
                "INSERT INTO dispatcher (id, pid, started_at, subscribed)
                 VALUES (1, {me}, '2026-12-01T08:00:00.000Z', 1);
                 INSERT INTO events (kind, actor, occurred_at, payload_json) VALUES
                   ('codex_round_started', 'makibad', '2026-12-01T09:00:00.000Z',
                    '{{\"task\":\"t\",\"mode\":\"diff\",\"round\":1,\"ended_recorded\":true}}');"
            ))
            .unwrap();
        let running = || rounds(w.conn(), &Bounds(None, None)).unwrap()["t"][0].running;
        assert!(running());
        // A worker's call of no readable time is in no interval.
        w.conn()
            .execute_batch(
                "INSERT INTO usage_calls (call_id, task_id, role, model, at) VALUES
                   ('u', 't', 'worker', 'm', 'no time');",
            )
            .unwrap();
        let u = read_json(w.conn()).unwrap().unwrap();
        assert_eq!(u["tasks"][0]["calls"], 1, "{u}");
        assert_eq!(u["tasks"][0]["since_rounds"], serde_json::json!([]), "{u}");
        let mut gone = std::process::Command::new("true").spawn().unwrap();
        let dead = gone.id();
        gone.wait().unwrap();
        let pid = |p: u32| {
            w.conn()
                .execute("UPDATE dispatcher SET pid = ?1", [p])
                .unwrap();
        };
        pid(dead);
        assert!(!running(), "its process is gone");
        pid(me);
        w.conn()
            .execute(
                "INSERT INTO events (kind, actor, occurred_at, payload_json) VALUES
                   ('dispatcher_stopped', 'makibad', '2026-12-01T10:00:00.000Z',
                    json_object('pid', ?1))",
                [me],
            )
            .unwrap();
        assert!(!running(), "it recorded its stop");
    }

    /// Issue 2788, diff review round 1: the newest call is the newest time, in one form, however
    /// the times were written.
    #[test]
    fn the_newest_call_is_chosen_by_its_time_and_said_in_one_form() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.conn()
            .execute_batch(
                "INSERT INTO usage_calls (call_id, task_id, role, model, at) VALUES
                   ('a', 't', 'worker', 'm', '2026-12-18T10:00:00.500Z'),
                   ('b', 't', 'worker', 'm', '2026-12-18T10:00:00Z'),
                   ('c', 't', 'worker', 'm', 'no time');",
            )
            .unwrap();
        let u = read_json(w.conn()).unwrap().unwrap();
        let newest = "2026-12-18T10:00:00.500Z";
        assert_eq!(u["tasks"][0]["by_role"][0]["newest_at"], newest, "{u}");
        let day = u["days"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| !d["day"].is_null())
            .unwrap();
        assert_eq!(day["newest_at"], newest, "{u}");
    }

    /// The defaults read past a line of the cap's length in one read.
    #[test]
    fn the_default_budget_per_file_is_above_the_line_cap() {
        let pass = Pass::new();
        assert!(pass.file_budget > pass.line_cap);
    }
}
