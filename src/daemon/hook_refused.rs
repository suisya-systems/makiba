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
            // A read that fails may succeed later: the file stays. A record is written whole,
            // so one that was read and is not a record never becomes one, and goes.
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("makibad: the hook's record {}: {e}", path.display());
                    continue;
                }
            };
            let record = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .filter(|v| v["at_ms"].is_u64());
            match (record, name.rsplit_once('@')) {
                // The file goes only once the ledger holds its event; a later pass tries again.
                (Some(v), Some((agent, _))) => {
                    if let Err(e) = w.transaction(|w| take(w, &name, agent, &v)) {
                        eprintln!("makibad: the hook's record {}: {e}", path.display());
                        continue;
                    }
                }
                _ => eprintln!(
                    "makibad: the hook's record {} cannot be read",
                    path.display()
                ),
            }
            if let Err(e) = std::fs::remove_file(&path) {
                eprintln!("makibad: the hook's record {}: {e}", path.display());
            }
        }
        Ok(())
    }
}

/// The event of the record `v` in the file `name`, unless it is there already.
fn take(w: &StateWriter, name: &str, agent: &str, v: &Value) -> Result<()> {
    let at: String = w.conn().query_row(
        "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1 / 1000.0, 'unixepoch')",
        [v["at_ms"].as_i64()],
        |r| r.get(0),
    )?;
    // Looked up by its time, which is indexed: the events of the kind only grow.
    let taken: bool = w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE occurred_at = ?1 AND +kind = 'hook_refused'
                          AND json_extract(payload_json, '$.record') = ?2)",
        [&at, name],
        |r| r.get(0),
    )?;
    if taken {
        return Ok(());
    }
    let task = agent.strip_prefix(crate::spec::WORKER_AGENT_PREFIX);
    w.append_event(&NewEvent {
        kind: "hook_refused",
        actor: Some("makibad"),
        run_task_id: task,
        payload: Some(&json!({
            "task_id": task, "agent": agent, "hook": v["hook"], "line": v["line"],
            "record": name,
        })),
        occurred_at: Some(&at),
        ..Default::default()
    })?;
    Ok(())
}
