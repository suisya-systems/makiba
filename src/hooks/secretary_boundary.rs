//! `makiba hook secretary-boundary` (Issue 1057): a `PreToolUse` hook on the secretary's file
//! tools (Edit, Write, MultiEdit, NotebookEdit) that lets them write only where its sandbox lets
//! Bash write: its own folder, its memory folder and its launch's temporary folder. Claude Code's
//! file tools are not held by the sandbox, and the secretary keeps the person's own permission
//! mode, so without this hook they wrote any path no deny rule names (`<config>/projects/<slug>/`
//! beside the memory folder, makiba's shared temporary folder).
//!
//! - The folder is `CLAUDE_PROJECT_DIR`, as for `worker-boundary`; its settings files and
//!   `.mcp.json` are refused (line L-K5).
//! - The memory folder is `MAKIBA_SECRETARY_MEMORY`, which makibad writes into this hook's
//!   command (`agents::set_memory_dir`): the folder it chose, not one derived again from an
//!   environment the base may have changed. Unset, no memory folder is let through.
//! - The temporary folder is `TMPDIR`, which the launch's environment names (Issue 243).
//!
//! Paths are compared after resolving symbolic links and `..`, as `worker-boundary` does.

use super::Refusal;
use super::worker_boundary::{LOCKED, resolve};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The variable of the hook's command that names the secretary's memory folder.
pub const MEMORY_VAR: &str = "MAKIBA_SECRETARY_MEMORY";

pub fn check(payload: &Value) -> Result<(), Refusal> {
    let mut path = super::field(payload, "/tool_input/file_path");
    if path.is_empty() {
        path = super::field(payload, "/tool_input/notebook_path");
    }
    let root = std::env::var("CLAUDE_PROJECT_DIR").unwrap_or_default();
    if root.is_empty() {
        return Err(Refusal::new(
            "L-K5",
            "CLAUDE_PROJECT_DIR unset",
            "CLAUDE_PROJECT_DIR is not set, so the secretary's folder is not known",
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
    if LOCKED
        .iter()
        .any(|l| file == root.join(l) || file == resolve(&root.join(l)))
    {
        return Err(Refusal::new(
            "L-K5",
            path.clone(),
            format!("{path} configures this agent (its settings carry the guard hooks)"),
        ));
    }
    let mut folders: Vec<PathBuf> = vec![root];
    folders.extend(
        [MEMORY_VAR, "TMPDIR"]
            .iter()
            .filter_map(|v| std::env::var(v).ok().filter(|d| !d.is_empty()))
            .map(|d| resolve(Path::new(&d))),
    );
    if folders.iter().any(|d| file.starts_with(d) && file != *d) {
        return Ok(());
    }
    let shown: Vec<String> = folders.iter().map(|d| d.display().to_string()).collect();
    Err(Refusal::new(
        "L-K5",
        path.clone(),
        format!(
            "{path} is outside the secretary's own folders ({}); write only inside them",
            shown.join(", ")
        ),
    ))
}
