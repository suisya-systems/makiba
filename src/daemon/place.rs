//! `place` (Issue 2461, step S-27): makibad puts a file the person handed over with `transfer` at
//! a tracked path of the worker's worktree, byte for byte.
//!
//! A worker changes a tracked file only with a file tool (`hook worker-boundary`, `hook
//! tracked-files`), and a file too large for the Write tool had no route from the kept folder's
//! `transferred/` to the path it replaces. Here no hook reads a new command: makibad writes, under
//! the tracked-files check's own lock, and leaves a Write call's record of the bytes, so the check
//! accepts them as it accepts a Write and the push lets them through by the blob id
//! `file_transferred` recorded (Issue 2187).
//!
//! The door's `place` (worker role, its own task, `Door::place`):
//!
//! 1. Under the door's lock: the run is open, a launched code run with its own repository
//!    (`keep::open_run`); the newest `file_transferred` of the task named `name` (`transferred`)
//!    holds a blob id; `to` is a plain path outside the kept folder and git's folder.
//! 2. With the door's lock released: `to` is a tracked path makibad may write (`destination`):
//!    not an agent's locked file, by its resolved target (`worker_boundary::locked`), and one
//!    stage-0 regular entry of the index.
//! 3. The check's lock first, then the door's lock and transaction: the run, its launch and the
//!    record are read again, and so is step 2 (the index may have changed meanwhile); the kept
//!    copy is read through no link and must have the recorded blob id (`kept_copy`); each folder
//!    of `to` is opened without following a link and its last part must be a regular file
//!    (`Target::open`). Then `hooks::tracked_files::placed` refuses while a stop stands or any call
//!    runs, writes the record before the bytes, and `Target::put` writes them to a temporary name
//!    and renames it over the file. `file_placed` is recorded and committed.
//!
//! Known limits: a commit that fails after the bytes are in place leaves them and their record
//! (bytes the person approved), unrecorded in the ledger; a call again writes the same bytes and
//! records them. A call whose end the check never saw holds `place` back for a day after it began.

use super::run_repo;
use super::transfer;
use rusqlite::{Connection, OptionalExtension, params};
use rustix::fs::{self, AtFlags, FileType, Mode, OFlags};
use serde_json::Value;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::Stdio;

/// The newest `file_transferred` of `task` whose name is `name`: its event id and payload.
pub fn transferred(
    c: &Connection,
    task: &str,
    name: &str,
) -> rusqlite::Result<Option<(i64, Value)>> {
    let row: Option<(i64, String)> = c
        .query_row(
            "SELECT id, payload_json FROM events
              WHERE kind = 'file_transferred' AND json_valid(payload_json)
                AND json_extract(payload_json, '$.task_id') = ?1
                AND json_extract(payload_json, '$.name') = ?2
              ORDER BY id DESC LIMIT 1",
            params![task, name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.and_then(|(id, p)| Some((id, serde_json::from_str(&p).ok()?))))
}

/// The recorded blob id of a `file_transferred` payload, when it holds one.
pub fn blob(payload: &Value) -> Option<&str> {
    payload["blob"]
        .as_str()
        .filter(|b| b.len() == 40 && b.bytes().all(|c| c.is_ascii_hexdigit()))
}

/// Why `name` is not a name a transfer gave, if it is not: one plain part.
pub fn refused_name(name: &str) -> Option<&'static str> {
    if name.is_empty() || name == "." || name == ".." {
        return Some("is not a file's name");
    }
    if name.contains(['/', '\0']) {
        return Some("holds a / or a NUL: give the name transfer gave the file");
    }
    None
}

/// The newest launch of `task`'s run: its id.
pub fn launch(c: &Connection, task: &str) -> rusqlite::Result<Option<i64>> {
    c.query_row(
        "SELECT max(l.id) FROM run_launch l JOIN runs r ON r.id = l.run_id WHERE r.task_id = ?1",
        [task],
        |r| r.get(0),
    )
}

