//! `makiba move out <file>` and `makiba move in <file>` (Issue 2614): the history in `state.db`
//! goes with the person to another machine (docs/moving-to-another-machine.md). Both run locally,
//! from the person's login shell, with no `makibad`.
//!
//! What is counted (`makiba metrics`, `makiba holder-cost`, the tokens per task) is counted from
//! events, pending entries and model calls by id, never by a path. So nothing recorded is
//! rewritten: the folders of the old machine stay in the ledger as history. Only what a new
//! `makibad` would act on is closed, and only in the copy (`close`).
//!
//! - `move out` opens the ledger read-only and never writes to it. It takes one snapshot
//!   (`VACUUM INTO`, what is still in the WAL included) into `<file>.partial`, works on that, and
//!   gives it its name once it is whole. It refuses while a run or a range is open, while `makibad`
//!   runs, and unless the base is shown to be stopped: a live agent could read the copy, which no
//!   deny rule names, and its session would write tokens after the last read of them.
//! - `move in` never writes over a ledger and never merges two. It works on `state.db.moving`,
//!   a name nothing else opens, and links it to `state.db` once it is checked.
//! - The locks: a move holds `makibad.lock`, so no `makibad` starts, and `move.lock` alone. The
//!   local verbs that write the ledger with no `makibad` (`up`, `down`, `approval-key`) hold
//!   `move.lock` shared until they end (`hold_shared`).
//!
//! The one record: the event `ledger_moved`, the last one of a moved ledger, with counts only.
//! `move in` compares them; the curator finds its last account by it (`daemon/curator.rs`).

use crate::daemon::usage::Pass;
use crate::daemon::{self, call};
use crate::db::writer::{StateWriter, write_event};
use crate::spec::{AGENT_PERSON, ErrorKind};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Mutex;
use std::time::Duration;

/// The event `move out` writes in the copy.
pub const MOVED: &str = "ledger_moved";
/// The lock file of a move, in the state folder.
pub const LOCK: &str = "move.lock";
/// The name `move in` works under, in the state folder.
pub const MOVING: &str = "state.db.moving";
/// Why a launch under way was failed in the copy.
const REASON: &str = "the history was moved to another machine";
/// What stops everything `move out` needs stopped.
const STOP: &str = "makiba down --secretary --stop-base";
/// What SQLite keeps beside a database.
const SIDES: [&str; 3] = ["-wal", "-shm", "-journal"];

pub type Failure = (ErrorKind, String);

fn internal(e: impl std::fmt::Display) -> Failure {
    (ErrorKind::Internal, e.to_string())
}

fn conflict(m: impl Into<String>) -> Failure {
    (ErrorKind::Conflict, m.into())
}

fn cannot<E: std::fmt::Display>(what: String) -> impl FnOnce(E) -> Failure {
    move |e| (ErrorKind::Unavailable, format!("cannot {what}: {e}"))
}

/// `path` with `suffix` after its last part.
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(suffix);
    p.into()
}

fn there(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn lock_file(path: &Path) -> Result<File, Failure> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(cannot(format!("open {}", path.display())))
}

/// The shared side of `move.lock`, held for the rest of the process.
static HELD: Mutex<BTreeMap<PathBuf, File>> = Mutex::new(BTreeMap::new());

/// Hold `move.lock` of the state folder `dir` shared until this process ends, or refuse because a
/// move runs. A state folder that is not there has no ledger to move or write.
pub(crate) fn hold_shared(dir: &Path) -> Result<(), Failure> {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    if held.contains_key(dir) || !dir.is_dir() {
        return Ok(());
    }
    let file = lock_file(&dir.join(LOCK))?;
    match file.try_lock_shared() {
        Ok(()) => {
            held.insert(dir.to_path_buf(), file);
            Ok(())
        }
        Err(TryLockError::WouldBlock) => Err(conflict(format!(
            "a `makiba move` runs on {}; nothing was done. Wait for it to end, then run this again",
            dir.display()
        ))),
        Err(TryLockError::Error(e)) => Err(internal(format!("cannot lock {LOCK}: {e}"))),
    }
}

