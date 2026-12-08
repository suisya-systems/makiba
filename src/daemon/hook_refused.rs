//! The refusals of the Claude Code hooks (Issue 274): each record file that
//! `hooks::refusal_record` left is taken in as the event `hook_refused`, dated at the refusal, and
//! removed. `makiba holder-cost` counts them by line.

use crate::db::Result;
use crate::db::writer::{NewEvent, StateWriter};
use crate::hooks::refusal_record::DIR;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub struct HookRefused {
    dir: PathBuf,
}

impl HookRefused {
    /// The pass of the organization whose state folder is `state`.
    pub fn new(state: &Path) -> HookRefused {
        HookRefused {
            dir: state.join("git-hooks").join(DIR),
        }
    }

    pub fn pass(&self, w: &StateWriter) -> Result<()> {
        // A folder that is not there, or cannot be read, holds nothing to take in.
        for file in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let path = file.path();
            if path.extension().is_none_or(|x| x != "json") {
                continue;
            }
            let name = file.file_name().to_string_lossy().into_owned();
            let record = std::fs::read(&path)
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
            // Removed first: a file that cannot be removed must not be counted on every pass.
            if let Err(e) = std::fs::remove_file(&path) {
                eprintln!("makibad: the hook's record {}: {e}", path.display());
                continue;
            }
            let (Some(v), Some((agent, _))) = (record, name.rsplit_once('@')) else {
                eprintln!(
                    "makibad: the hook's record {} cannot be read",
                    path.display()
                );
                continue;
            };
            take(w, agent, &v)?;
        }
        Ok(())
    }
}

fn take(w: &StateWriter, agent: &str, v: &Value) -> Result<()> {
    let at: Option<String> = w.conn().query_row(
        "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1 / 1000.0, 'unixepoch')",
        [v["at_ms"].as_i64()],
        |r| r.get(0),
    )?;
    let task = agent.strip_prefix(crate::spec::WORKER_AGENT_PREFIX);
    w.append_event(&NewEvent {
        kind: "hook_refused",
        actor: Some("makibad"),
        run_task_id: task,
        payload: Some(&json!({
            "task_id": task, "agent": agent, "hook": v["hook"], "line": v["line"],
        })),
        occurred_at: at.as_deref(),
        ..Default::default()
    })?;
    Ok(())
}
