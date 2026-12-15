//! A step that only the person's own shell can do (Issue 2176): a setting to change, or a restart.
//!
//! The secretary records one with `pending`, action `shell_step` (`door::shell_step`): a pending
//! entry with no run, escalated at once, whose context holds `by` [`BY`] and `shell`, the step's
//! parts and the command makibad built from them ([`line_of`]); the secretary gives no command
//! text. Recording it runs nothing and changes no setting. The entry is on the person's screen as
//! an answer entry with its `shell` and no yes or no to give (the door refuses both), until:
//!
//! - makibad sees it done ([`settle`], a pass of the loop's tick): it withdraws the entry as its
//!   own (`withdrawn_by` makibad, `done`, `done_at`) and tells the secretary once;
//! - or the secretary withdraws it (`pending withdraw`).
//!
//! Done, per step (every time is SQLite's `strftime('%Y-%m-%dT%H:%M:%fZ','now')` of one clock):
//!
//! - a setting: the key reads back the asked value (`language::get`, the newest `config_set`, as
//!   `config get` answers); `done_at` is that `config_set`'s time, when the setting took effect;
//! - a restart counts from `from`: the entry's `created_at`, or, with `after` (a setting step it
//!   must follow), the later of that and the setting step's `done_at`; while that step is still
//!   escalated the restart is not done. A setting step the secretary withdrew holds it no longer;
//! - `restart` (`makiba restart`): a `dispatcher_started` later than `from`;
//! - `down_up` (`makiba down && makiba up`): the `org_sessions` row was suspended after `from`
//!   (`down::suspend`) and resumed whole after that (`up::resume`, which gives every suspended run
//!   a relaunch; status `ACTIVE`), and makibad started at or after the suspension. A `makiba
//!   restart`, or a down followed by a start with no resume, leaves it open. It does not wait for
//!   each relaunched worker to start: a relaunch that fails is shown as any failed launch is.

use crate::db::Result;
use crate::db::writer::StateWriter;
use crate::pending::PendingContext;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

/// The entry's `context.by`.
pub const BY: &str = "shell_step";

/// The settings a step may ask for, each a project's or the organization's. Each is stored as one
/// `config_set` of its own key, so it reads back as `language::get` gives it.
const SETTINGS: [(&str, bool); 8] = [
    ("network_hosts", true),
    ("secretary_read_paths", false),
    ("conversation_language", false),
    ("artifact_language", true),
    ("allowed_repo_owners", false),
    ("required_checks", true),
    ("max_concurrent_workers", false),
    ("renew_idle_minutes", false),
];

/// Whether a step may ask for `key`, and whether it is a project's.
pub fn per_project(key: &str) -> Option<bool> {
    SETTINGS.iter().find(|(k, _)| *k == key).map(|(_, p)| *p)
}

/// `value` of `key` as its own `config set` stores it, or why that set would refuse it.
pub fn normalized(key: &str, value: &str) -> std::result::Result<String, String> {
    use super::language;
    match key {
        "network_hosts" => super::project::hosts_value(value),
        "secretary_read_paths" => crate::hooks::secretary_reads::paths_value(value),
        "conversation_language" | "artifact_language" => {
            let kind = language::kind_of(key).map_or("", |(k, _)| k);
            match language::sentence(kind, value) {
                Some(_) => Ok(value.to_string()),
                None => Err(format!(
                    "{key} is one of {}, not {value:?}",
                    language::codes(kind).join(", ")
                )),
            }
        }
        "allowed_repo_owners" => super::project::owners_value(value)
            .ok_or_else(|| format!("{key} is a comma list of GitHub owners, not {value:?}")),
        "required_checks" => super::required_checks::value(value),
        "max_concurrent_workers" | "renew_idle_minutes" => super::dispatch::capacity_value(value)
            .map(|n| n.to_string())
            .ok_or_else(|| format!("{key} is a whole number from 1, not {value:?}")),
        _ => Err(format!("no shell step sets {key:?}")),
    }
}