/// Whether `to` is a tracked path of `worktree` that makibad may write, and then whether its
/// entry is executable: not an agent's locked file by its resolved target, and exactly one
/// stage-0 entry of the index, of mode 100644 or 100755, named `to` byte for byte.
pub fn destination(gitdir: &Path, worktree: &Path, to: &str) -> Result<bool, String> {
    use crate::hooks::worker_boundary::{locked, resolve};
    if locked(&resolve(worktree), &resolve(&worktree.join(to))) {
        return Err(format!(
            "{to} configures the agent (its settings carry the guard hooks): place never writes it"
        ));
    }
    let out = run_repo::git(gitdir, worktree)
        .args(["ls-files", "--stage", "-z", "--"])
        .arg(format!(":(literal){to}"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git ls-files: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    // Each entry: `<mode> SP <blob> SP <stage> TAB <path> NUL`.
    let entries: Vec<&[u8]> = out
        .stdout
        .split(|b| *b == 0)
        .filter(|e| !e.is_empty())
        .collect();
    let untracked = || format!("{to} is not a tracked file: place writes only a file git tracks");
    let [entry] = entries.as_slice() else {
        return Err(untracked());
    };
    let Some(tab) = entry.iter().position(|b| *b == b'\t') else {
        return Err(untracked());
    };
    let (head, path) = (&entry[..tab], &entry[tab + 1..]);
    let fields: Vec<&[u8]> = head.split(|b| *b == b' ').collect();
    if path != to.as_bytes() {
        return Err(untracked());
    }
    match fields.as_slice() {
        [b"100644", _, b"0"] => Ok(false),
        [b"100755", _, b"0"] => Ok(true),
        [_, _, b"0"] => Err(format!(
            "{to} is tracked as a link or a submodule, not a regular file: place writes only a regular file"
        )),
        _ => Err(format!(
            "{to} is in a merge's conflict: place writes nothing there"
        )),
    }
}

/// The bytes of the kept copy `transferred/<name>` of `worktree`, read through no link, when
/// their blob id is `blob`.
pub fn kept_copy(worktree: &Path, name: &str, blob: &str) -> Result<Vec<u8>, String> {
    let root = transfer::open_dir(None, worktree)
        .map_err(|e| format!("the worktree cannot be opened: {}", e.kind()))?;
    let keep = transfer::open_dir(Some(&root), Path::new(run_repo::KEEP))
        .map_err(|e| format!("the kept folder cannot be opened: {}", e.kind()))?;
    let dir = transfer::open_dir(Some(&keep), Path::new(transfer::FOLDER))
        .map_err(|e| format!("{} cannot be opened: {}", transfer::FOLDER, e.kind()))?;
    let what = format!("{}/{name}", transfer::FOLDER);
    let Some(bytes) = transfer::read_regular(&dir, name, &what)? else {
        return Err(format!("{what} is not in the kept folder"));
    };
    if crate::hooks::tracked_files::blob_id(&bytes) != blob {
        return Err(format!(
            "{what} is not the file the person approved: it changed since transfer copied it"
        ));
    }
    Ok(bytes)
}

/// The folder of a tracked path, opened through no link, and its last part, a regular file.
pub struct Target {
    dir: OwnedFd,
    name: String,
}

impl Target {
    /// `to` of `worktree`: each folder opened without following a link; its last part must be a
    /// regular file, not followed.
    pub fn open(worktree: &Path, to: &str) -> Result<Target, String> {
        let parts: Vec<&str> = to.split('/').collect();
        let (name, folders) = parts.split_last().ok_or("the path is empty")?;
        let mut dir = transfer::open_dir(None, worktree)
            .map_err(|e| format!("the worktree cannot be opened: {}", e.kind()))?;
        for p in folders {
            dir = transfer::open_dir(Some(&dir), Path::new(p)).map_err(|e| {
                format!(
                    "the folder {p:?} of {to} cannot be opened without following a link: {}",
                    e.kind()
                )
            })?;
        }
        let st = fs::statat(&dir, *name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|e| format!("{to} cannot be read: {}", std::io::Error::from(e).kind()))?;
        if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
            return Err(format!(
                "{to} is not a regular file in the worktree (a link, a folder or another kind): place replaces only a regular file"
            ));
        }
        Ok(Target {
            dir,
            name: name.to_string(),
        })
    }

    /// `bytes` written to a temporary name of the folder (mode 0755 when `exec`, else 0644), then
    /// renamed over the file; on a failure the temporary file is removed and the file is as it was.
    pub fn put(&self, bytes: &[u8], exec: bool) -> Result<(), String> {
        let tmp = format!(".makiba-place-{}", crate::hooks::tracked_files::random_id());
        let mode = if exec { 0o755 } else { 0o644 };
        let fd = fs::openat(
            &self.dir,
            tmp.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(mode),
        )
        .map_err(|e| {
            format!(
                "the temporary file cannot be made: {}",
                std::io::Error::from(e).kind()
            )
        })?;
        let unlink = || {
            let _ = fs::unlinkat(&self.dir, tmp.as_str(), AtFlags::empty());
        };
        let mut file = std::fs::File::from(fd);
        let written = fs::fchmod(&file, Mode::from_raw_mode(mode))
            .map_err(std::io::Error::from)
            .and_then(|_| file.write_all(bytes))
            .and_then(|_| file.sync_all());
        drop(file);
        if let Err(e) = written {
            unlink();
            return Err(format!("the file cannot be written: {}", e.kind()));
        }
        if let Err(e) = fs::renameat(&self.dir, tmp.as_str(), &self.dir, self.name.as_str()) {
            unlink();
            return Err(format!(
                "the file cannot be put in place: {}",
                std::io::Error::from(e).kind()
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_one_plain_part() {
        assert!(refused_name("case.stl").is_none());
        for bad in ["", ".", "..", "a/b", "a\0b"] {
            assert!(refused_name(bad).is_some(), "{bad:?}");
        }
    }

    #[test]
    fn a_blob_is_forty_hex() {
        assert_eq!(
            blob(&serde_json::json!({"blob": "a".repeat(40)})),
            Some("a".repeat(40).as_str())
        );
        assert_eq!(blob(&serde_json::json!({"blob": null})), None);
        assert_eq!(blob(&serde_json::json!({"blob": "xyz"})), None);
    }
}
