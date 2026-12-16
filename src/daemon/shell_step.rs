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
//! - `install` (Issue 2217; `cargo install` of a released `version`): the installed binary (the
//!   file the command writes, `~/.local/bin/makiba --version`) reads that version or a newer one; `done_at` is
//!   when makibad saw it. With `after`, only once the step it follows is no longer escalated.
//! - `setup` (`makiba setup <OWNER/NAME>`): a `setup_applied` of that repository (compared
//!   ignoring case) later than `from`, counted as for a restart. A setup that finds nothing to
//!   apply records nothing, so its step stays until the secretary withdraws it.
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

/// The kinds of step (`context.shell.step`).
pub const STEPS: [&str; 4] = ["setting", "install", "setup", "restart"];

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

/// The command that installs the release `version` (`X.Y.Z`), one fixed form; `None` for any
/// other text (Issue 2217).
pub fn install_line(version: &str) -> Option<String> {
    crate::upgrade::is_version(version).then(|| {
        format!(
            "cargo install --locked --force --git https://github.com/suisya-systems/makiba --tag v{version} --bin makiba --root ~/.local makiba"
        )
    })
}

/// The command `makiba setup <repo>` for `repo` as `OWNER/NAME`; `None` for any other text
/// (Issue 2217): the owner is letters, digits and `-` and does not start with `-`, the name a
/// plain name.
pub fn setup_line(repo: &str) -> Option<String> {
    let (owner, name) = repo.split_once('/')?;
    let owner_ok = !owner.is_empty()
        && !owner.starts_with('-')
        && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    (owner_ok && plain(name)).then(|| format!("makiba setup {repo}"))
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
        "install" => install_line(shell["version"].as_str()?),
        "setup" => setup_line(shell["repo"].as_str()?),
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
    let context = PendingContext::lossy(&context);
    // After an install, the restart may come before makibad saw the install done: it counts from
    // its own recording, and only a start of that version or a newer one (`install_before`).
    if shell["how"] == "restart" && context.shell().is_some_and(|s| s["step"] == "install") {
        return Ok(Some(step.created_at.clone()));
    }
    let done_at = context.done_at().map(String::from);
    Ok(Some(match done_at {
        Some(at) if at > step.created_at => at,
        _ => step.created_at.clone(),
    }))
}

/// The version of the install step that `shell`'s `after` names, `None` when it follows none.
fn install_before(w: &StateWriter, shell: &Value) -> Result<Option<String>> {
    // Only `makiba restart`: a down_up counts from the install's done time, as its cycle is
    // its own evidence.
    let (Some(after), "restart") = (shell["after"].as_i64(), shell["how"].as_str().unwrap_or(""))
    else {
        return Ok(None);
    };
    let context: Option<String> = w
        .conn()
        .query_row(
            "SELECT context_json FROM pending WHERE id = ?1",
            [after],
            |r| r.get(0),
        )
        .optional()?;
    Ok(context.and_then(|c| {
        let c = PendingContext::lossy(&c);
        let s = c.shell()?;
        (s["step"] == "install")
            .then(|| s["version"].as_str().map(String::from))
            .flatten()
    }))
}

/// The version in what `makiba --version` printed (`makiba 0.6.0`, or the bare `0.6.0`).
fn version_in(out: &str) -> Option<String> {
    let out = out.trim();
    let v = out.strip_prefix("makiba ").unwrap_or(out).trim();
    crate::upgrade::is_version(v).then(|| v.to_string())
}

/// The version the installed binary prints for `--version`: the file the install command writes
/// (`~/.local/bin/makiba`, the `--root ~/.local` of [`install_line`]), run for at most three
/// seconds and at most once in two seconds. `None` when it cannot be run, prints no version, or
/// was run lately.
pub fn installed_version() -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|at| at.elapsed() < Duration::from_secs(2)) {
            return None;
        }
        *last = Some(Instant::now());
    }
    let file = std::path::Path::new(&std::env::var_os("HOME")?)
        .join(".local")
        .join("bin")
        .join("makiba");
    let mut child = Command::new(file)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let status = loop {
        if let Some(s) = child.try_wait().ok()? {
            break s;
        }
        if std::time::Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let mut out = String::new();
    child
        .stdout
        .take()?
        .take(256)
        .read_to_string(&mut out)
        .ok()?;
    status.success().then(|| version_in(&out)).flatten()
}

/// When a setup step is done: the first `setup_applied` of `repo` later than `from`.
fn setup_done(w: &StateWriter, repo: &str, from: &str) -> Result<Option<String>> {
    Ok(w.conn().query_row(
        "SELECT min(occurred_at) FROM events
         WHERE kind = 'setup_applied' AND occurred_at > ?2
           AND lower(json_extract(payload_json, '$.repo')) = lower(?1)",
        params![repo, from],
        |r| r.get(0),
    )?)
}

/// SQLite's now, the clock of every time here.
fn now(w: &StateWriter) -> Result<String> {
    Ok(w.conn()
        .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| {
            r.get(0)
        })?)
}

