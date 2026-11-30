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
    let root = std::env::var("CLAUDE_PROJECT_DIR").unwrap_or_default();
    let others: Vec<String> = [MEMORY_VAR, "TMPDIR"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .collect();
    judge(payload, &root, &others)
}

/// `check` with the secretary's folder `root` and its other folders `others` (empty ones are
/// none).
fn judge(payload: &Value, root: &str, others: &[String]) -> Result<(), Refusal> {
    // The path as the tool will open it, byte for byte: a trimmed name could be another file.
    let given = |key: &str| match payload.pointer(&format!("/tool_input/{key}")) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => Err(Refusal::new(
            super::FAIL_CLOSED,
            "the hook payload",
            format!("the file tool's {key} is not a string"),
        )),
    };
    let mut path = given("file_path")?;
    if path.is_empty() {
        path = given("notebook_path")?;
    }
    if root.is_empty() {
        return Err(Refusal::new(
            crate::lines::L_K5,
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
    let root = resolve(Path::new(root));
    if LOCKED
        .iter()
        .any(|l| file == root.join(l) || file == resolve(&root.join(l)))
    {
        return Err(Refusal::new(
            crate::lines::L_K5,
            path.clone(),
            format!("{path} configures this agent (its settings carry the guard hooks)"),
        ));
    }
    let mut folders: Vec<PathBuf> = vec![root];
    folders.extend(
        others
            .iter()
            .filter(|d| !d.is_empty())
            .map(|d| resolve(Path::new(d))),
    );
    if folders.iter().any(|d| file.starts_with(d) && file != *d) {
        return Ok(());
    }
    let shown: Vec<String> = folders.iter().map(|d| d.display().to_string()).collect();
    Err(Refusal::new(
        crate::lines::L_K5,
        path.clone(),
        format!(
            "{path} is outside the secretary's own folders ({}); write only inside them",
            shown.join(", ")
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A link in the secretary's folder whose name ends in a newline, pointing outside: a Write
    /// of it writes the outside file, so it is refused, whatever a trimmed name would resolve to.
    #[test]
    fn a_link_whose_name_ends_in_a_newline_is_judged_by_its_own_name() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("secretary");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let link = root.join("escape\n");
        std::os::unix::fs::symlink(outside.join("target.md"), &link).unwrap();
        let root_text = root.display().to_string();
        for key in ["file_path", "notebook_path"] {
            let payload = json!({"tool_input": {key: link.display().to_string()}});
            assert!(
                judge(&payload, &root_text, &[]).is_err(),
                "{key}: a Write through {link:?} was let through"
            );
        }
        let inside =
            json!({"tool_input": {"file_path": root.join("notes.md").display().to_string()}});
        assert_eq!(judge(&inside, &root_text, &[]), Ok(()));
    }
}
