//! A file the secretary prepared, handed to one run on the person's own yes (Issue 2139).
//!
//! The secretary's sandbox refuses writes into a worker's worktree, and a brief is text. Before
//! this, the only route to put a prepared file in front of a worker was a read-path question,
//! whose yes widens the project's `read_paths` for every later worker. Here no read list changes:
//!
//! - `ask` (the secretary's `transfer`, in the door's transaction): the run exists, is open and
//!   has a launch with a worktree; the file lies under the secretary's folder (`<state>/secretary`)
//!   and is opened part by part without following a link (`openat` with `O_NOFOLLOW`), and
//!   without blocking (`O_NONBLOCK`), so a FIFO cannot hold the door; it is a regular file of at
//!   most `MAX_BYTES`, and no more than that is read even if it grows. Its bytes are staged in
//!   `<state>/transfers/<entry>/<name>`, which no worker's settings reopen (the state folder lies
//!   under the home folder they deny), and one pending entry is put to the person: an escalated
//!   question, or a belt stop for a run of a range. The entry keeps the staged bytes' sha256 and
//!   git blob id (Issue 2187), the asked launch and its worktree (`transfer`), so the yes is to
//!   those bytes and that launch.
//! - only the person answers it, never typed (the door's `transfer_refusal`);
//! - `granted` (the person's yes, from the door's `answer`): the run is open and its newest launch
//!   is still the one asked for; the staged bytes still have the kept sha256; they are written
//!   into `<worktree>/<KEEP>/transferred/<name>` through no link the worker may have planted, to a
//!   temporary name first and then renamed without replacing anything (`RENAME_NOREPLACE` on Linux, `RENAME_EXCL` on macOS); a
//!   failed write leaves nothing under either name and keeps the staged copy. A file already
//!   there with the kept sha256 is a yes given again after a commit that failed: it is recorded,
//!   nothing is copied. makibad tells the worker itself and wakes it if parked, since the answer of
//!   a belt stop goes to the secretary, and a run in review is in use again. Issue 2187:
//!   `file_transferred` records the entry's blob id, and the push then lets exactly those bytes
//!   through for the task, at any path (`tracked_files::Ledger::approved`); an entry asked before
//!   the blob was kept records none and approves nothing for the push.
//! - `dropped`: a no, or a withdrawal, removes the staged copy.
//!
//! Known limits: the file is written inside the answer's transaction, so a commit that then fails
//! leaves it in the kept folder unrecorded until the yes is given again. The copy is as exposed as
//! any other file of the run's worktree. A staged copy of an entry left unanswered when its run
//! closes stays until the entry is answered or withdrawn.

use crate::db::Result;
use crate::db::writer::{NewEvent, StateWriter};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

/// The line of a transfer's pending entry (`context_json` `stop_line`), and its context key.
pub const LINE: &str = "transfer";

/// The most bytes a transfer copies.
pub const MAX_BYTES: u64 = 16 << 20;

/// The folder inside the run's kept folder that the copies go into.
pub const FOLDER: &str = "transferred";

/// The folder of the state folder that holds the staged copies, one folder per entry.
const STAGING: &str = "transfers";

/// The start of a temporary name in the kept folder's `FOLDER`: `.part-<entry>`. No source file
/// may be named so.
const TMP_PREFIX: &str = ".part-";

/// The state folder: the folder of the database `c` is open on.
fn state_dir(c: &Connection) -> Option<PathBuf> {
    let db = c.path().filter(|p| !p.is_empty())?;
    Path::new(db).parent().map(Path::to_path_buf)
}

