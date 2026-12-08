//! A refusal of a Claude Code hook left for makibad to count (Issue 274): one file,
//! `<prefix>@<time>-<pid>.json`, the prefix named by the variable [`VAR`] that makibad writes into
//! each launch's settings: `<state>/git-hooks/hook-refused/<agent>`, outside every agent's write
//! surface. It holds the hook and the line only, never the matched text. A record that cannot be
//! written is dropped: the refusal stands as it is.

use super::Refusal;
use serde_json::json;
use std::path::PathBuf;

/// The variable that holds a record's path prefix.
pub const VAR: &str = "MAKIBA_REFUSAL_RECORD";

/// The folder of the records under the hooks path.
pub const DIR: &str = "hook-refused";

pub(super) fn keep(hook: &str, refusal: &Refusal) {
    let Some(prefix) = std::env::var_os(VAR).filter(|p| PathBuf::from(p).is_absolute()) else {
        return;
    };
    let Ok(at) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) else {
        return;
    };
    let record = json!({
        "hook": hook, "line": refusal.line.to_string(), "at_ms": at.as_millis() as u64,
    });
    // Names are joined as text: a task id may hold a dot.
    let named = |end: &str| {
        let mut path = prefix.clone();
        path.push(format!("@{}-{}.{end}", at.as_nanos(), std::process::id()));
        PathBuf::from(path)
    };
    // Whole or not at all: makibad reads only `.json`.
    let part = named("part");
    if let Some(dir) = part.parent()
        && std::fs::create_dir_all(dir).is_ok()
        && std::fs::write(&part, record.to_string()).is_ok()
    {
        let _ = std::fs::rename(&part, named("json"));
    }
}
