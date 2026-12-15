//! `makiba hook auto-refused` (Issue 1473): a worker's `PermissionDenied` hook, run by Claude Code
//! after its auto mode refused a tool call. It records the refusal for makibad and does nothing
//! else: it prints nothing, so it never sends that event's `retry`, and always exits 0, also on
//! input it cannot read. The refusal stands.
//!
//! The record is one file, `<hooks path>/auto-refused/<task>/<tool_use_id>.json`, beside the
//! full-suite markers, where a worker's sandbox cannot write; `daemon::auto_refused` takes it in.
//!
//! `makiba hook auto-refused secretary` is the secretary's (Issue 1586), which has no task and no
//! repository: its record is `<state>/git-hooks/auto-refused-secretary/<tool_use_id>.json`, the
//! state folder named by `MAKIBA_STATE_DIR` as its launch sets it, where its sandbox cannot write.

use serde_json::{Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

/// The folder of the records under the hooks path.
pub const DIR: &str = "auto-refused";

/// The folder of the secretary's records under the hooks path, apart from the tasks' folders.
pub const SECRETARY_DIR: &str = "auto-refused-secretary";

/// `who` is the hook's argument: none for a worker, `secretary` for the secretary.
pub fn main(who: Option<&str>) -> ExitCode {
    let mut raw = Vec::new();
    if std::io::stdin().read_to_end(&mut raw).is_ok()
        && let Ok(payload) = super::read_payload(&raw)
    {
        let _ = keep(&payload, who);
    }
    ExitCode::SUCCESS
}

/// Writes the record of `payload`, or says why it could not.
fn keep(payload: &Value, who: Option<&str>) -> Result<(), String> {
    if super::field(payload, "/hook_event_name") != "PermissionDenied" {
        return Err("not a PermissionDenied event".into());
    }
    let id: String = super::field(payload, "/tool_use_id")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let tool = super::field(payload, "/tool_name");
    if id.is_empty() || tool.is_empty() {
        return Err("no tool call is named".into());
    }
    // Issue 2200: the call never ran; the tracked-files check takes its record for no call.
    if who.is_none() {
        super::tracked_files::mark_refused(&id);
    }
    // The whole step (Issue 1496): a Bash command, to its last character (Issue 1855: a final
    // newline is kept), else the tool's input.
    let mut step = String::new();
    if tool == "Bash" {
        step = payload["tool_input"]["command"]
            .as_str()
            .unwrap_or_default()
            .to_string();
    }
    if step.is_empty() {
        step = payload["tool_input"].to_string();
    }
    let to = match who {
        None => of_the_task(payload)?,
        Some("secretary") => std::env::var_os("MAKIBA_STATE_DIR")
            .map(PathBuf::from)
            .filter(|s| s.is_absolute())
            .ok_or("no state folder is named")?
            .join("git-hooks")
            .join(SECRETARY_DIR),
        Some(_) => return Err("no such role".into()),
    };
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_millis() as u64;
    let record = json!({
        "tool": tool, "step": step, "reason": super::field(payload, "/reason"),
        "tool_use_id": id, "at_ms": at,
    });
    let io = |e: std::io::Error| e.to_string();
    std::fs::create_dir_all(&to).map_err(io)?;
    // Whole or not at all: makibad reads only `.json`.
    let part = to.join(format!("{id}.part"));
    std::fs::write(&part, record.to_string()).map_err(io)?;
    std::fs::rename(&part, to.join(format!("{id}.json"))).map_err(io)
}

/// The folder of a worker's records: its task's, found through its repository.
fn of_the_task(payload: &Value) -> Result<PathBuf, String> {
    let dir = folder(payload);
    let hooks = git(&dir, &["config", "--get", "core.hooksPath"])?;
    let common = git(
        &dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let task = Path::new(&common).file_name().ok_or("no git folder")?;
    Ok(Path::new(&hooks).join(DIR).join(task))
}

// `git` and `folder` are as in `full_suite`.
fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .trim_end_matches('\n')
        .to_string())
}

/// The agent's folder: `CLAUDE_PROJECT_DIR`, else the payload's `cwd`, else the current folder.
fn folder(payload: &Value) -> PathBuf {
    if let Some(d) = std::env::var_os("CLAUDE_PROJECT_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    let cwd = super::field(payload, "/cwd");
    if !cwd.is_empty() {
        return PathBuf::from(cwd);
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}