/// Both locks of a move: no `makibad` runs or starts, and no local verb writes the ledger.
fn hold_alone(dir: &Path) -> Result<[File; 2], Failure> {
    let take = |name: &str, busy: String| {
        let file = lock_file(&dir.join(name))?;
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(TryLockError::WouldBlock) => Err(conflict(busy)),
            Err(TryLockError::Error(e)) => Err(internal(format!("cannot lock {name}: {e}"))),
        }
    };
    Ok([
        take(
            LOCK,
            "another makiba command (up, down, approval-key or move) runs on this ledger; wait for \
             it to end, then run this again"
                .into(),
        )?,
        take(
            "makibad.lock",
            format!("makibad runs; stop it with `{STOP}`, then run this again"),
        )?,
    ])
}

fn read_only(path: &Path) -> Result<Connection, Failure> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|c| c.busy_timeout(Duration::from_secs(5)).map(|()| c))
        .map_err(cannot(format!("open {}", path.display())))
}

fn schema(c: &Connection) -> rusqlite::Result<i64> {
    c.query_row("SELECT max(version) FROM schema_migrations", [], |r| {
        r.get(0)
    })
}

/// The runs and ranges still open, each with what ends it; none is what a move needs.
fn open_work(c: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut out: Vec<String> = c
        .prepare(
            "SELECT task_id, status FROM runs WHERE status NOT IN ('completed', 'abandoned')
             ORDER BY id",
        )?
        .query_map([], |r| {
            Ok(format!(
                "the run of {} is {}: land it or close it",
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?
            ))
        })?
        .collect::<Result<_, _>>()?;
    let ranges: Vec<i64> = c
        .prepare("SELECT id FROM ranges WHERE status = 'active' ORDER BY id")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    out.extend(
        ranges
            .iter()
            .map(|id| format!("range {id} is active: makiba range pause {id}")),
    );
    Ok(out)
}

fn refuse_open(found: Vec<String>) -> Result<(), Failure> {
    if found.is_empty() {
        return Ok(());
    }
    Err(conflict(format!(
        "the history cannot be moved yet, and nothing was written:\n  {}",
        found.join("\n  ")
    )))
}

/// `file` with its folder resolved; its folder must be there.
fn placed(file: &Path) -> Result<PathBuf, Failure> {
    let name = file.file_name().ok_or_else(|| {
        (
            ErrorKind::Usage,
            format!("{} names no file", file.display()),
        )
    })?;
    let folder = file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(std::fs::canonicalize(folder)
        .map_err(cannot(format!("find the folder {}", folder.display())))?
        .join(name))
}

/// The first look of `move out`: everything that stands in the way, said at once, also while
/// `makibad` runs. `take_out` looks again at the copy itself.
pub fn look(dir: &Path, file: &Path) -> Result<(), Failure> {
    let ledger = dir.join("state.db");
    if !there(&ledger) {
        return Err((
            ErrorKind::NotFound,
            format!("there is no ledger at {}", ledger.display()),
        ));
    }
    let file = placed(file)?;
    let c = read_only(&ledger)?;
    let version = schema(&c).map_err(internal)?;
    if version > crate::db::SCHEMA_VERSION {
        return Err(conflict(format!(
            "the ledger has schema {version}, newer than this makiba's {}: use the makiba that \
             wrote it",
            crate::db::SCHEMA_VERSION
        )));
    }
    let mut found = Vec::new();
    // An older schema may lack a table: the copy is brought to this one before it is asked.
    if version == crate::db::SCHEMA_VERSION {
        found = open_work(&c).map_err(internal)?;
    }
    for p in [file.clone(), beside(&file, ".partial")] {
        if there(&p) {
            found.push(format!(
                "{} is there already: name another file, or remove it",
                p.display()
            ));
        }
    }
    if let Err(e) = call::outside_agent_places(&c, &file, dir) {
        found.push(e);
    }
    refuse_open(found)
}

