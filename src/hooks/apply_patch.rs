//! Issue 2517: the files a patch of Codex's tool `apply_patch` names, for `worker-boundary` and
//! `tracked-files`.
//!
//! An allowlist of exact forms: the header lines `*** Add File: `, `*** Update File: `,
//! `*** Delete File: ` and, directly after an Update, `*** Move to: `, between `*** Begin Patch`
//! and `*** End Patch`. A patch with any other line where a header is due is refused whole. A body
//! line is told from a header by its first characters; nothing in it is read, and what the patch
//! would leave is not computed.
//!
//! The format is codex-cli 0.178.0's: the grammar its binary carries, and what its own applier
//! accepts, measured. That applier is more lenient (an indented header after an Add or a Delete,
//! white space at a name's end, a heredoc round the patch, an `*** Environment ID: ` line); those
//! forms are refused here. What matters for the hooks is the other way round: no line it takes as
//! a header is taken as body here. In an Add it takes any line without `+` for a header, in an
//! Update only a line that starts with `***`.

use super::worker_boundary::resolve;
use serde_json::Value;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// The tool's name in a hook's payload.
pub const TOOL: &str = "apply_patch";

/// The most files one patch may name: each is probed, and may cost a git, within the hook's budget.
const MOST: usize = 100;

const BEGIN: &str = "*** Begin Patch";
const END: &str = "*** End Patch";
const ADD: &str = "*** Add File: ";
const UPDATE: &str = "*** Update File: ";
const DELETE: &str = "*** Delete File: ";
const MOVE: &str = "*** Move to: ";
const END_OF_FILE: &str = "*** End of File";

/// One file section of a patch, by its headers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Named {
    Add(String),
    Update { name: String, to: Option<String> },
    Delete(String),
}

/// One path a patch writes or removes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// The name as the patch spells it.
    pub name: String,
    /// Where the name stands: its folder resolved, its last part not. A removal takes away this
    /// entry, a link included.
    pub stands: PathBuf,
    /// Where it leads, links followed. A write lands here.
    pub lands: PathBuf,
    /// The device and inode there now, if a file is: names that are hard links share it.
    pub inode: Option<(u64, u64)>,
    /// Whether the patch writes there, or removes it.
    pub writes: bool,
    /// The file an Update starts from; `None` for an Add and for a removal.
    pub from: Option<PathBuf>,
}

impl Target {
    /// The path the call changes.
    pub fn file(&self) -> &Path {
        if self.writes {
            &self.lands
        } else {
            &self.stands
        }
    }
}

/// Where the reader is in the patch.
#[derive(Clone, Copy, PartialEq)]
enum At {
    /// A header is due.
    Header,
    /// In an Add's lines.
    Add,
    /// Directly after an Update's header, where a Move may stand.
    Updated,
    /// In an Update's lines.
    Update,
}

/// Whether `line` is body inside an Update.
fn update_body(line: &str) -> bool {
    let l = line.strip_suffix('\r').unwrap_or(line);
    l.is_empty() || l == END_OF_FILE || l.starts_with([' ', '+', '-']) || l.starts_with("@@")
}