/// A project's name as `door::plain_name` takes it.
fn plain(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with(['.', '-'])
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// The command that sets `key` to `value`: `makiba config set <key> <value> [--project <p>]`,
/// the value one shell word (`shell::word`). `None` for a key no step sets, a project given to an
/// organization's key or missing from a project's, a project that is not a plain name, and a value
/// that starts with `-` or holds a control character. An empty value (a list cleared, where
/// [`normalized`] takes it) is the word `''`.
pub fn setting_line(key: &str, value: &str, project: Option<&str>) -> Option<String> {
    let scoped = match (per_project(key)?, project) {
        (true, Some(p)) => plain(p),
        (false, None) => true,
        _ => false,
    };
    let word = !value.starts_with('-') && !value.chars().any(char::is_control);
    if !scoped || !word {
        return None;
    }
    let of = project.map_or_else(String::new, |p| format!(" --project {p}"));
    Some(format!(
        "makiba config set {key} {}{of}",
        crate::shell::word(value)
    ))
}

/// The command of a restart of kind `how`.
pub fn restart_line(how: &str) -> Option<&'static str> {
    match how {
        "down_up" => Some("makiba down && makiba up"),
        "restart" => Some("makiba restart"),
        _ => None,
    }
}

/// The command of a step `shell` (its `step`, `key`, `value`, `project`, `how`), built again from
/// its parts and their checks; `None` when a part fails them.
pub fn line_of(shell: &Value) -> Option<String> {
    match shell["step"].as_str()? {
        "setting" => setting_line(
            shell["key"].as_str()?,
            shell["value"].as_str()?,
            match &shell["project"] {
                Value::Null => None,
                p => Some(p.as_str()?),
            },
        ),
        "restart" => restart_line(shell["how"].as_str()?).map(String::from),
        _ => None,
    }
}

/// An escalated step: its entry's id, `created_at` and context.
struct Open {
    id: i64,
    created_at: String,
    context: PendingContext,
}