/// The base must be shown to be stopped, for the session this shell names and for the one the last
/// `makibad` used: only "nothing listens" or "no socket" says so, as in `makiba up`. With the
/// stand-in base (`MAKIBA_BASE=stub`) nothing is asked.
fn base_stopped(c: &Connection) -> Result<(), Failure> {
    if std::env::var("MAKIBA_BASE").as_deref() == Ok("stub") {
        return Ok(());
    }
    let started: Option<String> = c
        .query_row(
            "SELECT payload_json FROM events WHERE kind = 'dispatcher_started'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    let last = started
        .and_then(|p| serde_json::from_str::<Value>(&p).ok())
        .and_then(|p| p["base_session"].as_str().map(String::from));
    let mut sessions = vec![daemon::base_session()];
    sessions.extend(last.filter(|s| *s != sessions[0]));
    for session in sessions {
        let why = match crate::transport::connect(&crate::base::session_socket(&session)) {
            Ok(_) => "it answers".to_string(),
            Err(e) if crate::up::stopped_session(e.kind()) => continue,
            Err(e) => format!("it cannot be told: {e}"),
        };
        return Err(conflict(format!(
            "the base's session {session} is not shown to be stopped ({why}), so an agent may \
             still run; stop it with `{STOP}`, then run this again"
        )));
    }
    Ok(())
}

/// The counts both sides of a move compare; the events are those before the event `before`.
fn counts(c: &Connection, before: i64) -> rusqlite::Result<Value> {
    let one = |sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0));
    Ok(json!({
        "events": c.query_row("SELECT count(*) FROM events WHERE id < ?1", [before], |r| {
            r.get::<_, i64>(0)
        })?,
        "runs": one("SELECT count(*) FROM runs")?,
        "launches": one("SELECT count(*) FROM run_launch")?,
        "pending": one("SELECT count(*) FROM pending")?,
        "usage_calls": one("SELECT count(*) FROM usage_calls")?,
        "input": one("SELECT COALESCE(sum(input), 0) FROM usage_calls")?,
        "output": one("SELECT COALESCE(sum(output), 0) FROM usage_calls")?,
        "cache_write": one("SELECT COALESCE(sum(cache_write), 0) FROM usage_calls")?,
        "cache_read": one("SELECT COALESCE(sum(cache_read), 0) FROM usage_calls")?,
    }))
}

/// Close in the copy what a new `makibad` would act on, and write the event of the move. The
/// pending entries stay as they are: `makiba metrics` reads what a stop was answered from them.
fn close(w: &StateWriter) -> crate::db::Result<Value> {
    const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ','now')";
    w.transaction(|w| {
        let c = w.conn();
        let result = json!({"ok": false, "error": {
            "kind": ErrorKind::Conflict.as_str(), "message": REASON, "hint": ""}});
        c.execute(
            &format!(
                "UPDATE commands SET status = 'failed', result_json = ?1, error_kind = ?2,
                   finished_at = {NOW} WHERE status = 'accepted'"
            ),
            params![result.to_string(), ErrorKind::Conflict.as_str()],
        )?;
        c.execute(
            "UPDATE run_launch SET stage = 'failed', failed_reason = ?1
             WHERE stage NOT IN ('verified', 'failed')",
            [REASON],
        )?;
        c.execute(
            &format!("UPDATE agents SET revoked_at = {NOW} WHERE revoked_at IS NULL"),
            [],
        )?;
        c.execute(
            &format!("UPDATE usage_folders SET settled_at = {NOW} WHERE settled_at IS NULL"),
            [],
        )?;
        let counted = counts(c, i64::MAX)?;
        write_event(w, MOVED, AGENT_PERSON, None, &json!({"counts": counted}))?;
        Ok(counted)
    })
}

/// `integrity_check` and `foreign_key_check` find nothing.
fn whole(c: &Connection) -> Result<(), String> {
    let first: String = c
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if first != "ok" {
        return Err(first);
    }
    let broken = c
        .prepare("PRAGMA foreign_key_check")
        .and_then(|mut q| q.exists([]))
        .map_err(|e| e.to_string())?;
    if broken {
        return Err("a row refers to one that is not there".into());
    }
    Ok(())
}

/// A file being made: removed with its side files when it goes out of scope, whatever happened.
struct Partial(PathBuf);