/// When a restart step is done, counted from `from`.
fn restart_done(
    w: &StateWriter,
    how: &str,
    from: &str,
    min_version: Option<&str>,
) -> Result<Option<String>> {
    let started_since = |since: &str, strict: bool| -> Result<Option<String>> {
        let op = if strict { ">" } else { ">=" };
        let mut q = w.conn().prepare(&format!(
            "SELECT occurred_at, json_extract(payload_json, '$.version') FROM events
             WHERE kind = 'dispatcher_started' AND occurred_at {op} ?1 ORDER BY occurred_at"
        ))?;
        let rows = q
            .query_map([since], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows.into_iter().find_map(|(at, version)| {
            let fits = min_version.is_none_or(|want| {
                version
                    .as_deref()
                    .is_some_and(|v| crate::upgrade::not_newer(want, v))
            });
            fits.then_some(at)
        }))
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
            Some("install") => format!(
                "The installed makiba reads version {}",
                shell["version"].as_str().unwrap_or_default()
            ),
            Some("setup") => format!(
                "Setup of {} was applied",
                shell["repo"].as_str().unwrap_or_default()
            ),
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
    settle_with(w, &installed_version)
}

/// [`settle`] with `installed` as the reader of the installed binary's version, asked at most
/// once per pass and only while an install step is open (Issue 2217). Steps are judged in the
/// order setting, install, restart, setup, so a step that follows another sees it done in the
/// same pass.
pub fn settle_with(w: &StateWriter, installed: &dyn Fn() -> Option<String>) -> Result<usize> {
    let mut withdrawn = 0;
    let mut version: Option<Option<String>> = None;
    for kind in ["setting", "install", "restart", "setup"] {
        for step in open_steps(w)? {
            let Some(shell) = step.context.shell().cloned() else {
                continue;
            };
            if shell["step"] != kind {
                continue;
            }
            let (done, at) = if kind == "setting" {
                ("read_back", setting_done(w, &shell)?)
            } else {
                let Some(from) = restart_from(w, &step, &shell)? else {
                    continue;
                };
                match kind {
                    "install" => {
                        let found = version.get_or_insert_with(installed);
                        let want = shell["version"].as_str().unwrap_or_default();
                        let reads = found
                            .as_deref()
                            .is_some_and(|f| crate::upgrade::not_newer(want, f));
                        ("installed", if reads { Some(now(w)?) } else { None })
                    }
                    "setup" => (
                        "setup_applied",
                        setup_done(w, shell["repo"].as_str().unwrap_or_default(), &from)?,
                    ),
                    _ => {
                        let want = install_before(w, &shell)?;
                        (
                            "started",
                            restart_done(
                                w,
                                shell["how"].as_str().unwrap_or_default(),
                                &from,
                                want.as_deref(),
                            )?,
                        )
                    }
                }
            };
            if let Some(at) = at
                && withdraw_done(w, &step, &shell, done, &at)?
            {
                withdrawn += 1;
            }
        }
    }
    Ok(withdrawn)
}

/// The step `shell` as the status read shows it.
pub fn shown(shell: &Value) -> Value {
    json!({
        "step": shell["step"], "key": shell["key"], "project": shell["project"],
        "version": shell["version"], "repo": shell["repo"],
        "value": shell["value"], "how": shell["how"], "after": shell["after"],
        "task": shell["task"], "command": shell["command"],
    })
}

#[cfg(test)]
mod tests {
    use super::{settle_with, version_in};
    use crate::db::writer::{NewEvent, StateWriter};
    use serde_json::json;

    fn step(w: &StateWriter, shell: serde_json::Value) -> i64 {
        let context = json!({"by": super::BY, "shell": shell, "why": "w"});
        w.conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json, status)
                 VALUES (NULL, 'question', 'q', ?1, 'escalated')",
                [context.to_string()],
            )
            .unwrap();
        w.conn().last_insert_rowid()
    }

    #[test]
    fn a_restart_after_an_install_counts_a_start_of_that_version_made_before_it_was_seen() {
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        let install = step(&w, json!({"step": "install", "version": "0.6.0"}));
        let restart = step(
            &w,
            json!({"step": "restart", "how": "restart", "after": install}),
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
        let start = |version: &str| {
            w.append_event(&NewEvent {
                kind: "dispatcher_started",
                actor: Some("makibad"),
                payload: Some(&json!({"version": version})),
                ..Default::default()
            })
            .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        // A start of the old version is no evidence; the new version's start is, though makibad
        // saw the installed file only after it.
        start("0.5.6");
        assert_eq!(settle_with(&w, &|| None).unwrap(), 0);
        start("0.6.0");
        assert_eq!(settle_with(&w, &|| Some("0.6.0".into())).unwrap(), 2);
        let status = |id: i64| -> String {
            w.conn()
                .query_row("SELECT status FROM pending WHERE id = ?1", [id], |r| {
                    r.get(0)
                })
                .unwrap()
        };
        assert_eq!(status(install), "withdrawn");
        assert_eq!(status(restart), "withdrawn");
    }

    #[test]
    fn a_down_up_after_an_install_is_not_done_by_a_plain_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        let install = step(&w, json!({"step": "install", "version": "0.6.0"}));
        let down_up = step(
            &w,
            json!({"step": "restart", "how": "down_up", "after": install}),
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
        w.append_event(&NewEvent {
            kind: "dispatcher_started",
            actor: Some("makibad"),
            payload: Some(&json!({"version": "0.6.0"})),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(settle_with(&w, &|| Some("0.6.0".into())).unwrap(), 1);
        let status: String = w
            .conn()
            .query_row("SELECT status FROM pending WHERE id = ?1", [down_up], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(status, "escalated");
    }

    #[test]
    fn the_version_is_read_from_what_makiba_prints() {
        assert_eq!(version_in("makiba 0.6.0\n").as_deref(), Some("0.6.0"));
        assert_eq!(version_in("0.6.0").as_deref(), Some("0.6.0"));
        assert_eq!(version_in("makiba 0.6"), None);
        assert_eq!(version_in("other 0.6.0"), None);
    }
}
