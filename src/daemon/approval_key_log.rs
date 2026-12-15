//! Issue 701: the acts of `makiba approval-key --make` that were recorded only in
//! `approval-key.log` beside the ledger (the ledger could not be written then) are taken into the
//! ledger at makibad's start, and by `makiba up` beside a running makibad (Issue 1034), each as an
//! `approval_key_made` event with `from_log` {file, line}. Issue 1051: the secretary is told of
//! each, in the same transaction, with the notice `approval-key --make` itself sends (Issue 702),
//! so what the secretary learns does not depend on where the act was first recorded.
//! The file is only read: it keeps its lines, and a line whose exact text an event already holds
//! is not taken again.

use crate::db::writer::{NewEvent, StateWriter};
use serde_json::{Value, json};
use std::path::Path;

/// The file beside the ledger that `approval-key --make` appends to.
pub const LOG: &str = "approval-key.log";

/// The notice to the secretary of the key `approval-key --make` made at `path`, recorded as event
/// `id` with `payload` (Issue 702): its path and its line for `.github/acceptance-approvers`, or
/// why that line could not be read.
pub(crate) fn made_notice(path: &str, id: i64, payload: &Value) -> String {
    let line = match payload["public"].as_str() {
        Some(line) => format!("Its line for .github/acceptance-approvers: {line}"),
        None => format!(
            "Its line for .github/acceptance-approvers could not be read: {}",
            payload["public_error"].as_str().unwrap_or("-")
        ),
    };
    format!(
        "The person made the approval key at {path} with makiba approval-key --make (event {id}, \
         approval_key_made). {line}"
    )
}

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
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    // A line still being appended (no newline yet) waits for the next start; it is cut off as
    // bytes, before decoding, so a tail cut inside a character holds back no complete line.
    let end = bytes.iter().rposition(|b| *b == b'\n').unwrap_or(0);
    let complete = String::from_utf8_lossy(&bytes[..end]);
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
            let id = w.append_event(&NewEvent {
                kind: "approval_key_made",
                actor: Some("person"),
                payload: Some(&payload),
                ..Default::default()
            })?;
            let path = payload["path"].as_str().unwrap_or("-");
            crate::daemon::door::person_act(w, None, &made_notice(path, id, &payload))?;
            taken.insert((*line).to_string());
            n += 1;
        }
        Ok(n)
    })
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tail cut inside a multibyte character keeps no complete line before it from being taken.
    #[test]
    fn a_cut_multibyte_tail_does_not_hold_back_the_complete_lines() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        let mut bytes = b"{\"kind\":\"approval_key_made\",\"scan\":\"\xc3\xa9\"}\n".to_vec();
        bytes.extend_from_slice(b"{\"scan\":\"\xc3");
        std::fs::write(dir.path().join(LOG), &bytes).unwrap();
        assert_eq!(take_in(&w, dir.path()), Ok(1));
        assert_eq!(take_in(&w, dir.path()), Ok(0));
        assert_eq!(std::fs::read(dir.path().join(LOG)).unwrap(), bytes);
    }
}