/// The secretary's folder of the state folder `state`.
fn secretary_dir(state: &Path) -> PathBuf {
    state.join("secretary")
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `openat(dir, name, flags | O_CLOEXEC, mode)`; `dir` `None` is the current folder (an absolute
/// `name`).
fn open_at(dir: Option<&OwnedFd>, name: &Path, flags: i32, mode: u32) -> io::Result<OwnedFd> {
    let c = CString::new(name.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a name holds a NUL"))?;
    let at = dir.map_or(libc::AT_FDCWD, |d| d.as_raw_fd());
    // SAFETY: `c` is a valid C string for the call; the descriptor returned is owned here.
    let fd = unsafe { libc::openat(at, c.as_ptr(), flags | libc::O_CLOEXEC, mode) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` was just returned by openat and is owned by no one else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// The folder `name` of `dir` (or the absolute folder `name`), opened without following a link
/// at its last part.
fn open_dir(dir: Option<&OwnedFd>, name: &Path) -> io::Result<OwnedFd> {
    open_at(
        dir,
        name,
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        0,
    )
}

/// Why opening a part failed, in words that name no absolute path.
fn open_error(what: &str, e: &io::Error) -> String {
    match e.raw_os_error() {
        Some(libc::ELOOP) => format!("{what} is a symbolic link, which a transfer never follows"),
        Some(libc::ENOTDIR) => format!("{what} is not a folder"),
        Some(libc::ENOENT) => format!("{what} is not there"),
        _ => format!("{what} cannot be opened: {}", e.kind()),
    }
}

/// The parts of `file` under the secretary's folder `secretary`: a path relative to it, or an
/// absolute path under it, each part a plain name (no `.`, `..` or empty part, no comma, no
/// control or pattern character).
fn source_parts(secretary: &Path, file: &str) -> std::result::Result<Vec<String>, String> {
    let path = Path::new(file);
    let rel: PathBuf = if path.is_absolute() {
        let under = |base: &Path| path.strip_prefix(base).ok().map(Path::to_path_buf);
        under(secretary)
            .or_else(|| under(&std::fs::canonicalize(secretary).ok()?))
            .ok_or_else(|| "the file is not under the secretary's folder".to_string())?
    } else {
        path.to_path_buf()
    };
    let mut parts = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(p) => {
                let p = p.to_str().ok_or("a part of the path is not UTF-8")?;
                if p.contains(',') || !crate::agents::read_scope::plain(p) {
                    return Err(format!(
                        "the part {p:?} holds a comma, a control character or a pattern character"
                    ));
                }
                parts.push(p.to_string());
            }
            _ => {
                return Err(
                    "the path holds a `.` or `..` part, or names the folder itself; name a file under the secretary's folder"
                        .into(),
                );
            }
        }
    }
    let Some(name) = parts.last() else {
        return Err("the path names no file".into());
    };
    // The kept folder's temporary names are makibad's own: a copy under one would be taken for
    // a yes's leftover and removed.
    if name.starts_with(TMP_PREFIX) {
        return Err(format!(
            "a file named {TMP_PREFIX}... is not copied: makibad keeps those names for its writes"
        ));
    }
    Ok(parts)
}

/// At most `max` bytes of `r`; refused when it holds more (a file that grew after it was sized).
pub fn capped_read(r: impl Read, max: u64) -> std::result::Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    r.take(max + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("the file cannot be read: {}", e.kind()))?;
    if buf.len() as u64 > max {
        return Err(format!("the file holds more than {max} bytes"));
    }
    Ok(buf)
}

/// The bytes of the regular file `name` of the folder `dir`, opened without following a link and
/// without blocking; `None` when nothing is there.
fn read_regular(
    dir: &OwnedFd,
    name: &str,
    what: &str,
) -> std::result::Result<Option<Vec<u8>>, String> {
    let fd = match open_at(
        Some(dir),
        Path::new(name),
        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        0,
    ) {
        Ok(fd) => fd,
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(None),
        Err(e) => return Err(open_error(what, &e)),
    };
    let file = File::from(fd);
    let meta = file
        .metadata()
        .map_err(|e| format!("{what} cannot be read: {}", e.kind()))?;
    if !meta.is_file() {
        return Err(format!("{what} is not a regular file"));
    }
    if meta.len() > MAX_BYTES {
        return Err(format!("{what} holds more than {MAX_BYTES} bytes"));
    }
    capped_read(file, MAX_BYTES).map(Some)
}

/// The bytes of `file` of the secretary's folder `secretary`, read without following a link.
fn read_source(secretary: &Path, file: &str) -> std::result::Result<(String, Vec<u8>), String> {
    let parts = source_parts(secretary, file)?;
    let mut dir =
        open_dir(None, secretary).map_err(|e| open_error("the secretary's folder", &e))?;
    let (name, folders) = parts.split_last().expect("at least one part");
    for p in folders {
        dir = open_dir(Some(&dir), Path::new(p))
            .map_err(|e| open_error(&format!("the part {p:?}"), &e))?;
    }
    match read_regular(&dir, name, &format!("the file {name:?}"))? {
        Some(bytes) => Ok((name.clone(), bytes)),
        None => Err(format!("the file {name:?} is not there")),
    }
}

/// An open run: its newest launch's id, that launch's worktree, its range.
type OpenRun = (i64, String, Option<i64>);

/// A run's row as `open_run` reads it: its status, its range, its newest launch and worktree.
type RunRow = (String, Option<i64>, Option<i64>, Option<String>);

/// The open run of `task`, or why it is not one.
fn open_run(c: &Connection, task: &str) -> Result<std::result::Result<OpenRun, String>> {
    let row: Option<RunRow> = c
        .query_row(
            "SELECT r.status, r.range_id,
                    (SELECT l.id FROM run_launch l WHERE l.run_id = r.id ORDER BY l.id DESC LIMIT 1),
                    (SELECT l.worktree FROM run_launch l WHERE l.run_id = r.id
                     ORDER BY l.id DESC LIMIT 1)
             FROM runs r WHERE r.task_id = ?1",
            [task],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    Ok(match row {
        None => Err(format!("no task {task:?}")),
        Some((status, ..)) if ["completed", "abandoned"].contains(&status.as_str()) => {
            Err(format!("the run of {task} is closed"))
        }
        Some((_, range, Some(launch), Some(worktree))) if !worktree.is_empty() => {
            Ok((launch, worktree, range))
        }
        Some(_) => Err(format!(
            "the run of {task} has no launch with a worktree yet"
        )),
    })
}

/// The entry still waiting on a transfer of `name` to `task`, if any.
fn waiting(c: &Connection, task: &str, name: &str) -> Result<Option<i64>> {
    Ok(c.query_row(
        "SELECT p.id FROM pending p JOIN runs r ON r.id = p.run_id
         WHERE r.task_id = ?1 AND p.status IN ('open', 'escalated') AND json_valid(p.context_json)
           AND json_extract(p.context_json, '$.stop_line') = 'transfer'
           AND json_extract(p.context_json, '$.transfer.name') = ?2
         ORDER BY p.id DESC LIMIT 1",
        params![task, name],
        |r| r.get(0),
    )
    .optional()?)
}

/// The staged copy of entry `id` in the state folder `state`.
fn staged(state: &Path, id: i64, name: &str) -> PathBuf {
    state.join(STAGING).join(id.to_string()).join(name)
}

/// Write `bytes` as the new file `path` (mode 0600), its folders made 0700.
fn stage(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

/// The secretary's `transfer` of `file` to `task` for `reason`, in the door's transaction:
/// `Err` with why when it is refused (the caller rolls back; nothing is left staged), else the
/// pending entry put to the person. A staged file is pushed to `undo`, which removes it when the
/// door's record or commit fails.
pub fn ask(
    w: &StateWriter,
    task: &str,
    file: &str,
    reason: &str,
    undo: &mut Vec<(PathBuf, Option<Vec<u8>>)>,
) -> Result<std::result::Result<Value, String>> {
    let (launch, worktree, range) = match open_run(w.conn(), task)? {
        Ok(r) => r,
        Err(why) => return Ok(Err(why)),
    };
    let Some(state) = state_dir(w.conn()) else {
        return Ok(Err("the state folder is not known".into()));
    };
    let (name, bytes) = match read_source(&secretary_dir(&state), file) {
        Ok(r) => r,
        Err(why) => return Ok(Err(why)),
    };
    if let Some(id) = waiting(w.conn(), task, &name)? {
        return Ok(Ok(json!({"pending_id": id, "name": name, "waiting": true})));
    }
    let size = bytes.len() as u64;
    let sha = sha256_hex(&bytes);
    // Issue 2187: the push lets these bytes through on the yes, by their blob id.
    let blob = crate::hooks::tracked_files::blob_id(&bytes);
    let project: String = w.conn().query_row(
        "SELECT coalesce(p.slug, '') FROM runs r LEFT JOIN projects p ON p.id = r.project_id
         WHERE r.task_id = ?1",
        [task],
        |r| r.get(0),
    )?;
    let to = format!("{}/{FOLDER}/{name}", super::run_repo::KEEP);
    let question = format!(
        "Should makibad copy {name} ({size} bytes, sha256 {}) from the secretary's folder into task {task}'s kept folder? The secretary says: {reason}",
        &sha[..12]
    );
    let background = format!(
        "The secretary prepared the file for task {task} of project {project}. Its sandbox cannot write into a worker's worktree; makibad holds a copy of the file as it is now, and copies those bytes only on your yes."
    );
    let if_yes = format!(
        "makibad copies it to {to} in task {task}'s worktree and tells the worker; no read list changes. The push of task {task} then sends these exact bytes wherever the worker puts them; a changed byte is refused."
    );
    let if_no = "Nothing is copied, and makibad removes the copy it was holding.".to_string();
    let recommend = "None: makiba cannot tell whether the task needs the file.";
    let why = "Only the secretary knows what the file is for.";
    let object = json!({
        "task": task, "name": name, "size": size, "sha256": sha, "blob": blob, "reason": reason,
        "launch": launch, "worktree": worktree,
    });
    let id = match range {
        Some(range) => {
            let n: i64 = w.conn().query_row(
                "SELECT count(*) FROM events WHERE kind = 'transfer_asked'",
                [],
                |r| r.get(0),
            )?;
            let (id, _) = super::belt::stop(
                w,
                &super::belt::Stop {
                    range,
                    task: Some(task),
                    line: LINE,
                    key: format!("{LINE}:{task}:{}", n + 1),
                    question: question.clone(),
                    background,
                    if_yes,
                    if_no,
                    recommend,
                    why,
                    recommend_answer: "none",
                    more: json!({"owner": true, "transfer": object}),
                },
            )?;
            id
        }
        None => {
            let context = json!({
                "stop_line": LINE, "by": "makibad", "to": crate::spec::AGENT_PERSON,
                "owner": true, "background": background, "if_yes": if_yes, "if_no": if_no,
                "recommend": recommend, "why": why, "recommend_answer": "none",
                "transfer": object,
            });
            w.conn().execute(
                "INSERT INTO pending (run_id, kind, question, context_json, status)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'question', ?2, ?3, 'escalated')",
                params![task, question, context.to_string()],
            )?;
            let id = w.conn().last_insert_rowid();
            super::door::notice(
                w,
                crate::spec::AGENT_SECRETARY,
                task,
                &format!(
                    "Pending entry {id} is escalated for the person: {question} Put it to the person; only the person answers it, never typed."
                ),
            )?;
            id
        }
    };
    let path = staged(&state, id, &name);
    if let Err(e) = stage(&path, &bytes) {
        let _ = std::fs::remove_dir_all(path.parent().unwrap_or(&path));
        return Ok(Err(format!("the copy cannot be held: {}", e.kind())));
    }
    undo.push((path, None));
    w.append_event(&NewEvent {
        kind: "transfer_asked",
        actor: Some("makibad"),
        payload: Some(&json!({
            "task_id": task, "pending_id": id, "name": name, "size": size, "sha256": sha,
            "blob": blob,
        })),
        run_task_id: Some(task),
        ..Default::default()
    })?;
    Ok(Ok(
        json!({"pending_id": id, "name": name, "size": size, "sha256": sha}),
    ))
}

/// Whether pending entry `id` is a transfer's.
pub fn is_entry(c: &Connection, id: i64) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending WHERE id = ?1 AND json_valid(context_json)
                          AND json_extract(context_json, '$.stop_line') = 'transfer')",
        [id],
        |r| r.get(0),
    )
}

/// What a yes does in the kept folder: the bytes were written, or were there already.
#[derive(Debug, PartialEq)]
pub enum Placed {
    Written,
    Recovered,
}

/// Rename `old` to `new` inside the open folder `dir`, failing with `EEXIST` where `new` exists.
#[cfg(target_os = "linux")]
fn rename_noreplace(dir: RawFd, old: &CStr, new: &CStr) -> libc::c_int {
    // SAFETY: both names are valid C strings and `dir` is an open folder descriptor.
    unsafe { libc::renameat2(dir, old.as_ptr(), dir, new.as_ptr(), libc::RENAME_NOREPLACE) }
}

/// The same on macOS, where `renameat2` does not exist: `renameatx_np` with `RENAME_EXCL`.
#[cfg(target_os = "macos")]
fn rename_noreplace(dir: RawFd, old: &CStr, new: &CStr) -> libc::c_int {
    // SAFETY: both names are valid C strings and `dir` is an open folder descriptor.
    unsafe { libc::renameatx_np(dir, old.as_ptr(), dir, new.as_ptr(), libc::RENAME_EXCL) }
}

/// Write `bytes` as `name` into the folder `dir`: to the temporary name `tmp` first, through
/// `write`, then renamed without replacing anything. On a failure after the temporary file is
/// made, it is removed; nothing is then under either name.
pub fn place_in(
    dir: &OwnedFd,
    tmp: &str,
    name: &str,
    bytes: &[u8],
    write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
) -> std::result::Result<(), String> {
    let fd = open_at(
        Some(dir),
        Path::new(tmp),
        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW,
        0o600,
    )
    .map_err(|e| open_error("the temporary file in the kept folder", &e))?;
    let mut file = File::from(fd);
    let unlink = || {
        if let Ok(c) = CString::new(tmp) {
            // SAFETY: `c` is a valid C string; `dir` is an open folder descriptor.
            unsafe { libc::unlinkat(dir.as_raw_fd(), c.as_ptr(), 0) };
        }
    };
    if let Err(e) = write(&mut file, bytes).and_then(|_| file.sync_all()) {
        unlink();
        return Err(format!("the copy cannot be written: {}", e.kind()));
    }
    drop(file);
    let (old, new) = match (CString::new(tmp), CString::new(name)) {
        (Ok(o), Ok(n)) => (o, n),
        _ => {
            unlink();
            return Err("a name holds a NUL".into());
        }
    };
    let r = rename_noreplace(dir.as_raw_fd(), &old, &new);
    if r != 0 {
        let e = io::Error::last_os_error();
        unlink();
        return Err(match e.raw_os_error() {
            Some(libc::EEXIST) => format!("{name} is in the kept folder already"),
            _ => format!("the copy cannot be put in place: {}", e.kind()),
        });
    }
    Ok(())
}

/// Put `bytes` (sha256 `sha`), or none when nothing is staged, as `name` into the kept folder of
/// `worktree`, entry `id`, through no link.
fn place(
    worktree: &Path,
    name: &str,
    id: i64,
    bytes: Option<&[u8]>,
    sha: &str,
) -> std::result::Result<Placed, String> {
    let root = open_dir(None, worktree).map_err(|e| open_error("the run's worktree", &e))?;
    let keep = open_dir(Some(&root), Path::new(super::run_repo::KEEP)).map_err(|e| {
        match e.raw_os_error() {
            Some(libc::ENOENT) => "the run has no kept folder".to_string(),
            _ => open_error("the run's kept folder", &e),
        }
    })?;
    let folder = CString::new(FOLDER).expect("no NUL");
    // SAFETY: `folder` is a valid C string and `keep` an open folder descriptor.
    if unsafe { libc::mkdirat(keep.as_raw_fd(), folder.as_ptr(), 0o700) } != 0 {
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::EEXIST) {
            return Err(format!("the folder {FOLDER} cannot be made: {}", e.kind()));
        }
    }
    let dir = open_dir(Some(&keep), Path::new(FOLDER))
        .map_err(|e| open_error(&format!("{FOLDER} in the kept folder"), &e))?;
    if let Some(there) = read_regular(&dir, name, &format!("{name} in the kept folder"))? {
        if sha256_hex(&there) == sha {
            return Ok(Placed::Recovered);
        }
        return Err(format!("{name} is in the kept folder already"));
    }
    let Some(bytes) = bytes else {
        return Err("the copy makibad held is gone".into());
    };
    // The temporary name is the entry's own and short whatever `name` is (NAME_MAX). One left by
    // a yes that stopped before its rename is removed first: unlinkat follows no link, and only
    // this entry's yes, under the door's lock, writes that name.
    let tmp = format!("{TMP_PREFIX}{id}");
    let c_tmp = CString::new(tmp.as_str()).expect("no NUL");
    // SAFETY: `c_tmp` is a valid C string and `dir` an open folder descriptor.
    if unsafe { libc::unlinkat(dir.as_raw_fd(), c_tmp.as_ptr(), 0) } != 0 {
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::ENOENT) {
            return Err(format!(
                "a temporary file left in {FOLDER} cannot be removed: {}",
                e.kind()
            ));
        }
    }
    place_in(&dir, &tmp, name, bytes, |f, b| f.write_all(b))?;
    Ok(Placed::Written)
}

/// The person's yes to transfer entry `id`, in the answer's transaction: `Err` with why when it
/// is refused (nothing is recorded; a file written is not left), else the bytes are in the run's
/// kept folder, `file_transferred` is recorded, the staged copy is removed, and the worker is told
/// and woken.
pub fn granted(w: &StateWriter, id: i64) -> Result<std::result::Result<(), String>> {
    let row: Option<(Option<String>, String)> = w
        .conn()
        .query_row(
            "SELECT r.task_id, p.context_json FROM pending p LEFT JOIN runs r ON r.id = p.run_id
             WHERE p.id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((Some(task), context)) = row else {
        return Ok(Err(format!("pending entry {id} belongs to no run")));
    };
    let context = crate::pending::PendingContext::lossy(&context);
    let t = context.transfer().cloned().unwrap_or(Value::Null);
    let (Some(name), Some(sha), Some(size), Some(launch), Some(worktree)) = (
        t["name"].as_str(),
        t["sha256"].as_str(),
        t["size"].as_u64(),
        t["launch"].as_i64(),
        t["worktree"].as_str(),
    ) else {
        return Ok(Err(format!(
            "pending entry {id} does not hold what a transfer needs"
        )));
    };
    let (now_launch, now_worktree, _) = match open_run(w.conn(), &task)? {
        Ok(r) => r,
        Err(why) => return Ok(Err(why)),
    };
    if now_launch != launch || now_worktree != worktree {
        return Ok(Err(format!(
            "the run of {task} was launched again since the request; the secretary asks again"
        )));
    }
    let Some(state) = state_dir(w.conn()) else {
        return Ok(Err("the state folder is not known".into()));
    };
    let held = staged(&state, id, name);
    let bytes = match std::fs::read(&held) {
        Ok(b) if sha256_hex(&b) == sha => Some(b),
        Ok(_) => return Ok(Err("the copy makibad held has changed".into())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => {
            return Ok(Err(format!(
                "the copy makibad held cannot be read: {}",
                e.kind()
            )));
        }
    };
    let placed = match place(Path::new(worktree), name, id, bytes.as_deref(), sha) {
        Ok(p) => p,
        Err(why) => return Ok(Err(why)),
    };
    let to = format!("{}/{FOLDER}/{name}", super::run_repo::KEEP);
    // Issue 2187: the blob id the entry kept of the bytes it asked about (the bytes in place have
    // its sha256), which the push then lets through; none for an entry asked before it was kept,
    // whose words did not say the push sends them.
    let blob = t["blob"]
        .as_str()
        .filter(|b| b.len() == 40 && b.bytes().all(|c| c.is_ascii_hexdigit()));
    w.append_event(&NewEvent {
        kind: "file_transferred",
        actor: Some("makibad"),
        payload: Some(&json!({
            "task_id": task, "pending_id": id, "name": name, "size": size, "sha256": sha,
            "blob": blob, "to": to, "recovered": placed == Placed::Recovered,
        })),
        run_task_id: Some(&task),
        ..Default::default()
    })?;
    // The staged copy is removed by `sweep`, once this record is committed.
    // Woken first, so that the wake names the transfer; the notice then waits in its box.
    super::park::unpark(w, &task, "transfer", json!(id))?;
    let agent = crate::spec::worker_agent_id(&task);
    super::door::notice(
        w,
        &agent,
        &task,
        &format!(
            "makibad copied {name} ({size} bytes) to {to} in your worktree, on the person's yes to pending entry {id}."
        ),
    )?;
    // Issue 2187: the work goes back to the worker: a run in review is in use again, also when
    // the answer itself goes to the secretary (a belt stop of a range's task).
    super::door::sent_back(w, &agent)?;
    Ok(Ok(()))
}

/// After a door verb is committed: the staged copy of each entry that no longer waits (answered
/// or withdrawn) is removed. It runs after the commit, never in the transaction, so that an
/// answer whose record does not stand leaves the bytes a later yes needs. A folder whose entry
/// was never committed (an ask whose record failed) goes too.
pub fn sweep(c: &Connection) {
    let Some(state) = state_dir(c) else {
        return;
    };
    let Ok(folders) = std::fs::read_dir(state.join(STAGING)) else {
        return;
    };
    for f in folders.flatten() {
        let Some(id) = f.file_name().to_str().and_then(|s| s.parse::<i64>().ok()) else {
            continue;
        };
        let waits: bool = c
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM pending WHERE id = ?1
                                  AND status IN ('open', 'escalated'))",
                [id],
                |r| r.get(0),
            )
            .unwrap_or(true);
        if !waits {
            let _ = std::fs::remove_dir_all(f.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_grew_past_the_cap_is_refused() {
        let big = vec![7u8; 11];
        assert_eq!(capped_read(&big[..], 11), Ok(big.clone()));
        let why = capped_read(&big[..], 10).unwrap_err();
        assert!(why.contains("more than 10 bytes"), "{why}");
    }

    #[test]
    fn a_failed_write_leaves_nothing_under_either_name() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = open_dir(None, tmp.path()).unwrap();
        let r = place_in(&dir, ".f.1.part", "f", b"bytes", |f, b| {
            f.write_all(&b[..2])?;
            Err(io::Error::other("disk full"))
        });
        assert!(r.unwrap_err().contains("cannot be written"));
        assert!(!tmp.path().join("f").exists());
        assert!(!tmp.path().join(".f.1.part").exists());
        // A good write lands, and a second one never replaces it.
        place_in(&dir, ".f.1.part", "f", b"bytes", |f, b| f.write_all(b)).unwrap();
        assert_eq!(std::fs::read(tmp.path().join("f")).unwrap(), b"bytes");
        let r = place_in(&dir, ".f.2.part", "f", b"other", |f, b| f.write_all(b));
        assert!(r.unwrap_err().contains("already"));
        assert_eq!(std::fs::read(tmp.path().join("f")).unwrap(), b"bytes");
        assert!(!tmp.path().join(".f.2.part").exists());
    }

    /// A worktree with its kept folder, for `place`.
    fn kept() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(super::super::run_repo::KEEP)).unwrap();
        tmp
    }

    #[test]
    fn a_temporary_file_left_by_a_stopped_yes_does_not_block_the_next() {
        let tmp = kept();
        let folder = tmp.path().join(super::super::run_repo::KEEP).join(FOLDER);
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join(".part-7"), b"half").unwrap();
        let sha = sha256_hex(b"bytes");
        assert_eq!(
            place(tmp.path(), "f", 7, Some(b"bytes"), &sha),
            Ok(Placed::Written)
        );
        assert_eq!(std::fs::read(folder.join("f")).unwrap(), b"bytes");
        assert!(!folder.join(".part-7").exists());
    }

    #[test]
    fn a_name_of_the_longest_length_is_placed() {
        let tmp = kept();
        let name = "n".repeat(255);
        let sha = sha256_hex(b"bytes");
        assert_eq!(
            place(tmp.path(), &name, 123456789, Some(b"bytes"), &sha),
            Ok(Placed::Written)
        );
        let folder = tmp.path().join(super::super::run_repo::KEEP).join(FOLDER);
        assert_eq!(std::fs::read(folder.join(&name)).unwrap(), b"bytes");
    }

    #[test]
    fn a_source_path_is_plain_and_under_the_secretarys_folder() {
        let s = Path::new("/state/secretary");
        assert_eq!(
            source_parts(s, "notes/a.json").unwrap(),
            ["notes", "a.json"]
        );
        assert_eq!(
            source_parts(s, "/state/secretary/notes/a.json").unwrap(),
            ["notes", "a.json"]
        );
        for bad in [
            "../x",
            "notes/../a",
            "/etc/passwd",
            "",
            ".",
            "a,b",
            "a*b",
            ".part-7",
            "notes/.part-1",
        ] {
            assert!(source_parts(s, bad).is_err(), "{bad}");
        }
    }
}
