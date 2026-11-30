//! Issue 701: the acts of `makiba approval-key --make` that were recorded only in
//! `approval-key.log` beside the ledger (the ledger could not be written then) are taken into the
//! ledger at makibad's start, each as an `approval_key_made` event with `from_log` {file, line}.
//! The file is only read: it keeps its lines, and a line whose exact text an event already holds
//! is not taken again.

use crate::db::writer::{NewEvent, StateWriter};
use serde_json::{Value, json};
use std::path::Path;

/// The file beside the ledger that `approval-key --make` appends to.
pub const LOG: &str = "approval-key.log";

/// Take every complete line of `<dir>/approval-key.log` that no `approval_key_made` event holds
/// into the ledger, in one transaction. The number taken; no file is 0. A link at the file's
/// place is never followed.
pub fn take_in(w: &StateWriter, dir: &Path) -> Result<usize, String> {
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt;
    let path = dir.join(LOG);
    let mut f = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(format!("cannot open {}: {e}", path.display())),
    };
    if !f.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    let mut text = String::new();
    f.read_to_string(&mut text)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    // A line still being appended (no newline yet) waits for the next start.
    let complete = match text.rfind('\n') {
        Some(end) => &text[..end],
        None => "",
    };
    let lines: Vec<&str> = complete.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.is_empty() {
        return Ok(0);
    }
    let file = path.to_string_lossy().into_owned();
    w.transaction(|w| {
        let mut taken: std::collections::HashSet<String> = {
            let mut s = w
                .conn()
                .prepare("SELECT payload_json FROM events WHERE kind = 'approval_key_made'")?;
            s.query_map([], |r| r.get::<_, String>(0))?
                .filter_map(|p| p.ok())
                .filter_map(|p| serde_json::from_str::<Value>(&p).ok())
                .filter_map(|v| v["from_log"]["line"].as_str().map(String::from))
                .collect()
        };
        let mut n = 0;
        for line in &lines {
            if taken.contains(*line) {
                continue;
            }
            let mut payload = match serde_json::from_str::<Value>(line) {
                Ok(Value::Object(mut fields)) => {
                    fields.remove("kind");
                    Value::Object(fields)
                }
                _ => json!({}),
            };
            payload["from_log"] = json!({"file": file, "line": line});
            w.append_event(&NewEvent {
                kind: "approval_key_made",
                actor: Some("person"),
                payload: Some(&payload),
                ..Default::default()
            })?;
            taken.insert((*line).to_string());
            n += 1;
        }
        Ok(n)
    })
    .map_err(|e| e.to_string())
}
