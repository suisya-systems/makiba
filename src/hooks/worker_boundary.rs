//! `makiba hook worker-boundary` (M4-3): a `PreToolUse` hook on the file tools (Edit, Write,
//! MultiEdit, NotebookEdit) that lets them write only inside the agent's own folder and
//! `~/.claude/plans/`, and never the Claude Code settings or MCP configuration in that folder
//! (inventory HK-6, lines L-K4 and L-K5). Ported from claude-org-ja's
//! `.hooks/check-worker-boundary.sh` with the cases of its test.
//!
//! The folder is `CLAUDE_PROJECT_DIR`, which Claude Code gives its hooks: the folder the agent was
//! started in, a worker's worktree. Without it the hook refuses. Paths are compared after
//! resolving symbolic links and `..` (as `realpath -m`), so a path that climbs out is refused.
//! Unlike the original, nothing outside the folder takes a note: a worker hands its note in its
//! done report.
//!
//! The file tools only: a Bash command that writes is bounded by the sandbox's write surface.

use super::Refusal;
use serde_json::Value;
use std::path::{Component, Path, PathBuf};

/// Files in the folder that configure the agent itself.
pub(crate) const LOCKED: &[&str] = &[
    ".claude/settings.json",
    ".claude/settings.local.json",
    ".mcp.json",
];

/// The path the file tool will open, byte for byte (a trimmed name could be another file):
/// `file_path`, or `notebook_path` when `file_path` is absent, null or empty; empty when neither
/// is given. A key read whose value is not a string is refused. `worker-boundary` and
/// `secretary-boundary` both read the path here (Issue 1090).
pub fn tool_path(payload: &Value) -> Result<String, Refusal> {
    let given = |key: &str| match payload.pointer(&format!("/tool_input/{key}")) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => Err(Refusal::new(
            super::FAIL_CLOSED,
            "the hook payload",
            format!("the file tool's {key} is not a string"),
        )),
    };
    let path = given("file_path")?;
    if path.is_empty() {
        return given("notebook_path");
    }
    Ok(path)
}

pub fn check(payload: &Value) -> Result<(), Refusal> {
    let path = tool_path(payload)?;
    let root = std::env::var("CLAUDE_PROJECT_DIR").unwrap_or_default();
    if root.is_empty() {
        return Err(Refusal::new(
            crate::lines::L_K4,
            "CLAUDE_PROJECT_DIR unset",
            "CLAUDE_PROJECT_DIR is not set, so the agent's folder is not known",
        ));
    }
    if path.is_empty() {
        return Err(Refusal::new(
            super::FAIL_CLOSED,
            "the hook payload",
            "the file tool's payload has no file_path",
        ));
    }
    let file = resolve(Path::new(&path));
    let root = resolve(Path::new(&root));
    // A locked file may be a link to another file in the folder: that file is locked too.
    if LOCKED
        .iter()
        .any(|l| file == root.join(l) || file == resolve(&root.join(l)))
    {
        return Err(Refusal::new(
            crate::lines::L_K5,
            path.clone(),
            format!(
                "{path} configures this agent (its settings carry the guard hooks); ask the secretary instead"
            ),
        ));
    }
    if file.starts_with(&root) && file != root {
        return Ok(());
    }
    if let Some(home) = std::env::var_os("HOME") {
        let plans = resolve(&Path::new(&home).join(".claude/plans"));
        if file.starts_with(&plans) && file != plans {
            return Ok(());
        }
    }
    Err(Refusal::new(
        crate::lines::L_K4,
        path.clone(),
        format!(
            "{path} is outside this agent's folder {}; write only inside it",
            root.display()
        ),
    ))
}

/// `path` made absolute, with symbolic links of its existing part resolved and `.` and `..`
/// applied, as `realpath -m` does.
pub fn resolve(path: &Path) -> PathBuf {
    resolve_links(path, 0)
}

/// `resolve`, following at most 40 links that point to a missing file, as the kernel does.
fn resolve_links(path: &Path, depth: usize) -> PathBuf {
    let mut out = if path.is_absolute() {
        PathBuf::from("/")
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
    };
    let mut exists = true;
    for c in path.components() {
        match c {
            Component::Normal(name) => {
                out.push(name);
                if exists {
                    match std::fs::canonicalize(&out) {
                        Ok(real) => out = real,
                        // A link to a missing file: a write creates its target, so the path is
                        // the target's (makiba's addition; `realpath -m` follows it too).
                        Err(_) => match std::fs::read_link(&out) {
                            Ok(target) if depth < 40 => {
                                let parent = out.parent().unwrap_or(Path::new("/")).to_path_buf();
                                out = resolve_links(&parent.join(target), depth + 1);
                                exists = false;
                            }
                            _ => exists = false,
                        },
                    }
                }
            }
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    out
}
