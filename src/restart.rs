//! `makiba restart` (Issue 1228, spec section 12): the person's request that the running
//! `makibad` re-execute the file at the path it was started from, so that a rebuilt or reinstalled
//! `makiba` runs without `makiba down` and `makiba up`. The runs, their terminals and the base are
//! kept: the restart is a stop as on a signal and a start of the same process image's path.
//!
//! The person key, not the environment, is the authority: the verb is a door verb, and unlike
//! `up` and `down` it does not refuse a shell that holds the base's variables, so a program the
//! base starts (the base's own exec) can run it. No agent role lists it, and the operator is
//! refused at the door.
//!
//! The request carries an `idem` of its own, so that an answer lost when the old image execs is
//! found again in the ledger. The verb returns once: the request's row is `done` (makibad marks
//! it after its `dispatcher_stopped`), a `dispatcher_started` newer than the newest
//! `dispatcher_stopped` is recorded, the dispatcher is subscribed, and the door answers with the
//! build of the file at the path.

use crate::cli::{ask_idem, exit};
use crate::spec::ErrorKind;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

/// How long the verb waits for the new image: a watchdog over a hang, not the condition.
const WAIT: Duration = Duration::from_secs(60);

fn fail(kind: ErrorKind, message: &str) -> ExitCode {
    eprintln!("makiba: {}: {message}", kind.as_str());
    exit(kind.exit_code())
}

/// The idem of this request: the process and the time, never reused.
fn idem() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("restart-{}-{nanos}", std::process::id())
}

fn ledger(dir: &Path) -> Option<Connection> {
    let c =
        Connection::open_with_flags(dir.join("state.db"), OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    c.busy_timeout(Duration::from_secs(5)).ok()?;
    Some(c)
}

/// The status and the kept answer of the request recorded under `idem`, if it was recorded.
fn recorded(dir: &Path, idem: &str) -> Option<(String, Option<String>)> {
    ledger(dir)?
        .query_row(
            "SELECT status, result_json FROM commands WHERE verb = 'restart' AND idem = ?1",
            [idem],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .ok()
        .flatten()
}

/// Whether the new image runs: the request is `done`, a `dispatcher_started` is newer than the
/// newest `dispatcher_stopped`, and the dispatcher row says subscribed.
fn restarted(dir: &Path, idem: &str) -> bool {
    let Some(c) = ledger(dir) else { return false };
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM commands WHERE verb = 'restart' AND idem = ?1
                          AND status = 'done')
            AND (SELECT max(id) FROM events WHERE kind = 'dispatcher_started')
                > coalesce((SELECT max(id) FROM events WHERE kind = 'dispatcher_stopped'), 0)
            AND EXISTS (SELECT 1 FROM dispatcher WHERE id = 1 AND subscribed = 1)",
        [idem],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

fn digest_of(path: &Path) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    crate::build::hash(&mut f).ok()
}

/// `makiba restart`.
pub fn main() -> ExitCode {
    let dir = crate::daemon::state_dir();
    let log = dir.join("makibad.log");
    let start = std::fs::metadata(&log).map_or(0, |m| m.len());
    let idem = idem();
    let answer = match ask_idem("restart", json!({}), Some(&idem)) {
        Ok(a) => a,
        Err((kind, message, false)) => return fail(kind, &message),
        // Written, and the answer lost: the ledger says whether it was accepted.
        Err((kind, message, true)) => match recorded(&dir, &idem) {
            Some((status, Some(kept))) if status != "rejected" => {
                serde_json::from_str::<Value>(&kept)
                    .map(|v| json!({"ok": true, "result": v["result"].clone()}))
                    .unwrap_or_else(|_| json!({"ok": true, "result": {}}))
            }
            Some((_, kept)) => {
                let e: Value = kept
                    .and_then(|k| serde_json::from_str(&k).ok())
                    .unwrap_or_default();
                json!({"ok": false, "error": e["error"].clone()})
            }
            None => return fail(kind, &message),
        },
    };
    if answer["ok"] != json!(true) {
        let e = &answer["error"];
        let kind = e["kind"].as_str().unwrap_or("internal");
        eprintln!(
            "makiba: {kind}: {}",
            e["message"].as_str().unwrap_or_default()
        );
        if let Some(hint) = e["hint"].as_str().filter(|h| !h.is_empty()) {
            eprintln!("{hint}");
        }
        let code = ErrorKind::ALL
            .iter()
            .find(|k| k.as_str() == kind)
            .map_or(ErrorKind::Internal.exit_code(), |k| k.exit_code());
        return exit(code);
    }
    let path = answer["result"]["path"].as_str().map(PathBuf::from);
    let pid = answer["result"]["pid"].as_u64();
    let want = path.as_deref().and_then(digest_of);
    let until = Instant::now() + WAIT;
    while Instant::now() < until {
        if restarted(&dir, &idem) {
            // The door that answers now is the new image's, of the file at the path.
            if let Ok(a) = ask_idem("status", json!({}), None)
                && a["ok"] == json!(true)
                && (want.is_none() || a["build"].as_str() == want.as_deref())
            {
                let _ = std::io::Write::write_all(
                    &mut std::io::stdout(),
                    format!(
                        "makibad: restarted onto {} (pid {})\n",
                        path.as_deref()
                            .map_or("its started path".into(), |p| p.display().to_string()),
                        pid.map_or("unknown".into(), |p| p.to_string())
                    )
                    .as_bytes(),
                );
                return ExitCode::SUCCESS;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    fail(
        ErrorKind::Unavailable,
        &format!(
            "makibad did not answer as restarted within {} s; see {}{}",
            WAIT.as_secs(),
            log.display(),
            crate::up::log_tail(&log, start)
        ),
    )
}