impl Partial {
    /// Made new, readable by this user only.
    fn create(path: PathBuf) -> Result<(Partial, File), Failure> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(cannot(format!("make {}", path.display())))?;
        Ok((Partial(path), file))
    }

    /// Give the finished file the name `to`, replacing nothing, so that it stays after a power
    /// loss: its bytes are synced before it has the name, the folder after. A sync that fails is a
    /// failure, and takes the name back.
    fn publish(self, to: &Path) -> Result<(), Failure> {
        for side in SIDES.map(|s| beside(&self.0, s)) {
            if there(&side) {
                return Err(internal(format!("{} is still there", side.display())));
            }
        }
        File::open(&self.0)
            .and_then(|f| f.sync_all())
            .map_err(cannot(format!("sync {}", self.0.display())))?;
        std::fs::hard_link(&self.0, to).map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => {
                conflict(format!("{} is there already: left as it is", to.display()))
            }
            _ => (
                ErrorKind::Unavailable,
                format!(
                    "cannot link {}: {e}; a disk without hard links, as some USB sticks are, \
                     cannot take it: use a folder on this machine's own disk",
                    to.display()
                ),
            ),
        })?;
        let folder = to.parent().unwrap_or(Path::new("."));
        std::fs::remove_file(&self.0)
            .and_then(|()| File::open(folder)?.sync_all())
            .map_err(|e| {
                let _ = std::fs::remove_file(to);
                cannot(format!("finish {}", to.display()))(e)
            })
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        for p in SIDES.iter().map(|s| beside(&self.0, s)) {
            let _ = std::fs::remove_file(p);
        }
        let _ = std::fs::remove_file(&self.0);
    }
}

/// `move out` past its first look: the copy of the ledger of `dir` at `file`, and its counts.
/// `pass` reads the sessions' files (a test gives one with smaller budgets).
///
/// It does not ask whether an agent may write `file`: `makiba move out` does, by `take_out_where`.
pub fn take_out(dir: &Path, file: &Path, pass: Pass) -> Result<Value, Failure> {
    take_out_where(dir, file, pass, |_, _| Ok(()))
}

/// `take_out`, with `may` asked about the resolved `file` once both locks are held, so that what
/// the first look found may have changed since.
fn take_out_where(
    dir: &Path,
    file: &Path,
    mut pass: Pass,
    may: impl Fn(&Connection, &Path) -> Result<(), String>,
) -> Result<Value, Failure> {
    let file = placed(file)?;
    let _locks = hold_alone(dir)?;
    let old = read_only(&dir.join("state.db"))?;
    may(&old, &file).map_err(conflict)?;
    base_stopped(&old)?;
    let (partial, made) = Partial::create(beside(&file, ".partial"))?;
    drop(made);
    let name = partial.0.to_str().ok_or_else(|| {
        (
            ErrorKind::Usage,
            format!("{} is not UTF-8 text", file.display()),
        )
    })?;
    old.execute("VACUUM INTO ?1", [name])
        .map_err(cannot(format!("copy the ledger to {name}")))?;
    drop(old);
    let w = StateWriter::open(&partial.0).map_err(internal)?;
    refuse_open(open_work(w.conn()).map_err(internal)?)?;
    pass.catch_up(&w).map_err(internal)?.map_err(|unread| {
        (
            ErrorKind::Unavailable,
            format!(
                "the tokens of these sessions cannot be read, and the new machine cannot read \
                 them later; nothing was written:\n  {}",
                unread.join("\n  ")
            ),
        )
    })?;
    let counted = close(&w).map_err(internal)?;
    whole(w.conn()).map_err(|e| internal(format!("the copy is not whole: {e}")))?;
    // Out of the WAL, so that the one file is all of it.
    let mode: String = w
        .conn()
        .query_row("PRAGMA journal_mode = DELETE", [], |r| r.get(0))
        .map_err(internal)?;
    if mode != "delete" {
        return Err(internal(format!("the copy stays in journal mode {mode}")));
    }
    drop(w);
    partial.publish(&file)?;
    Ok(counted)
}

/// `move out` past its first look, as the command runs it.
fn take_out_checked(dir: &Path, file: &Path) -> Result<Value, Failure> {
    take_out_where(dir, file, Pass::new(), |c, file| {
        call::outside_agent_places(c, file, dir)
    })
}

/// Refuse a state folder that holds a ledger, or what SQLite keeps beside one.
fn no_ledger(dir: &Path) -> Result<(), Failure> {
    let ledger = dir.join("state.db");
    let found = std::iter::once(ledger.clone())
        .chain(SIDES.map(|s| beside(&ledger, s)))
        .find(|p| there(p));
    let Some(found) = found else {
        return Ok(());
    };
    Err(conflict(format!(
        "{} is there already: a ledger is never written over, and two are never merged; nothing was \
         done. If it holds nothing you need, stop makiba with `{STOP}`, move the folder {} aside, \
         and run this again",
        found.display(),
        dir.display()
    )))
}