fn open_steps(w: &StateWriter) -> Result<Vec<Open>> {
    let mut q = w.conn().prepare(
        "SELECT id, created_at, context_json FROM pending
         WHERE status = 'escalated' AND run_id IS NULL AND json_valid(context_json)
           AND json_extract(context_json, '$.by') = ?1
         ORDER BY id",
    )?;
    let rows = q
        .query_map([BY], |r| {
            Ok(Open {
                id: r.get(0)?,
                created_at: r.get(1)?,
                context: PendingContext::lossy(&r.get::<_, String>(2)?),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// When a setting step is done: the time of the `config_set` that made it read back.
fn setting_done(w: &StateWriter, shell: &Value) -> Result<Option<String>> {
    let (Some(key), Some(value)) = (shell["key"].as_str(), shell["value"].as_str()) else {
        return Ok(None);
    };
    let project = shell["project"].as_str().unwrap_or("");
    let newest: Option<(Option<String>, String)> = w
        .conn()
        .query_row(
            "SELECT json_extract(payload_json, '$.value'), occurred_at FROM events
             WHERE kind = 'config_set' AND json_extract(payload_json, '$.project') = ?1
               AND json_extract(payload_json, '$.key') = ?2
             ORDER BY id DESC LIMIT 1",
            params![project, key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(newest.and_then(|(v, at)| (v.as_deref() == Some(value)).then_some(at)))
}

/// Where a restart's evidence counts from; `None` while the setting step it follows is open.
fn restart_from(w: &StateWriter, step: &Open, shell: &Value) -> Result<Option<String>> {
    let Some(after) = shell["after"].as_i64() else {
        return Ok(Some(step.created_at.clone()));
    };
    let before: Option<(String, String)> = w
        .conn()
        .query_row(
            "SELECT status, context_json FROM pending WHERE id = ?1",
            [after],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((status, context)) = before else {
        return Ok(Some(step.created_at.clone()));
    };
    if status == "escalated" {
        return Ok(None);
    }
    let done_at = PendingContext::lossy(&context).done_at().map(String::from);
    Ok(Some(match done_at {
        Some(at) if at > step.created_at => at,
        _ => step.created_at.clone(),
    }))
}

/// When a restart step is done, counted from `from`.
fn restart_done(w: &StateWriter, how: &str, from: &str) -> Result<Option<String>> {
    let started_since = |since: &str, strict: bool| -> Result<Option<String>> {
        let op = if strict { ">" } else { ">=" };
        Ok(w.conn().query_row(
            &format!(
                "SELECT min(occurred_at) FROM events
                 WHERE kind = 'dispatcher_started' AND occurred_at {op} ?1"
            ),
            [since],
            |r| r.get(0),
        )?)
    };
    match how {
        "restart" => started_since(from, true),
        "down_up" => {
            let session: Option<(Option<String>, Option<String>, String)> = w
                .conn()
                .query_row(
                    "SELECT suspended_at, resumed_at, status FROM org_sessions WHERE id = 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((Some(suspended), Some(resumed), status)) = session else {
                return Ok(None);
            };
            if suspended.as_str() <= from || resumed < suspended || status != "ACTIVE" {
                return Ok(None);
            }
            Ok(started_since(&suspended, false)?.map(|started| started.max(resumed)))
        }
        _ => Ok(None),
    }
}

/// Withdraw step `id` as done, and tell the secretary, in one transaction. Returns whether this
/// call withdrew it.
fn withdraw_done(
    w: &StateWriter,
    step: &Open,
    shell: &Value,
    done: &str,
    done_at: &str,
) -> Result<bool> {
    w.transaction(|w| {
        let changed = w.conn().execute(
            "UPDATE pending SET status = 'withdrawn',
               context_json = json_set(context_json, '$.withdrawn_by', 'makibad',
                                       '$.done', ?2, '$.done_at', ?3)
             WHERE id = ?1 AND status = 'escalated'",
            params![step.id, done, done_at],
        )?;
        if changed != 1 {
            return Ok(false);
        }
        let command = shell["command"].as_str().unwrap_or_default();
        let what = match shell["step"].as_str() {
            Some("setting") => {
                let of = shell["project"]
                    .as_str()
                    .map(|p| format!(" of project {p}"))
                    .unwrap_or_default();
                format!(
                    "Setting {}{of} reads {}",
                    shell["key"].as_str().unwrap_or_default(),
                    shell["value"].as_str().unwrap_or_default()
                )
            }
            _ if shell["how"] == "down_up" => "makiba down and makiba up ran: the suspended runs \
                 were given relaunches and makibad started again"
                .to_string(),
            _ => "makibad started again".to_string(),
        };
        let body = format!(
            "Shell step {id} is done: {command}. {what}. It left the person's screen; no answer \
             is needed.",
            id = step.id
        );
        match shell["task"].as_str() {
            Some(task) => super::door::notice(w, crate::spec::AGENT_SECRETARY, task, &body)?,
            None => super::door::notice_untasked(w, crate::spec::AGENT_SECRETARY, &body)?,
        };
        Ok(true)
    })
}

/// One pass: every escalated step that is done is withdrawn as makibad's and told to the
/// secretary; setting steps first, so a restart that follows one sees it done in the same pass.
/// Returns how many were withdrawn. Reads only the escalated steps; writes nothing when none is
/// done.
pub fn settle(w: &StateWriter) -> Result<usize> {
    let mut withdrawn = 0;
    for step in open_steps(w)? {
        let Some(shell) = step.context.shell().cloned() else {
            continue;
        };
        if shell["step"] != "setting" {
            continue;
        }
        if let Some(at) = setting_done(w, &shell)?
            && withdraw_done(w, &step, &shell, "read_back", &at)?
        {
            withdrawn += 1;
        }
    }
    for step in open_steps(w)? {
        let Some(shell) = step.context.shell().cloned() else {
            continue;
        };
        if shell["step"] != "restart" {
            continue;
        }
        let Some(from) = restart_from(w, &step, &shell)? else {
            continue;
        };
        let how = shell["how"].as_str().unwrap_or_default();
        if let Some(at) = restart_done(w, how, &from)?
            && withdraw_done(w, &step, &shell, "started", &at)?
        {
            withdrawn += 1;
        }
    }
    Ok(withdrawn)
}

/// The step `shell` as the status read shows it.
pub fn shown(shell: &Value) -> Value {
    json!({
        "step": shell["step"], "key": shell["key"], "project": shell["project"],
        "value": shell["value"], "how": shell["how"], "after": shell["after"],
        "task": shell["task"], "command": shell["command"],
    })
}