/// The files `patch` names, in order, or why it is refused.
pub fn read(patch: &str) -> Result<Vec<Named>, String> {
    let text = patch.strip_suffix('\n').unwrap_or(patch);
    let lines: Vec<&str> = text.split('\n').collect();
    if lines[0] != BEGIN {
        return Err(format!("its first line is not exactly \"{BEGIN}\""));
    }
    if lines.len() < 2 || lines[lines.len() - 1] != END {
        return Err(format!("its last line is not exactly \"{END}\""));
    }
    let mut out: Vec<Named> = Vec::new();
    let mut count = 0;
    let mut at = At::Header;
    for (i, line) in lines.iter().enumerate().take(lines.len() - 1).skip(1) {
        if at == At::Add && line.starts_with('+') {
            continue;
        }
        if matches!(at, At::Updated | At::Update) && update_body(line) {
            at = At::Update;
            continue;
        }
        let named = |name: &str| plain(name).map_err(|why| format!("line {}: {why}", i + 1));
        if let Some(name) = line.strip_prefix(ADD) {
            out.push(Named::Add(named(name)?));
            at = At::Add;
        } else if let Some(name) = line.strip_prefix(UPDATE) {
            out.push(Named::Update {
                name: named(name)?,
                to: None,
            });
            at = At::Updated;
        } else if let Some(name) = line.strip_prefix(DELETE) {
            out.push(Named::Delete(named(name)?));
            at = At::Header;
        } else if let (At::Updated, Some(name), Some(Named::Update { to, .. })) =
            (at, line.strip_prefix(MOVE), out.last_mut())
        {
            *to = Some(named(name)?);
            at = At::Update;
        } else {
            return Err(format!(
                "line {} is not one of the accepted headers (\"{ADD}<name>\", \"{UPDATE}<name>\", \
                 \"{DELETE}<name>\", or \"{MOVE}<name>\" directly after an Update), at the line's \
                 start: {:?}",
                i + 1,
                line.chars().take(80).collect::<String>()
            ));
        }
        count += 1;
        if count > MOST {
            return Err(format!(
                "it names more than {MOST} files; send it as smaller patches"
            ));
        }
    }
    if out.is_empty() {
        return Err("it names no file".into());
    }
    Ok(out)
}

/// `name`, if it is a plain path: one that the hooks and Codex can only read as the same file.
fn plain(name: &str) -> Result<String, String> {
    let shown = || name.chars().take(80).collect::<String>();
    if name.is_empty() {
        return Err("the header names no file".into());
    }
    if name.trim() != name || name.chars().any(char::is_control) {
        return Err(format!(
            "the name {:?} starts or ends with white space or holds a control character",
            shown()
        ));
    }
    let parts = name.strip_prefix('/').unwrap_or(name).split('/');
    if parts.into_iter().any(|p| matches!(p, "" | "." | "..")) {
        return Err(format!(
            "the name {:?} has an empty, \".\" or \"..\" part; write the path without it",
            shown()
        ));
    }
    Ok(name.to_string())
}

/// What the patch of `payload` writes and removes, or why the call is refused. A relative name is
/// read in the payload's `cwd`, which Codex gives as the folder the patch is applied in.
pub fn targets(payload: &Value) -> Result<Vec<Target>, String> {
    let Some(patch) = payload
        .pointer("/tool_input/command")
        .and_then(Value::as_str)
    else {
        return Err("the payload holds no patch text".into());
    };
    match payload.get("tool_target_is_remote") {
        None | Some(Value::Bool(false)) => {}
        Some(_) => {
            return Err("its files are not on this machine, so they cannot be checked".into());
        }
    }
    let cwd = payload
        .get("cwd")
        .and_then(Value::as_str)
        .map(Path::new)
        .filter(|c| c.is_absolute())
        .ok_or("the payload's cwd is not an absolute path")?;
    let target = |name: &str, writes: bool, from: Option<PathBuf>| {
        let path = cwd.join(name);
        let stands = match (path.parent(), path.file_name()) {
            (Some(dir), Some(last)) => resolve(dir).join(last),
            _ => path.clone(),
        };
        let lands = resolve(&path);
        Target {
            name: name.to_string(),
            stands,
            inode: std::fs::metadata(&lands).ok().map(|m| (m.dev(), m.ino())),
            lands,
            writes,
            from,
        }
    };
    let mut out: Vec<Target> = Vec::new();
    for n in read(patch)? {
        match n {
            Named::Add(name) => out.push(target(&name, true, None)),
            Named::Delete(name) => out.push(target(&name, false, None)),
            Named::Update { name, to } => {
                let start = resolve(&cwd.join(&name));
                match to {
                    None => out.push(target(&name, true, Some(start))),
                    Some(to) => {
                        out.push(target(&name, false, None));
                        out.push(target(&to, true, Some(start)));
                    }
                }
            }
        }
    }
    for (i, a) in out.iter().enumerate() {
        for b in &out[..i] {
            if [&a.stands, &a.lands]
                .iter()
                .any(|p| **p == b.stands || **p == b.lands)
                || (a.inode.is_some() && a.inode == b.inode)
            {
                return Err(format!(
                    "{:?} and {:?} are the same file; send its changes as separate patches",
                    b.name, a.name
                ));
            }
        }
    }
    Ok(out)
}