/// A `move in` ended between its link and the removal left the ledger a second name: take that
/// name away, under the locks, so never from a `move in` that still runs.
fn drop_second_name(dir: &Path) {
    let moving = dir.join(MOVING);
    if !there(&moving) {
        return;
    }
    let Ok(_locks) = hold_alone(dir) else {
        return;
    };
    let id = |p: &Path| {
        std::fs::symlink_metadata(p)
            .ok()
            .map(|m| (m.dev(), m.ino()))
    };
    if id(&moving).is_some() && id(&moving) == id(&dir.join("state.db")) {
        let _ = std::fs::remove_file(&moving);
    }
}

/// The checks of a file handed to `move in`, on a read-only connection to the copy of it: its
/// counts, or why it is not one `move out` made.
fn checked(copy: &Path) -> Result<Value, String> {
    let c = read_only(copy).map_err(|(_, e)| e)?;
    let text = |e: rusqlite::Error| e.to_string();
    let mode: String = c
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .map_err(text)?;
    if mode != "delete" {
        return Err(format!("it was opened since it was made (journal {mode})"));
    }
    whole(&c)?;
    let version = schema(&c).map_err(text)?;
    if version > crate::db::SCHEMA_VERSION {
        return Err(format!(
            "it has schema {version}, newer than this makiba's {}: update makiba on this machine",
            crate::db::SCHEMA_VERSION
        ));
    }
    let (id, kind, payload): (i64, String, Option<String>) = c
        .query_row(
            "SELECT id, kind, payload_json FROM events ORDER BY id DESC LIMIT 1",
            [],
            |r| r.try_into(),
        )
        .map_err(text)?;
    if kind != MOVED {
        return Err("its last event is not the move: `makiba move out` did not make it, or it was used since".into());
    }
    if !open_work(&c).map_err(text)?.is_empty() {
        return Err("a run or a range in it is open".into());
    }
    let said = payload
        .and_then(|p| serde_json::from_str::<Value>(&p).ok())
        .map(|p| p["counts"].clone())
        .unwrap_or_default();
    let found = counts(&c, id).map_err(text)?;
    if said != found {
        return Err("its counts are not those `makiba move out` wrote".into());
    }
    Ok(found)
}

/// `move in`: the ledger of `file` becomes the one of the state folder `dir`; its counts.
pub fn take_in(dir: &Path, file: &Path) -> Result<Value, Failure> {
    no_ledger(dir).inspect_err(|_| drop_second_name(dir))?;
    let mut from = File::open(file).map_err(cannot(format!("open {}", file.display())))?;
    std::fs::create_dir_all(dir).map_err(cannot(format!("make {}", dir.display())))?;
    let _locks = hold_alone(dir)?;
    no_ledger(dir)?;
    // One left by a move cut short is nothing's: this one makes it again.
    let moving = dir.join(MOVING);
    drop(Partial(moving.clone()));
    let (partial, mut to) = Partial::create(moving)?;
    std::io::copy(&mut from, &mut to).map_err(cannot(format!("copy {}", file.display())))?;
    drop(to);
    let counted = checked(&partial.0).map_err(|e| {
        conflict(format!(
            "{} cannot be taken: {e}; nothing was put in place",
            file.display()
        ))
    })?;
    partial.publish(&dir.join("state.db"))?;
    Ok(counted)
}

/// The settings in force whose value names an absolute path, by project and key, never by value.
fn absolute_settings(c: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut newest: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut q = c.prepare(
        "SELECT payload_json FROM events WHERE kind = 'config_set'
           AND payload_json IS NOT NULL ORDER BY id",
    )?;
    for p in q.query_map([], |r| r.get::<_, String>(0))? {
        let p: Value = serde_json::from_str(&p?).unwrap_or_default();
        let text = |k: &str| p[k].as_str().unwrap_or_default().to_string();
        newest.insert((text("project"), text("key")), text("value"));
    }
    let absolute = |v: &str| {
        v.split(|c: char| c.is_whitespace() || "\"'=,:;[](){}".contains(c))
            .any(|w| w.len() > 1 && w.starts_with('/') && !w.starts_with("//"))
    };
    Ok(newest
        .into_iter()
        .filter(|(_, v)| absolute(v))
        .map(|((project, key), _)| match project.as_str() {
            "" => key,
            p => format!("{key} (project {p})"),
        })
        .collect())
}

/// The lines both halves print, so that the person can hold them side by side.
fn said(ledger: &Path, counted: &Value) -> Result<String, Failure> {
    let c = read_only(ledger)?;
    let newest: Option<String> = c
        .query_row(
            "SELECT max(occurred_at) FROM events WHERE kind <> 'ledger_moved'",
            [],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let n = |k: &str| counted[k].as_i64().unwrap_or(0);
    let mut out = format!(
        "events: {}, the newest at {}\nruns: {}\nlaunches: {}\npending entries: {}\n\
         model calls: {}\ntokens: input {}, output {}, cache write {}, cache read {}\n",
        n("events"),
        newest.as_deref().unwrap_or("-"),
        n("runs"),
        n("launches"),
        n("pending"),
        n("usage_calls"),
        n("input"),
        n("output"),
        n("cache_write"),
        n("cache_read"),
    );
    let settings = absolute_settings(&c).map_err(internal)?;
    if !settings.is_empty() {
        out.push_str(&format!(
            "settings that name an absolute path, to look at on the new machine: {}\n",
            settings.join(", ")
        ));
    }
    Ok(out)
}

/// The folder the secretary's memory is read from under the state folder `dir`: its name is made
/// from the path of the secretary's folder, so it is another one on another machine.
fn memory_folder(dir: &Path) -> Option<PathBuf> {
    let agent = std::env::var(daemon::door::LAUNCH_AGENT_ENV)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "claude_code".into());
    crate::agents::by_name(&agent)?
        .memory_dir(dir, &dir.join("secretary"))
        .ok()
}

fn run(action: &str, file: &Path) -> Result<String, Failure> {
    if let Some(v) = crate::up::agent_variable() {
        return Err((
            ErrorKind::Denied,
            crate::up::agent_refusal(
                "makiba move",
                format!("{v} is set: run `makiba move` from the person's login shell"),
            ),
        ));
    }
    let dir = daemon::state_dir();
    if let Some(m) = daemon::state_dir_refusal(&dir) {
        return Err((ErrorKind::Denied, m));
    }
    if action == "out" {
        look(&dir, file)?;
        let counted = take_out_checked(&dir, file)?;
        return Ok(format!(
            "{}moved out: {}\nIt holds every message of this organization: keep it private, and \
             delete it here before `makiba up` runs again.\nNext, on the new machine: makiba move in <file>\n",
            said(file, &counted)?,
            file.display()
        ));
    }
    let counted = take_in(&dir, file)?;
    let ledger = dir.join("state.db");
    let mut out = format!(
        "{}moved in: {}\n",
        said(&ledger, &counted)?,
        ledger.display()
    );
    if let Some(memory) = memory_folder(&dir) {
        out.push_str(&format!(
            "the secretary's memory is read from: {}\n",
            memory.display()
        ));
    }
    out.push_str(
        "Next, before `makiba up`: compare the numbers with the old machine, then delete the file \
         moved in (docs/moving-to-another-machine.md).\n",
    );
    Ok(out)
}

/// `makiba move out|in <file>`.
pub fn main(action: &str, file: &Path) -> ExitCode {
    match run(action, file) {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err((kind, message)) => {
            eprintln!("makiba: {}: {message}", kind.as_str());
            ExitCode::from(kind.exit_code() as u8)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sandbox given the file's folder after the first look is seen under the locks: nothing of
    /// the copy is made there.
    #[test]
    fn a_folder_an_agent_may_write_since_the_first_look_gets_no_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let (state, carried) = (root.join("state"), root.join("carried"));
        std::fs::create_dir_all(state.join("settings")).unwrap();
        std::fs::create_dir(&carried).unwrap();
        drop(StateWriter::open(&state.join("state.db")).unwrap());
        let settings = json!({"sandbox": {"filesystem": {"allowWrite": [carried]}}});
        std::fs::write(state.join("settings/t.json"), settings.to_string()).unwrap();
        let (kind, said) = take_out_checked(&state, &carried.join("moved.db")).unwrap_err();
        assert_eq!(kind, ErrorKind::Conflict);
        assert!(
            said.contains("a place a launch's sandbox may write"),
            "{said}"
        );
        assert_eq!(std::fs::read_dir(&carried).unwrap().count(), 0);
    }
}
