//! The door (spec section 3): one request handler and its two entrances. The person's `makiba`
//! uses a Unix socket, one JSON line in and one out. Agents call the tools of an MCP server on
//! 127.0.0.1, one tool per verb, with their token as the key. The same port also carries the
//! channel servers' held requests (`GET /channel/next`, `crate::channel::Hub`).
//!
//! The key is the only thing that says who calls. A request with no key, an empty one, or one
//! that is unknown or revoked is `denied`, whatever process sent it; nothing here takes the
//! absence of a key to mean the person. Peer credentials on the socket are used only to refuse a
//! connection from another user id, before anything is read.
//!
//! Every request with a verb is recorded in `commands` (spec section 5.2) except a `usage` error,
//! and `(actor, idem)` returns the first answer again. The requests are handled one at a time
//! (one lock around the door's own connection to `state.db`).

use crate::base::Base;
use crate::channel::Hub;
use crate::cli::LINE_MAX;
use crate::db::writer::{NewEvent, RunUpsert, StateWriter};
use crate::hooks::{private_repos, private_strings};
use crate::pending::PendingContext;
use crate::spec::{
    AGENT_SECRETARY, DoorError, ErrorKind, KIND_REPORT_DONE, KIND_RUN_CLOSED, Role, Verb,
    close_command, worker_agent_id,
};
use crate::transport::{self, Published, Stream};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The MCP server's one path.
pub const MCP_PATH: &str = "/mcp";
/// The `actor` of a request that carries no valid key.
pub const UNKNOWN_ACTOR: &str = "unknown";
/// Every blocking read and write of a connection gives up after this.
const IO_LIMIT: Duration = Duration::from_secs(5);
/// MCP protocol versions answered as asked; any other gets the first.
const PROTOCOLS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// What a request comes to: the response's `result`, or its `error`.
pub type Response = Result<Value, DoorError>;

pub fn sha256_hex(text: &str) -> String {
    hex_sha256(text.as_bytes())
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A new key: 32 random bytes, hex (spec section 4).
pub fn random_key() -> std::io::Result<String> {
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Make a key for an agent and store only its hash. The key goes into the agent's launch
/// arguments (M3-4), never into its environment.
pub fn issue_key(
    w: &StateWriter,
    role: Role,
    agent_id: &str,
    run_id: Option<i64>,
    spawn_id: Option<&str>,
) -> Result<String, String> {
    let key = random_key().map_err(|e| format!("cannot make a key: {e}"))?;
    w.write(|| {
        w.conn().execute(
            "INSERT INTO agents (agent_id, role, run_id, key_sha256, spawn_id)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![agent_id, role.as_str(), run_id, sha256_hex(&key), spawn_id],
        )
    })
    .map_err(|e| format!("cannot store the key's hash: {e}"))?;
    Ok(key)
}

/// Whether pending entry `id` is of a step auto mode refused (Issue 1473).
fn auto_mode_entry(c: &Connection, id: i64) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending WHERE id = ?1
                          AND json_extract(context_json, '$.stop_line') = ?2)",
        params![id, super::auto_refused::LINE],
        |r| r.get(0),
    )
}

/// Whether a yes to pending entry `id`, of a step auto mode refused, is kept from the worker
/// (Issue 1500): the entry asks whether to end the task, or one that does was answered yes.
fn auto_mode_ends(c: &Connection, id: i64) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending p JOIN pending e ON e.run_id = p.run_id
                        WHERE p.id = ?1 AND json_extract(e.context_json, '$.again') = 1
                          AND (e.id = p.id OR (e.status = 'answered' AND e.answer = 'yes')))",
        [id],
        |r| r.get(0),
    )
}

/// Issue 1473: why `role` may not answer or withdraw the entry `args` names, of a step auto mode
/// refused, or `None`: only the person does, and never typed into the worker's terminal, where the
/// answer would enter the session as the person's own words. (The operator is refused by the
/// entry's `owner` mark.)
fn auto_mode_refusal(
    w: &StateWriter,
    v: Verb,
    role: Role,
    args: &Value,
) -> rusqlite::Result<Option<String>> {
    let withdraw = v == Verb::Pending && args["action"] == json!("withdraw");
    if v != Verb::Answer && !withdraw {
        return Ok(None);
    }
    let Some(id) = args["id"].as_i64() else {
        return Ok(None);
    };
    if !auto_mode_entry(w.conn(), id)? {
        return Ok(None);
    }
    Ok(if role != Role::Person {
        Some(format!(
            "pending entry {id} is of a step auto mode refused: only the person answers or withdraws it"
        ))
    } else if args["typed"] == json!(true) {
        Some(format!(
            "pending entry {id} is of a step auto mode refused: its answer is never typed"
        ))
    } else {
        None
    })
}

/// Issue 2006: why `role` may not answer or withdraw the entry `args` names, a stop of the check
/// after a worker's call (`tracked_files::LINE`), or `None`: only the person does, and never typed.
fn tracked_write_refusal(
    w: &StateWriter,
    v: Verb,
    role: Role,
    args: &Value,
) -> rusqlite::Result<Option<String>> {
    let withdraw = v == Verb::Pending && args["action"] == json!("withdraw");
    if v != Verb::Answer && !withdraw {
        return Ok(None);
    }
    let Some(id) = args["id"].as_i64() else {
        return Ok(None);
    };
    let entry: bool = w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM pending WHERE id = ?1
                          AND json_extract(context_json, '$.stop_line') = ?2)",
        params![id, super::tracked_files::LINE],
        |r| r.get(0),
    )?;
    if !entry {
        return Ok(None);
    }
    Ok(if role != Role::Person {
        Some(format!(
            "pending entry {id} is a stop of a Bash call that changed what git tracks: only the person answers or withdraws it"
        ))
    } else if args["typed"] == json!(true) {
        Some(format!(
            "pending entry {id} is a stop of a Bash call that changed what git tracks: its answer is never typed"
        ))
    } else {
        None
    })
}

/// Issue 2043: why `role` may not answer the entry `args` names, a read a worker's sandbox
/// refused (`read_extend`), or `None`: only the person does, and never typed. Its withdrawal is
/// not refused: it opens nothing.
fn read_path_refusal(
    w: &StateWriter,
    v: Verb,
    role: Role,
    args: &Value,
) -> rusqlite::Result<Option<String>> {
    if v != Verb::Answer {
        return Ok(None);
    }
    let Some(id) = args["id"].as_i64() else {
        return Ok(None);
    };
    if super::read_extend::entry_path(w.conn(), id)?.is_none() {
        return Ok(None);
    }
    Ok(if role != Role::Person {
        Some(format!(
            "pending entry {id} asks whether a refused read opens: only the person answers it"
        ))
    } else if args["typed"] == json!(true) {
        Some(format!(
            "pending entry {id} asks whether a refused read opens: its answer is never typed"
        ))
    } else {
        None
    })
}

/// Issue 2139: why `role` may not answer the entry `args` names, a transfer of a file of the
/// secretary's (`transfer`), or `None`: only the person does, and never typed. Its withdrawal is
/// not refused: it copies nothing. Issue 2185: an admit's entry (`admit`), whose yes lets refused
/// files leave the run, alike.
fn transfer_refusal(
    w: &StateWriter,
    v: Verb,
    role: Role,
    args: &Value,
) -> rusqlite::Result<Option<String>> {
    if v != Verb::Answer {
        return Ok(None);
    }
    let Some(id) = args["id"].as_i64() else {
        return Ok(None);
    };
    let asks = if super::transfer::is_entry(w.conn(), id)? {
        "whether makibad copies a file into a task's kept folder"
    } else if super::admit::is_entry(w.conn(), id)? {
        "whether the push sends files no file tool wrote"
    } else {
        return Ok(None);
    };
    Ok(if role != Role::Person {
        Some(format!(
            "pending entry {id} asks {asks}: only the person answers it"
        ))
    } else if args["typed"] == json!(true) {
        Some(format!(
            "pending entry {id} asks {asks}: its answer is never typed"
        ))
    } else {
        None
    })
}

/// Issue 2176: why no one may answer the entry `args` names yes or no, a step for the person's
/// own shell (`shell_step`), or `None`. It leaves the list when makibad sees it done, or when the
/// secretary withdraws it; an explain (Issue 2173) leaves it open and is not refused.
fn shell_step_refusal(w: &StateWriter, v: Verb, args: &Value) -> rusqlite::Result<Option<String>> {
    if v != Verb::Answer || !matches!(args["answer"].as_str(), Some("yes" | "no")) {
        return Ok(None);
    }
    let Some(id) = args["id"].as_i64() else {
        return Ok(None);
    };
    let shell: bool = w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM pending WHERE id = ?1 AND json_valid(context_json)
           AND json_extract(context_json, '$.by') = ?2)",
        params![id, super::shell_step::BY],
        |r| r.get(0),
    )?;
    Ok(shell.then(|| {
        format!(
            "pending entry {id} is a step in the person's own shell: it leaves the list when makibad sees it done; the secretary withdraws it with pending withdraw"
        )
    }))
}

/// `after` of a shell step (Issue 2176, 2217): none, or the id of a shell step of one of the
/// `kinds`, still escalated or done.
fn shell_after(w: &StateWriter, args: &Value, kinds: &[&str]) -> Result<Option<i64>, DoorError> {
    let what = kinds.join(" or ");
    let id = match args.get("after") {
        None | Some(Value::Null) => return Ok(None),
        Some(v) => v
            .as_i64()
            .ok_or_else(|| usage(format!("after is the id of a shell step of a {what}")))?,
    };
    let before: Option<(String, String)> = w
        .conn()
        .query_row(
            "SELECT status, context_json FROM pending WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(internal)?;
    let ok = before.as_ref().is_some_and(|(status, context)| {
        let context = PendingContext::lossy(context);
        let done = status == "escalated" || context.done_at().is_some();
        done && context
            .shell()
            .is_some_and(|s| kinds.iter().any(|k| s["step"] == *k))
    });
    if !ok {
        return Err(usage(format!(
            "after is the id of a shell step of a {what}, still escalated or done: {id} is not"
        )));
    }
    Ok(Some(id))
}

/// `pending` action `shell_step` (Issue 2176), the secretary's: one escalated entry with no run
/// for a step only the person's own shell can do, a setting (`key`, `value`, `project`) or a
/// restart (`how`, and `after`, the setting step it follows), with `why` and maybe `task`.
/// makibad builds the command from the checked parts (`shell_step::setting_line`,
/// `restart_line`); nothing is run and no setting changes. The same command (and `after`) still
/// escalated is that entry.
fn shell_step(w: &StateWriter, role: Role, args: &Value) -> Response {
    use super::shell_step as step;
    if role != Role::Secretary {
        return Err(refuse(
            ErrorKind::Denied,
            "only the secretary records a step in the person's own shell",
            "",
        ));
    }
    let c = w.conn();
    let why = str_arg(args, "why")?.trim();
    if why.is_empty() || why.chars().any(char::is_control) {
        return Err(usage(
            "why is one line saying why the person must run it, in the conversation language",
        ));
    }
    let task = match args.get("task") {
        None | Some(Value::Null) => None,
        Some(Value::String(t)) => {
            if !run_exists(w, t)? {
                return Err(refuse(ErrorKind::NotFound, format!("no task {t:?}"), ""));
            }
            Some(t.as_str())
        }
        Some(_) => return Err(usage("the argument task is a task id")),
    };
    let text = |name: &str| args.get(name).and_then(Value::as_str);
    let shell = match str_arg(args, "step")? {
        "setting" => {
            let key = str_arg(args, "key")?;
            let Some(per_project) = step::per_project(key) else {
                return Err(usage(format!(
                    "a shell step sets one of network_hosts, secretary_read_paths, conversation_language, artifact_language, allowed_repo_owners, required_checks, max_concurrent_workers, renew_idle_minutes, not {key:?}"
                )));
            };
            let project = text("project").filter(|p| !p.is_empty());
            match (per_project, project) {
                (true, Some(p)) => {
                    plain_name("project", p)?;
                    active_project(w, p)?;
                }
                (true, None) => {
                    return Err(usage(format!("{key} is a project's: name it with project")));
                }
                (false, Some(_)) => {
                    return Err(usage(format!("{key} is the organization's: no project")));
                }
                (false, None) => {}
            }
            let value = step::normalized(key, str_arg(args, "value")?).map_err(usage)?;
            let Some(line) = step::setting_line(key, &value, project) else {
                return Err(usage(format!(
                    "the value of {key} does not start with '-' and holds no control character: {value:?}"
                )));
            };
            // A setting never set reads as empty: clearing it asks nothing of the person.
            let now = super::language::get(c, project.unwrap_or(""), key).map_err(internal)?;
            if now.as_deref().unwrap_or("") == value {
                return Err(refuse(
                    ErrorKind::Conflict,
                    format!("{key} already reads {value:?}: nothing for the person to run"),
                    "",
                ));
            }
            json!({"step": "setting", "key": key, "project": project, "value": value,
                   "how": null, "after": null, "task": task, "command": line})
        }
        "restart" => {
            let how = str_arg(args, "how")?;
            let Some(line) = step::restart_line(how) else {
                return Err(usage(format!("how is down_up or restart, not {how:?}")));
            };
            let after = shell_after(w, args, &["setting", "install"])?;
            json!({"step": "restart", "key": null, "project": null, "value": null,
                   "how": how, "after": after, "task": task, "command": line})
        }
        // Issue 2217: the install of a released version, one fixed command.
        "install" => {
            let version = str_arg(args, "version")?;
            let Some(line) = step::install_line(version) else {
                return Err(usage(format!(
                    "version is a release, three numbers like 0.6.0, not {version:?}"
                )));
            };
            let after = shell_after(w, args, &step::STEPS)?;
            json!({"step": "install", "key": null, "project": null, "value": null,
                   "how": null, "after": after, "task": task, "command": line,
                   "version": version, "repo": null})
        }
        // Issue 2217: `makiba setup <OWNER/NAME>`, one fixed command.
        "setup" => {
            let repo = str_arg(args, "repo")?;
            let Some(line) = step::setup_line(repo) else {
                return Err(usage(format!("repo is OWNER/NAME of GitHub, not {repo:?}")));
            };
            let after = shell_after(w, args, &step::STEPS)?;
            json!({"step": "setup", "key": null, "project": null, "value": null,
                   "how": null, "after": after, "task": task, "command": line,
                   "version": null, "repo": repo})
        }
        other => {
            return Err(usage(format!(
                "step is setting, install, setup or restart, not {other:?}"
            )));
        }
    };
    let command = shell["command"].as_str().unwrap_or_default().to_string();
    // One open step per command and `after`.
    let open: Vec<(i64, String)> = c
        .prepare(
            "SELECT id, context_json FROM pending
             WHERE status = 'escalated' AND run_id IS NULL AND json_valid(context_json)
               AND json_extract(context_json, '$.by') = ?1 ORDER BY id",
        )
        .and_then(|mut q| {
            q.query_map([step::BY], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
        })
        .map_err(internal)?;
    for (id, context) in open {
        let context = PendingContext::lossy(&context);
        if let Some(s) = context.shell()
            && s["command"] == json!(command)
            && s["after"] == shell["after"]
        {
            return Ok(json!({"id": id, "status": "escalated", "command": command}));
        }
    }
    let context = json!({
        "by": step::BY, "shell": shell, "why": why,
        "if_yes": "makibad sees it done, takes it off the person's list and tells you.",
        "if_no": "It stays on the person's list until it is done or you withdraw it.",
        "recommend": "Run it.",
    });
    c.execute(
        "INSERT INTO pending (run_id, kind, question, context_json, status)
         VALUES (NULL, 'question', ?1, ?2, 'escalated')",
        params![
            format!("Run in your own shell: {command}"),
            context.to_string()
        ],
    )
    .map_err(internal)?;
    Ok(json!({"id": c.last_insert_rowid(), "status": "escalated", "command": command}))
}

/// `transfer` (Issue 2139), the secretary's: `transfer::ask`, in the door's transaction.
fn transfer(w: &StateWriter, args: &Value, undo: &mut Vec<(PathBuf, Option<Vec<u8>>)>) -> Response {
    let task = str_arg(args, "task")?;
    let file = str_arg(args, "file")?;
    let reason = str_arg(args, "reason")?;
    if reason.trim().is_empty() {
        return Err(usage("the reason is not empty: the person reads it"));
    }
    match super::transfer::ask(w, task, file, reason, undo).map_err(internal)? {
        Ok(v) => Ok(v),
        Err(why) => Err(refuse(
            ErrorKind::Conflict,
            format!("the transfer is refused: {why}; nothing was asked"),
            "",
        )),
    }
}

/// `admit` (Issue 2185), the secretary's: `admit::ask`, in the door's transaction.
fn admit(w: &StateWriter, args: &Value) -> Response {
    let task = str_arg(args, "task")?;
    let reason = str_arg(args, "reason")?;
    if reason.trim().is_empty() {
        return Err(usage("the reason is not empty: the person reads it"));
    }
    match super::admit::ask(w, task, reason).map_err(internal)? {
        Ok(v) => Ok(v),
        Err(why) => Err(refuse(
            ErrorKind::Conflict,
            format!("the admit is refused: {why}; nothing was asked"),
            "",
        )),
    }
}

/// Issue 1754: why `role` may not answer the entry `args` names, the question of a hold for the
/// person, or `None`: only the person's own answer (the person or the operator) lifts that hold,
/// so an answer the secretary relays is refused. Its withdrawal is not refused: it lifts the hold
/// with it.
fn hold_answer_refusal(
    w: &StateWriter,
    v: Verb,
    role: Role,
    args: &Value,
) -> rusqlite::Result<Option<String>> {
    if v != Verb::Answer || role == Role::Person {
        return Ok(None);
    }
    let Some(id) = args["id"].as_i64() else {
        return Ok(None);
    };
    let held: bool = w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM pending WHERE id = ?1 AND json_valid(context_json)
                          AND json_extract(context_json, '$.hold') IS NOT NULL)",
        [id],
        |r| r.get(0),
    )?;
    Ok(held.then(|| {
        format!(
            "pending entry {id} is the question of a hold for the person: only the person answers it"
        )
    }))
}

/// Issue 2173: the person's third answer, which asks for more explanation of an entry.
pub(crate) const EXPLAIN: &str = "explain";

/// Issue 2173: as SQL, whether the pending entry aliased `p` takes the person's explain: one put
/// to the person, a question (not one made from a screen) escalated or set aside, or a merge
/// entry still open or escalated. `duties` reads the same.
pub(crate) fn takes_explain_sql(p: &str) -> String {
    format!(
        "(({p}.kind = 'question' AND {p}.prompt_text IS NULL
           AND {p}.status IN ('escalated', 'set_aside'))
          OR ({p}.kind = 'merge' AND {p}.status IN ('open', 'escalated')))"
    )
}

/// Issue 2173: why the request `args` may not ask for more explanation of its entry, or `None`.
/// Only the person's own key gives it (not the operator, not any agent); it is never typed and
/// carries no claim of who decided; and only an entry put to the person takes it.
fn explain_refusal(
    w: &StateWriter,
    v: Verb,
    actor: &str,
    args: &Value,
) -> rusqlite::Result<Option<DoorError>> {
    if v != Verb::Answer || args.get("answer").and_then(Value::as_str) != Some(EXPLAIN) {
        return Ok(None);
    }
    if actor != crate::spec::AGENT_PERSON {
        return Ok(Some(refuse(
            ErrorKind::Denied,
            "only the person asks for more explanation of a pending entry, with their own key",
            "the person runs makiba answer <id> explain in their own shell",
        )));
    }
    if args.get("typed") == Some(&json!(true)) {
        return Ok(Some(usage("an explain is never typed; nothing was done")));
    }
    if !matches!(args.get("decided_by"), None | Some(Value::Null)) {
        return Ok(Some(usage(
            "an explain is the person's own and takes no decided_by; nothing was done",
        )));
    }
    let Some(id) = args["id"].as_i64() else {
        return Ok(None);
    };
    let row: Option<(String, String, bool)> = w
        .conn()
        .query_row(
            &format!(
                "SELECT p.kind, p.status, {} FROM pending p WHERE p.id = ?1",
                takes_explain_sql("p")
            ),
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(match row {
        None => Some(refuse(
            ErrorKind::NotFound,
            format!("no pending entry {id}"),
            "",
        )),
        Some((_, _, true)) => None,
        Some((kind, status, false)) => Some(refuse(
            ErrorKind::Conflict,
            format!(
                "pending entry {id} ({kind}, {status}) takes no explain: only a question or merge put to the person does, and not a permission prompt; nothing was recorded"
            ),
            "",
        )),
    })
}

/// Issue 2045: the question whose yes by the person lets the secretary close `task` as abandoned.
pub(super) fn abandon_question(task: &str) -> String {
    format!("Abandon {task} and close it as abandoned")
}

/// `abandon_question` of the task of the run aliased `run`, as SQL.
pub(super) fn abandon_question_sql(run: &str) -> String {
    format!("('Abandon ' || {run}.task_id || ' and close it as abandoned')")
}

/// The id of the newest answered entry of the run `run_id` (an SQL expression) asking `question`
/// (an SQL expression), as SQL. Newest by the door's record of the answer, as `language_approval`
/// reads it (Issue 1521): never by the entry's id, since two entries of one question may be
/// answered in either order, nor by `answered_at`. An answered entry with no such record counts
/// as the newest.
pub(super) fn newest_answered_sql(run_id: &str, question: &str) -> String {
    format!(
        "(SELECT p.id FROM pending p WHERE p.run_id = {run_id} AND p.kind = 'question'
            AND p.status = 'answered' AND p.question = {question}
          ORDER BY (SELECT max(c.id) FROM commands c
                     WHERE c.status IN ('accepted', 'done') AND c.verb = 'answer'
                       AND json_extract(c.args_json, '$.id') = p.id) DESC NULLS FIRST,
                   p.id DESC LIMIT 1)"
    )
}

/// Issue 2045: why `actor` may not answer the entry `args` names, the abandon question of its
/// run's task, or `None`. Only the person's own answer counts for the close, so any other answer
/// (the secretary's, the operator's) is refused and leaves the entry to the person.
fn abandon_answer_refusal(
    w: &StateWriter,
    v: Verb,
    actor: &str,
    args: &Value,
) -> rusqlite::Result<Option<String>> {
    if v != Verb::Answer || actor == crate::spec::AGENT_PERSON {
        return Ok(None);
    }
    let Some(id) = args["id"].as_i64() else {
        return Ok(None);
    };
    let task: Option<String> = w
        .conn()
        .query_row(
            &format!(
                "SELECT r.task_id FROM pending p JOIN runs r ON r.id = p.run_id
                 WHERE p.id = ?1 AND p.kind = 'question' AND p.question = {}",
                abandon_question_sql("r")
            ),
            [id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(task.map(|task| {
        format!("pending entry {id} asks to abandon {task}: only the person answers it")
    }))
}

/// Issue 1754: the end of the hold for the person that entry `id` asks, in the caller's
/// transaction: `merge_hold_lifted` with the entry's id, when the entry is such a question.
fn hold_question_ended(
    w: &StateWriter,
    actor: &str,
    id: i64,
    reason: &str,
) -> crate::db::Result<()> {
    let row: Option<(i64, String)> = w
        .conn()
        .query_row(
            "SELECT json_extract(p.context_json, '$.hold'), r.task_id FROM pending p
             JOIN runs r ON r.id = p.run_id
             WHERE p.id = ?1 AND json_valid(p.context_json)
               AND json_extract(p.context_json, '$.hold') IS NOT NULL",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((hold, task)) = row else {
        return Ok(());
    };
    w.append_event(&NewEvent {
        kind: "merge_hold_lifted",
        actor: Some(actor),
        payload: Some(&json!({"task_id": task, "hold": hold, "pending_id": id,
                              "reason": reason, "by": actor})),
        run_task_id: Some(&task),
        ..Default::default()
    })?;
    Ok(())
}

/// Issue 1810: at a landing, in the caller's transaction, the ordinary holds that name what they
/// wait for (`until`) and still stand, of open runs, whose pull request or Issue has now landed
/// (`gate::order_landed`, as a merge order reads it) are lifted by makibad, and the secretary is
/// told each. A hold that names nothing, and a hold for the person's answer, are left.
pub(super) fn lift_holds_landed(w: &StateWriter) -> crate::db::Result<()> {
    let named: Vec<(i64, String, String, Option<String>)> = {
        let mut q = w.conn().prepare(
            "SELECT h.id, r.task_id, json_extract(h.payload_json, '$.until'),
                    json_extract(h.payload_json, '$.reason')
             FROM events h JOIN runs r ON r.id = h.run_id
             WHERE h.kind = 'merge_held' AND json_extract(h.payload_json, '$.until') IS NOT NULL
               AND r.status NOT IN ('completed', 'abandoned')
             ORDER BY h.id",
        )?;
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    for (hold, task, until, reason) in named {
        if super::auto_merge::ordinary_hold(w.conn(), &task)? != Some(hold) {
            continue;
        }
        let Ok(until) = serde_json::from_str::<Value>(&until) else {
            continue;
        };
        let (Some(after), Some(number), Some(repo)) = (
            until["after"].as_str(),
            until["number"].as_i64(),
            until["repo"].as_str(),
        ) else {
            continue;
        };
        let project = until["project"].as_str();
        if !super::gate::order_landed(w.conn(), repo, after, number, project)? {
            continue;
        }
        let what = if after == "pr" {
            "pull request"
        } else {
            "Issue"
        };
        w.append_event(&NewEvent {
            kind: "merge_hold_lifted",
            actor: Some("makibad"),
            payload: Some(&json!({"task_id": task, "hold": hold, "by": "makibad",
                                  "reason": format!("{what} {repo}#{number} landed"),
                                  "until": until})),
            run_task_id: Some(&task),
            ..Default::default()
        })?;
        super::verify::notify_secretary(
            w,
            Some(&task),
            &format!(
                "makibad lifted the hold of task {task}: {what} {repo}#{number}, which it waited for, has landed (the hold's reason: {}).",
                reason.as_deref().unwrap_or("none given")
            ),
        )?;
    }
    Ok(())
}

/// Issue 1754: the questions of holds for the person of `task`'s run still open or escalated,
/// withdrawn in the caller's transaction, when its pull request landed or the run closes: the
/// hold ended with them.
pub(super) fn withdraw_hold_questions(w: &StateWriter, task: &str) -> crate::db::Result<()> {
    w.conn().execute(
        "UPDATE pending SET status = 'withdrawn'
         WHERE run_id = (SELECT id FROM runs WHERE task_id = ?1)
           AND status IN ('open', 'escalated') AND json_valid(context_json)
           AND json_extract(context_json, '$.hold') IS NOT NULL",
        [task],
    )?;
    Ok(())
}

/// Issue 1201: why the operator may not make the request `v` with `args`, or `None`. The owner
/// allowed it: `answer` (save an entry the secretary marked as the owner's decision), `range`
/// `propose`, `pause`, `end` and `skip`, `merge` `hold` and `lift`, `pending` (save withdrawing an
/// entry marked as the owner's, which would let it be asked again unmarked), and the reads `send`,
/// `status`, `show`, `peek`, `events` and `gate`. Everything else stays the person's.
fn operator_refusal(w: &StateWriter, v: Verb, args: &Value) -> rusqlite::Result<Option<String>> {
    let action = args.get("action").and_then(Value::as_str);
    let owners = |w: &StateWriter| -> rusqlite::Result<Option<i64>> {
        let Some(id) = args.get("id").and_then(Value::as_i64) else {
            return Ok(None);
        };
        let marked: bool = w.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM pending WHERE id = ?1
                              AND json_extract(context_json, '$.owner') = 1)",
            [id],
            |r| r.get(0),
        )?;
        Ok(marked.then_some(id))
    };
    let allowed = match v {
        Verb::Answer | Verb::Pending if v == Verb::Answer || action == Some("withdraw") => {
            if let Some(id) = owners(w)? {
                let what = if v == Verb::Answer {
                    "answer"
                } else {
                    "withdraw"
                };
                return Ok(Some(format!(
                    "the operator may not {what} pending entry {id}: the brief marks it as the owner's decision"
                )));
            }
            true
        }
        Verb::Pending
        | Verb::Send
        | Verb::Status
        | Verb::Show
        | Verb::Peek
        | Verb::Events
        | Verb::Gate => true,
        Verb::Range => matches!(
            action,
            Some("propose" | "pause" | "end" | "end_proposed" | "skip")
        ),
        Verb::Merge => matches!(action, Some("hold" | "lift")),
        _ => false,
    };
    Ok((!allowed).then(|| match action {
        Some(a) => format!(
            "the operator may not {} {a}: the person keeps it",
            v.as_str()
        ),
        None => format!("the operator may not {}: the person keeps it", v.as_str()),
    }))
}

/// Who made a person's act, as its notice to the secretary names them (Issue 1201).
pub(super) fn who(actor: &str) -> &'static str {
    if actor == crate::spec::AGENT_OPERATOR {
        "The operator"
    } else {
        "The person"
    }
}

fn caller(conn: &Connection, key: &str) -> rusqlite::Result<Option<(String, Role)>> {
    if key.is_empty() {
        return Ok(None);
    }
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT agent_id, role FROM agents WHERE key_sha256 = ?1 AND revoked_at IS NULL",
            [sha256_hex(key)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.and_then(|(id, role)| {
        let role = Role::ALL.iter().copied().find(|r| r.as_str() == role)?;
        Some((id, role))
    }))
}

/// The agent a token is bound to, for the channel servers' requests (`Hub::new`).
pub fn agent_of(db: &Path, token: &str) -> Option<String> {
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    conn.busy_timeout(IO_LIMIT).ok()?;
    caller(&conn, token).ok().flatten().map(|(id, _)| id)
}

pub(super) fn refuse(
    kind: ErrorKind,
    message: impl Into<String>,
    hint: impl Into<String>,
) -> DoorError {
    DoorError {
        kind,
        message: message.into(),
        hint: hint.into(),
    }
}

/// Open a request's write transaction (`BEGIN IMMEDIATE`) through the writer, which logs a hold
/// of the lock over a second as `label` at the caller's line (Issue 561). A SQLite error keeps
/// SQLite's own text, as the door answered before.
///
/// A begin that could not get the write lock (`SQLITE_BUSY`) is logged with `label`, the time it
/// waited and the caller's line (Issue 619), so makibad's log shows when the door itself fails
/// to get the lock.
#[track_caller]
fn begin_as(w: &StateWriter, label: &str) -> Result<(), String> {
    let at = std::panic::Location::caller();
    let since = Instant::now();
    w.begin_as(label).map_err(|e| match e {
        crate::db::Error::Sqlite(e) => {
            if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy) {
                w.log(&format!(
                    "{label}: the write lock was not had in {:.1} s ({}:{})",
                    since.elapsed().as_secs_f64(),
                    at.file(),
                    at.line()
                ));
            }
            e.to_string()
        }
        e => e.to_string(),
    })
}

pub(super) fn internal(e: impl std::fmt::Display) -> DoorError {
    refuse(
        ErrorKind::Internal,
        e.to_string(),
        "makibad's log has the detail",
    )
}

pub(super) fn usage(message: impl Into<String>) -> DoorError {
    refuse(ErrorKind::Usage, message, "")
}

/// The response line of spec section 3.
pub fn line(r: &Response) -> Value {
    match r {
        Ok(v) => json!({"ok": true, "result": v}),
        Err(e) => json!({"ok": false, "error": error_json(e)}),
    }
}

fn error_json(e: &DoorError) -> Value {
    json!({"kind": e.kind.as_str(), "message": e.message, "hint": e.hint})
}

fn from_line(v: &Value) -> Response {
    if v["ok"] == json!(true) {
        return Ok(v["result"].clone());
    }
    let e = &v["error"];
    let kind = ErrorKind::ALL
        .iter()
        .copied()
        .find(|k| Some(k.as_str()) == e["kind"].as_str())
        .unwrap_or(ErrorKind::Internal);
    let text = |k: &str| e[k].as_str().unwrap_or_default().to_string();
    Err(refuse(kind, text("message"), text("hint")))
}

/// The status a response is recorded with; `None`: not recorded (spec section 3, `usage`).
fn status_of(r: &Response) -> Option<&'static str> {
    match r {
        Ok(_) => Some("done"),
        Err(e) => match e.kind {
            ErrorKind::Usage => None,
            ErrorKind::Denied | ErrorKind::Conflict | ErrorKind::NotFound | ErrorKind::Stale => {
                Some("rejected")
            }
            ErrorKind::Unavailable | ErrorKind::Internal => Some("failed"),
        },
    }
}

/// A verb that has a tool for agents, as `spec::VERBS` says.
pub fn has_tool(v: Verb) -> bool {
    crate::spec::VERBS.iter().any(|e| e.verb == v && e.tool)
}

/// The tools a role is listed: its verbs (spec section 4) that have a tool.
pub fn tools_of(role: Role) -> Vec<Verb> {
    role.verbs()
        .iter()
        .copied()
        .filter(|v| has_tool(*v))
        .collect()
}

/// The arguments a verb takes besides its tool's (Issue 1945): those only the person's commands
/// send over the socket, those makibad's passes read back from a recorded `project` command, and
/// every argument of a verb that has no tool.
fn more_args(v: Verb) -> &'static [&'static str] {
    match v {
        Verb::Project => &[
            "hosts",
            "ci_reported",
            "asking",
            "read",
            "stale_for",
            "branch",
            "need",
        ],
        Verb::Update => &["head"],
        Verb::Merge => &["shown", "signature"],
        Verb::Config => &["action", "key", "value", "project", "expect"],
        Verb::Gate => &["repo", "pr", "head"],
        Verb::Events => &["after", "limit"],
        Verb::Pass => &["id", "shown"],
        Verb::Upgrade => &["version"],
        Verb::Setup => &[
            "action",
            "repo",
            "slug",
            "slug_why",
            "register",
            "ci_reported",
            "add_owner",
            "owners_read",
            "hosts_read",
            "hosts",
            "reads_read",
            "reads",
            "notes",
            "ci_words",
            "branch",
            "pull_unread",
            "checks",
            "ruleset",
            "pull",
            "commit",
            "read",
            "asking",
        ],
        _ => &[],
    }
}

/// The first argument of `args` that `v` does not take (Issue 1945): neither a property of its
/// tool's definition nor one of [`more_args`].
fn unknown_arg(v: Verb, args: &Value) -> Option<String> {
    let definition = tool(v);
    let props = &definition["inputSchema"]["properties"];
    args.as_object()?
        .keys()
        .find(|k| props.get(k.as_str()).is_none() && !more_args(v).contains(&k.as_str()))
        .cloned()
}

pub(super) fn str_arg<'a>(args: &'a Value, name: &str) -> Result<&'a str, DoorError> {
    args.get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| usage(format!("the argument {name} (text) is missing")))
}

/// The door's state: its own connection to `state.db`, and the base for typed sends.
pub struct Door {
    w: Mutex<StateWriter>,
    base: Arc<dyn Base>,
    /// The agent module `dispatch` gives a launch: `MAKIBA_LAUNCH_AGENT`, read when `makibad`
    /// starts, so no request can choose it.
    agent: String,
    /// The state folder, where `state.db` is: the places a review reads (Issue 135).
    state: PathBuf,
    /// The readers' programs, read when the door is made, so no request chooses them.
    review: super::review::Programs,
    /// Issue 2214: the waits before each retry of a round whose reader was unavailable.
    review_waits: Vec<std::time::Duration>,
    /// The tasks whose review runs now: one at a time per task.
    reviewing: Mutex<std::collections::HashSet<String>>,
    /// The entries an answer could not reopen, for the tick to reopen (Issue 629).
    reopens: Reopens,
}

impl Door {
    pub fn new(w: StateWriter, base: Arc<dyn Base>, agent: String) -> Door {
        let state = w
            .conn()
            .path()
            .and_then(|p| Path::new(p).parent().map(Path::to_path_buf))
            .unwrap_or_default();
        let reopens = Reopens::load(&state);
        Door {
            w: Mutex::new(w),
            base,
            agent,
            state,
            review: super::review::Programs::from_env(),
            review_waits: super::review::RETRY_WAITS.to_vec(),
            reviewing: Mutex::new(Default::default()),
            reopens,
        }
    }

    /// The entries this door's answers could not reopen (Issue 629): the tick's to reopen.
    pub fn reopens(&self) -> Reopens {
        self.reopens.clone()
    }

    /// The readers of `review` (Issue 135): the other model's program and the same model's.
    pub fn with_review_programs(mut self, other: PathBuf, same: PathBuf) -> Door {
        self.review.other = other;
        self.review.same = same;
        self
    }

    /// The boundary the readers run in (Issue 262): a program taking bubblewrap's arguments.
    pub fn with_review_boundary(mut self, boundary: PathBuf) -> Door {
        self.review.boundary = boundary;
        self
    }

    /// The waits before each retry of a round whose reader was unavailable (Issue 2214).
    pub fn with_review_waits(mut self, waits: Vec<std::time::Duration>) -> Door {
        self.review_waits = waits;
        self
    }

    fn writer(&self) -> std::sync::MutexGuard<'_, StateWriter> {
        self.w.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Issue 2078: the answer of a merge `request` gets the state of the check of the other open
    /// tasks' declared tests on the tree the head would land (`crosscheck`), when the project has
    /// another open task to check. It changes nothing the request decided or recorded.
    fn with_crosscheck(&self, args: &Value, r: Response) -> Response {
        let mut v = r?;
        let request = matches!(
            args.get("action"),
            None | Some(Value::Null) | Some(Value::String(_))
        ) && args["action"].as_str().is_none_or(|a| a == "request");
        let (Some(repo), Some(pr), Some(head)) = (
            args["repo"].as_str(),
            args["pr"].as_i64(),
            args["head"].as_str(),
        ) else {
            return Ok(v);
        };
        if !request || !v.is_object() {
            return Ok(v);
        }
        let w = self.writer();
        let task = super::prwatch::followed(w.conn(), None)
            .ok()
            .and_then(|fs| {
                fs.into_iter()
                    .find(|f| f.pr == pr && f.repo.eq_ignore_ascii_case(repo))
            })
            .map(|f| f.task);
        if let Some(task) = task
            && let Ok(Some(words)) = super::crosscheck::words(w.conn(), &task, repo, pr, head)
        {
            v["crosscheck"] = words;
        }
        Ok(v)
    }

    /// Who holds `key`, if anyone.
    pub fn caller(&self, key: Option<&str>) -> Option<(String, Role)> {
        let w = self.writer();
        key.and_then(|k| caller(w.conn(), k).ok().flatten())
    }

    /// One request. `tool` is true on the MCP server, where a verb without a tool is refused.
    pub fn handle(
        &self,
        key: Option<&str>,
        verb: &str,
        args: Value,
        idem: Option<&str>,
        tool: bool,
    ) -> Response {
        let w = self.writer();
        let who = match key {
            Some(k) => caller(w.conn(), k).map_err(internal)?,
            None => None,
        };
        let Some((actor, role)) = who else {
            // No replay for a caller nobody knows: its `idem` is not kept.
            let r = Err(refuse(
                ErrorKind::Denied,
                "no valid key: the request carries no key, or one this door does not know",
                "an agent's key is in its MCP configuration; the person's is the person key file",
            ));
            let kept = withheld(&w, &self.state, verb, &args);
            let _ = record(&w, UNKNOWN_ACTOR, verb, &kept, None, &r);
            return r;
        };
        if let Some(idem) = idem
            && let Some(first) = replay(&w, &actor, idem).map_err(internal)?
        {
            return first;
        }
        let Some(v) = Verb::ALL.iter().copied().find(|v| v.as_str() == verb) else {
            return Err(usage(format!("no verb {verb:?}")));
        };
        if !role.verbs().contains(&v) || (tool && !has_tool(v)) {
            let r = Err(refuse(
                ErrorKind::Denied,
                format!("{} may not use {verb}", role.as_str()),
                "",
            ));
            let kept = withheld(&w, &self.state, verb, &args);
            let _ = record(&w, &actor, verb, &kept, idem, &r);
            return r;
        }
        // Issues 2049, 2085: a brief, or a range's brief head, holding a known private string is
        // refused before anything is recorded, since the command's record would hold it.
        if matches!(v, Verb::Dispatch | Verb::Range)
            && let Some(refusal) = private_brief(&w, &self.state, &args, true)
        {
            return Err(refusal);
        }
        // Issue 1201: the operator, with the person's role, may make only the acts the owner allowed.
        if actor == crate::spec::AGENT_OPERATOR
            && let Some(message) = operator_refusal(&w, v, &args).map_err(internal)?
        {
            let r = Err(refuse(
                ErrorKind::Denied,
                message,
                "the person makes it in their own shell with the person key",
            ));
            let _ = record(&w, &actor, verb, &args, idem, &r);
            return r;
        }
        // Issue 2173: an explain is the person's own word, never typed, and only for an entry put
        // to the person. A usage refusal is not recorded, as no usage refusal is.
        if let Some(e) = explain_refusal(&w, v, &actor, &args).map_err(internal)? {
            let r = Err(e);
            let _ = record(&w, &actor, verb, &args, idem, &r);
            return r;
        }
        // Issue 1473: whether a step auto mode refused is tried again is the person's alone.
        if let Some(message) = auto_mode_refusal(&w, v, role, &args).map_err(internal)? {
            let r = Err(refuse(
                ErrorKind::Denied,
                message,
                "the person answers it with makiba answer in their own shell",
            ));
            let _ = record(&w, &actor, verb, &args, idem, &r);
            return r;
        }
        // Issue 2006: a stop of the check after a worker's call is the person's alone, never typed.
        if let Some(message) = tracked_write_refusal(&w, v, role, &args).map_err(internal)? {
            let r = Err(refuse(
                ErrorKind::Denied,
                message,
                "the person answers it with makiba answer in their own shell",
            ));
            let _ = record(&w, &actor, verb, &args, idem, &r);
            return r;
        }
        // Issue 2043: whether a refused read opens is the person's alone, never typed.
        if let Some(message) = read_path_refusal(&w, v, role, &args).map_err(internal)? {
            let r = Err(refuse(
                ErrorKind::Denied,
                message,
                "the person answers it with makiba answer in their own shell",
            ));
            let _ = record(&w, &actor, verb, &args, idem, &r);
            return r;
        }
        // Issue 2139: whether makibad copies a file into a task's kept folder is the person's
        // alone, never typed. Issue 2185: so is whether the push sends files it refused.
        if let Some(message) = transfer_refusal(&w, v, role, &args).map_err(internal)? {
            let r = Err(refuse(
                ErrorKind::Denied,
                message,
                "the person answers it with makiba answer in their own shell",
            ));
            let _ = record(&w, &actor, verb, &args, idem, &r);
            return r;
        }
        // Issue 2176: a step for the person's own shell is run, not answered yes or no.
        if let Some(message) = shell_step_refusal(&w, v, &args).map_err(internal)? {
            let r = Err(refuse(
                ErrorKind::Denied,
                message,
                "the person runs its command in their own shell",
            ));
            let _ = record(&w, &actor, verb, &args, idem, &r);
            return r;
        }
        // Issue 1754: the question of a hold for the person is answered by the person alone.
        if let Some(message) = hold_answer_refusal(&w, v, role, &args).map_err(internal)? {
            let r = Err(refuse(
                ErrorKind::Denied,
                message,
                "the person answers it with makiba answer in their own shell",
            ));
            let _ = record(&w, &actor, verb, &args, idem, &r);
            return r;
        }
        // Issue 2045: the abandon question of a task is answered by the person alone.
        if let Some(message) = abandon_answer_refusal(&w, v, &actor, &args).map_err(internal)? {
            let r = Err(refuse(
                ErrorKind::Denied,
                message,
                "the person answers it with makiba answer in their own shell",
            ));
            let _ = record(&w, &actor, verb, &args, idem, &r);
            return r;
        }
        // Issue 1945: an argument this door does not take is refused, not ignored, so a newer
        // command never runs here without it. A usage refusal is not recorded: nothing changes.
        if let Some(name) = unknown_arg(v, &args) {
            return Err(usage(format!(
                "{verb} takes no argument {name:?} at this makibad; nothing was done"
            )));
        }
        if v == Verb::Gate {
            return self.gate(w, &actor, &args, idem);
        }
        if v == Verb::Pass {
            return stop_pass(&w, &actor, &args, idem);
        }
        if v == Verb::Upgrade {
            return upgrade(&w, &self.state, &actor, &args, idem);
        }
        if v == Verb::Merge {
            let r = self.merge(w, &actor, role, &args, idem, false);
            return self.with_crosscheck(&args, r);
        }
        if v == Verb::Review && role == Role::Worker {
            return self.review(w, &actor, &args, idem);
        }
        // Issue 307: the check before CI reads GitHub and git with the lock released, as the gate.
        let mut base_merge = false;
        // A rerun records no new head (Issue 375): the head was checked when it was recorded.
        let rerun = args.get("state").and_then(Value::as_str) == Some("rerun");
        // Issue 1189: the task's branch, compared with the pull request's head branch at GitHub.
        let task_branch = |w: &StateWriter| -> Result<Option<String>, DoorError> {
            let Some(task) = args.get("task").and_then(Value::as_str) else {
                return Ok(None);
            };
            run_branch(w.conn(), task).map_err(internal)
        };
        let w = match (v, gate_args(&args)) {
            (Verb::Pr, Ok((repo, pr, head))) if !rerun => {
                let projects = active_projects(&w).map_err(internal)?;
                let failed = failed_heads(w.conn(), &repo, pr).map_err(internal)?;
                let mine = task_branch(&w)?;
                let before = newest_watch(&w, &repo, pr).map_err(internal)?;
                // Issue 358: the head recorded last, which a pushed merge of the base is judged against.
                let prev = match args.get("state").and_then(Value::as_str) {
                    Some("pushed") => newest_head(&w, &repo, pr).map_err(internal)?,
                    _ => None,
                };
                drop(w);
                let mut found = pr_before_ci(
                    &projects,
                    &failed,
                    &repo,
                    pr,
                    &head,
                    prev.as_deref(),
                    mine.as_deref(),
                );
                let w = self.writer();
                // The same request may have been recorded while the lock was released.
                if let Some(idem) = idem
                    && let Some(first) = replay(&w, &actor, idem).map_err(internal)?
                {
                    return first;
                }
                // Another record of this pull request went in meanwhile: this one may be older.
                if found.is_ok() && newest_watch(&w, &repo, pr).map_err(internal)? != before {
                    found = Err(Before::Ci(format!(
                        "{repo}#{pr} was recorded again while this record was checked; nothing was recorded, record the newest head again"
                    )));
                }
                match found {
                    Err(Before::Ci(why)) => {
                        let r = Err(refuse(
                            ErrorKind::Conflict,
                            why,
                            "the test commit goes to origin alone first (makibad pushes and records a reported first test commit itself); record a later head once CI failed there",
                        ));
                        let _ = record(&w, &actor, verb, &args, idem, &r);
                        return r;
                    }
                    Err(Before::Branch(b)) => {
                        let r = Err(branch_refusal(&w, &args, &repo, pr, mine.as_deref(), &b)?);
                        let _ = record(&w, &actor, verb, &args, idem, &r);
                        return r;
                    }
                    Ok(merge) => base_merge = merge,
                }
                w
            }
            // Issue 1189: a rerun records no head, but the task it names is checked against the
            // pull request's head branch as opened and pushed are. The branch of a pull request
            // does not change, so a record made meanwhile does not matter here.
            (Verb::Pr, Ok((repo, pr, _))) if rerun => match task_branch(&w)? {
                None => w,
                Some(mine) => {
                    let projects = active_projects(&w).map_err(internal)?;
                    drop(w);
                    let found = pr_head_branch(&projects, &repo, pr);
                    let w = self.writer();
                    if let Some(idem) = idem
                        && let Some(first) = replay(&w, &actor, idem).map_err(internal)?
                    {
                        return first;
                    }
                    let r = match found {
                        Ok(Some(b)) if b != mine => {
                            Err(branch_refusal(&w, &args, &repo, pr, Some(&mine), &b)?)
                        }
                        Ok(_) => Ok(()),
                        Err(why) => Err(refuse(ErrorKind::Conflict, why, "")),
                    };
                    if let Err(e) = r {
                        let r = Err(e);
                        let _ = record(&w, &actor, verb, &args, idem, &r);
                        return r;
                    }
                    w
                }
            },
            _ => w,
        };
        // Issue 317: the Issue a dispatch names is read from GitHub with the lock released.
        let (w, issue) = match (v, dispatch_issue(&args)) {
            (Verb::Dispatch, Some(n)) => {
                let origin = dispatch_origin(&w, &args).map_err(internal)?;
                drop(w);
                let read = read_issue(&args, origin.as_deref(), n);
                let w = self.writer();
                // The same request may have been recorded while the lock was released.
                if let Some(idem) = idem
                    && let Some(first) = replay(&w, &actor, idem).map_err(internal)?
                {
                    return first;
                }
                (w, Some(read))
            }
            _ => (w, None),
        };
        // Issue 1971: which of a range's Issues are closed is asked of GitHub at the person's
        // approval, with the lock released.
        let check = (v == Verb::Range)
            .then(|| super::belt::approve_check(&w, role, &args))
            .flatten();
        let (w, closed) = match check {
            Some(check) => {
                drop(w);
                let found = super::belt::closed_on_github(
                    &super::gh::program(),
                    &check,
                    &std::sync::atomic::AtomicBool::new(false),
                    ISSUE_READ_TIMEOUT,
                );
                let w = self.writer();
                if let Some(idem) = idem
                    && let Some(first) = replay(&w, &actor, idem).map_err(internal)?
                {
                    return first;
                }
                (w, Some(found))
            }
            None => (w, None),
        };
        if v == Verb::Events {
            // A read that a client repeats: recorded, it would write a row and an event per
            // poll and show the client its own polls (spec section 3). Refusals are recorded above.
            return events(&w, &args);
        }
        if args.get("typed") == Some(&json!(true)) {
            // Typed sends are recorded before anything is typed, outside the verb's transaction.
            let target = match v {
                Verb::Send => str_arg(&args, "to")
                    .and_then(|to| Ok((to, str_arg(&args, "text")?)))
                    .and_then(|(to, text)| {
                        recipient(&w, role, to)?;
                        if let Some(e) = json_block_refusal(role, to, text) {
                            return Err(e);
                        }
                        // A parked worker has no terminal: the message is stored, which wakes it.
                        if parked(&w, to)? {
                            return Ok(None);
                        }
                        Ok(Some((to.to_string(), text.to_string(), None)))
                    }),
                // An answer to a stop makibad wrote goes to the secretary, as a message: never typed.
                // Nor is one to a parked worker, which has no terminal (Issue 283).
                Verb::Answer => question(&w, &args).and_then(|q| match q {
                    Some(q) if q.to != crate::spec::AGENT_SECRETARY && !parked(&w, &q.to)? => {
                        Ok(Some((q.to.clone(), q.body.clone(), Some(q))))
                    }
                    _ => Ok(None),
                }),
                _ => Ok(None),
            };
            match target {
                Err(e) => {
                    let r = Err(e);
                    let _ = record(&w, &actor, verb, &args, idem, &r);
                    return r;
                }
                Ok(Some((to, text, q))) => {
                    // `None`: the run was parked before the send was recorded (Issue 332), so
                    // nothing was typed or stored; the verb's own path below stores it instead.
                    if let Some(r) = self.typed(
                        &w,
                        &actor,
                        verb,
                        &args,
                        idem,
                        &to,
                        &text,
                        |w, id| match &q {
                            None => Ok(json!({"id": id})),
                            Some(q) => q.answered_alone(w, &actor, role, id),
                        },
                    ) {
                        return r;
                    }
                }
                // An answer to a prompt types no text: the verb's own path.
                Ok(None) => {}
            }
        }
        // Issue 578: a peek reads the base, and the answer of a prompt reads it and presses its
        // key, with no transaction open, so the base's waits never hold the write lock. The
        // door's lock stays held: no other request of the door comes between.
        let peeked = (v == Verb::Peek).then(|| peek(&w, &*self.base, &args));
        // Issue 2096: what the secretary's next launch leaves out of the read paths being set.
        // It lists folders and resolves links, so it too is read before the transaction.
        let left_out = (v == Verb::Config)
            .then(|| read_paths_left_out(&w, &*self.base, &args))
            .flatten();
        if v == Verb::Answer && matches!(question(&w, &args), Ok(None)) {
            return answer_prompt(&w, &*self.base, &self.reopens, &actor, role, &args, idem);
        }
        // The verb's writes and its record are one transaction (a verb's own transaction joins it).
        // IMMEDIATE takes the write lock first: a deferred one that reads, then writes after
        // makibad's loop has written, fails at once with `database is locked` (WAL snapshot).
        let label = format!("door {verb}");
        if let Err(e) = begin_as(&w, &label) {
            return Err(internal(e));
        }
        // A decided candidate's file, or a placed ledger, is written outside the transaction: its
        // old bytes (or its absence) come back when its record does not stand.
        let mut undo = Vec::new();
        let r = match v {
            Verb::Candidate => candidate(&w, &actor, &args, &mut undo),
            Verb::Goal => goal(&w, &actor, &args, &mut undo),
            Verb::Dispatch => dispatch(&w, &self.agent, &actor, &args, issue.as_ref()),
            Verb::Range if closed.is_some() => {
                super::belt::range_checked(&w, &actor, role, &args, closed.as_ref())
            }
            Verb::Peek => {
                peeked.unwrap_or_else(|| Err(internal("peek is read by the door's handle")))
            }
            Verb::Config => config(&w, &actor, &args, left_out),
            _ => run(
                &w,
                &self.agent,
                &actor,
                role,
                v,
                &args,
                base_merge,
                &mut undo,
            ),
        };
        if r.is_err() && w.rollback().is_ok() {
            let _ = begin_as(&w, &label);
        }
        // A report refused after its notes were saved leaves none of them (Issue 1557).
        if r.is_err() && v == Verb::Report {
            for (path, _) in &undo {
                let _ = std::fs::remove_file(path);
            }
        }
        // A saved note is a file outside the transaction: it goes when its record does.
        let unsave = || {
            if let (Verb::Note, Ok(saved)) = (v, &r)
                && let Some(file) = saved["file"].as_str()
            {
                let _ = std::fs::remove_file(super::curator::knowledge_dir().join(file));
            }
            for (path, old) in undo.iter().rev() {
                let _ = match old {
                    Some(old) => replace_file(path, old),
                    None => std::fs::remove_file(path),
                };
            }
        };
        // A verb's writes stand only with their record: without it a retry would repeat them.
        // A transaction SQLite rolled back by itself (a full disk) is gone: nothing was done.
        if !record(&w, &actor, verb, &args, idem, &r) || w.conn().is_autocommit() {
            let _ = w.rollback();
            unsave();
            return Err(internal(
                "the request could not be recorded; nothing was done",
            ));
        }
        if let Err(e) = w.commit() {
            let _ = w.rollback();
            unsave();
            return Err(internal(e));
        }
        // Issue 2139: a transfer's held copy goes only once its answer or withdrawal is committed.
        if r.is_ok() && matches!(v, Verb::Answer | Verb::Pending) {
            super::transfer::sweep(w.conn());
        }
        // Issues 1104 and 1244: the full-suite markers change only after the verb that changed a
        // grant (a grant, a hand-off, a release, a report, a close) is committed, so that a verb
        // rolled back leaves no marker the ledger never granted and removes none that stands.
        if r.is_ok() {
            let task = match v {
                Verb::Close => args["task_id"].as_str(),
                Verb::Suite | Verb::Report => args["task"].as_str(),
                _ => None,
            };
            if let Some(task) = task {
                super::suite::markers_agree(&w, task);
            }
        }
        r
    }

    /// `send` with `typed` (spec section 7). The command is recorded before anything is typed, as
    /// not finished, so a retry of the same `idem` after a crash answers that the outcome is not
    /// known instead of typing again. `send_typed` records the message before it types.
    /// `after` runs once the text was typed, with the message id, and gives the result (an
    /// answer marks its entry answered there). `None` when the recipient's run was parked before
    /// the message was recorded: nothing was typed or stored, and the command is not recorded.
    #[allow(clippy::too_many_arguments)]
    fn typed(
        &self,
        w: &StateWriter,
        actor: &str,
        verb: &str,
        args: &Value,
        idem: Option<&str>,
        to: &str,
        text: &str,
        after: impl FnOnce(&StateWriter, i64) -> Response,
    ) -> Option<Response> {
        let unknown: Response = Err(internal(
            "the outcome of an earlier typed send with this idem is not known; it is not sent again",
        ));
        let Some(id) = insert_command(w, actor, verb, args, idem, "accepted", &unknown) else {
            return Some(Err(internal("cannot record the request")));
        };
        let r = super::delivery::send_typed(w, &*self.base, actor, to, "message", text);
        if matches!(r, Err(super::delivery::TypedError::Parked)) {
            if let Err(e) = w.write(|| w.conn().execute("DELETE FROM commands WHERE id = ?1", [id]))
            {
                eprintln!("makibad: cannot remove command {id}: {e}");
                return Some(Err(internal(e)));
            }
            return None;
        }
        let r = r
            .map_err(|e| match e {
                super::delivery::TypedError::Usage(m) => usage(m),
                super::delivery::TypedError::Conflict(m) => refuse(
                    ErrorKind::Conflict,
                    m,
                    "nothing was typed or stored; send again later or without typed",
                ),
                super::delivery::TypedError::Failed(m) => internal(m),
                super::delivery::TypedError::Parked => {
                    internal("the run was parked; handled above")
                }
            })
            .and_then(|id| after(w, id));
        let done = w.write(|| match status_of(&r) {
            None => w
                .conn()
                .execute("DELETE FROM commands WHERE id = ?1", [id])
                .map(|_| ()),
            Some(status) => w
                .conn()
                .execute(
                    "UPDATE commands SET status = ?1, result_json = ?2, error_kind = ?3,
                       finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?4",
                    params![
                        status,
                        line(&r).to_string(),
                        r.as_ref().err().map(|e| e.kind.as_str()),
                        id
                    ],
                )
                .map(|_| ()),
        });
        if let Err(e) = done {
            eprintln!("makibad: cannot finish command {id}: {e}");
        }
        Some(r)
    }
}

fn replay(w: &StateWriter, actor: &str, idem: &str) -> rusqlite::Result<Option<Response>> {
    let first: Option<Option<String>> = w
        .conn()
        .query_row(
            "SELECT result_json FROM commands WHERE actor = ?1 AND idem = ?2",
            params![actor, idem],
            |r| r.get(0),
        )
        .optional()?;
    Ok(first.map(|j| {
        j.and_then(|j| serde_json::from_str::<Value>(&j).ok())
            .map_or_else(
                || Err(internal("the first answer was not kept")),
                |v| from_line(&v),
            )
    }))
}

/// The run a request names, for its `command_received` (Issue 699).
enum RequestTask {
    None,
    One(String),
    /// A pull request several runs share as their current one: the runs, sorted.
    Shared(Vec<String>),
}

/// The run a request names: the string argument `task_id` or `task`; else, for `send`, the task
/// of a worker recipient `w-<task>` (Issue 854); else, for `pending`, `answer` and `merge`, the task of the pending entry its integer `id` names; else the run whose
/// current pull request is its `repo` and `pr`, or the runs when several share it.
fn request_task(w: &StateWriter, verb: &str, args: &Value) -> rusqlite::Result<RequestTask> {
    if let Some(t) = ["task_id", "task"]
        .iter()
        .find_map(|k| args.get(*k).and_then(Value::as_str))
    {
        return Ok(RequestTask::One(t.to_string()));
    }
    if verb == "send"
        && let Some(t) = args
            .get("to")
            .and_then(Value::as_str)
            .and_then(|to| to.strip_prefix(crate::spec::WORKER_AGENT_PREFIX))
            .filter(|t| !t.is_empty())
    {
        return Ok(RequestTask::One(t.to_string()));
    }
    if ["pending", "answer", "merge"].contains(&verb)
        && let Some(id) = args.get("id").and_then(Value::as_i64)
    {
        let t: Option<String> = w
            .conn()
            .query_row(
                "SELECT r.task_id FROM pending p JOIN runs r ON r.id = p.run_id WHERE p.id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        return Ok(t.map_or(RequestTask::None, RequestTask::One));
    }
    let (Some(repo), Some(pr)) = (
        args.get("repo").and_then(Value::as_str),
        args.get("pr").and_then(Value::as_i64),
    ) else {
        return Ok(RequestTask::None);
    };
    let sql = format!(
        "SELECT r.task_id FROM runs r WHERE lower({}) = lower(?1) AND {} = ?2 ORDER BY r.task_id",
        super::belt::current_pr_sql("r", "repo"),
        super::belt::current_pr_sql("r", "pr")
    );
    let mut tasks: Vec<String> = w
        .conn()
        .prepare(&sql)?
        .query_map(params![repo, pr], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(match tasks.len() {
        0 => RequestTask::None,
        1 => RequestTask::One(tasks.remove(0)),
        _ => RequestTask::Shared(tasks),
    })
}

/// One `commands` row and its `command_received` event. Returns the row's id.
pub(super) fn insert_command(
    w: &StateWriter,
    actor: &str,
    verb: &str,
    args: &Value,
    idem: Option<&str>,
    status: &str,
    r: &Response,
) -> Option<i64> {
    let run = || -> crate::db::Result<i64> {
        let finished = status != "accepted";
        w.conn().execute(
            "INSERT INTO commands (actor, verb, args_json, idem, status, result_json, error_kind, finished_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7,
                     CASE WHEN ?8 THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') END)",
            params![
                actor,
                verb,
                args.to_string(),
                idem,
                status,
                line(r).to_string(),
                r.as_ref().err().map(|e| e.kind.as_str()),
                finished
            ],
        )?;
        let id = w.conn().last_insert_rowid();
        let mut payload =
            json!({"command_id": id, "verb": verb, "status": status, "task_id": null});
        match request_task(w, verb, args)? {
            RequestTask::One(t) => payload["task_id"] = json!(t),
            RequestTask::Shared(ts) => payload["tasks"] = json!(ts),
            RequestTask::None => {}
        }
        w.append_event(&NewEvent {
            kind: "command_received",
            actor: Some(actor),
            payload: Some(&payload),
            ..Default::default()
        })?;
        Ok(id)
    };
    w.write(run)
        .map_err(|e| eprintln!("makibad: cannot record a {verb} request of {actor}: {e}"))
        .ok()
}

/// Finish the `dispatch` command of `task` while it is `accepted` (spec section 5.2, Issue 145):
/// `done`, or `failed` with `error_kind` and the reason as the `error` beside its accepted line,
/// which stays, so a retry of the same idem still answers it. Called inside the transaction that
/// settles the run's launch.
pub(super) fn finish_dispatch(
    w: &StateWriter,
    task: &str,
    failed: Option<(ErrorKind, &str)>,
) -> rusqlite::Result<()> {
    let (status, kind, error) = match failed {
        None => ("done", None, None),
        Some((k, m)) => (
            "failed",
            Some(k.as_str()),
            Some(json!({"kind": k.as_str(), "message": m, "hint": ""}).to_string()),
        ),
    };
    w.conn().execute(
        "UPDATE commands SET status = ?2, error_kind = ?3,
           result_json = CASE WHEN ?4 IS NULL THEN result_json
                              ELSE json_set(COALESCE(result_json, '{}'), '$.error', json(?4)) END,
           finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE verb = 'dispatch' AND status = 'accepted'
           AND json_extract(args_json, '$.task_id') = ?1",
        params![task, status, kind, error],
    )?;
    Ok(())
}

fn record(
    w: &StateWriter,
    actor: &str,
    verb: &str,
    args: &Value,
    idem: Option<&str>,
    r: &Response,
) -> bool {
    // `dispatch`, `close`, `push` and `update` return at `accepted` and finish later (spec section 5.2); a
    // close of a run closed already is `done` again.
    let status = match (verb, r) {
        // Issue 1584: a request to prepare is finished here; its work is the command `setup`.
        // Never `accepted` as a `project`, which the fetch pass clones and registers.
        ("project", Ok(_)) if args["prepare"] == json!(true) => status_of(r),
        ("dispatch" | "project", Ok(_)) => Some("accepted"),
        ("close", Ok(v)) if v.get("closed").is_none() => Some("accepted"),
        // `makibad`'s secretary pass carries a renewal out (Issue 46).
        ("renew", Ok(_)) => Some("accepted"),
        // `makibad`'s loop carries a restart out by its stop and exec (Issue 1228).
        ("restart", Ok(_)) => Some("accepted"),
        ("push" | "update", Ok(_)) => Some("accepted"),
        _ => status_of(r),
    };
    match status {
        Some(status) => insert_command(w, actor, verb, args, idem, status, r).is_some(),
        None => true,
    }
}

/// `base_merge`: what the door judged outside its lock for `pr pushed` (Issue 358), never an
/// argument of the request.
#[allow(clippy::too_many_arguments)]
fn run(
    w: &StateWriter,
    agent: &str,
    actor: &str,
    role: Role,
    v: Verb,
    args: &Value,
    base_merge: bool,
    undo: &mut Vec<(PathBuf, Option<Vec<u8>>)>,
) -> Response {
    let r = match v {
        // Its Issue is read before the transaction (Issue 317): `handle` calls `dispatch`.
        Verb::Dispatch => Err(internal("dispatch is handled by the door's handle")),
        Verb::Status => status(w),
        // Read before the transaction (Issue 578): `handle` calls `peek`.
        Verb::Peek => Err(internal("peek is read by the door's handle")),
        Verb::Pending => pending(w, role, args),
        Verb::Answer => answer(w, actor, role, args),
        Verb::Renew => renew(w, args),
        Verb::Handover => handover(w, args),
        Verb::Send => {
            let to = str_arg(args, "to")?;
            let text = str_arg(args, "text")?;
            recipient(w, role, to)?;
            if let Some(e) = json_block_refusal(role, to, text) {
                return Err(e);
            }
            match super::project::base_stale(w, role, actor, to, text).map_err(internal)? {
                Some(answer) => Ok(answer),
                None => {
                    let id = store_message(w, actor, to, "message", None, text)?;
                    Ok(json!({"id": id}))
                }
            }
        }
        Verb::Report => report_saving(w, actor, role, args, undo),
        Verb::Suite => suite(w, actor, role, args),
        Verb::Transfer => transfer(w, args, undo),
        Verb::Admit => admit(w, args),
        Verb::Close => close(w, actor, role, args),
        Verb::Show => show(w, actor, args),
        Verb::Inbox => {
            let b = super::inbox::inbox(w, actor).map_err(internal)?;
            let messages: Vec<Value> = b
                .messages
                .iter()
                .map(|m| json!({"id": m.id, "text": m.text}))
                .collect();
            Ok(json!({"messages": messages, "more": b.more}))
        }
        // What it names is read before the transaction (Issue 2096): `handle` calls `config`.
        Verb::Config => Err(internal("config is handled by the door's handle")),
        Verb::Pr => pr(w, args, base_merge),
        Verb::Note => note(w, actor, args),
        Verb::Push => push(w, args),
        Verb::Project => match args.get("prepare") {
            None | Some(Value::Bool(false)) => {
                let slug = str_arg(args, "slug")?;
                plain_name("slug", slug)?;
                let hosts = args.get("hosts").and_then(Value::as_str);
                super::project::accept(w, role, actor, slug, str_arg(args, "repo")?, hosts)
            }
            Some(Value::Bool(true)) => setup_request(w, role, actor, args),
            // A "true" in quotes, or a null, must never fall through to a registration.
            Some(_) => Err(usage("prepare is true or false")),
        },
        Verb::Update => update(w, args),
        Verb::Range => super::belt::range(w, actor, role, args),
        Verb::Review => review_allowance(w, actor, args),
        Verb::Restart => restart(w, actor),
        Verb::Setup => setup_verb(w, actor, args),
        other => Err(internal(format!("{} is not built yet", other.as_str()))),
    }?;
    // A done report, a close, an escalation and a stop written for a recorded head free a slot:
    // the belt fills it in the same transaction (belt.md 3.4, 4.1). Any other answer of these
    // verbs fills nothing new.
    if matches!(v, Verb::Report | Verb::Close | Verb::Pending | Verb::Pr) {
        super::belt::fill(w, agent).map_err(internal)?;
    }
    Ok(r)
}

/// `restart` (spec section 12, Issue 1228): the person's request that makibad re-execute the file
/// at the path it was started from. The command's own row, `accepted`, is what makibad's loop
/// takes up: it stops as on a signal, marks the row `done` after `dispatcher_stopped`, and execs.
/// Only the person key reaches here: no agent role lists the verb, and the operator is refused.
/// Refused when the file at that path is not an executable file, or a restart is under way.
fn restart(w: &StateWriter, actor: &str) -> Response {
    use std::os::unix::fs::PermissionsExt;
    let Some(path) = super::exe::started_path() else {
        return Err(refuse(
            ErrorKind::Unavailable,
            "makibad cannot restart: the path it was started from is not known",
            "run makiba down and makiba up from a login shell",
        ));
    };
    let runnable =
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    if !runnable {
        return Err(refuse(
            ErrorKind::Unavailable,
            format!(
                "makibad cannot restart: no executable file at {}",
                path.display()
            ),
            "install makiba at that path, then run makiba restart again",
        ));
    }
    let under_way: bool = w
        .conn()
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM commands WHERE verb = 'restart' AND status = 'accepted')",
            [],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if under_way {
        return Err(refuse(
            ErrorKind::Conflict,
            "a restart of makibad is under way",
            "wait for it to finish (makiba status)",
        ));
    }
    if upgrade_runs(path).map_err(|e| refuse(ErrorKind::Unavailable, e, ""))? {
        return Err(refuse(
            ErrorKind::Conflict,
            "an upgrade of makiba is under way",
            "wait for it to finish",
        ));
    }
    let pid = std::process::id();
    let body = format!(
        "{} asked makibad to restart onto the installed binary at {} (pid {pid}); the runs and \
         their terminals are kept.",
        who(actor),
        path.display()
    );
    person_act(w, None, &body).map_err(internal)?;
    Ok(json!({"restart": "accepted", "path": path.display().to_string(), "pid": pid}))
}

/// Whether an upgrade of the file at `path` holds the lock of its `bin` folder (Issue 1583).
fn upgrade_runs(path: &Path) -> Result<bool, String> {
    // Resolved as the run resolves its own file, so both lock the same folder.
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let Some(bin) = crate::upgrade::installed_bin(&path) else {
        return Ok(false);
    };
    let folder =
        std::fs::File::open(bin).map_err(|e| format!("cannot open {}: {e}", bin.display()))?;
    match folder.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(std::fs::TryLockError::Error(e)) => Err(format!("cannot lock {}: {e}", bin.display())),
    }
}

/// An admitted `upgrade`: what starts the run once its record is committed. `lock` is the lock of
/// the `bin` folder, held from here until the run ends.
struct Upgrade {
    path: PathBuf,
    lock: std::fs::File,
    id: String,
    version: Option<String>,
}

/// Whether the person's request to upgrade is taken (Issue 1583). Only the person key reaches
/// here: no agent role lists the verb, and the operator is refused. The caller chooses the version
/// alone: the releases, the installer, the file replaced and the environment are `makibad`'s.
fn admit_upgrade(w: &StateWriter, args: &Value, idem: Option<&str>) -> Result<Upgrade, DoorError> {
    let version = match args.get("version") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_str()
                .filter(|v| crate::upgrade::is_version(v))
                .ok_or_else(|| usage("version is X.Y.Z"))?
                .to_string(),
        ),
    };
    // It names the result's file.
    let id = idem
        .filter(|i| crate::upgrade::is_request_id(i))
        .ok_or_else(|| usage("upgrade needs an idem of letters, digits and -"))?
        .to_string();
    let no = |message: String| {
        refuse(
            ErrorKind::Unavailable,
            message,
            "run makiba upgrade from the person's login shell",
        )
    };
    if let Some(v) = crate::up::agent_variable() {
        return Err(no(format!(
            "makibad cannot upgrade: {v} is set in its environment"
        )));
    }
    let path = super::exe::started_path()
        .and_then(|p| std::fs::canonicalize(p).ok())
        .ok_or_else(|| no("makibad cannot upgrade: no file at the path it started from".into()))?;
    let bin = crate::upgrade::installed_bin(&path).ok_or_else(|| {
        no(format!(
            "makibad cannot upgrade: {} is not installed as DIR/bin/makiba",
            path.display()
        ))
    })?;
    let restarting: bool = w
        .conn()
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM commands WHERE verb = 'restart' AND status = 'accepted')",
            [],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if restarting {
        return Err(refuse(
            ErrorKind::Conflict,
            "a restart of makibad is under way",
            "wait for it to finish (makiba status)",
        ));
    }
    let lock = std::fs::File::open(bin)
        .map_err(|e| no(format!("makibad cannot upgrade: {}: {e}", bin.display())))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            return Err(refuse(
                ErrorKind::Conflict,
                "an upgrade of makiba is under way",
                "wait for it to finish",
            ));
        }
        Err(std::fs::TryLockError::Error(e)) => {
            return Err(no(format!("makibad cannot upgrade: cannot lock: {e}")));
        }
    }
    Ok(Upgrade {
        path: path.clone(),
        lock,
        id,
        version,
    })
}

/// Start the admitted run in a session of its own, so that nothing that ends `makibad`, or the
/// program that asked, ends it. A thread waits for it while this `makibad` lives.
fn start_upgrade(state: &Path, u: Upgrade) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(state.join(crate::upgrade::LOG))?;
    let mut cmd = std::process::Command::new(&u.path);
    cmd.args(["upgrade", "--request", &u.id]);
    cmd.args(["--running-version", env!("CARGO_PKG_VERSION")]);
    if let Some(digest) = super::exe::running_digest() {
        cmd.args(["--running", digest]);
    }
    if let Some(v) = &u.version {
        cmd.args(["--version", v]);
    }
    cmd.env_remove(super::secretary::SECRETARY_ENV)
        .stdin(std::process::Stdio::from(u.lock))
        .stdout(log.try_clone()?)
        .stderr(log);
    // SAFETY: setsid(2) is async-signal-safe and touches no memory of the parent.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// `upgrade` (spec section 12, Issue 1583): admit, record with the secretary's notice, and only
/// then start the run.
fn upgrade(
    w: &StateWriter,
    state: &Path,
    actor: &str,
    args: &Value,
    idem: Option<&str>,
) -> Response {
    if let Err(e) = begin_as(w, "door upgrade") {
        return Err(internal(e));
    }
    let admitted = admit_upgrade(w, args, idem);
    let r = match &admitted {
        Err(e) => Err(refuse(e.kind, e.message.clone(), e.hint.clone())),
        Ok(u) => {
            let body = format!(
                "{} asked makibad to upgrade makiba to {}: makiba stops and starts again, and \
                 the work in progress resumes.",
                who(actor),
                u.version.as_deref().unwrap_or("the latest release")
            );
            person_act(w, None, &body).map_err(internal).map(|_| {
                let at = |p: PathBuf| p.display().to_string();
                json!({
                    "upgrade": "accepted",
                    "record": at(state.join(crate::upgrade::RESULTS).join(format!("{}.json", u.id))),
                    "bin": at(u.path.parent().map(Path::to_path_buf).unwrap_or_default()),
                    "log": at(state.join(crate::upgrade::LOG)),
                })
            })
        }
    };
    if r.is_err() && w.rollback().is_ok() {
        let _ = begin_as(w, "door upgrade");
    }
    if !record(w, actor, "upgrade", args, idem, &r) || w.conn().is_autocommit() {
        let _ = w.rollback();
        return Err(internal(
            "the request could not be recorded; nothing was done",
        ));
    }
    if let Err(e) = w.commit() {
        let _ = w.rollback();
        return Err(internal(e));
    }
    if r.is_ok()
        && let Ok(u) = admitted
    {
        let id = u.id.clone();
        if let Err(e) = start_upgrade(state, u) {
            let _ = crate::upgrade::write_result(
                &state.join(crate::upgrade::RESULTS),
                &id,
                "failed",
                Some(ErrorKind::Unavailable),
                &format!("makibad could not start the upgrade: {e}; nothing changed"),
            );
        }
    }
    r
}

/// `renew` (spec section 12, Issue 46): the handover is stored in the command's own row, which
/// `makibad`'s secretary pass takes up. One renewal at a time.
fn renew(w: &StateWriter, args: &Value) -> Response {
    handover_checks(w, args)?;
    Ok(json!({"renewal": "accepted"}))
}

/// `handover` (spec section 12, Issue 502): the handover is stored in the command's own row,
/// `done`, and the secretary is not replaced; the next decision of `makiba up` resumes from it
/// (spec section 5.3).
fn handover(w: &StateWriter, args: &Value) -> Response {
    handover_checks(w, args)?;
    Ok(json!({"handover": "stored"}))
}

/// What `renew` and `handover` refuse: a handover that is missing, empty or over `HANDOVER_MAX`
/// (`usage`), and any while a renewal is under way (`conflict`): that renewal's launch carries its
/// own handover.
fn handover_checks(w: &StateWriter, args: &Value) -> Result<(), DoorError> {
    let handover = str_arg(args, "handover")?;
    if handover.trim().is_empty() {
        return Err(usage("the handover is empty"));
    }
    if handover.len() > super::secretary::HANDOVER_MAX {
        return Err(usage(format!(
            "the handover is over {} bytes",
            super::secretary::HANDOVER_MAX
        )));
    }
    let under_way: bool = w
        .conn()
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM commands WHERE verb = 'renew' AND status = 'accepted')",
            [],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if under_way {
        return Err(refuse(
            ErrorKind::Conflict,
            "a renewal of the secretary is under way",
            "wait for it to finish (makiba status)",
        ));
    }
    Ok(())
}

/// `status` (spec section 12): what the person's local `makiba status --json` prints, read from
/// the door's own database file. Read in `makibad`, its `merge_approval_mode` is the gate's, and
/// its `conversation_language` the one the secretary's launch resolves (Issue 770).
fn status(w: &StateWriter) -> Response {
    crate::status_local::read_as(&db_file(w)?, crate::status_local::Reader::Makibad)
        .map_err(internal)
}

/// `events` (Issue 168): the person's `makiba events --json`, read from the door's own file.
fn events(w: &StateWriter, args: &Value) -> Response {
    let after = args
        .get("after")
        .and_then(Value::as_i64)
        .ok_or_else(|| usage("the argument after (an event id) is missing"))?;
    let limit = match args.get("limit") {
        None | Some(Value::Null) => None,
        Some(n) => Some(
            n.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| usage("limit is a count"))?,
        ),
    };
    crate::status_local::events(&db_file(w)?, after, limit, None).map_err(internal)
}

/// The path of the door's own database file.
fn db_file(w: &StateWriter) -> Result<std::path::PathBuf, DoorError> {
    let file: String = w
        .conn()
        .query_row(
            "SELECT file FROM pragma_database_list WHERE name = 'main'",
            [],
            |r| r.get(0),
        )
        .map_err(internal)?;
    Ok(file.into())
}

/// How many lines `peek` returns when not told, and at most.
const PEEK_LINES: u64 = 40;
const PEEK_MAX: u64 = 1000;

/// The one live terminal of `task`'s worker, or `not_found`.
fn worker_terminal(base: &dyn Base, task: &str) -> Result<crate::base::Terminal, DoorError> {
    super::delivery::find_terminal(base, &worker_agent_id(task))
        .map_err(|e| refuse(ErrorKind::Unavailable, format!("the base: {e}"), ""))?
        .ok_or_else(|| {
            refuse(
                ErrorKind::NotFound,
                format!("task {task:?} has no single live worker terminal"),
                "",
            )
        })
}

/// `peek` (spec section 12): the last lines of a worker's screen, read through the base.
fn peek(w: &StateWriter, base: &dyn Base, args: &Value) -> Response {
    let task = str_arg(args, "task_id")?;
    let lines = match args.get("lines") {
        None | Some(Value::Null) => PEEK_LINES,
        Some(n) => n
            .as_u64()
            .filter(|n| (1..=PEEK_MAX).contains(n))
            .ok_or_else(|| usage(format!("lines is a number from 1 to {PEEK_MAX}")))?,
    };
    if !run_exists(w, task)? {
        return Err(refuse(ErrorKind::NotFound, format!("no task {task:?}"), ""));
    }
    let t = worker_terminal(base, task)?;
    let screen = base
        .read(&t.id, lines as usize)
        .map_err(|e| refuse(ErrorKind::Unavailable, format!("the base: {e}"), ""))?;
    Ok(json!({"task_id": task, "lines": screen}))
}

fn id_arg(args: &Value) -> Result<i64, DoorError> {
    args.get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| usage("the argument id (a pending id) is missing"))
}

/// `pending` (spec section 12): the table of questions kept by hand, the logic of claude-org-ja's
/// `pending_decisions.py` on the `pending` table.
/// Issue 1422: the design entry `id` answered `yes` by makibad (`design_approval::decide`), with
/// the review it rests on and `design_approved`, in the escalation's transaction; `None` when the
/// entry goes to the person.
fn design_approved(w: &StateWriter, id: i64) -> Result<Option<Value>, DoorError> {
    let state_dir = w
        .conn()
        .path()
        .and_then(|p| Path::new(p).parent().map(Path::to_path_buf))
        .unwrap_or_default();
    let places = super::prepare::Places::from_env(&state_dir);
    let by = super::design_approval::BY;
    let Some(on) = super::design_approval::decide(w.conn(), &places.repos, id).map_err(internal)?
    else {
        return Ok(None);
    };
    let changed = w
        .conn()
        .execute(
            "UPDATE pending SET status = 'answered', answer = 'yes', answered_by = ?1,
               answered_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
               context_json = json_set(context_json, '$.approved_on', json(?2))
             WHERE id = ?3 AND status = 'open'",
            params![by, on.to_string(), id],
        )
        .map_err(internal)?;
    if changed != 1 {
        return Ok(None);
    }
    let task: String = w
        .conn()
        .query_row(
            "SELECT r.task_id FROM pending p JOIN runs r ON r.id = p.run_id WHERE p.id = ?1",
            [id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let mut payload = on.clone();
    payload["pending_id"] = json!(id);
    payload["task_id"] = json!(task);
    w.append_event(&NewEvent {
        kind: "design_approved",
        actor: Some(by),
        payload: Some(&payload),
        run_task_id: Some(&task),
        ..Default::default()
    })
    .map_err(internal)?;
    // Issue 1804: the worker is told the answer as an answer of the door is, and a parked run is
    // woken by it, named as such (Issue 283).
    let question: String = w
        .conn()
        .query_row("SELECT question FROM pending WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .map_err(internal)?;
    let worker = crate::spec::worker_agent_id(&task);
    super::park::unpark(w, &task, "answer", json!(id)).map_err(internal)?;
    store_message(
        w,
        by,
        &worker,
        "message",
        Some(&task),
        &format!("Answer to pending entry {id} ({question}): yes"),
    )?;
    super::park::settle(w).map_err(internal)?;
    Ok(Some(
        json!({"id": id, "status": "answered", "answered_by": by, "approved_on": on}),
    ))
}

/// A question's words for comparison (Issue 1775): lower case, one space between words, no
/// closing `?`, `.` or `!`.
fn question_key(text: &str) -> String {
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    words
        .trim_end_matches(['?', '.', '!'])
        .trim_end()
        .to_lowercase()
}

/// Issue 1775: `pending add` of `question` for `task` is refused when an answered entry of the
/// same task, or of a run of the same project whose `issue_refs` names an Issue the task's run
/// names, already decides it: the same question answered other than yes, or the step its answer
/// leads to (its `if_yes` for a yes, its `if_no` for a no). The refusal names that entry and its
/// answer. Only the newest answer of a question decides, newest by the door's record of what
/// answered it, as `language_approval` reads it; a newer answer the person did not give decides
/// nothing. A yes never keeps its own question from being asked again: makibad's checks read the
/// person's yes to the exact question of the run and may ask for it anew (a known limit asked
/// before the last diff review, `accepted_limit`).
fn answered_decides(c: &Connection, task: &str, question: &str) -> Result<(), DoorError> {
    let key = question_key(question);
    let mut q = c
        .prepare(
            "SELECT p.id, p.question, p.answer, p.context_json, o.task_id,
                    p.answered_by = 'person' FROM pending p
               JOIN runs o ON o.id = p.run_id
               JOIN runs r ON r.task_id = ?1
              WHERE p.kind = 'question' AND p.status = 'answered' AND p.answer IS NOT NULL
                AND (o.id = r.id
                  OR (o.project_id = r.project_id AND EXISTS (
                        SELECT 1
                          FROM json_each(CASE WHEN json_valid(o.issue_refs)
                                              THEN o.issue_refs ELSE '[]' END) a
                          JOIN json_each(CASE WHEN json_valid(r.issue_refs)
                                              THEN r.issue_refs ELSE '[]' END) b
                            ON a.value = b.value)))
              ORDER BY (SELECT max(c.id) FROM commands c
                         WHERE c.status IN ('accepted', 'done')
                           AND (c.verb = 'answer' OR (c.verb = 'pending'
                                AND json_extract(c.args_json, '$.action') = 'escalate'))
                           AND json_extract(c.args_json, '$.id') = p.id) DESC NULLS FIRST,
                       p.id DESC",
        )
        .map_err(internal)?;
    let rows = q
        .query_map([task], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, bool>(5)?,
            ))
        })
        .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
        .map_err(internal)?;
    let mut seen = std::collections::HashSet::new();
    for (id, asked, answer, context, of, by_person) in rows {
        let asked_key = question_key(&asked);
        // Newest first: an older answer of a question already seen is superseded.
        if !seen.insert(asked_key.clone()) || !by_person {
            continue;
        }
        let step = PendingContext::lossy(&context)
            .value()
            .get(format!("if_{answer}"))
            .and_then(Value::as_str)
            .map(question_key);
        // The entry's own question is never its step: a yes leaves it askable.
        let how = if asked_key == key {
            if answer == "yes" {
                continue;
            }
            "already asked this question"
        } else if step.as_deref() == Some(key.as_str()) {
            "already decided this step"
        } else {
            continue;
        };
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "pending entry {id} of task {of} {how}, and it was answered {answer:?}: {asked:?}"
            ),
            "act on that answer; do not ask the person again",
        ));
    }
    Ok(())
}

/// Issue 1859: the secretary's `pending add` of a question of `task`, whose context is `context`,
/// or its `escalate` of the entry `own`, is refused when another unanswered entry of the task
/// already asks about the same stop, naming that entry: a stop
/// question `makibad` wrote (unless the add is a design or review-round question, or its
/// `stop_line` names another line); a hand-merge request, which takes no yes or no, when the
/// add's `stop_line` is `gate` or `tests`; or the secretary's own escalated design question,
/// review-round question of the same kind, or question of the same `stop_line`. A design or
/// review-round question is only ever the same stop as one of its own kind. One of the
/// secretary's still `open` has not reached the person and refuses nothing.
fn asked_already(
    c: &Connection,
    task: &str,
    context: &Value,
    own: Option<i64>,
) -> Result<(), DoorError> {
    match same_stop_entry(c, task, context, own)? {
        None => Ok(()),
        Some((id, asked)) => Err(refuse(
            ErrorKind::Conflict,
            format!("pending entry {id} of task {task} is already open for this stop: {asked:?}"),
            "the person is asked once: act on that entry (a merge entry is closed by the merge); a question of another stop says so with the pending tool's stop_line (budget, tests, gate or own), and your own design or review-round question is withdrawn before it is asked otherwise",
        )),
    }
}

/// The entry `asked_already` refuses for: its number and question.
fn same_stop_entry(
    c: &Connection,
    task: &str,
    context: &Value,
    own: Option<i64>,
) -> Result<Option<(i64, String)>, DoorError> {
    let design = context["kind"] == "design";
    let rounds = context.get("review_rounds").is_some();
    let open: Option<(i64, String)> = c
        .query_row(
            "SELECT p.id, p.question FROM pending p JOIN runs r ON r.id = p.run_id
             WHERE r.task_id = ?1 AND p.status IN ('open', 'escalated') AND p.prompt_text IS NULL
               AND json_valid(p.context_json) AND p.id IS NOT ?6
               AND CASE
                 WHEN p.kind = 'merge'
                 THEN coalesce(json_extract(p.context_json, '$.hand') = 1
                               AND NOT ?2 AND NOT ?3 AND ?4 IN ('gate', 'tests'), 0)
                 WHEN coalesce(json_extract(p.context_json, '$.by') = 'makibad', 0)
                 THEN NOT ?2 AND NOT ?3
                      AND (?4 IS NULL
                           OR coalesce(?4 = json_extract(p.context_json, '$.stop_line'), 0))
                 ELSE p.status = 'escalated' AND coalesce(
                      (?2 AND json_extract(p.context_json, '$.kind') = 'design')
                      OR (?3 AND json_extract(p.context_json, '$.review_rounds') IS NOT NULL
                          AND coalesce(json_extract(p.context_json, '$.review_kind'), 'diff') = ?5)
                      OR (NOT ?2 AND NOT ?3
                          AND coalesce(json_extract(p.context_json, '$.kind'), '') != 'design'
                          AND json_extract(p.context_json, '$.review_rounds') IS NULL
                          AND ?4 != 'own' AND json_extract(p.context_json, '$.asks_line') = ?4), 0)
               END
             ORDER BY p.id LIMIT 1",
            params![
                task,
                design,
                rounds,
                context["asks_line"].as_str(),
                context["review_kind"].as_str().unwrap_or("diff"),
                own,
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(internal)?;
    Ok(open)
}

/// Whether the turn `key` has an `unasked_question` raised and not cleared (Issue 1774).
fn unasked_open(c: &Connection, key: &str) -> Result<bool, DoorError> {
    c.query_row(
        "SELECT COALESCE((SELECT kind FROM events
           WHERE kind IN ('anomaly_raised', 'anomaly_cleared')
             AND json_extract(payload_json, '$.rule') = 'unasked_question'
             AND json_extract(payload_json, '$.turn_key') = ?1
           ORDER BY id DESC LIMIT 1) = 'anomaly_raised', 0)",
        [key],
        |r| r.get(0),
    )
    .map_err(internal)
}

/// Puts the owner mark of an add's `context`, which is only ever set, on the entry `id`.
fn mark_owner(c: &Connection, id: i64, context: &Value) -> Result<(), DoorError> {
    if context["owner"] == true {
        c.execute(
            "UPDATE pending SET context_json = json_set(context_json, '$.owner', json('true'))
             WHERE id = ?1",
            [id],
        )
        .map_err(internal)?;
    }
    Ok(())
}

/// The answer to an add that links the entry `id` to the turn `key` (Issue 2029). The add's
/// owner mark goes on the linked entry.
fn link(c: &Connection, id: i64, status: &str, key: &str, context: &Value) -> Response {
    mark_owner(c, id, context)?;
    Ok(json!({"id": id, "status": status, "covers": key}))
}

/// The turn key in the secretary's `covers` when its unasked question is raised (Issue 2029).
fn covering<'a>(c: &Connection, role: Role, args: &'a Value) -> Result<Option<&'a str>, DoorError> {
    Ok(match args.get("covers").and_then(Value::as_str) {
        Some(key) if role == Role::Secretary && unasked_open(c, key)? => Some(key),
        _ => None,
    })
}

fn pending(w: &StateWriter, role: Role, args: &Value) -> Response {
    let c = w.conn();
    // Issue 1774: the turn whose unasked question this call covers; the commands row is its
    // record, and the rule `unasked_question` reads it there.
    if !matches!(
        args.get("covers"),
        None | Some(Value::Null) | Some(Value::String(_))
    ) {
        return Err(usage(
            "the argument covers is a turn key such as \"<spawn>#<turn>\"",
        ));
    }
    match str_arg(args, "action")? {
        "set_aside" => set_aside(w, role, args),
        "explained" => explained(w, role, args),
        "shell_step" => shell_step(w, role, args),
        "not_pending" => {
            if role != Role::Secretary {
                return Err(refuse(
                    ErrorKind::Denied,
                    "only the secretary says its own question needed no pending entry",
                    "",
                ));
            }
            let key = str_arg(args, "covers")?;
            let why = str_arg(args, "why")?;
            if !matches!(why, "no_question" | "no_task") {
                return Err(usage(format!("why is no_question or no_task, not {why:?}")));
            }
            // Only a raised one: a clear of a turn not raised (yet) would hide its question.
            if !unasked_open(c, key)? {
                return Err(refuse(
                    ErrorKind::NotFound,
                    format!("no open unasked_question for the turn {key:?}"),
                    "makiba status lists the open anomalies with their turns",
                ));
            }
            Ok(json!({"covers": key, "why": why}))
        }
        "add" => {
            let task = str_arg(args, "task")?;
            let q = str_arg(args, "question")?;
            if q.trim().is_empty() {
                return Err(usage("the question is not empty"));
            }
            // Issue 255's context parts, and the belt's stop fields beside them (Issue 257).
            let mut context = context_arg(args)?;
            if let Value::Object(m) = &mut context {
                m.extend(super::belt::stop_fields(args)?);
            }
            // Issue 843: the existing tests the design edits, each named on the question's first
            // line (the line every view of the entry shows), so the person's yes is to what they
            // were shown.
            if let Some(list) = edits_tests_arg(args, q)?
                && let Value::Object(m) = &mut context
            {
                m.insert("edits_tests".into(), json!(list));
            }
            // Issue 1529: the same question in plain words, in the person's language.
            if let Some(plain) = written_plain(c, args)?
                && let Value::Object(m) = &mut context
            {
                m.insert("plain".into(), plain);
            }
            // Issue 1394: the review rounds in all that a yes to this question allows, of diff
            // rounds unless review_kind says design (Issue 1651).
            if let Some(rounds) = review_rounds_arg(args)?
                && let Value::Object(m) = &mut context
            {
                m.insert("review_rounds".into(), rounds);
            }
            if let Some(kind) = review_kind_arg(args)?
                && let Value::Object(m) = &mut context
            {
                m.insert("review_kind".into(), json!(kind));
            }
            // Issue 1201: a decision the brief marks as the owner's, whose answer the operator may
            // not give. Only set, never cleared: an add of the same question without it keeps it.
            match args.get("owner") {
                None | Some(Value::Null) | Some(Value::Bool(false)) => {}
                Some(Value::Bool(true)) => {
                    if let Value::Object(m) = &mut context {
                        m.insert("owner".into(), json!(true));
                    }
                }
                Some(_) => return Err(usage("the argument owner is true or false")),
            }
            // Issue 1859: the line of the stop the question is about, or `own` for none.
            match args.get("stop_line") {
                None | Some(Value::Null) => {}
                Some(Value::String(l)) if ["budget", "tests", "gate", "own"].contains(&&**l) => {
                    if let Value::Object(m) = &mut context {
                        m.insert("asks_line".into(), json!(l));
                    }
                }
                Some(_) => return Err(usage("stop_line is budget, tests, gate or own")),
            }
            if !run_exists(w, task)? {
                return Err(refuse(ErrorKind::NotFound, format!("no task {task:?}"), ""));
            }
            // Issue 2029: with covers of a raised unasked question, an entry that already holds
            // the question is linked to the turn, neither refused nor made a second time.
            let linking = covering(c, role, args)?;
            // Issues 2122, 2126: plain words added again renew an escalated entry; only the
            // words and the owner mark change.
            if let Some(plain) = context.get("plain")
                && let Some(id) = renewed_escalated(c, task, q)?
            {
                // Checked against what the entry holds, not the rounds this call gives: only the
                // words are kept.
                rounds_shown(c, Some(id), q, &json!({"plain": plain}))?;
                c.execute(
                    "UPDATE pending SET context_json = json_set(context_json, '$.plain', json(?1))
                     WHERE id = ?2",
                    params![plain.to_string(), id],
                )
                .map_err(internal)?;
                if let Some(key) = linking {
                    return link(c, id, "escalated", key, &context);
                }
                mark_owner(c, id, &context)?;
                return Ok(json!({"id": id, "status": "escalated"}));
            }
            if let Some(key) = linking {
                let escalated: Option<i64> = c
                    .query_row(
                        "SELECT p.id FROM pending p JOIN runs r ON r.id = p.run_id
                         WHERE r.task_id = ?1 AND p.kind = 'question' AND p.question = ?2
                           AND p.status = 'escalated' AND p.prompt_text IS NULL
                         ORDER BY p.id LIMIT 1",
                        params![task, q],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(internal)?;
                if let Some(id) = escalated {
                    return link(c, id, "escalated", key, &context);
                }
            }
            answered_decides(c, task, q)?;
            // The same question of the same task, still open, is that entry (pending_decisions.py
            // `append`); once escalated (but for plain words, above), withdrawn or answered, it
            // opens a new one. An entry made from a screen is never it. The parts given are
            // written into its context (Issue 255).
            let open: Option<i64> = c
                .query_row(
                    "SELECT p.id FROM pending p JOIN runs r ON r.id = p.run_id
                     WHERE r.task_id = ?1 AND p.kind = 'question' AND p.question = ?2
                       AND p.status = 'open' AND p.prompt_text IS NULL ORDER BY p.id LIMIT 1",
                    params![task, q],
                    |r| r.get(0),
                )
                .optional()
                .map_err(internal)?;
            rounds_shown(c, open, q, &context)?;
            if let Some(id) = open {
                c.execute(
                    "UPDATE pending SET context_json = json_patch(context_json, ?1) WHERE id = ?2",
                    params![context.to_string(), id],
                )
                .map_err(internal)?;
                return Ok(json!({"id": id, "status": "open"}));
            }
            if role == Role::Secretary
                && let Err(refused) = asked_already(c, task, &context, None)
            {
                let Some(key) = linking else {
                    return Err(refused);
                };
                let Some((id, _)) = same_stop_entry(c, task, &context, None)? else {
                    return Err(refused);
                };
                let status: String = c
                    .query_row("SELECT status FROM pending WHERE id = ?1", [id], |r| {
                        r.get(0)
                    })
                    .map_err(internal)?;
                return link(c, id, &status, key, &context);
            }
            c.execute(
                "INSERT INTO pending (run_id, kind, question, context_json)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'question', ?2, ?3)",
                params![task, q, context.to_string()],
            )
            .map_err(internal)?;
            Ok(json!({"id": c.last_insert_rowid(), "status": "open"}))
        }
        action @ ("escalate" | "withdraw") => {
            let id = id_arg(args)?;
            // Issue 2029: an entry already put to the person, named with covers, is linked to
            // the turn whose question was raised as unasked, and left as it is. A merge asks
            // the person while it is open.
            if action == "escalate"
                && let Some(key) = covering(c, role, args)?
            {
                let put: Option<String> = c
                    .query_row(
                        "SELECT status FROM pending WHERE id = ?1
                           AND (status IN ('escalated', 'answered')
                                OR (kind = 'merge' AND status = 'open'))",
                        [id],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(internal)?;
                if let Some(status) = put {
                    return Ok(json!({"id": id, "status": status, "covers": key}));
                }
            }
            // Issue 432: a pending merge stays open for the person's key (an escalated one could
            // not be approved) and is withdrawn by merge withdraw, with its notice.
            let merge: bool = c
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM pending WHERE id = ?1 AND kind = 'merge')",
                    [id],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            if merge {
                return Err(refuse(
                    ErrorKind::Denied,
                    format!("pending entry {id} is a merge, which pending does not {action}"),
                    "withdraw it with merge, action withdraw and its id; the person approves or refuses it with makiba merge",
                ));
            }
            if action == "escalate" {
                missing_context(c, id)?;
                // A range task's stop is recorded with its kind and the recommended answer
                // (belt.md 5.2): whether the person takes the recommendation is counted from them.
                let missing = super::belt::stop_parts_missing(c, id).map_err(internal)?;
                if !missing.is_empty() {
                    return Err(refuse(
                        ErrorKind::Usage,
                        format!(
                            "pending entry {id} is a stop of a range task and cannot be escalated without {}",
                            missing.join(" and ")
                        ),
                        "add them with pending add (the same task and question): stop_kind is design, scope, order, naming or other; recommend_answer is yes, no or none",
                    ));
                }
                // Issue 1529: not the person's own escalate, which has no way to give plain words.
                if role == Role::Secretary {
                    missing_plain(c, id)?;
                    // Issue 1859: two drafts of one stop may both be open; one is put forward.
                    let draft: Option<(String, String)> = c
                        .query_row(
                            "SELECT r.task_id, p.context_json FROM pending p
                             JOIN runs r ON r.id = p.run_id
                             WHERE p.id = ?1 AND p.status = 'open' AND p.kind = 'question'
                               AND p.prompt_text IS NULL AND json_valid(p.context_json)",
                            [id],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()
                        .map_err(internal)?;
                    if let Some((task, context)) = draft {
                        let context = PendingContext::lossy(&context);
                        asked_already(c, &task, context.value(), Some(id))?;
                    }
                }
                // Issue 1422: a design whose review passed and whose files touch no trust
                // boundary is approved by makibad itself, on the review it rests on.
                if let Some(on) = design_approved(w, id)? {
                    return Ok(on);
                }
            }
            let (to, from) = if action == "escalate" {
                ("escalated", "('open')")
            } else {
                ("withdrawn", "('open','escalated','set_aside')")
            };
            let changed = c
                .execute(
                    &format!("UPDATE pending SET status = ?1 WHERE id = ?2 AND status IN {from}"),
                    params![to, id],
                )
                .map_err(internal)?;
            if changed == 1 {
                if action == "escalate" {
                    super::belt::stopped(w, "makibad", id).map_err(internal)?;
                } else {
                    // Issue 1754: the question of a hold for the person takes its hold with it.
                    hold_question_ended(w, "makibad", id, "its question was withdrawn")
                        .map_err(internal)?;
                    // A parked run whose last question is withdrawn waits for nobody (Issue 283).
                    super::park::settle(w).map_err(internal)?;
                }
                return Ok(json!({"id": id, "status": to}));
            }
            let now: Option<String> = c
                .query_row("SELECT status FROM pending WHERE id = ?1", [id], |r| {
                    r.get(0)
                })
                .optional()
                .map_err(internal)?;
            Err(match now {
                None => refuse(ErrorKind::NotFound, format!("no pending entry {id}"), ""),
                Some(st) => refuse(
                    ErrorKind::Conflict,
                    format!("pending entry {id} is {st}; it cannot be {to}"),
                    "",
                ),
            })
        }
        "list" => {
            let mut q = c
                .prepare(
                    "SELECT p.id, r.task_id, p.kind, p.question, p.status FROM pending p
                     LEFT JOIN runs r ON r.id = p.run_id
                     WHERE p.status IN ('open','escalated') ORDER BY p.id",
                )
                .map_err(internal)?;
            let rows = q
                .query_map([], |r| {
                    Ok(
                        json!({"id": r.get::<_, i64>(0)?, "task_id": r.get::<_, Option<String>>(1)?,
                              "kind": r.get::<_, String>(2)?, "question": r.get::<_, String>(3)?,
                              "status": r.get::<_, String>(4)?}),
                    )
                })
                .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
                .map_err(internal)?;
            // Issue 1637: the entries set aside are listed apart: none of them waits for an answer.
            let aside: Vec<Value> = set_aside_entries(c)
                .map_err(internal)?
                .into_iter()
                .map(|(id, question, reason)| {
                    json!({"id": id, "question": question, "reason": reason})
                })
                .collect();
            Ok(json!({"entries": rows, "set_aside": aside}))
        }
        "count" => answer_counts(c, args),
        other => Err(usage(format!(
            "action is add, escalate, withdraw, set_aside, explained, list, count or not_pending, not {other:?}"
        ))),
    }
}

/// The longest reason the secretary gives when it sets an entry aside.
const SET_ASIDE_REASON_MAX: usize = 200;

/// The entries set aside (Issue 1637), oldest first: each with its id, question and reason.
pub(crate) fn set_aside_entries(c: &Connection) -> rusqlite::Result<Vec<(i64, String, String)>> {
    c.prepare(
        "SELECT id, question, coalesce(json_extract(context_json, '$.set_aside'), '')
         FROM pending WHERE status = 'set_aside' AND json_valid(context_json) ORDER BY id",
    )?
    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
    .collect()
}

/// `pending set_aside` (Issue 1637): the secretary sets aside its own refused-step entry, with a
/// one-line reason. Only the secretary's entry of a step auto mode refused for the secretary
/// itself (no run, `subject` secretary) that still waits (escalated); a worker's entry, one the
/// person answered or withdrew, and any other entry are refused. The entry leaves the person's
/// list, is neither answered nor withdrawn, and the person can still answer or withdraw it.
fn set_aside(w: &StateWriter, role: Role, args: &Value) -> Response {
    if role != Role::Secretary {
        return Err(refuse(
            ErrorKind::Denied,
            "only the secretary sets aside its own refused step",
            "",
        ));
    }
    let c = w.conn();
    let id = id_arg(args)?;
    let reason = str_arg(args, "reason")?.trim();
    let one_line = !reason
        .chars()
        .any(|ch| ch.is_control() || ch == '\u{2028}' || ch == '\u{2029}');
    if reason.is_empty() || !one_line || reason.chars().count() > SET_ASIDE_REASON_MAX {
        return Err(usage(format!(
            "reason is one line of at most {SET_ASIDE_REASON_MAX} characters, saying why nothing needs the person"
        )));
    }
    let row: Option<(String, bool)> = c
        .query_row(
            "SELECT status, run_id IS NULL
                    AND json_extract(context_json, '$.stop_line') = ?2
                    AND json_extract(context_json, '$.subject') = 'secretary'
             FROM pending WHERE id = ?1 AND json_valid(context_json)",
            params![id, super::auto_refused::LINE],
            |r| Ok((r.get(0)?, r.get::<_, Option<bool>>(1)?.unwrap_or(false))),
        )
        .optional()
        .map_err(internal)?;
    let Some((status, own)) = row else {
        return Err(refuse(
            ErrorKind::NotFound,
            format!("no pending entry {id}"),
            "",
        ));
    };
    if !own {
        return Err(refuse(
            ErrorKind::Denied,
            format!(
                "pending entry {id} is not a step auto mode refused for the secretary: only that entry is set aside"
            ),
            "",
        ));
    }
    let changed = c
        .execute(
            "UPDATE pending SET status = 'set_aside',
               context_json = json_set(context_json, '$.set_aside', ?2)
             WHERE id = ?1 AND status = 'escalated'",
            params![id, reason],
        )
        .map_err(internal)?;
    if changed == 0 {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "pending entry {id} is {status}; only one that waits for the person is set aside"
            ),
            "",
        ));
    }
    Ok(json!({"id": id, "status": "set_aside", "reason": reason}))
}

/// `pending count` (Issue 1519): the answers of a period by who decided and who entered them, and
/// how each group compares with the recommendation. An answer that records no claim of who decided
/// reads null, save makibad's own.
fn answer_counts(c: &Connection, args: &Value) -> Response {
    let bound = |name: &str| -> Result<Option<String>, DoorError> {
        let bad = |v: &str| usage(format!("{name} is a date or a date and time, not {v}"));
        match args.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(t)) => c
                .query_row(
                    "SELECT CASE WHEN ?1 GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]*'
                       THEN strftime('%Y-%m-%dT%H:%M:%fZ', ?1) END",
                    [t],
                    |r| r.get::<_, Option<String>>(0),
                )
                .map_err(internal)?
                .map(Some)
                .ok_or_else(|| bad(t)),
            Some(other) => Err(bad(&other.to_string())),
        }
    };
    let (from, to) = (bound("from")?, bound("to")?);
    let mut q = c
        .prepare(
            "SELECT decided, answered_by, count(*),
                    total(answer IN ('yes','no') AND rec = answer),
                    total(answer IN ('yes','no') AND rec IN ('yes','no') AND rec != answer),
                    total(rec = 'none')
             FROM (SELECT CASE WHEN answered_by = 'makibad' THEN 'makibad'
                               ELSE json_extract(context_json, '$.decided_by') END AS decided,
                          answered_by, answer,
                          json_extract(context_json, '$.recommend_answer') AS rec
                   FROM pending
                   WHERE status = 'answered' AND coalesce(answer, '') != 'merged'
                     AND (?1 IS NULL OR answered_at >= ?1) AND (?2 IS NULL OR answered_at < ?2))
             GROUP BY decided, answered_by ORDER BY decided IS NULL, decided, answered_by",
        )
        .map_err(internal)?;
    let mut answers = 0;
    let mut rows = Vec::new();
    let mut found = q.query(params![from, to]).map_err(internal)?;
    while let Some(r) = found.next().map_err(internal)? {
        let text = |i: usize| r.get::<_, Option<String>>(i).map_err(internal);
        let total = |i: usize| r.get::<_, f64>(i).map(|n| n as i64).map_err(internal);
        let n: i64 = r.get(2).map_err(internal)?;
        let (same, differed, none) = (total(3)?, total(4)?, total(5)?);
        answers += n;
        rows.push(json!({
            "decided_by": text(0)?, "entered_by": text(1)?, "answers": n,
            "as_recommended": same, "differed": differed, "recommended_none": none,
            "recommendation_not_recorded": n - same - differed - none,
        }));
    }
    // Issue 2173: the person's requests for more explanation, apart from the answers.
    let explain_asked: i64 = c
        .query_row(
            "SELECT count(*) FROM events
             WHERE kind = 'pending_explain_asked' AND actor = ?3
               AND (?1 IS NULL OR occurred_at >= ?1) AND (?2 IS NULL OR occurred_at < ?2)",
            params![from, to, crate::spec::AGENT_PERSON],
            |r| r.get(0),
        )
        .map_err(internal)?;
    Ok(
        json!({"from": from, "to": to, "answers": answers, "rows": rows,
              "explain_asked": explain_asked}),
    )
}

/// Who may be claimed to have decided an answer (Issue 1519).
const DECIDERS: [&str; 3] = [
    crate::spec::AGENT_PERSON,
    crate::spec::AGENT_OPERATOR,
    crate::spec::AGENT_SECRETARY,
];

/// `answer`'s `decided_by` (Issue 1519): the enterer's claim of who decided. Only `pending count`
/// reads what it records; every approval reads `answered_by`.
fn decided_by_arg(args: &Value) -> Result<Option<String>, DoorError> {
    let bad = |v: &str| {
        usage(format!(
            "decided_by is person, operator or secretary, not {v}"
        ))
    };
    match args.get("decided_by") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(d)) if DECIDERS.contains(&d.as_str()) => Ok(Some(d.clone())),
        Some(Value::String(d)) => Err(bad(d)),
        Some(other) => Err(bad(&other.to_string())),
    }
}

/// Who decided, as an answer by `actor` with the claim `claim` records it: an answer with the
/// person's own key and no claim is the person's decision; another's is not known.
fn decided<'a>(actor: &str, claim: Option<&'a str>) -> Option<&'a str> {
    claim.or((actor == crate::spec::AGENT_PERSON).then_some(crate::spec::AGENT_PERSON))
}

/// The parts of a pending entry's context (Issue 255), each required to escalate an entry made
/// by `add`.
pub const CONTEXT_PARTS: [&str; 5] = ["background", "if_yes", "if_no", "recommend", "why"];

/// `pending add`'s `review_rounds` (Issue 1394): the review rounds in all a yes allows, a whole
/// number or "unlimited"; `None` when it is not given. `rounds_shown` holds the number above the
/// cap of its kind.
fn review_rounds_arg(args: &Value) -> Result<Option<Value>, DoorError> {
    match args.get("review_rounds") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s == "unlimited" => Ok(Some(json!(s))),
        Some(v) => v
            .as_i64()
            .map(|n| Some(json!(n)))
            .ok_or_else(|| usage("review_rounds is a whole number, or \"unlimited\"")),
    }
}

/// `pending add`'s `review_kind` (Issue 1651): which rounds `review_rounds` counts; `None` when it
/// is not given, which an entry reads as diff.
fn review_kind_arg(args: &Value) -> Result<Option<&str>, DoorError> {
    match args.get("review_kind") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(k)) if k == "diff" || k == "design" => Ok(Some(k)),
        Some(_) => Err(usage("review_kind is diff or design")),
    }
}

/// Whether `line` names `rounds`: the number with no digit right before or after it, or the word
/// itself.
fn names_rounds(line: &str, rounds: &str) -> bool {
    let part = |c: char| c.is_ascii_alphanumeric();
    let digit = |c: char| c.is_ascii_digit();
    let numeric = rounds.starts_with(digit);
    line.match_indices(rounds).any(|(at, _)| {
        let edge = |c: Option<char>| c.is_none_or(|c| !if numeric { digit(c) } else { part(c) });
        edge(line[..at].chars().next_back()) && edge(line[at + rounds.len()..].chars().next())
    })
}

/// Issue 1394: refuses an add after which an entry would ask for review rounds that the person is
/// not shown: `question`'s first line names them, and so does the plain question when the entry
/// has one. The number is above the cap of its kind. For design rounds (Issue 1651) the first line
/// also says design, and the entry is no design stop: a yes to more rounds must never read as the
/// person's approval of the design. `open` is the entry the add fills in, whose stored parts count
/// where the add gives none.
fn rounds_shown(
    c: &Connection,
    open: Option<i64>,
    question: &str,
    context: &Value,
) -> Result<(), DoorError> {
    let (mut rounds, mut plain, mut kind, mut stop) = (None, None, None, None);
    if let Some(id) = open {
        (rounds, plain, kind, stop) = c
            .query_row(
                "SELECT CAST(json_extract(context_json, '$.review_rounds') AS TEXT),
                        json_extract(context_json, '$.plain.question'),
                        json_extract(context_json, '$.review_kind'),
                        json_extract(context_json, '$.kind')
                 FROM pending WHERE id = ?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .map_err(internal)?;
    }
    if let Some(given) = context["review_kind"].as_str() {
        kind = Some(given.to_string());
    }
    if let Some(given) = context["kind"].as_str() {
        stop = Some(given.to_string());
    }
    if let Some(given) = context.get("review_rounds") {
        rounds = Some(
            given
                .as_str()
                .map_or_else(|| given.to_string(), String::from),
        );
    }
    if let Some(given) = context["plain"]["question"].as_str() {
        plain = Some(given.to_string());
    }
    let Some(rounds) = rounds else {
        return match kind {
            Some(_) => Err(usage("review_kind is given only with review_rounds")),
            None => Ok(()),
        };
    };
    let design = kind.as_deref() == Some("design");
    let cap = super::review::cap_of(if design { "design" } else { "diff" });
    if rounds != "unlimited" && rounds.parse::<i64>().map_or(true, |n| n <= cap) {
        return Err(usage(format!(
            "review_rounds is a whole number above {cap}, or \"unlimited\""
        )));
    }
    let first = question.lines().next().unwrap_or_default();
    if design && stop.as_deref() == Some("design") {
        return Err(refuse(
            ErrorKind::Usage,
            "an entry that asks for design rounds is no design stop",
            "give it stop_kind other: a yes to more rounds does not approve the design",
        ));
    }
    if design && !first.to_lowercase().contains("design") {
        return Err(refuse(
            ErrorKind::Usage,
            "the question's first line does not say that the rounds are design rounds",
            "write the word design where the person reads it",
        ));
    }
    let missing = if !names_rounds(first, &rounds) {
        "the question's first line"
    } else if plain.is_some_and(|p| !names_rounds(&p, &rounds)) {
        "the plain question"
    } else {
        return Ok(());
    };
    Err(refuse(
        ErrorKind::Usage,
        format!("{missing} does not name the review_rounds, {rounds}"),
        "write the number of rounds in all (or unlimited) where the person reads it",
    ))
}

/// Issue 843: `pending add`'s `edits_tests`, an array of non-blank paths, each of which the
/// question's first line holds as a whole path; `None` when it is not given.
fn edits_tests_arg(args: &Value, question: &str) -> Result<Option<Vec<String>>, DoorError> {
    let list = match args.get("edits_tests") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(a)) => a,
        Some(_) => return Err(usage("the argument edits_tests is an array of paths")),
    };
    let mut paths = Vec::new();
    for v in list {
        match v.as_str().map(str::trim) {
            Some(p) if !p.is_empty() => paths.push(p.to_string()),
            _ => return Err(usage("the argument edits_tests is an array of paths")),
        }
    }
    let first = question.lines().next().unwrap_or_default();
    let missing: Vec<&str> = paths
        .iter()
        .map(String::as_str)
        .filter(|p| !names_whole_path(first, p))
        .collect();
    if !missing.is_empty() {
        return Err(refuse(
            ErrorKind::Usage,
            format!(
                "the question's first line does not name {} of edits_tests",
                missing.join(", ")
            ),
            "name each existing test the design edits on the question's first line, the line the person is shown",
        ));
    }
    Ok(Some(paths))
}

/// Issue 868: whether `line` holds `path` as a whole path: at some occurrence, the character
/// before it and the one after it are the line's edge or a delimiter (white space, a quote, a
/// backtick, a bracket, `,`, `;` or `:`); every other character may be part of a longer path. A
/// run of full stops right after it ends a sentence when the line ends or a delimiter follows.
fn names_whole_path(line: &str, path: &str) -> bool {
    let delimiter = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '`' | '\'' | '"' | ',' | ';' | ':' | '(' | ')' | '[' | ']' | '<' | '>'
            )
    };
    line.match_indices(path).any(|(at, _)| {
        let before = line[..at].chars().next_back();
        let after = line[at + path.len()..]
            .trim_start_matches('.')
            .chars()
            .next();
        before.is_none_or(delimiter) && after.is_none_or(delimiter)
    })
}

/// The context parts `add` was given, not blank, as one object.
fn context_arg(args: &Value) -> Result<Value, DoorError> {
    let mut m = Map::new();
    for part in CONTEXT_PARTS {
        match args.get(part) {
            None | Some(Value::Null) => {}
            Some(Value::String(t)) if t.trim().is_empty() => {}
            Some(Value::String(t)) => {
                m.insert(part.into(), json!(t));
            }
            Some(_) => return Err(usage(format!("the argument {part} is text"))),
        }
    }
    Ok(Value::Object(m))
}

/// `pending add`'s `plain` (Issue 1529): the question in plain words, every one of
/// `crate::pending::PLAIN_PARTS` a text that is not blank, with a `background` when one is given
/// (Issue 2148); `None` when it is not given.
fn plain_arg(args: &Value) -> Result<Option<Value>, DoorError> {
    let given = match args.get("plain") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Object(m)) => m,
        Some(_) => return Err(usage("the argument plain is an object of texts")),
    };
    let mut plain = Map::new();
    let mut missing = Vec::new();
    for part in crate::pending::PLAIN_PARTS {
        match given.get(part).and_then(Value::as_str) {
            Some(t) if !t.trim().is_empty() => {
                plain.insert(part.into(), json!(t));
            }
            _ => missing.push(part),
        }
    }
    if !missing.is_empty() {
        return Err(usage(format!(
            "the argument plain holds no text for {}",
            missing.join(", ")
        )));
    }
    match given.get("background") {
        None | Some(Value::Null) => {}
        Some(Value::String(t)) if t.trim().is_empty() => {}
        Some(Value::String(t)) => {
            plain.insert("background".into(), json!(t));
        }
        Some(_) => return Err(usage("the argument plain.background is text")),
    }
    Ok(Some(Value::Object(plain)))
}

/// [`plain_arg`], with the language the words are written in (Issue 2122). Words that say they are
/// written in another language than the person reads are refused (Issue 2129); words that say none
/// are taken as of that one.
fn written_plain(c: &Connection, args: &Value) -> Result<Option<Value>, DoorError> {
    let mut plain = plain_arg(args)?;
    if let Some(Value::Object(m)) = &mut plain {
        let language = super::language::read_language(c).map_err(internal)?;
        match &args["plain"]["language"] {
            Value::Null => {}
            Value::String(written) if super::language::code(written) == language => {}
            Value::String(written) => {
                return Err(refuse(
                    ErrorKind::Usage,
                    format!(
                        "the plain words are written in {written:?}, and the person reads {language:?}"
                    ),
                    format!("write them in {language:?} and add them again"),
                ));
            }
            _ => return Err(usage("the argument plain.language is a language code")),
        }
        m.insert("language".into(), json!(language));
    }
    Ok(plain)
}

/// The schema of `plain`, as `pending add` and a merge hold take it.
fn plain_schema() -> Value {
    let text = json!({"type": "string"});
    let mut properties =
        Map::from_iter(crate::pending::PLAIN_PARTS.map(|p| (p.into(), text.clone())));
    properties.insert("background".into(), text.clone());
    properties.insert(
        "language".into(),
        json!({"type": "string", "description": "The code of the language these words are written in, such as ja. It is the conversation language; words in another are refused."}),
    );
    let required: Vec<&str> = crate::pending::PLAIN_PARTS
        .into_iter()
        .chain(["language"])
        .collect();
    json!({"type": "object", "properties": properties, "required": required})
}

/// The escalated entry of the question `q` of `task` that takes the plain words an add gives:
/// one whose words are stale (Issue 2122), else the oldest, unless an open entry of the question
/// waits for them. Staleness alone does not find it (Issue 2126): words are recorded with the
/// language set when they are added, which may not be the one they are written in.
fn renewed_escalated(c: &Connection, task: &str, q: &str) -> Result<Option<i64>, DoorError> {
    let mut st = c
        .prepare(
            "SELECT p.id, p.status FROM pending p JOIN runs r ON r.id = p.run_id
             WHERE r.task_id = ?1 AND p.kind = 'question' AND p.question = ?2
               AND p.status IN ('open', 'escalated') AND p.prompt_text IS NULL
             ORDER BY p.id",
        )
        .map_err(internal)?;
    let asking: Vec<(i64, String)> = st
        .query_map(params![task, q], |r| Ok((r.get(0)?, r.get(1)?)))
        .and_then(|rows| rows.collect())
        .map_err(internal)?;
    let mut escalated = asking
        .iter()
        .filter_map(|(id, status)| (status == "escalated").then_some(*id));
    let stale = super::language::stale_entries(c).map_err(internal)?;
    if let Some(id) = escalated
        .clone()
        .find(|id| stale.iter().any(|(s, _)| s == id))
    {
        return Ok(Some(id));
    }
    let open = asking.iter().any(|(_, status)| status == "open");
    Ok(escalated.next().filter(|_| !open))
}

/// Refuses to escalate an entry made by `add` without its plain words (Issue 1529), while the
/// organization has set a conversation language. Only the stored setting counts, not the language
/// of makibad's environment.
fn missing_plain(c: &Connection, id: i64) -> Result<(), DoorError> {
    if super::language::get(c, "", "conversation_language")
        .map_err(internal)?
        .is_none()
    {
        return Ok(());
    }
    let row: Option<(bool, PendingContext)> = c
        .query_row(
            "SELECT prompt_text IS NOT NULL, context_json FROM pending WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get::<_, PendingContext>(1)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((false, context)) = row else {
        return Ok(());
    };
    if context.plain().is_some() {
        return Ok(());
    }
    Err(refuse(
        ErrorKind::Usage,
        format!(
            "pending entry {id} cannot be escalated without its plain words: {} is missing",
            crate::pending::PLAIN_PARTS.join(", ")
        ),
        "add plain with pending add (the same task and question)",
    ))
}

/// Refuses to escalate an entry made by `add` whose context lacks a part, naming those parts.
/// An entry made from a screen (`prompt_text`) is not checked: its screen is its context.
fn missing_context(c: &Connection, id: i64) -> Result<(), DoorError> {
    let row: Option<(bool, PendingContext)> = c
        .query_row(
            "SELECT prompt_text IS NOT NULL, context_json FROM pending WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get::<_, PendingContext>(1)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((false, context)) = row else {
        return Ok(());
    };
    let missing: Vec<&str> = CONTEXT_PARTS
        .into_iter()
        .filter(|p| context.part(p).is_none_or(|t| t.trim().is_empty()))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    Err(refuse(
        ErrorKind::Usage,
        format!(
            "pending entry {id} cannot be escalated without its context: {} is missing",
            missing.join(", ")
        ),
        "add them with pending add (the same task and question)",
    ))
}

/// A question an `answer` names, ready to be sent to its worker.
struct Question {
    id: i64,
    answer: String,
    to: String,
    task: Option<String>,
    body: String,
    /// The entry's kind and its question, word for word.
    kind: String,
    question: String,
    /// The claim of who decided the answer (Issue 1519).
    decided_by: Option<String>,
}

impl Question {
    /// Mark the entry answered, after its message `message` was stored (or typed). The person's
    /// answer to a worker is told to the secretary (Issue 612); an answer to a stop makibad wrote
    /// is the secretary's message already.
    fn answered(&self, w: &StateWriter, actor: &str, role: Role, message: i64) -> Response {
        let changed = w
            .conn()
            .execute(
                "UPDATE pending SET status = 'answered', answer = ?1, answered_by = ?2,
                   answered_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                   context_json = json_patch(context_json, json_object('decided_by', ?4))
                 WHERE id = ?3 AND (status IN ('open','escalated','set_aside')
                   OR (status = 'answered' AND answer = 'no' AND ?1 = 'yes'
                       AND json_extract(context_json, '$.stop_line') = 'auto_mode'))",
                params![
                    self.answer,
                    actor,
                    self.id,
                    decided(actor, self.decided_by.as_deref())
                ],
            )
            .map_err(internal)?;
        if changed != 1 {
            return Err(internal(format!(
                "pending entry {} changed while it was answered",
                self.id
            )));
        }
        // Issue 1371: the person's own yes to the language check question is a pass of holder
        // `language`, recorded with the answer; the merge attempt that lands by it claims it.
        self.language_passed(w, actor).map_err(internal)?;
        // Issue 1929: the person's own yes to a question about review rounds raises the allowance.
        self.rounds_raised(w, actor).map_err(internal)?;
        // Issue 1754: the person's yes to the question of a hold for the person lifts that hold.
        if self.answer == "yes" {
            hold_question_ended(w, actor, self.id, "the person answered yes").map_err(internal)?;
        }
        if role == Role::Person && self.to != crate::spec::AGENT_SECRETARY {
            let task = self.task.as_deref().unwrap_or("-");
            let told = person_act(
                w,
                self.task.as_deref(),
                &format!(
                    "{} answered pending entry {} of task {task}: {}. The answer was sent to the worker.\n{}",
                    who(actor),
                    self.id,
                    self.answer,
                    self.body
                ),
            )
            .map_err(internal)?;
            // A yes to a design that has reached the worker asks nothing (Issue 1555).
            let design: bool = w
                .conn()
                .query_row(
                    "SELECT json_extract(context_json, '$.kind') IS 'design'
                     FROM pending WHERE id = ?1",
                    [self.id],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            if self.answer == "yes" && design {
                super::delivery::hold(w, told).map_err(internal)?;
            }
        }
        // A `no` to a failed dependency's question releases a design-only wait (Issue 284).
        super::ahead::answered(w, self.id, &self.answer).map_err(internal)?;
        // A stop answered to the secretary may have been a parked run's last (Issue 283).
        super::park::settle(w).map_err(internal)?;
        Ok(json!({"id": self.id, "status": "answered", "message": message}))
    }

    /// `answered` in a transaction of its own, for a typed answer, whose text was typed with no
    /// transaction open: the entry and the person's notice stand together or not at all.
    fn answered_alone(&self, w: &StateWriter, actor: &str, role: Role, message: i64) -> Response {
        begin_as(w, "door answer typed").map_err(internal)?;
        let r = self.answered(w, actor, role, message);
        if r.is_err() {
            let _ = w.rollback();
            return r;
        }
        if let Err(e) = w.commit() {
            let _ = w.rollback();
            return Err(internal(e));
        }
        r
    }

    /// Issue 1929: when `actor` is the person and the answer is yes to an entry of a task whose
    /// context names `review_rounds` (written by `pending add`), the task's allowance of the
    /// entry's `review_kind` (none is diff) is raised to that number, in the caller's
    /// transaction, as the person's own `review` call with `pending` would set it. Only a raise:
    /// an allowance already unlimited, or at or above the number, stays as it is.
    fn rounds_raised(&self, w: &StateWriter, actor: &str) -> crate::db::Result<()> {
        if actor != crate::spec::AGENT_PERSON || self.answer != "yes" {
            return Ok(());
        }
        let Some(task) = self.task.as_deref() else {
            return Ok(());
        };
        let asked: Option<(Option<rusqlite::types::Value>, String)> = w
            .conn()
            .query_row(
                "SELECT json_extract(context_json, '$.review_rounds'),
                        COALESCE(json_extract(context_json, '$.review_kind'), 'diff')
                 FROM pending WHERE id = ?1",
                [self.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        use rusqlite::types::Value as Sql;
        let (rounds, mode) = match asked {
            Some((Some(Sql::Integer(n)), mode)) => (Some(n), mode),
            Some((Some(Sql::Text(t)), mode)) if t == "unlimited" => (None, mode),
            _ => return Ok(()),
        };
        if mode != "diff" && mode != "design" {
            return Ok(());
        }
        let previous = rounds_allowed(w, task, &mode)?;
        let raises = match (previous, rounds) {
            (None, _) => false,
            (Some(_), None) => true,
            (Some(p), Some(n)) => n > p,
        };
        if !raises {
            return Ok(());
        }
        w.append_event(&NewEvent {
            kind: "codex_round_cap_changed",
            actor: Some(actor),
            payload: Some(&json!({
                "task": task, "mode": mode, "allowed": allowed_json(rounds),
                "previous": allowed_json(previous),
                "reason": format!("the person answered pending entry {} yes", self.id),
                "pending": self.id,
            })),
            run_task_id: Some(task),
            ..Default::default()
        })?;
        Ok(())
    }

    /// Issue 1371 (stop-pass.md section 3): when `actor` is the person and the answer is yes to a
    /// question of a task in the language check's own form (`language_subject`), whose pull
    /// request has a recorded head, the `stop_passed` of holder `language`, in the caller's
    /// transaction. The judgment reads the answer as before (`language_approval`); this is its
    /// record.
    fn language_passed(&self, w: &StateWriter, actor: &str) -> crate::db::Result<()> {
        if actor != crate::spec::AGENT_PERSON || self.answer != "yes" || self.kind != "question" {
            return Ok(());
        }
        let Some(task) = self.task.as_deref() else {
            return Ok(());
        };
        let Some((repo, pr)) = language_subject(&self.question) else {
            return Ok(());
        };
        let Some(head) = super::belt::recorded_head(w, &repo, pr)? else {
            return Ok(());
        };
        let pass = crate::stop_pass::language_case(&repo, pr, &head, &self.question);
        w.append_event(&NewEvent {
            kind: "stop_passed",
            actor: Some(crate::spec::AGENT_PERSON),
            payload: Some(&json!({
                "pending_id": self.id, "holder": crate::stop_pass::HOLDER_LANGUAGE,
                "case": pass["case"], "case_sum": pass["case_sum"], "note": null,
            })),
            run_task_id: Some(task),
            ..Default::default()
        })?;
        Ok(())
    }
}

/// `text` with `> ` before each of its lines, whatever ends them.
fn quoted(text: &str) -> String {
    let mut out = String::from("> ");
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        let in_crlf = c == '\r' && chars.peek() == Some(&'\n');
        if !in_crlf
            && matches!(
                c,
                '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
            )
        {
            out.push_str("> ");
        }
    }
    out
}

/// The entry an `answer` names: `Some` for an open question, `None` for a prompt (answered by
/// `answer` itself); refused when there is none or it is closed.
fn question(w: &StateWriter, args: &Value) -> Result<Option<Question>, DoorError> {
    let id = id_arg(args)?;
    let answer = str_arg(args, "answer")?;
    if !["yes", "no"].contains(&answer) {
        return Err(usage(format!("answer is yes or no, not {answer:?}")));
    }
    let decided_by = decided_by_arg(args)?;
    let note = args
        .get("note")
        .and_then(Value::as_str)
        .filter(|n| !n.is_empty());
    let row: Option<(String, String, Option<String>, String, bool, bool)> = w
        .conn()
        .query_row(
            "SELECT p.kind, p.status, r.task_id, p.question,
                    coalesce(json_extract(p.context_json, '$.by') = 'makibad'
                             AND json_extract(p.context_json, '$.range_id') IS NOT NULL, 0)
                    OR coalesce(json_extract(p.context_json, '$.hold') IS NOT NULL, 0)
                    OR (p.run_id IS NULL
                        AND coalesce(json_extract(p.context_json, '$.by') = ?2
                                     OR json_extract(p.context_json, '$.stop_line') = 'auto_mode',
                                     0)),
                    p.prompt_text IS NOT NULL
             FROM pending p LEFT JOIN runs r ON r.id = p.run_id WHERE p.id = ?1",
            params![id, UP_BY],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()
        .map_err(internal)?;
    let Some((kind, status, task, question, belt_stop, screen)) = row else {
        return Err(refuse(
            ErrorKind::NotFound,
            format!("no pending entry {id}"),
            "",
        ));
    };
    // Issue 432: a pending merge lands only on the person's key, never on an answer.
    if kind == "merge" {
        if let Some((e, _)) = merge_entry(w, id).map_err(internal)?
            && e.context.hand()
        {
            return Err(hand_refusal(id, &e.context));
        }
        return Err(refuse(
            ErrorKind::Denied,
            format!(
                "pending entry {id} is a merge: approve it with makiba merge approve {id} (the person's key)"
            ),
            "tell the person the entry's id; they approve or refuse it in their shell",
        ));
    }
    // Issue 1473: a yes to a step auto mode refused goes to its worker, also after a no. Issue
    // 1500: a yes to ending the task goes to the secretary, so that the worker never reads it as
    // leave to run the step. The secretary's (Issue 1586), which has no task, is answered once, to
    // the secretary, as a stop of makibad is.
    let retry =
        answer == "yes" && task.is_some() && auto_mode_entry(w.conn(), id).map_err(internal)?;
    let was_no = || -> Result<bool, DoorError> {
        w.conn()
            .query_row(
                "SELECT status = 'answered' AND answer = 'no' FROM pending WHERE id = ?1",
                [id],
                |r| Ok(r.get::<_, Option<bool>>(0)?.unwrap_or(false)),
            )
            .map_err(internal)
    };
    let live =
        ["open", "escalated", "set_aside"].contains(&status.as_str()) || (retry && was_no()?);
    if !live {
        return Err(refuse(
            ErrorKind::Conflict,
            format!("pending entry {id} is {status} already"),
            "",
        ));
    }
    // The question goes with the answer: two answers of one task are told apart.
    let mut body = format!("Answer to pending entry {id} ({question}): {answer}");
    if let Some(note) = note {
        body.push_str(&format!("\nNote: {note}"));
    }
    // A stop makibad wrote itself (a gate refusal, a budget; belt.md section 5) is answered to
    // the secretary, who acts on it; it may be a stop of a whole range, with no task. So is an
    // entry `makiba up` wrote for the person (Issue 664, `up_needs_person`), which has no run.
    // Issue 2045: so is the abandon question of a task, so that its answer wakes no worker.
    let to_worker = retry && !auto_mode_ends(w.conn(), id).map_err(internal)?;
    let abandon = task
        .as_deref()
        .is_some_and(|t| question == abandon_question(t));
    if (belt_stop || abandon) && kind == "question" && !to_worker {
        // Issue 1743: the secretary takes the person's message as their word, so no line of the
        // question can pass for their answer or note.
        let mut body = format!("Answer to pending entry {id} (quoted below): {answer}");
        if let Some(note) = note {
            body.push_str(&format!("\nNote: {note}"));
        }
        body.push_str(&format!("\n{}", quoted(&question)));
        return Ok(Some(Question {
            id,
            answer: answer.to_string(),
            to: crate::spec::AGENT_SECRETARY.to_string(),
            task,
            body,
            kind,
            question,
            decided_by,
        }));
    }
    let Some(task) = task else {
        return Err(refuse(
            ErrorKind::Conflict,
            format!("pending entry {id} belongs to no task, so nobody can be answered"),
            "",
        ));
    };
    if kind == "prompt" {
        return Ok(None);
    }
    // Issue 1562: a question made from a screen is a prompt that was not recognized. An answer
    // would press nothing and close the only entry of a request that is still shown.
    if screen {
        return Err(refuse(
            ErrorKind::Denied,
            format!(
                "pending entry {id} is a permission prompt makiba does not recognize, so it takes no yes or no"
            ),
            "answer the prompt in the worker's terminal; the entry is withdrawn once the worker is no longer blocked on it",
        ));
    }
    Ok(Some(Question {
        id,
        answer: answer.to_string(),
        to: worker_agent_id(&task),
        task: Some(task),
        body,
        kind,
        question,
        decided_by,
    }))
}

/// `answer` (spec sections 7 and 12) of a question: its answer is queued to the worker and the
/// entry is answered, in the caller's transaction. The answer of a prompt is `answer_prompt`,
/// called by `handle` before any transaction (Issue 578).
fn answer(w: &StateWriter, actor: &str, role: Role, args: &Value) -> Response {
    // Issue 2173: an explain answers nothing; `handle`'s `explain_refusal` let it through.
    if args.get("answer").and_then(Value::as_str) == Some(EXPLAIN) {
        return explain(w, actor, args);
    }
    let Some(q) = question(w, args)? else {
        return Err(internal(
            "the answer of a prompt is handled by the door's handle",
        ));
    };
    // Issue 2043: the person's yes to a refused read adds it, after its checks are run again.
    if q.answer == "yes"
        && let Some(task) = &q.task
        && let Some(path) = super::read_extend::entry_path(w.conn(), q.id).map_err(internal)?
        && let Err(why) =
            super::read_extend::granted(w, actor, task, q.id, &path).map_err(internal)?
    {
        return Err(refuse(
            ErrorKind::Conflict,
            format!("{path} is not opened: {why}; nothing was recorded"),
            "withdraw the entry (pending, action withdraw)",
        ));
    }
    // Issue 2139: the person's yes to a transfer copies the file. The copy makibad held goes with
    // any answer, after the commit (`transfer::sweep`).
    if q.answer == "yes"
        && super::transfer::is_entry(w.conn(), q.id).map_err(internal)?
        && let Err(why) = super::transfer::granted(w, q.id).map_err(internal)?
    {
        return Err(refuse(
            ErrorKind::Conflict,
            format!("the file is not copied: {why}; nothing was recorded"),
            "withdraw the entry (pending, action withdraw)",
        ));
    }
    // Issue 2185: the person's yes to an admit lets those blobs through for the task.
    if q.answer == "yes"
        && super::admit::is_entry(w.conn(), q.id).map_err(internal)?
        && let Err(why) = super::admit::granted(w, q.id).map_err(internal)?
    {
        return Err(refuse(
            ErrorKind::Conflict,
            format!("the files are not let through: {why}; nothing was recorded"),
            "withdraw the entry (pending, action withdraw)",
        ));
    }
    // A parked worker is woken by its answer, named as such (Issue 283).
    if q.to != crate::spec::AGENT_SECRETARY
        && let Some(task) = &q.task
    {
        super::park::unpark(w, task, "answer", json!(q.id)).map_err(internal)?;
    }
    let id = store_message(w, actor, &q.to, "message", q.task.as_deref(), &q.body)?;
    auto_mode_withheld(w, &q, id).map_err(internal)?;
    q.answered(w, actor, role, id)
}

/// The longest explanation `pending explained` records (Issue 2173), as a message body.
const EXPLAINED_MAX: usize = crate::spec::BODY_LIMIT;

/// An entry that takes the person's explain, as `explain` and `pending explained` read it.
struct ExplainEntry {
    task: Option<String>,
    question: String,
    /// Who wrote it, when makibad or `makiba up` did (`$.by`).
    by: Option<String>,
    /// The language of its stored plain words.
    language: Option<String>,
    /// Whether it holds plain words `pending add` (or a hold for the person) wrote.
    written_plain: bool,
}

/// The entry `id` when it takes the person's explain (`takes_explain_sql`), else a refusal.
fn explain_entry(c: &Connection, id: i64) -> Result<ExplainEntry, DoorError> {
    let row = c
        .query_row(
            &format!(
                "SELECT r.task_id, p.question,
                        CASE WHEN json_valid(p.context_json)
                             THEN json_extract(p.context_json, '$.by') END,
                        CASE WHEN json_valid(p.context_json)
                             THEN json_extract(p.context_json, '$.plain.language') END,
                        CASE WHEN json_valid(p.context_json)
                             THEN json_type(p.context_json, '$.plain.question') = 'text' END,
                        {}
                 FROM pending p LEFT JOIN runs r ON r.id = p.run_id WHERE p.id = ?1",
                takes_explain_sql("p")
            ),
            [id],
            |r| {
                Ok((
                    ExplainEntry {
                        task: r.get(0)?,
                        question: r.get(1)?,
                        by: r.get(2)?,
                        language: r.get(3)?,
                        written_plain: r.get::<_, Option<bool>>(4)?.unwrap_or(false),
                    },
                    r.get::<_, bool>(5)?,
                ))
            },
        )
        .optional()
        .map_err(internal)?;
    match row {
        None => Err(refuse(
            ErrorKind::NotFound,
            format!("no pending entry {id}"),
            "",
        )),
        Some((_, false)) => Err(refuse(
            ErrorKind::Conflict,
            format!("pending entry {id} is no longer put to the person; nothing was recorded"),
            "",
        )),
        Some((e, true)) => Ok(ExplainEntry {
            written_plain: e.written_plain && e.by.is_none(),
            ..e
        }),
    }
}

/// Issue 2173, in the caller's transaction: the person asks for more explanation of the entry
/// `args` names. It records `pending_explain_asked` and tells the secretary, and nothing else: the
/// entry keeps its status and has no answer, no worker is sent anything or woken, and no hold,
/// approval, allowance, grant or copy follows from it.
fn explain(w: &StateWriter, actor: &str, args: &Value) -> Response {
    let id = id_arg(args)?;
    let note = args
        .get("note")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|n| !n.is_empty());
    let entry = explain_entry(w.conn(), id)?;
    let event = w
        .append_event(&NewEvent {
            kind: "pending_explain_asked",
            actor: Some(actor),
            payload: Some(&json!({"pending_id": id, "note": note, "task_id": entry.task})),
            run_task_id: entry.task.as_deref(),
            ..Default::default()
        })
        .map_err(internal)?;
    let language = match &entry.language {
        Some(l) => l.clone(),
        None => super::language::read_language(w.conn()).map_err(internal)?,
    };
    let mut body = format!(
        "The person asked for more explanation of pending entry {id}; it stays open and nothing was answered."
    );
    if let Some(by) = &entry.by {
        body.push_str(&format!(
            " {by} wrote the entry: explain it from its context and records."
        ));
    }
    match note {
        Some(note) => body.push_str(&format!("\nTheir note (quoted below):\n{}", quoted(note))),
        None => body.push_str("\nThey wrote no note."),
    }
    body.push_str(&format!(
        "\nThe question (quoted below):\n{}",
        quoted(&entry.question)
    ));
    body.push_str(&format!(
        "\nExplain it in the person's language: the language of their note when they wrote one, else {language:?}. Then call pending, action explained, with id {id} and your explanation as text"
    ));
    if entry.written_plain {
        body.push_str(", and plain to rewrite its plain words");
    }
    body.push_str(", and put the entry to the person again by its id.");
    let notice = match entry.task.as_deref() {
        Some(task) => notice(w, crate::spec::AGENT_SECRETARY, task, &body),
        None => notice_untasked(w, crate::spec::AGENT_SECRETARY, &body),
    }
    .map_err(internal)?;
    Ok(json!({"id": id, "status": "explain_asked", "event": event, "notice": notice}))
}

/// `pending explained` (Issue 2173): the secretary records its explanation of the entry `id`,
/// whose newest explain it answers, and may rewrite the plain words the entry holds in place, so
/// that the person is asked again under the same number. Nothing else changes.
fn explained(w: &StateWriter, role: Role, args: &Value) -> Response {
    if role != Role::Secretary {
        return Err(refuse(
            ErrorKind::Denied,
            "only the secretary records its explanation of a pending entry",
            "",
        ));
    }
    let c = w.conn();
    let id = id_arg(args)?;
    let text = str_arg(args, "text")?.trim();
    if text.is_empty() || text.chars().count() > EXPLAINED_MAX {
        return Err(usage(format!(
            "text is the explanation, at most {EXPLAINED_MAX} characters"
        )));
    }
    let language = match args.get("language") {
        None | Some(Value::Null) => None,
        Some(Value::String(l)) => Some(super::language::code(l)),
        Some(_) => return Err(usage("the argument language is a language code")),
    };
    let entry = explain_entry(c, id)?;
    let newest = |kind: &str| -> Result<Option<i64>, DoorError> {
        c.query_row(
            "SELECT max(id) FROM events WHERE kind = ?1
               AND json_extract(payload_json, '$.pending_id') = ?2",
            params![kind, id],
            |r| r.get(0),
        )
        .map_err(internal)
    };
    let Some(asked) = newest("pending_explain_asked")? else {
        return Err(refuse(
            ErrorKind::Conflict,
            format!("the person did not ask for more explanation of pending entry {id}"),
            "",
        ));
    };
    if newest("pending_explained")?.is_some_and(|e| e > asked) {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "pending entry {id} was explained after the person last asked; nothing was recorded"
            ),
            "",
        ));
    }
    let plain = match args.get("plain") {
        None | Some(Value::Null) => None,
        Some(_) if !entry.written_plain => {
            return Err(usage(format!(
                "pending entry {id} holds no plain words written for it, so plain is not taken; nothing was recorded"
            )));
        }
        Some(_) => written_plain(c, args)?,
    };
    if let Some(plain) = &plain {
        // The new words show the review rounds a yes grants, as a renewal's must (Issue 1394).
        rounds_shown(c, Some(id), &entry.question, &json!({"plain": plain}))?;
        c.execute(
            "UPDATE pending SET context_json = json_set(context_json, '$.plain', json(?1))
             WHERE id = ?2",
            params![plain.to_string(), id],
        )
        .map_err(internal)?;
    }
    w.append_event(&NewEvent {
        kind: "pending_explained",
        actor: Some(crate::spec::AGENT_SECRETARY),
        payload: Some(
            &json!({"pending_id": id, "text": text, "language": language,
                              "plain_renewed": plain.is_some(), "asked": asked}),
        ),
        run_task_id: entry.task.as_deref(),
        ..Default::default()
    })
    .map_err(internal)?;
    Ok(json!({"id": id, "status": "explained", "plain_renewed": plain.is_some()}))
}

/// Issue 1855, in the caller's transaction: a yes to try a step auto mode refused once more, sent
/// to the worker as message `message`, is marked `retry_of` (its entry) on its `message_sent`. The
/// yes to ending the task fails each such message of the task's worker not yet delivered, so that
/// neither a push nor `inbox` gives it after that yes.
fn auto_mode_withheld(w: &StateWriter, q: &Question, message: i64) -> rusqlite::Result<()> {
    let Some(task) = q.task.as_deref() else {
        return Ok(());
    };
    if q.answer != "yes" || !auto_mode_entry(w.conn(), q.id)? {
        return Ok(());
    }
    let worker = worker_agent_id(task);
    if q.to == worker {
        w.conn().execute(
            "UPDATE events SET payload_json = json_set(payload_json, '$.retry_of', ?2)
             WHERE id = (SELECT event_id FROM messages WHERE id = ?1)",
            params![message, q.id],
        )?;
        return Ok(());
    }
    let ends: bool = w.conn().query_row(
        "SELECT coalesce(json_extract(context_json, '$.again') = 1, 0) FROM pending WHERE id = ?1",
        [q.id],
        |r| r.get(0),
    )?;
    if ends {
        w.conn().execute(
            "UPDATE event_deliveries SET status = 'failed',
               last_error = 'the person said yes to ending the task'
             WHERE status = 'pending' AND recipient = ?1
               AND source_event_id IN (
                 SELECT id FROM events WHERE kind = 'message_sent'
                   AND json_extract(payload_json, '$.retry_of') IS NOT NULL)",
            [worker],
        )?;
    }
    Ok(())
}

/// What the answer of a prompt read before its reservation: the entry, its episode and the key.
struct Pressing {
    id: i64,
    task: String,
    sum: String,
    created: String,
    spawn: String,
    answer: String,
    terminal: crate::base::TerminalRef,
    key: &'static str,
}

/// Whether a key press that failed with `e` may still have reached the terminal: the request was
/// written, or may have been, and no reply was read (`write`, `read`, `closed`, or a reply that
/// could not be read). A refusal the base answered, and a failure before anything was written
/// (`connect`, `socket`, `organization`), pressed nothing (Issue 578). The same holds for the
/// text of a typed send (Issue 630, `delivery::send_typed`).
pub(super) fn key_may_have_gone(e: &crate::base::BaseError) -> bool {
    use crate::base::BaseError;
    match e {
        BaseError::Unavailable(d) | BaseError::Other(d) => {
            matches!(d.kind.as_str(), "write" | "read" | "closed" | "reply")
        }
        _ => false,
    }
}

/// How many times the reopening of an entry whose key the base refused is tried (Issue 578).
const UNDO_TRIES: usize = 3;

/// A prompt entry reserved as answered whose key the base refused, with no key pressed, and
/// what the reservation wrote: put back by `reopen`.
#[derive(Debug, Clone)]
struct Reopen {
    pending: i64,
    /// The entry's status before the reservation: `open` or `escalated`.
    was: String,
    /// The reservation's `prompt_answered`.
    event: i64,
    /// The `commands` row of the answer, finished with `refusal`.
    command: i64,
    /// That row's `received_at`: with the ids, what tells this answer from another state.db's.
    received: String,
    refusal: Response,
}

impl Reopen {
    /// The record as kept in the file beside state.db (Issue 1067).
    fn to_json(&self) -> Value {
        json!({
            "pending": self.pending,
            "was": self.was,
            "event": self.event,
            "command": self.command,
            "received": self.received,
            "message": self.refusal.as_ref().err().map_or("", |e| e.message.as_str()),
        })
    }

    /// A record read back from the file: its refusal is the one the answer made.
    fn from_json(v: &Value) -> Option<Reopen> {
        Some(Reopen {
            pending: v.get("pending")?.as_i64()?,
            was: v.get("was")?.as_str()?.to_string(),
            event: v.get("event")?.as_i64()?,
            command: v.get("command")?.as_i64()?,
            received: v.get("received")?.as_str()?.to_string(),
            refusal: Err(refuse(
                ErrorKind::Unavailable,
                v.get("message")?.as_str()?,
                "",
            )),
        })
    }
}

/// The reservation undone, in one transaction: the entry back to what it was, its event gone, and
/// the command finished with the refusal. Only while the answer's command (by id and
/// `received_at`) is still `accepted` and its `prompt_answered` of that entry is still there: a
/// record whose undo already landed (kept in the file by a stop before its rewrite, Issue 1067),
/// or one that outlived its state.db, writes nothing. Returns whether it wrote.
fn reopen(w: &StateWriter, r: &Reopen) -> crate::db::Result<bool> {
    w.transaction(|w| {
        let ours: bool = w.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM commands WHERE id = ?1 AND verb = 'answer'
                              AND status = 'accepted' AND received_at = ?4)
                AND EXISTS (SELECT 1 FROM events WHERE id = ?2 AND kind = 'prompt_answered'
                              AND json_extract(payload_json, '$.pending_id') = ?3)",
            params![r.command, r.event, r.pending, r.received],
            |row| row.get(0),
        )?;
        if !ours {
            return Ok(false);
        }
        w.conn().execute(
            "UPDATE pending SET status = ?1, answer = NULL, answered_by = NULL,
               answered_at = NULL WHERE id = ?2 AND status = 'answered'",
            params![r.was, r.pending],
        )?;
        w.conn()
            .execute("DELETE FROM events WHERE id = ?1", [r.event])?;
        finish_command(w, r.command, &r.refusal)?;
        Ok(true)
    })
}

/// The file beside state.db that keeps the entries to reopen across a restart (Issue 1067).
const REOPENS_FILE: &str = "prompt-reopens.json";

/// The kept entries and the file that holds them; `file` is `None` when they live in memory only.
#[derive(Default)]
struct Kept {
    list: Vec<Reopen>,
    file: Option<PathBuf>,
}

impl Kept {
    /// The file written anew with what is kept (removed when nothing is): written beside it,
    /// synced, then renamed over it. A failure is logged; memory still holds the entries.
    fn save(&self) {
        let Some(file) = &self.file else { return };
        let done = if self.list.is_empty() {
            match std::fs::remove_file(file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            }
        } else {
            let text = Value::Array(self.list.iter().map(Reopen::to_json).collect()).to_string();
            let tmp = file.with_extension("json.tmp");
            (|| {
                let mut f = std::fs::File::create(&tmp)?;
                f.write_all(text.as_bytes())?;
                f.sync_all()?;
                std::fs::rename(&tmp, file)?;
                if let Some(dir) = file.parent() {
                    std::fs::File::open(dir)?.sync_all()?;
                }
                Ok(())
            })()
        };
        if let Err(e) = done {
            eprintln!("makibad: cannot write {}: {e}", file.display());
        }
    }
}

/// The entries whose key the base refused and whose reopening did not land in the answer's tries
/// (Issue 629): the write lock was held each time. The tick's `pass` reopens them once it gets
/// the lock.
///
/// The ledger cannot be written while the lock is held, so they are kept in makibad's memory and
/// in `prompt-reopens.json` beside state.db (Issue 1067). Restart rule: the next makibad reads the
/// file when its door is made, and its first pass that gets the lock reopens them; no key is
/// pressed again for them. One lock covers the list, the pass's transactions and the file, so an
/// answer kept during a pass is never written over. A file that cannot be read is left as it is,
/// and the entries are then kept in memory only.
#[derive(Clone, Default)]
pub struct Reopens(Arc<Mutex<Kept>>);

impl Reopens {
    /// The entries kept in the state folder `state` by an earlier makibad. With no folder (a
    /// database in memory), they are kept in memory only.
    fn load(state: &Path) -> Reopens {
        if state.as_os_str().is_empty() {
            return Reopens::default();
        }
        let file = state.join(REOPENS_FILE);
        let read = match std::fs::read_to_string(&file) {
            Ok(text) => serde_json::from_str::<Value>(&text)
                .map_err(|e| e.to_string())
                .and_then(|v| {
                    v.as_array()
                        .ok_or("not a list".to_string())?
                        .iter()
                        .map(|r| Reopen::from_json(r).ok_or(format!("not a record: {r}")))
                        .collect::<Result<Vec<_>, _>>()
                }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.to_string()),
        };
        match read {
            Ok(list) => Reopens(Arc::new(Mutex::new(Kept {
                list,
                file: Some(file),
            }))),
            Err(e) => {
                eprintln!(
                    "makibad: cannot read {}: {e}; the prompt entries to reopen are kept in memory only",
                    file.display()
                );
                Reopens::default()
            }
        }
    }

    fn push(&self, r: Reopen) {
        let mut k = self.0.lock().unwrap_or_else(|p| p.into_inner());
        k.list.push(r);
        k.save();
    }

    /// Reopen every entry kept, each in its own transaction; one that fails stays for the next
    /// pass. With none kept, nothing is written. Returns how many were reopened.
    pub fn pass(&self, w: &StateWriter) -> crate::db::Result<usize> {
        let mut k = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if k.list.is_empty() {
            return Ok(0);
        }
        let mut done = 0;
        let mut first = None;
        let mut left = Vec::new();
        for r in std::mem::take(&mut k.list) {
            match reopen(w, &r) {
                Ok(true) => done += 1,
                Ok(false) => {}
                Err(e) => {
                    first.get_or_insert(e);
                    left.push(r);
                }
            }
        }
        k.list = left;
        k.save();
        match first {
            Some(e) => Err(e),
            None => Ok(done),
        }
    }
}

fn prompt_stale(id: i64, why: String) -> DoorError {
    refuse(
        ErrorKind::Stale,
        format!("pending entry {id}: {why}; nothing was typed"),
        "list the pending entries again (an entry whose prompt changed can be withdrawn; \
         makibad then records the prompt shown now)",
    )
}

/// The reads of a prompt's answer (M6-8), with no transaction open: the entry, the same episode
/// (the launch recorded, no status since the entry), the terminal blocked on that prompt and the
/// prompt on a fresh read of its screen. Any difference is `stale`.
fn prompt_read(w: &StateWriter, base: &dyn Base, args: &Value) -> Result<Pressing, DoorError> {
    let id = id_arg(args)?;
    let answer = str_arg(args, "answer")?;
    let (task, sum, created): (String, Option<String>, String) = w
        .conn()
        .query_row(
            "SELECT r.task_id, p.prompt_sum, p.created_at FROM pending p
             JOIN runs r ON r.id = p.run_id WHERE p.id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(internal)?;
    let base_err =
        |e: crate::base::BaseError| refuse(ErrorKind::Unavailable, format!("the base: {e}"), "");
    let Some(sum) = sum else {
        return Err(prompt_stale(id, "it holds no recognized prompt".into()));
    };
    let scene = super::prompts::scene(w, &task).map_err(internal)?;
    let Some(scene) = scene.filter(|s| s.blocked_since.as_ref().is_some_and(|at| *at <= created))
    else {
        return Err(prompt_stale(
            id,
            format!("{task} is no longer blocked on that prompt"),
        ));
    };
    let t = match super::delivery::find_terminal(base, &worker_agent_id(&task)) {
        Ok(Some(t)) if super::prompts::blocked_terminal(&t, &scene.spawn) => t,
        Ok(_) => {
            return Err(prompt_stale(
                id,
                format!("{task}'s terminal is not blocked on that prompt"),
            ));
        }
        Err(e) => return Err(base_err(e)),
    };
    let screen = base.read(&t.id, 0).map_err(base_err)?;
    let agent = crate::agents::by_name(&scene.agent)
        .ok_or_else(|| internal(format!("no agent module {:?}", scene.agent)))?;
    let Some(view) = agent
        .recognize_prompt(&screen)
        .filter(|v| sha256_hex(&v.text) == sum)
    else {
        return Err(prompt_stale(
            id,
            format!("the prompt on {task}'s screen is not the one recorded"),
        ));
    };
    let key = if answer == "yes" {
        view.yes_key
    } else {
        view.no_key
    };
    Ok(Pressing {
        id,
        task,
        sum,
        created,
        spawn: scene.spawn,
        answer: answer.to_string(),
        terminal: t.id,
        key,
    })
}

/// `request` and its record in one transaction of its own: a refusal of a request whose reads ran
/// with no transaction open.
#[track_caller]
fn record_alone(
    w: &StateWriter,
    actor: &str,
    verb: &str,
    args: &Value,
    idem: Option<&str>,
    r: Response,
) -> Response {
    if let Err(e) = begin_as(w, &format!("door {verb}")) {
        return Err(internal(e));
    }
    if !record(w, actor, verb, args, idem, &r) || w.conn().is_autocommit() {
        let _ = w.rollback();
        return Err(internal(
            "the request could not be recorded; nothing was done",
        ));
    }
    if let Err(e) = w.commit() {
        let _ = w.rollback();
        return Err(internal(e));
    }
    r
}

/// The `commands` row `id`, recorded `accepted`, finished with `r` (as a typed send's is).
fn finish_command(w: &StateWriter, id: i64, r: &Response) -> rusqlite::Result<usize> {
    let status = status_of(r).unwrap_or("failed");
    w.conn().execute(
        "UPDATE commands SET status = ?1, result_json = ?2, error_kind = ?3,
           finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?4",
        params![
            status,
            line(r).to_string(),
            r.as_ref().err().map(|e| e.kind.as_str()),
            id
        ],
    )
}

/// `answer` of a prompt (M6-8, Issue 578): exactly one key, and only while the same episode's
/// prompt is on a fresh read of the screen. The base is read and the key pressed with no
/// transaction open, so its waits never hold the write lock:
///
/// 1. the reads (`prompt_read`); a refusal is recorded alone;
/// 2. the reservation, in one transaction: the entry still open or escalated with the same prompt
///    and episode, then `answered`, its `prompt_answered`, and the command `accepted` with an
///    outcome not known (so a retry of the same idem after a crash never presses again). The
///    prompts pass withdraws only open or escalated entries, so it leaves a reserved one alone;
/// 3. the key;
/// 4. the command finished: `done`; or, when the base refused and nothing was pressed, the entry
///    back to what it was and its event gone, in one transaction (tried `UNDO_TRIES` times, then
///    left to the tick's `Reopens::pass`, Issue 629); or, when the outcome of the press is not
///    known, the entry answered and the command `failed`.
fn answer_prompt(
    w: &StateWriter,
    base: &dyn Base,
    reopens: &Reopens,
    actor: &str,
    role: Role,
    args: &Value,
    idem: Option<&str>,
) -> Response {
    const VERB: &str = "answer";
    let p = match prompt_read(w, base, args) {
        Ok(p) => p,
        Err(e) => return record_alone(w, actor, VERB, args, idem, Err(e)),
    };
    let unknown: Response = Err(internal(
        "the outcome of an earlier answer with this idem is not known; no key is pressed again",
    ));
    if let Err(e) = begin_as(w, "door answer") {
        return Err(internal(e));
    }
    let reserved = (|| -> Result<(String, i64, i64, String), DoorError> {
        let was: Option<String> = w
            .conn()
            .query_row(
                "SELECT status FROM pending WHERE id = ?1 AND prompt_sum = ?2
                   AND status IN ('open','escalated')",
                params![p.id, p.sum],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?;
        let same = super::prompts::scene(w, &p.task)
            .map_err(internal)?
            .is_some_and(|s| {
                s.spawn == p.spawn && s.blocked_since.as_ref().is_some_and(|at| *at <= p.created)
            });
        let Some(was) = was.filter(|_| same) else {
            return Err(prompt_stale(
                p.id,
                format!("the entry or {}'s prompt changed while it was read", p.task),
            ));
        };
        w.conn()
            .execute(
                "UPDATE pending SET status = 'answered', answer = ?1, answered_by = ?2,
                   answered_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                   context_json = json_patch(context_json, json_object('decided_by', ?4))
                 WHERE id = ?3",
                params![
                    p.answer,
                    actor,
                    p.id,
                    decided(actor, decided_by_arg(args)?.as_deref())
                ],
            )
            .map_err(internal)?;
        let payload = json!({"pending_id": p.id, "prompt_sum": p.sum, "key": p.key});
        let event = w
            .append_event(&NewEvent {
                kind: "prompt_answered",
                actor: Some(actor),
                payload: Some(&payload),
                run_task_id: Some(&p.task),
                ..Default::default()
            })
            .map_err(internal)?;
        let command = insert_command(w, actor, VERB, args, idem, "accepted", &unknown)
            .ok_or_else(|| internal("cannot record the request"))?;
        let received: String = w
            .conn()
            .query_row(
                "SELECT received_at FROM commands WHERE id = ?1",
                [command],
                |row| row.get(0),
            )
            .map_err(internal)?;
        Ok((was, event, command, received))
    })();
    let (was, event, command, received) = match reserved {
        Ok(r) => r,
        Err(e) => {
            let _ = w.rollback();
            return record_alone(w, actor, VERB, args, idem, Err(e));
        }
    };
    if w.conn().is_autocommit() {
        return Err(internal(
            "the request could not be recorded; nothing was done",
        ));
    }
    if let Err(e) = w.commit() {
        let _ = w.rollback();
        return Err(internal(e));
    }
    let r: Response = match base.keys(&p.terminal, &[p.key]) {
        Ok(()) => Ok(json!({"id": p.id, "status": "answered", "key": p.key})),
        // Nothing was pressed (the base refused, or the request never reached it), so the entry
        // is open again for another answer.
        Err(e) if !key_may_have_gone(&e) => {
            let r = Err(refuse(
                ErrorKind::Unavailable,
                format!("the base: {e}; no key was pressed"),
                "",
            ));
            // Tried again while the lock is held elsewhere (each try waits the busy timeout); an
            // entry left answered with no key pressed is the tick's to reopen (Issue 629).
            let undo = Reopen {
                pending: p.id,
                was,
                event,
                command,
                received,
                refusal: r.clone(),
            };
            let mut undone = reopen(w, &undo);
            for _ in 1..UNDO_TRIES {
                if undone.is_ok() {
                    break;
                }
                undone = reopen(w, &undo);
            }
            if let Err(e) = undone {
                eprintln!("makibad: cannot reopen pending entry {} yet: {e}", p.id);
                reopens.push(undo);
                return Err(internal(format!(
                    "pending entry {}: no key was pressed (the base: {}), but the entry could not be \
                     reopened yet ({e}); it stays answered until makibad's next pass reopens it, \
                     and the prompt is still on the worker's screen",
                    p.id,
                    r.as_ref().err().map_or("", |e| e.message.as_str())
                )));
            }
            return r;
        }
        Err(e) => Err(internal(format!(
            "pending entry {}: the outcome of the key press is not known: {e}",
            p.id
        ))),
    };
    // The person's answer is told to the secretary once its key was pressed (Issue 612), in one
    // transaction with the command's finish: a press that did not happen is told nothing.
    let finished = w.transaction(|w| {
        if role == Role::Person && r.is_ok() {
            person_act(
                w,
                Some(&p.task),
                &format!(
                    "{} answered the permission prompt of pending entry {} of task {}: {} (key {} pressed).",
                    who(actor),
                    p.id,
                    p.task,
                    p.answer,
                    p.key
                ),
            )?;
        }
        finish_command(w, command, &r)?;
        Ok(())
    });
    if let Err(e) = finished {
        eprintln!("makibad: cannot finish command {command}: {e}");
    }
    r
}

/// A name that becomes a path component and part of an agent id: `[A-Za-z0-9._-]`, not starting
/// with `.` or `-`.
pub(crate) fn plain_name(what: &str, s: &str) -> Result<(), DoorError> {
    let ok = !s.is_empty()
        && !s.starts_with(['.', '-'])
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(usage(format!(
            "{what} is letters, digits, '.', '_' and '-', and does not start with '.' or '-': {s:?}"
        )))
    }
}

/// The project of a `document` dispatch given none (spec section 12 requires one for `code` only).
const DOCUMENTS_PROJECT: &str = "documents";

/// How long a dispatch waits for the Issue it names (Issue 317): under the 30 s `makiba dispatch`
/// waits for the door's answer.
const ISSUE_READ_TIMEOUT: Duration = Duration::from_secs(20);

/// An Issue as a dispatch read it: its title, its text as the brief carries it, and the model its
/// body chooses (Issue 1513).
struct ReadIssue {
    title: String,
    text: String,
    model: Option<&'static str>,
}

/// The Issue a dispatch names, or why it could not be read (Issue 317).
type IssueRead = Result<ReadIssue, String>;

/// The Issue a dispatch names, when it names a valid one.
/// Only for a dispatch whose kind and project are valid: the project becomes a path in the read
/// (`triage::repo_of`), so nothing is read for one that `dispatch` refuses. A code dispatch has a
/// project of its own: `documents` is a document's only (Issue 355).
fn dispatch_issue(args: &Value) -> Option<i64> {
    let kind = args.get("kind").and_then(Value::as_str);
    let named = args
        .get("project")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    if !matches!(kind, Some("code" | "document"))
        || (kind == Some("code") && !named)
        || plain_name("project", dispatch_project(args)).is_err()
    {
        return None;
    }
    args.get("issue").and_then(Value::as_i64).filter(|n| *n > 0)
}

/// The GitHub URL of the dispatch's project, if it has one recorded.
fn dispatch_origin(w: &StateWriter, args: &Value) -> rusqlite::Result<Option<String>> {
    let slug = dispatch_project(args);
    Ok(w.conn()
        .query_row(
            "SELECT origin_url FROM projects WHERE slug = ?1",
            [slug],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
}

fn dispatch_project(args: &Value) -> &str {
    args.get("project")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(DOCUMENTS_PROJECT)
}

/// Read Issue `n` of the dispatch's project with `gh issue view`, outside the door's lock: its
/// title, body and comments, in the form a range's brief has (`belt::issue_text`).
fn read_issue(args: &Value, origin: Option<&str>, n: i64) -> IssueRead {
    // One deadline for the whole read: finding the repository, then `gh`.
    let started = Instant::now();
    let slug = dispatch_project(args);
    let repos = super::prepare::Places::from_env(Path::new("")).repos;
    let repo = super::triage::repo_of_within(slug, origin, &repos, ISSUE_READ_TIMEOUT).ok_or_else(
        || format!("project {slug} has no GitHub repository, or its clone did not say in time"),
    )?;
    let left = ISSUE_READ_TIMEOUT.saturating_sub(started.elapsed());
    if left.is_zero() {
        return Err("gh timed out".into());
    }
    let program = super::gh::program();
    let never = std::sync::atomic::AtomicBool::new(false);
    let text = super::gh::run_gh_for(
        &program,
        &[
            "issue",
            "view",
            &n.to_string(),
            "--repo",
            &format!("github.com/{repo}"),
            "--json",
            "title,body,comments",
        ],
        &never,
        left,
    )
    .map_err(|e| match e {
        super::gh::GhError::Missing => format!("{program} not found"),
        super::gh::GhError::Cancelled => "cancelled".into(),
        super::gh::GhError::Failed(f) => f.message,
    })?;
    let v: Value =
        serde_json::from_str(&text).map_err(|_| "gh issue view wrote no JSON".to_string())?;
    let comments: Vec<Value> = v["comments"]
        .as_array()
        .map(|cs| {
            cs.iter()
                .map(|c| {
                    json!({"author": c["author"]["login"].as_str().unwrap_or("-"),
                           "at": c["createdAt"], "body": c["body"]})
                })
                .collect()
        })
        .unwrap_or_default();
    let title = v["title"].as_str().unwrap_or("");
    let body = v["body"].as_str().unwrap_or("");
    Ok(ReadIssue {
        title: title.to_string(),
        text: super::belt::issue_text(n, title, body, &comments),
        model: super::belt::issue_model(body),
    })
}

/// The arguments that become a brief, and what a refusal calls each: a `dispatch`'s brief, and a
/// `range`'s brief head, the head of every brief of its tasks (Issue 2085).
const BRIEF_ARGS: [(&str, &str); 2] = [("brief", "the brief"), ("brief_head", "the brief head")];

/// The arguments a refused caller's record keeps (Issue 2049): where `private_brief` refuses a
/// `dispatch` or a `range`, its briefs are left out of them.
fn withheld<'a>(w: &StateWriter, state: &Path, verb: &str, args: &'a Value) -> Cow<'a, Value> {
    // No run comes of a refused caller's act, so no repository's name is left out of the list.
    if ![Verb::Dispatch.as_str(), Verb::Range.as_str()].contains(&verb)
        || private_brief(w, state, args, false).is_none()
    {
        return Cow::Borrowed(args);
    }
    let mut kept = args.clone();
    for (name, _) in BRIEF_ARGS {
        if args.get(name).is_some() {
            kept[name] = json!("<withheld>");
        }
    }
    Cow::Owned(kept)
}

/// Why a dispatch's brief or a range's brief head (`BRIEF_ARGS`) is refused, when it is (Issues
/// 2049, 2085): it holds a string makibad knows to be private to the person's machine, or the list
/// of those strings cannot be known. The list is the push's, from the hooks folder; without that
/// file it is made here as makibad makes it (`private_repos::list_now`). With `run`, the text is
/// read for the run of the project `args` names, which may write its own repository's name
/// (`private_repos::without_own`). Only the text as given is read: what makibad appends to it is
/// not the caller's. No value is shown.
fn private_brief(w: &StateWriter, state: &Path, args: &Value, run: bool) -> Option<DoorError> {
    // A brief that is not a string is refused later, but recorded with that refusal.
    let briefs: Vec<(&str, String)> = BRIEF_ARGS
        .iter()
        .filter_map(|(name, what)| {
            let mut text = String::new();
            strings(args.get(name).filter(|b| !b.is_null())?, &mut text);
            Some((*what, text))
        })
        .collect();
    if briefs.is_empty() {
        return None;
    }
    let hooks = super::prepare::Places::from_env(state)
        .settings
        .with_file_name("git-hooks");
    let list = match private_strings::read(&hooks).or_else(|_| private_repos::list_now(w)) {
        Ok(list) => list,
        Err(why) => {
            return Some(refuse(
                ErrorKind::Internal,
                format!(
                    "the list of known private strings cannot be read or derived ({why}); nothing was recorded"
                ),
                "",
            ));
        }
    };
    let list = if run {
        private_repos::without_own(list, w.conn(), dispatch_project(args))
    } else {
        list
    };
    let (what, kind, line) = briefs.iter().find_map(|(what, text)| {
        let (kind, line) = private_strings::first(text.as_bytes(), &list)?;
        Some((what, kind, line))
    })?;
    Some(refuse(
        ErrorKind::Conflict,
        format!(
            "{what} holds {} (line {line}); nothing was recorded",
            kind.words()
        ),
        "write <home> (or ~ for a path under it), example.com, another project and the like in its place",
    ))
}

/// Every string in `v`, its objects' keys too, one after another on lines of their own.
fn strings(v: &Value, out: &mut String) {
    let mut add = |s: &str| {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(s);
    };
    match v {
        Value::String(s) => add(s),
        Value::Array(items) => items.iter().for_each(|i| strings(i, out)),
        Value::Object(map) => {
            for (key, value) in map {
                strings(&Value::String(key.clone()), out);
                strings(value, out);
            }
        }
        _ => {}
    }
}

/// The forms of a skill candidate (skills/curate).
const FORMS: [&str; 4] = ["check", "rule", "role-item", "skill"];

/// `dispatch` (spec section 12): a `queued` run, its first `run_launch` row and `delegate_sent`.
/// The caller's transaction holds them together with the command's record. `issue` is the read of
/// the Issue it names, made before the transaction (Issue 317): its text follows the brief, and the
/// line naming the curated index follows that (`belt::index_line`); a dispatch without an Issue
/// keeps its brief as given.
fn dispatch(
    w: &StateWriter,
    agent: &str,
    actor: &str,
    args: &Value,
    issue_read: Option<&IssueRead>,
) -> Response {
    let kind = str_arg(args, "kind")?;
    if !["code", "document"].contains(&kind) {
        return Err(usage(format!("kind is code or document, not {kind:?}")));
    }
    let task = str_arg(args, "task_id")?;
    plain_name("task_id", task)?;
    let title = str_arg(args, "title")?;
    let brief = str_arg(args, "brief")?;
    if title.trim().is_empty() || brief.trim().is_empty() {
        return Err(usage("the title and the brief are not empty"));
    }
    let opt = |name: &str| {
        args.get(name)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let project = match (opt("project"), kind) {
        (Some(p), _) => p,
        (None, "code") => return Err(usage("--project is required for kind code")),
        (None, _) => DOCUMENTS_PROJECT,
    };
    plain_name("project", project)?;
    if kind == "code" && super::project::under_way(w, project).map_err(internal)? {
        return Err(refuse(
            ErrorKind::Conflict,
            format!("the repository of project {project} is being fetched"),
            "dispatch once the notice says the project tool is done",
        ));
    }
    if run_exists(w, task)? {
        return Err(refuse(
            ErrorKind::Conflict,
            format!("task {task:?} was dispatched already"),
            "a task id is used once; dispatch under another id",
        ));
    }
    let issue = match args.get("issue") {
        None | Some(Value::Null) => None,
        Some(n) => Some(
            n.as_i64()
                .filter(|n| *n > 0)
                .ok_or_else(|| usage("issue is an Issue number"))?,
        ),
    };
    // Issue 1548: what a code task of an early project is told, or nothing.
    let early = match kind {
        "code" => super::belt::early_line(w.conn(), project).map_err(internal)?,
        _ => String::new(),
    };
    // The brief the worker starts from, and what the answer says of the Issue's text.
    let (brief, issue_text) = match (issue, issue_read) {
        (Some(_), Some(Ok(read))) => (
            format!(
                "{}{}{early}{}",
                brief.trim_end(),
                read.text,
                super::belt::index_line()
            ),
            Some("read".into()),
        ),
        (Some(n), read) => {
            let why = match read {
                Some(Err(why)) => why.as_str(),
                _ => "it was not read",
            };
            (
                format!(
                    "{}\n\nIssue #{n}: makibad could not read its text at dispatch ({why}). Ask the secretary for it.\n{early}{}",
                    brief.trim_end(),
                    super::belt::index_line()
                ),
                Some(format!("unreadable: {why}")),
            )
        }
        (None, _) if early.is_empty() => (brief.to_string(), None),
        (None, _) => (format!("{}\n{early}", brief.trim_end()), None),
    };
    // Issue 337: a task whose test commit waits for the person's approval of its design.
    let design_first = match args.get("design_first") {
        None | Some(Value::Null) => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| usage("design_first is true or false"))?,
    };
    // Issue 1792: the pattern and the form of an approved skill candidate's task, which makibad
    // writes into the landing record when its pull request merges (form_landed.rs).
    let candidate = match (opt("pattern"), opt("form")) {
        (None, None) => None,
        (Some(pattern), Some(form)) => {
            kebab("pattern", pattern)?;
            if !FORMS.contains(&form) {
                return Err(usage(format!(
                    "form is one of {}, not {form:?}",
                    FORMS.join(", ")
                )));
            }
            Some((pattern, form))
        }
        _ => return Err(usage("pattern and form are given together")),
    };
    // Issue 1513: the model the dispatch names, else the one its Issue's line chooses.
    let model = opt("model").or(match (issue, issue_read) {
        (Some(_), Some(Ok(read))) => read.model,
        _ => None,
    });
    let refs = issue.map(|n| super::belt::issue_ref(project, n));
    let refs: Vec<&str> = refs.iter().map(String::as_str).collect();
    let spawn = random_key().map_err(internal)?[..32].to_string();
    let worktree = super::prepare::Places::from_env(Path::new(""))
        .workplace(kind, project, task)
        .display()
        .to_string();
    let store = || -> crate::db::Result<()> {
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: project,
            title: Some(title),
            status: Some("queued"),
            branch: opt("branch"),
            issue_refs: (!refs.is_empty()).then_some(&refs[..]),
            ..Default::default()
        })?;
        w.conn().execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, model, brief, worktree)
             VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, ?3, ?4, ?5, ?6, ?7)",
            params![task, spawn, kind, agent, model, brief, worktree],
        )?;
        let mut sent = json!({"task_id": task, "spawn_id": spawn, "kind": kind});
        if design_first {
            sent["design_first"] = json!(true);
        }
        if let Some((pattern, form)) = candidate {
            sent["pattern"] = json!(pattern);
            sent["form"] = json!(form);
        }
        // Issue 1437: the Issue's own title, which `title` (the task's) need not be.
        if let (Some(_), Some(Ok(read))) = (issue, issue_read)
            && !read.title.trim().is_empty()
        {
            sent["issue_title"] = json!(read.title);
        }
        w.append_event(&NewEvent {
            kind: "delegate_sent",
            actor: Some(actor),
            payload: Some(&sent),
            run_task_id: Some(task),
            ..Default::default()
        })?;
        Ok(())
    };
    store().map_err(internal)?;
    let mut answer = json!({"task_id": task, "spawn_id": spawn, "status": "queued"});
    if let Some(t) = issue_text {
        answer["issue_text"] = json!(t);
    }
    Ok(answer)
}

/// May `role` send to `to`, and is there such a recipient?
/// Issue 1977: the first JSON block of a secretary's message to a worker that does not parse, as
/// a refusal naming its position in the message. A block is a line that starts with `{`, ends
/// with `}` and holds a double quote (outside a fence), or the body of a fenced block marked
/// `json`. A prose line that starts with a bracket and the other fenced blocks are not read; a
/// json fence never closed is not read.
fn json_block_refusal(role: Role, to: &str, text: &str) -> Option<DoorError> {
    if role != Role::Secretary || !to.starts_with(crate::spec::WORKER_AGENT_PREFIX) {
        return None;
    }
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();
        if let Some((info, close)) = fence_at(&lines, i) {
            let json = info.trim().eq_ignore_ascii_case("json");
            if let (true, Some(end)) = (json, close) {
                let body = lines[i + 1..end].join("\n");
                if let Some(r) = json_refusal(&body, i + 2) {
                    return Some(r);
                }
            }
            match close {
                Some(end) => i = end + 1,
                None => break,
            }
            continue;
        }
        if line.starts_with('{')
            && line.ends_with('}')
            && line.contains('"')
            && let Some(r) = json_refusal(lines[i], i + 1)
        {
            return Some(r);
        }
        i += 1;
    }
    None
}

/// The code fence `lines[at]` opens: its info string, and the line that closes it, `None` when
/// none does. A fence is three or more backticks or tildes; it closes at a line of the same
/// character, at least as long, with nothing after it.
fn fence_at<'a>(lines: &[&'a str], at: usize) -> Option<(&'a str, Option<usize>)> {
    let line = lines[at].trim();
    let c = ['`', '~'].into_iter().find(|c| line.starts_with(*c))?;
    let n = line.chars().take_while(|x| *x == c).count();
    if n < 3 {
        return None;
    }
    let close = lines[at + 1..]
        .iter()
        .position(|l| {
            let l = l.trim();
            let k = l.chars().take_while(|x| *x == c).count();
            k >= n && l.len() == k * c.len_utf8()
        })
        .map(|p| at + 1 + p);
    Some((&line[n * c.len_utf8()..], close))
}

/// The refusal for `block` (starting at line `first` of the message) when it does not parse.
fn json_refusal(block: &str, first: usize) -> Option<DoorError> {
    let e = serde_json::from_str::<Value>(block).err()?;
    let what = e.to_string();
    let what = what.split(" at line ").next().unwrap_or(&what);
    Some(refuse(
        ErrorKind::Usage,
        format!(
            "not sent: the JSON at line {first} of your message does not parse: {what} at line {} column {}",
            first + e.line() - 1,
            e.column()
        ),
        "correct it and send again. Only a line that starts with { and ends with } and holds a double quote, and a fenced block marked json, are read as JSON; a prose line that starts with a bracket and other fenced blocks are not",
    ))
}

fn recipient(w: &StateWriter, role: Role, to: &str) -> Result<(), DoorError> {
    if let Some(only) = role.send_only_to()
        && !only.contains(&to)
    {
        return Err(refuse(
            ErrorKind::Denied,
            format!("a {} sends to {} only", role.as_str(), only.join(", ")),
            "",
        ));
    }
    let known = match to.strip_prefix(crate::spec::WORKER_AGENT_PREFIX) {
        _ if to == crate::spec::AGENT_SECRETARY || to == crate::spec::AGENT_CURATOR => true,
        Some(task) => run_exists(w, task)?,
        None => false,
    };
    if known {
        Ok(())
    } else {
        Err(refuse(
            ErrorKind::NotFound,
            format!("no recipient {to:?}"),
            "",
        ))
    }
}

/// Whether `agent` is the worker of a parked run (Issue 283).
fn parked(w: &StateWriter, agent: &str) -> Result<bool, DoorError> {
    super::park::parked_worker(w, agent)
        .map(|t| t.is_some())
        .map_err(internal)
}

fn run_exists(w: &StateWriter, task: &str) -> Result<bool, DoorError> {
    w.conn()
        .query_row("SELECT 1 FROM runs WHERE task_id = ?1", [task], |_| Ok(()))
        .optional()
        .map(|r| r.is_some())
        .map_err(internal)
}

/// A message, its `message_sent` event and its delivery row, as `delivery::pass` takes them.
fn store_message(
    w: &StateWriter,
    sender: &str,
    recipient: &str,
    kind: &str,
    task: Option<&str>,
    body: &str,
) -> Result<i64, DoorError> {
    message_row(w, sender, recipient, kind, task, body).map_err(internal)
}

/// A notice of `makibad` to `recipient` about `task` (a pass that cannot finish, Issue 37).
pub(super) fn notice(
    w: &StateWriter,
    recipient: &str,
    task: &str,
    body: &str,
) -> crate::db::Result<i64> {
    message_row(w, "makibad", recipient, "notice", Some(task), body)
}

/// A notice of `makibad` to `recipient` about `task` that asks the secretary for an act (Issue
/// 1800): its `message_sent` payload carries `ask_kind` (what the notice asks) and `ask_act` (the
/// act whose record ends the asking), which `duties` reads. `act` is one of `duties::ACTS`.
pub(super) fn notice_asking(
    w: &StateWriter,
    recipient: &str,
    task: &str,
    body: &str,
    kind: &str,
    act: &str,
) -> crate::db::Result<i64> {
    let id = notice(w, recipient, task, body)?;
    w.conn().execute(
        "UPDATE events SET payload_json = json_set(payload_json, '$.ask_kind', ?2, '$.ask_act', ?3)
         WHERE id = (SELECT event_id FROM messages WHERE id = ?1)",
        params![id, kind, act],
    )?;
    Ok(id)
}

/// A notice of `makibad` to `recipient` about no task (the triage scan, Issue 40).
pub(super) fn notice_untasked(
    w: &StateWriter,
    recipient: &str,
    body: &str,
) -> crate::db::Result<i64> {
    message_row(w, "makibad", recipient, "notice", None, body)
}

/// A notice to the secretary of an act the person did through their key (Issue 612, belt.md 3.4):
/// the person deals with the secretary only, so the secretary hears of it in the act's own
/// transaction. Tied to `task` when the act has one. The callers write it only for the role
/// `person`; the secretary's own acts are not told back to it.
pub(crate) fn person_act(
    w: &StateWriter,
    task: Option<&str>,
    body: &str,
) -> crate::db::Result<i64> {
    match task {
        Some(task) => notice(w, crate::spec::AGENT_SECRETARY, task, body),
        None => notice_untasked(w, crate::spec::AGENT_SECRETARY, body),
    }
}

/// Who an entry `up_needs_person` writes is by (`context.by`).
pub(crate) const UP_BY: &str = "makiba up";

/// A failure of `makiba up` that needs the person (Issue 664): `lines` are the lines `up` printed
/// for it, in order. In the caller's transaction: the person's pending entry for `subject`, with
/// no run and `escalated` at once as a belt stop of a whole range is (`belt::stop`), or the one
/// still open or escalated, whose `lines` and `background` become this `up`'s unless they were
/// printed later (`lines_at`); then one notice to
/// the secretary, who puts the entry to the person. `up` writes it itself, before makibad starts
/// or beside a running one: the notice waits in `event_deliveries` for the secretary's channel or
/// its `inbox`. Returns the entry's id.
pub(crate) fn up_needs_person(
    w: &StateWriter,
    subject: &str,
    lines: &[String],
    kept: Option<UpKept<'_>>,
) -> crate::db::Result<i64> {
    up_needs_person_pass(w, subject, lines, kept, None)
}

/// `up_needs_person` with the case a pass lets past (Issue 949, `crate::stop_pass::up_case`), or
/// none: a new entry carries it as `pass`; the entry still open takes it in place of its own, or
/// loses its own with none. The door passes only the case an entry shows now (`stale` otherwise).
pub(crate) fn up_needs_person_pass(
    w: &StateWriter,
    subject: &str,
    lines: &[String],
    kept: Option<UpKept<'_>>,
    pass: Option<&Value>,
) -> crate::db::Result<i64> {
    // A record an `up` kept beside the ledger (Issue 695) is taken in once: one that an entry of
    // `up`, whatever its status, has taken in already writes nothing more.
    if let Some(k) = &kept
        && let Some(id) = w
            .conn()
            .query_row(
                "SELECT p.id FROM pending p, json_each(p.context_json, '$.kept') k
                 WHERE p.run_id IS NULL AND json_extract(p.context_json, '$.by') = ?1
                   AND k.value = ?2 LIMIT 1",
                params![UP_BY, k.id],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
    {
        return Ok(id);
    }
    // When the lines were printed: a kept record's own time, else now. An older record never
    // replaces the lines of a newer one.
    let at: String = match &kept {
        Some(k) => k.at.to_string(),
        None => w
            .conn()
            .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| {
                r.get(0)
            })?,
    };
    let printed = lines.join(" | ");
    let printed = match &kept {
        Some(k) => format!("{printed} (kept beside the ledger since {})", k.at),
        None => printed,
    };
    let background = format!("makiba up printed: {printed}");
    let what = subject.replace('_', " ");
    let known: Option<(i64, String)> = w
        .conn()
        .query_row(UP_ENTRY, params![UP_BY, subject], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    // A clean `up` withdraws the entry by itself (`up_clean`): the key step's when that step is
    // clean (Issue 696), a failure's when `up` runs to its end (Issue 815).
    let tail = "Put it to the person with its id; their answer closes it and comes back to you. \
                If they act without answering, a clean makiba up withdraws it by itself.";
    let (entry, body) = match known {
        Some((id, status)) => {
            w.conn().execute(
                "UPDATE pending SET context_json = json_patch(context_json, ?1)
                 WHERE id = ?2 AND coalesce(json_extract(context_json, '$.lines_at'), '') <= ?3",
                params![
                    json!({"lines": lines, "background": background, "lines_at": at,
                           "pass": pass})
                    .to_string(),
                    id,
                    at
                ],
            )?;
            let body = format!(
                "makiba up: the {what} needs the person again; pending entry {id} is still \
                 {status}. makiba up printed: {printed}. {tail}"
            );
            (id, body)
        }
        None => {
            let t = up_texts(subject);
            let mut context = json!({
                "by": UP_BY, "subject": subject, "to": crate::spec::AGENT_PERSON,
                "lines": lines, "background": background, "lines_at": at,
                "if_yes": t.if_yes, "if_no": t.if_no, "recommend": "Yes.", "why": t.why,
            });
            if let Some(p) = pass {
                context["pass"] = p.clone();
            }
            w.conn().execute(
                "INSERT INTO pending (run_id, kind, question, context_json, status)
                 VALUES (NULL, 'question', ?1, ?2, 'escalated')",
                params![t.question, context.to_string()],
            )?;
            let id = w.conn().last_insert_rowid();
            let body = format!(
                "makiba up: the {what} needs the person; pending entry {id} is escalated for \
                 them. makiba up printed: {printed}. {tail}"
            );
            (id, body)
        }
    };
    if let Some(k) = &kept {
        w.conn().execute(
            "UPDATE pending SET context_json = json_set(context_json, '$.kept',
               json_insert(coalesce(json_extract(context_json, '$.kept'), '[]'), '$[#]', ?1))
             WHERE id = ?2",
            params![k.id, entry],
        )?;
    }
    notice_untasked(w, crate::spec::AGENT_SECRETARY, &body)?;
    Ok(entry)
}

/// A notice of `makiba up` to the secretary that needs no answer (Issue 1259: a core it stopped
/// and started again in place), with no pending entry.
pub(crate) fn up_notice(w: &StateWriter, body: &str) -> crate::db::Result<i64> {
    notice_untasked(w, crate::spec::AGENT_SECRETARY, body)
}

/// A record a failing `makiba up` kept beside the ledger (Issue 695): when it was kept, and its
/// name there, which the entry that takes it in keeps in `kept`.
pub(crate) struct UpKept<'a> {
    pub(crate) at: &'a str,
    pub(crate) id: &'a str,
}

/// The texts of the entry `up_needs_person` writes for a subject.
struct UpTexts {
    question: &'static str,
    if_yes: &'static str,
    if_no: &'static str,
    why: &'static str,
}

/// `approval_key`: the key step of an `up` that went on (Issue 664); `up`: a failure that stopped
/// `up`, non-zero (Issue 695).
fn up_texts(subject: &str) -> UpTexts {
    match subject {
        "up" => UpTexts {
            question: "makiba up stopped and needs you: will you act on what its lines say, then \
                       run makiba up again?",
            if_yes: "Once the cause is gone, the next makiba up goes on from there.",
            if_no: "makiba up stops at the same place until the cause is gone.",
            why: "makiba up starts the organization only when the machine, the base and makibad \
                  are as it needs them.",
        },
        _ => UpTexts {
            question: "makiba up left the approval key needing you: will you act on what its lines \
                       say (for most of them, run makiba down --secretary, then makiba up)?",
            if_yes: "Once you have acted, the next makiba up makes or keeps the key with no warning.",
            if_no: "Without the key no acceptance approval can be signed; with a warning, an agent may read the key.",
            why: "makiba merge approve signs acceptance approvals only with a key no agent can read.",
        },
    }
}

/// The entry `up_needs_person` keeps open for a subject: the newest one with no run, open or
/// escalated (its id, then its status).
const UP_ENTRY: &str = "SELECT id, status FROM pending
     WHERE run_id IS NULL AND kind = 'question' AND status IN ('open', 'escalated')
       AND json_extract(context_json, '$.by') = ?1
       AND json_extract(context_json, '$.subject') = ?2
     ORDER BY id DESC LIMIT 1";

/// Whether `subject` has an entry `up_needs_person` wrote still open or escalated (Issue 696),
/// read on any connection, so a clean `up` with none opens no writer for it.
pub(crate) fn up_entry_open(c: &rusqlite::Connection, subject: &str) -> crate::db::Result<bool> {
    Ok(c.query_row(UP_ENTRY, params![UP_BY, subject], |_| Ok(()))
        .optional()?
        .is_some())
}

/// A `makiba up` whose step of `subject` was clean (Issue 696): for `up`, one that ran to its end
/// (Issue 815). In the caller's transaction: the
/// entry `up_needs_person` keeps open or escalated for `subject` is withdrawn as makibad's own,
/// and one notice tells the secretary it was withdrawn and why. Returns the entry's id, or `None`
/// with nothing written when no such entry is open.
pub(crate) fn up_clean(w: &StateWriter, subject: &str) -> crate::db::Result<Option<i64>> {
    let Some(id) = w
        .conn()
        .query_row(UP_ENTRY, params![UP_BY, subject], |r| r.get::<_, i64>(0))
        .optional()?
    else {
        return Ok(None);
    };
    w.conn().execute(
        "UPDATE pending SET status = 'withdrawn',
           context_json = json_set(context_json, '$.withdrawn_by', 'makibad')
         WHERE id = ?1",
        [id],
    )?;
    let body = match subject {
        "up" => format!(
            "makiba up: makiba up no longer needs the person; pending entry {id} was withdrawn \
             by makibad: this makiba up ran to its end. Tell the person it is closed; no answer \
             is needed."
        ),
        _ => {
            let what = subject.replace('_', " ");
            format!(
                "makiba up: the {what} no longer needs the person; pending entry {id} was \
                 withdrawn by makibad: this makiba up's {what} step was clean. Tell the person it \
                 is closed; no answer is needed."
            )
        }
    };
    notice_untasked(w, crate::spec::AGENT_SECRETARY, &body)?;
    Ok(Some(id))
}

fn message_row(
    w: &StateWriter,
    sender: &str,
    recipient: &str,
    kind: &str,
    task: Option<&str>,
    body: &str,
) -> crate::db::Result<i64> {
    let store = || -> crate::db::Result<i64> {
        // A message to a parked worker wakes it (Issue 283); an answer has already done so with
        // its own reason, and a run no longer parked is left as it is.
        if let Some(task) = super::park::parked_worker(w, recipient)? {
            super::park::unpark(w, &task, "message", json!({"from": sender, "kind": kind}))?;
        }
        // A message (a send or an answer) sends a run in review back to work (Issue 654); a
        // notice of makibad does not.
        if kind == "message" {
            sent_back(w, recipient)?;
        }
        let event = w.append_event(&NewEvent {
            kind: "message_sent",
            actor: Some(sender),
            run_task_id: task,
            ..Default::default()
        })?;
        w.conn().execute(
            "INSERT INTO messages (event_id, sender, recipient, kind, run_id, body)
             VALUES (?1, ?2, ?3, ?4, (SELECT id FROM runs WHERE task_id = ?5), ?6)",
            params![event, sender, recipient, kind, task, body],
        )?;
        let id = w.conn().last_insert_rowid();
        w.conn().execute(
            "UPDATE events SET payload_json = json_object('message_id', ?1) WHERE id = ?2",
            params![id, event],
        )?;
        w.conn().execute(
            "INSERT INTO event_deliveries (source_event_id, recipient, status, attempt)
             VALUES (?1, ?2, 'pending', 0)",
            params![event, recipient],
        )?;
        Ok(id)
    };
    store()
}

/// What a worker's done report hands makibad (Issue 1557): its lesson note with its topic, its
/// `Lessons:` line, and whether it declares nothing left open.
struct Handed<'a> {
    note: Option<(&'a str, &'a str)>,
    lessons: Option<&'a str>,
    nothing_open: bool,
}

/// Read and check `Handed` from a report's arguments: only a worker's done may give any of them,
/// and a report that declares nothing open may not leave its note or its `Lessons:` line in the
/// text alone, where makibad would not save it.
fn handed<'a>(
    args: &'a Value,
    role: Role,
    state: &str,
    text: &str,
) -> Result<Handed<'a>, DoorError> {
    let given = |name: &str| -> Result<Option<&'a str>, DoorError> {
        match args.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(t)) => Ok(Some(t.as_str())),
            Some(_) => Err(usage(format!("the argument {name} is text"))),
        }
    };
    let (note, topic, lessons) = (given("note")?, given("note_topic")?, given("lessons")?);
    let nothing_open = match args.get("nothing_open") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err(usage("the argument nothing_open is true or false")),
    };
    let any = note.is_some() || topic.is_some() || lessons.is_some() || nothing_open.is_some();
    if any && (role != Role::Worker || state != "done") {
        return Err(usage(
            "note, note_topic, lessons and nothing_open are of a worker's done report only",
        ));
    }
    let note = match (note, topic) {
        (None, None) => None,
        (Some(note), Some(topic)) => {
            kebab("note_topic", topic)?;
            note_headings(note)?;
            Some((note, topic))
        }
        _ => return Err(usage("note and note_topic are given together")),
    };
    if lessons.is_some_and(|l| !l.starts_with("Lessons:") || l.contains(['\n', '\r'])) {
        return Err(usage("lessons is the report's one line starting Lessons:"));
    }
    let nothing_open = nothing_open == Some(true);
    if nothing_open && note.is_none() && text.lines().any(|l| NOTE_HEADINGS.contains(&l.trim_end()))
    {
        return Err(usage(
            "the text has a note: pass it as note with note_topic, or leave nothing_open out",
        ));
    }
    if nothing_open && lessons.is_none() && text.lines().any(|l| l.starts_with("Lessons:")) {
        return Err(usage(
            "the text has a Lessons: line: pass it as lessons, or leave nothing_open out",
        ));
    }
    Ok(Handed {
        note,
        lessons,
        nothing_open,
    })
}

/// Issue 2007: refuse a worker's report that is not of the shape the worker rules ask, and say
/// whether it proposes a follow-up.
fn report_shape(
    w: &StateWriter,
    task: &str,
    state: &str,
    text: &str,
    handed: &Handed,
) -> Result<bool, DoorError> {
    let code: bool = w
        .conn()
        .query_row(
            "SELECT l.kind = 'code' FROM run_launch l JOIN runs r ON r.id = l.run_id
             WHERE r.task_id = ?1 ORDER BY l.id DESC LIMIT 1",
            [task],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?
        .unwrap_or(false);
    if code && state == "start" {
        start_names_head(w, task, text)?;
    }
    if code && state == "done" {
        if let Some(line) = text
            .lines()
            .find(|l| l.starts_with("Lessons:") && handed.lessons != Some(l.trim_end()))
        {
            return Err(usage(format!(
                "the text has a Lessons: line that is not passed as lessons: take {line:?} out of \
                 the text and pass it as the argument lessons"
            )));
        }
        if handed.lessons.is_none() && !fast_forward_only(text) {
            return Err(usage(
                "a done report of a code task passes its Lessons: line as the argument lessons \
                 (`Lessons: none matched` when none did)",
            ));
        }
    }
    if let Some(why) = handed.lessons.and_then(lessons_fault) {
        return Err(usage(format!(
            "lessons is malformed: {why}. The form is `Lessons: <note>#<entry id> (<source>): \
             used; ...` with #<entry id> left out when no entry was used, <source> one of index, \
             brief, rule, role, and in place of `used` also `not applicable (<why>)` or \
             `wrong (<fact>)`; or `Lessons: none matched`, `(no index)` after it when there is none"
        )));
    }
    let follow_ups = follow_ups(text);
    if let Some(line) = follow_ups.unmarked {
        return Err(usage(format!(
            "the follow-up {line:?} says neither now nor backlog: write the mark first, as \
             `Follow-up (now): <what and why>`, or under a `Follow-ups:` line as \
             `- backlog: <what, why and the condition>`; when there is none, `Follow-ups: none`"
        )));
    }
    if handed.nothing_open {
        let earlier: bool = w
            .conn()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM events e JOIN runs r ON r.id = e.run_id
                 WHERE r.task_id = ?1 AND e.kind = 'worker_reported'
                   AND json_extract(e.payload_json, '$.follow_up') = 1)",
                [task],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if earlier || follow_ups.any {
            return Err(usage(
                "a report of this task proposed a follow-up, so nothing_open is not true: leave it \
                 out",
            ));
        }
    }
    Ok(follow_ups.any)
}

/// Issue 2007: a start report of a code task names the commit its work tree is at, which holds
/// the commit the run was dispatched from. A run with no record of that commit (made before this
/// Issue) whose work tree cannot be read is let through.
fn start_names_head(w: &StateWriter, task: &str, text: &str) -> Result<(), DoorError> {
    let base: Option<String> = w
        .conn()
        .query_row(
            "SELECT json_extract(e.payload_json, '$.start') FROM events e
             JOIN runs r ON r.id = e.run_id
             WHERE r.task_id = ?1 AND e.kind = 'run_worktree_made' ORDER BY e.id DESC LIMIT 1",
            [task],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    let run = review_run(w, task)?;
    let read = w
        .conn()
        .path()
        .and_then(|p| Path::new(p).parent())
        .and_then(|state| {
            let gitdir =
                super::run_repo::dir(&super::prepare::Places::from_env(state).settings, task);
            let head = super::run_repo::is_run(&gitdir, &run.workplace)
                .then(|| super::run_repo::commit(&gitdir, &run.workplace, "HEAD"))
                .flatten()?;
            Some((gitdir, head))
        });
    let Some((gitdir, head)) = read else {
        return match base {
            None => Ok(()),
            Some(_) => Err(refuse(
                ErrorKind::Conflict,
                format!(
                    "the HEAD of the worktree {} cannot be read, so the commit a start report \
                     names cannot be checked",
                    run.workplace.display()
                ),
                "report blocked saying so",
            )),
        };
    };
    if let Some(base) = base
        && super::run_repo::read(
            &gitdir,
            &run.workplace,
            &["merge-base", "--is-ancestor", &base, &head],
        )
        .is_err()
    {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "your worktree's HEAD {head} does not hold {base}, the commit this run was \
                 dispatched from: merge {base}, then report start naming the new HEAD"
            ),
            "",
        ));
    }
    if !text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|t| t == head)
    {
        return Err(usage(format!(
            "a start report of a code task names the commit it starts from, your worktree's \
             HEAD, in full: {head}"
        )));
    }
    Ok(())
}

/// The part of `line` (a report's `lessons`) that is not of the grammar of the worker rules, or
/// `None`.
fn lessons_fault(line: &str) -> Option<String> {
    let Some(rest) = line.strip_prefix("Lessons:") else {
        return Some("it does not start Lessons:".to_string());
    };
    let rest = rest.trim();
    if matches!(rest, "none matched" | "none matched (no index)") {
        return None;
    }
    let (mut depth, mut from, mut parts) = (0usize, 0, Vec::new());
    for (at, c) in rest.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ';' if depth == 0 => {
                parts.push(&rest[from..at]);
                from = at + 1;
            }
            _ => {}
        }
    }
    parts.push(&rest[from..]);
    // One `;` after the last entry is let through.
    if parts.len() > 1 && parts.last().is_some_and(|p| p.trim().is_empty()) {
        parts.pop();
    }
    parts
        .into_iter()
        .map(str::trim)
        .find_map(|p| lesson_fault(p).map(|why| format!("in the entry {p:?}, {why}")))
}

/// What one entry of `lessons` is wrong in, or `None`.
fn lesson_fault(entry: &str) -> Option<&'static str> {
    let word = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    };
    let Some((note, rest)) = entry.split_once(" (") else {
        return Some("there is no `(<source>)` after the note");
    };
    let (name, id) = note
        .split_once('#')
        .map_or((note, None), |(n, i)| (n, Some(i)));
    let kebab = name.split('-').all(|w| {
        !w.is_empty()
            && w.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    });
    if !kebab {
        return Some("the note is not a note's name (kebab-case, no folder, no .md)");
    }
    if id.is_some_and(|i| !word(i)) {
        return Some("what follows # is not one entry id");
    }
    let Some((source, outcome)) = rest.split_once("): ") else {
        return Some("there is no `: ` and outcome after `(<source>)`");
    };
    if !["index", "brief", "rule", "role"].contains(&source) {
        return Some("the source is not index, brief, rule or role");
    }
    let reason = |lead: &str| {
        outcome
            .strip_prefix(lead)
            .and_then(|r| r.strip_suffix(')'))
            .is_some_and(|r| !r.trim().is_empty())
    };
    if outcome == "used" || reason("not applicable (") || reason("wrong (") {
        return None;
    }
    Some("the outcome is not `used`, `not applicable (<why>)` or `wrong (<fact>)`")
}

/// What the follow-ups of a report text say.
#[derive(Default)]
struct FollowUps<'a> {
    /// The text proposes at least one.
    any: bool,
    /// The first that says neither `now` nor `backlog`.
    unmarked: Option<&'a str>,
}

impl<'a> FollowUps<'a> {
    fn add(&mut self, line: &'a str, marked: bool) {
        self.any = true;
        if !marked && self.unmarked.is_none() {
            self.unmarked = Some(line.trim());
        }
    }
}

/// Whether `s` says there is none: the word alone, with no more than punctuation after it.
fn says_none(s: &str) -> bool {
    s.to_ascii_lowercase()
        .strip_prefix("none")
        .is_some_and(|r| {
            r.trim_matches([' ', '.', ',', ':', ';', ')', '*', '_'])
                .is_empty()
        })
}

/// The words of `line` after its list marker, heading marks and emphasis, and whether it is a
/// list item.
fn bare_line(line: &str) -> (&str, bool) {
    let mut s = line.trim_start();
    let mut item = false;
    if let Some(r) = ["- ", "* ", "+ "].iter().find_map(|m| s.strip_prefix(m)) {
        (s, item) = (r, true);
    } else {
        let r = s.trim_start_matches(|c: char| c.is_ascii_digit());
        if r.len() < s.len()
            && let Some(r) = r.strip_prefix(". ").or_else(|| r.strip_prefix(") "))
        {
            (s, item) = (r, true);
        }
    }
    (
        s.trim_start_matches(['#', '*', '_', '`', '[', '(', ' ']),
        item,
    )
}

/// Whether `s` starts with the mark `now` or `backlog`, as a word of its own.
fn follow_up_mark(s: &str) -> bool {
    let s = s.trim_start_matches([':', '*', '_', '`', '[', '(', ')', ']', '-', ' ', ',']);
    ["now", "backlog"].iter().any(|m| {
        s.get(..m.len()).is_some_and(|w| w.eq_ignore_ascii_case(m))
            && !s[m.len()..].starts_with(|c: char| c.is_alphanumeric())
    })
}

/// What follows the follow-up label `bare` starts with, or `None` when it starts with none.
fn follow_up_label(bare: &str) -> Option<&str> {
    let lower = bare.to_ascii_lowercase();
    let at = if lower.starts_with("proposed ") { 9 } else { 0 };
    let word = ["follow-up", "followup", "follow up"]
        .iter()
        .find(|w| lower[at..].starts_with(**w))?;
    let mut end = at + word.len();
    if lower[end..].starts_with('s') {
        end += 1;
    }
    let rest = &bare[end..];
    // `Follow-up of #N` is the line of an Issue's text that names its parent.
    let next = rest.trim_start().to_ascii_lowercase();
    (!rest.starts_with(|c: char| c.is_alphanumeric()) && !next.starts_with("of #")).then_some(rest)
}

/// Read `text` for follow-ups, outside fenced code. A follow-up is a line that starts with
/// `Follow-up` (or `Follow-ups`, `Followup`, `Follow up`, also after `Proposed `); a label with
/// nothing after it, or ending `:` with no mark, is a heading, and each list item under it is a
/// follow-up, however the list is indented; an item indented further than the list's own is a
/// detail of one. Its mark is the first word after the label (a number of the label aside, or
/// after its colon), or of the item. A heading with no list under it is itself a follow-up with no
/// mark when it says more than the label and a count, or has prose under it that does not say
/// there is none.
fn follow_ups(text: &str) -> FollowUps<'_> {
    let mut found = FollowUps::default();
    let mut under = false;
    // The indentation of the items of the list under the last heading.
    let mut margin = usize::MAX;
    // The heading under which nothing is read yet, and whether it says more than the label.
    let mut open: Option<(&str, bool)> = None;
    let lines: Vec<&str> = text.lines().collect();
    let mut at = 0;
    while at < lines.len() {
        let line = lines[at];
        // A block of code is not read. A fence that never closes hides nothing, and a line of
        // inline code is no backtick fence.
        if let Some((info, Some(end))) = fence_at(&lines, at)
            && !(line.trim_start().starts_with('`') && info.contains('`'))
        {
            at = end + 1;
            continue;
        }
        at += 1;
        let (words, item) = bare_line(line);
        if let Some(rest) = follow_up_label(words) {
            // A list item under a heading is what the heading introduces.
            if let Some((head, true)) = open.take()
                && !item
            {
                found.add(head, false);
            }
            // `Follow-up 2 (now): ...`, `Follow-ups (2):`.
            let rest = rest
                .trim_start()
                .trim_start_matches(|c: char| c.is_ascii_digit() || c == '#' || c == '.');
            let tail = rest
                .trim_matches([':', '*', '_', '.', ' '])
                .to_ascii_lowercase();
            let count = tail
                .trim_matches(['(', ')'])
                .chars()
                .all(|c| c.is_ascii_digit());
            // In a list under a heading, such a line is an item of it, not a heading of its own,
            // and it does not end the list.
            let indent = line.len() - line.trim_start().len();
            let listed = under && item && indent <= margin;
            if listed {
                (margin, open) = (indent, None);
            }
            if says_none(&tail) {
            } else if !listed
                && (count || (rest.trim_end().ends_with(':') && !follow_up_mark(rest)))
            {
                (under, margin) = (true, usize::MAX);
                open = Some((line, !count));
            } else {
                let after = rest.split_once(':').map(|(_, a)| a);
                found.add(
                    line,
                    follow_up_mark(rest) || after.is_some_and(follow_up_mark),
                );
            }
        } else if under {
            let indent = line.len() - line.trim_start().len();
            if item && indent <= margin {
                margin = indent;
                open = None;
                if !says_none(words) {
                    found.add(line, follow_up_mark(words));
                }
            } else if !item && words.chars().any(char::is_alphanumeric) {
                let heading = line.trim_start().starts_with('#');
                if let Some((head, worded)) = open.take()
                    && !says_none(words)
                    && (worded || !heading)
                {
                    found.add(head, false);
                }
                under = indent > 0;
            }
        }
    }
    if let Some((head, true)) = open {
        found.add(head, false);
    }
    found
}

/// Save what a done report handed over, through `note`: the lines to end its body with, and
/// whether every save held. Each file saved is put in `undo`, for the door to remove when the
/// report does not stand.
fn save_handed(
    w: &StateWriter,
    actor: &str,
    task: &str,
    handed: &Handed,
    undo: &mut Vec<(PathBuf, Option<Vec<u8>>)>,
) -> (Vec<String>, bool) {
    let used = handed.lessons.map(|line| {
        let kept = "a use record (Issue 330)";
        format!(
            "## Facts\n{line}\n\n## Judgment\n{kept}\n\n## Grounds\n{kept}\n\n## Where it applies\n{kept}\n"
        )
    });
    let notes = handed
        .note
        .into_iter()
        .chain(used.as_deref().map(|text| (text, "lesson-use")));
    let (mut lines, mut all) = (Vec::new(), true);
    for (text, topic) in notes {
        match note(
            w,
            actor,
            &json!({"task": task, "topic": topic, "text": text}),
        ) {
            Ok(saved) => {
                let file = saved["file"].as_str().unwrap_or_default();
                undo.push((super::curator::knowledge_dir().join(file), None));
                lines.push(format!("[makiba] saved {file}"));
            }
            Err(e) => {
                eprintln!("makibad: the {topic} note of {task}: {e:?}");
                all = false;
            }
        }
    }
    if !all {
        lines.push("[makiba] could not save the note: save it with mcp__makiba__note.".to_string());
    }
    (lines, all)
}

/// Issue 1768: the head a done report of `task` names, among its full ids (40 lowercase hex
/// digits standing alone). Issue 1902: the commit the run's worktree is at, when the text names
/// it and no commit that descends from it, so a base, a test commit or a tree written after the
/// head is not taken for it; else the last one. With it, the last one.
fn reported_head<'a>(w: &StateWriter, task: &str, text: &'a str) -> Option<(&'a str, &'a str)> {
    let ids: Vec<&str> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| t.len() == 40 && t.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .collect();
    let last = ids.last().copied()?;
    let head = named_tip(w, task, &ids).unwrap_or(last);
    Some((head, last))
}

/// The commit the run's worktree is at, when it is one of `ids` and none of the others descends
/// from it. `None` too for a run with no repository of its own and for a read that fails.
fn named_tip<'a>(w: &StateWriter, task: &str, ids: &[&'a str]) -> Option<&'a str> {
    let run = review_run(w, task).ok().filter(|r| r.kind == "code")?;
    let state = w.conn().path().and_then(|p| Path::new(p).parent())?;
    let gitdir = super::run_repo::dir(&super::prepare::Places::from_env(state).settings, task);
    if !super::run_repo::is_run(&gitdir, &run.workplace) {
        return None;
    }
    let head = super::run_repo::commit(&gitdir, &run.workplace, "HEAD")?;
    let tip = ids.iter().copied().find(|id| *id == head)?;
    let later = ids.iter().any(|id| {
        *id != tip
            && super::run_repo::read(
                &gitdir,
                &run.workplace,
                &["merge-base", "--is-ancestor", tip, id],
            )
            .is_ok()
    });
    (!later).then_some(tip)
}

/// Issue 1908: the pull request (`repo`, `pr`) of the newest `ci_completed` at `head`, when it is
/// failed and nothing makes that failure expected. Read across every run of the task's project: a
/// task that continues another task's pull request reuses the watch and results recorded under the
/// earlier run (Issue 1125). Not refused: a watch of `head` still running (a rerun; a watch that
/// ended or was superseded by a newer head does not count), the failed result's own
/// `acceptance_approvable` (written right after it in one transaction, Issue 1816), or a head
/// pushed as the declared test commit (`branch_pushed` `test_commit`, Issue 1564).
fn failed_ci_at(
    w: &StateWriter,
    task: &str,
    head: &str,
) -> Result<Option<(String, i64)>, DoorError> {
    w.conn()
        .query_row(
            "WITH runs_of AS (
               SELECT o.id FROM runs o
               WHERE o.project_id = (SELECT r.project_id FROM runs r WHERE r.task_id = ?1)
             ),
             f AS (
               SELECT e.id, e.payload_json FROM events e
               WHERE e.kind = 'ci_completed' AND e.run_id IN (SELECT id FROM runs_of)
                 AND lower(json_extract(e.payload_json, '$.head_oid')) = lower(?2)
               ORDER BY e.id DESC LIMIT 1
             )
             SELECT json_extract(f.payload_json, '$.repo'), json_extract(f.payload_json, '$.pr')
             FROM f
             WHERE json_extract(f.payload_json, '$.status') = 'failed'
               AND NOT EXISTS (SELECT 1 FROM pr_watches p
                               WHERE lower(p.head_oid) = lower(?2) AND p.status = 'watching'
                                 AND p.run_id IN (SELECT id FROM runs_of))
               AND NOT EXISTS (SELECT 1 FROM events a
                               WHERE a.kind = 'acceptance_approvable' AND a.id > f.id
                                 AND a.run_id IN (SELECT id FROM runs_of)
                                 AND lower(json_extract(a.payload_json, '$.head_oid')) = lower(?2))
               AND NOT EXISTS (SELECT 1 FROM events b
                               WHERE b.kind = 'branch_pushed'
                                 AND b.run_id IN (SELECT id FROM runs_of)
                                 AND json_extract(b.payload_json, '$.test_commit') = 1
                                 AND lower(json_extract(b.payload_json, '$.head')) = lower(?2))",
            params![task, head],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(internal)
}

/// Issue 1808: whether a done report's text is only the one-line report of a worker that took the
/// branch's update in, `fast-forwarded to <head>, nothing committed` (the worker rules), which
/// brings no new work.
fn fast_forward_only(text: &str) -> bool {
    let line = text.trim().trim_end_matches('.');
    line.strip_prefix("fast-forwarded to ")
        .and_then(|rest| rest.strip_suffix(", nothing committed"))
        .is_some_and(|head| !head.is_empty() && head.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Issue 1768: makibad's own push of the head a worker's done report names, accepted for its push
/// pass (push.rs), which pushes it only when it is the branch's test commit and by the same checks
/// as a `push` with `head`. Only for the first push of a code run: nothing pushed for the run, no
/// push or update of the task under way or done, and no pull request recorded or being opened for
/// the project's branch. Issue 1780: otherwise, for a code run whose current pull request is open
/// and a head it has not recorded last, makibad's own push of that head as a fix, when
/// `push::fix_refusal` finds no reason against it and no push or update of the task is under way.
fn auto_push(w: &StateWriter, task: &str, head: &str, last: &str) -> Result<Auto, DoorError> {
    let first: bool = w
        .conn()
        .query_row(
            "SELECT
               COALESCE((SELECT l.kind = 'code' FROM run_launch l WHERE l.run_id = r.id
                         ORDER BY l.id DESC LIMIT 1), 0)
               AND NOT EXISTS (SELECT 1 FROM events e WHERE e.run_id = r.id
                               AND e.kind IN ('branch_pushed', 'branch_updated'))
               AND NOT EXISTS (SELECT 1 FROM commands c WHERE c.verb IN ('push', 'update')
                               AND c.status IN ('accepted', 'done') AND json_valid(c.args_json)
                               AND json_extract(c.args_json, '$.task') = r.task_id)
               AND NOT EXISTS (SELECT 1 FROM pr_watches p JOIN runs o ON o.id = p.run_id
                               WHERE o.project_id = r.project_id
                                 AND COALESCE(o.branch, 'makiba/' || o.task_id)
                                     = COALESCE(r.branch, 'makiba/' || r.task_id))
               AND NOT EXISTS (SELECT 1 FROM events a WHERE a.kind = 'pr_open_attempted'
                               AND json_valid(a.payload_json)
                               AND json_extract(a.payload_json, '$.branch')
                                   = COALESCE(r.branch, 'makiba/' || r.task_id)
                               AND a.run_id IN (SELECT o.id FROM runs o
                                                WHERE o.project_id = r.project_id))
             FROM runs r WHERE r.task_id = ?1",
            [task],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?
        .unwrap_or(false);
    let r: Response = Ok(json!({"task": task, "status": "accepted"}));
    if first {
        let mut args = json!({"task": task, "reported": head});
        // Issue 1902: push.rs gives such a head no more than it gave when the last id was read.
        if head != last {
            args["last"] = json!(last);
        }
        return insert_command(w, "makibad", "push", &args, None, "accepted", &r)
            .map(Auto::First)
            .ok_or_else(|| internal("cannot record makibad's own push"));
    }
    // Issue 1780: a fix of the run's open pull request.
    let code: bool = w
        .conn()
        .query_row(
            "SELECT l.kind = 'code' FROM run_launch l JOIN runs r ON r.id = l.run_id
             WHERE r.task_id = ?1 ORDER BY l.id DESC LIMIT 1",
            [task],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?
        .unwrap_or(false);
    if !code {
        return Ok(Auto::Not);
    }
    let Some((repo, pr)) = super::push::open_pr(w.conn(), task).map_err(internal)? else {
        return Ok(Auto::Not);
    };
    if newest_head(w, &repo, pr).map_err(internal)?.as_deref() == Some(head) {
        return Ok(Auto::Not);
    }
    let under_way: Option<(i64, String)> = w
        .conn()
        .query_row(
            "SELECT id, verb FROM commands WHERE verb IN ('push', 'update')
               AND status = 'accepted' AND json_valid(args_json)
               AND json_extract(args_json, '$.task') = ?1
             ORDER BY id LIMIT 1",
            [task],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(internal)?;
    if let Some((id, verb)) = under_way {
        return Ok(Auto::Refused(format!(
            "a {verb} of the task is under way (command {id})"
        )));
    }
    if let Err(why) = super::push::fix_refusal(w.conn(), task).map_err(internal)? {
        return Ok(Auto::Refused(why));
    }
    let args = json!({"task": task, "reported": head, "fix": true});
    insert_command(w, "makibad", "push", &args, None, "accepted", &r)
        .map(|id| Auto::Fix(id, repo, pr))
        .ok_or_else(|| internal("cannot record makibad's own push"))
}

/// Issue 1980: whether `head`, the head a done report names, needs no push: it is the run's base
/// or an ancestor of it (the work tree's `origin/<base branch>`), or an ancestor of, or equal to, a
/// head recorded at origin for the run (a push, a pull request's head, a watch) or of the head of
/// its open pull request. A run with no repository of its own and a read that fails say no.
fn head_covered(w: &StateWriter, task: &str, head: &str) -> bool {
    let Some(run) = review_run(w, task).ok().filter(|r| r.kind == "code") else {
        return false;
    };
    let Some(state) = w.conn().path().and_then(|p| Path::new(p).parent()) else {
        return false;
    };
    let gitdir = super::run_repo::dir(&super::prepare::Places::from_env(state).settings, task);
    if !super::run_repo::is_run(&gitdir, &run.workplace) {
        return false;
    }
    let holds = |other: &str| {
        super::run_repo::read(
            &gitdir,
            &run.workplace,
            &["merge-base", "--is-ancestor", head, other],
        )
        .is_ok()
    };
    if holds(&format!("refs/remotes/origin/{}", run.branch)) {
        return true;
    }
    let mut heads: Vec<String> = w
        .conn()
        .prepare(
            "SELECT h FROM (
               SELECT e.id AS id, COALESCE(json_extract(e.payload_json, '$.head'),
                                           json_extract(e.payload_json, '$.new'),
                                           json_extract(e.payload_json, '$.head_oid')) AS h
                 FROM events e JOIN runs r ON r.id = e.run_id
                WHERE r.task_id = ?1 AND json_valid(e.payload_json)
                  AND e.kind IN ('branch_pushed', 'branch_updated', 'pr_opened', 'fix_pushed')
               UNION ALL
               SELECT 0, p.head_oid FROM pr_watches p JOIN runs r ON r.id = p.run_id
                WHERE r.task_id = ?1)
             WHERE h IS NOT NULL",
        )
        .and_then(|mut q| {
            q.query_map([task], |r| r.get::<_, String>(0))?
                .collect::<Result<_, _>>()
        })
        .unwrap_or_default();
    if let Ok(Some((repo, pr))) = super::push::open_pr(w.conn(), task)
        && let Ok(Some(newest)) = newest_head(w, &repo, pr)
    {
        heads.push(newest);
    }
    heads.iter().any(|h| holds(h))
}

/// What a worker's done report that names a head asks of makibad's own push.
enum Auto {
    /// Nothing: the push stays the secretary's, as before.
    Not,
    /// Issue 1768: the push of the first test commit, the command's id.
    First(i64),
    /// Issue 1780: the push of a fix of the pull request `repo#pr`, the command's id.
    Fix(i64, String, i64),
    /// Issue 1780: a fix head makibad does not push, and why.
    Refused(String),
}

/// `report` for a caller that keeps no undo list (this file's tests).
#[cfg(test)]
fn report(w: &StateWriter, actor: &str, role: Role, args: &Value) -> Response {
    report_saving(w, actor, role, args, &mut Vec::new())
}

/// `report`: each note file it saves is put in `undo` (Issue 1557).
fn report_saving(
    w: &StateWriter,
    actor: &str,
    role: Role,
    args: &Value,
    undo: &mut Vec<(PathBuf, Option<Vec<u8>>)>,
) -> Response {
    let state = str_arg(args, "state")?;
    if !["start", "done", "blocked"].contains(&state) {
        return Err(usage(format!(
            "state is start, done or blocked, not {state:?}"
        )));
    }
    let task = str_arg(args, "task")?;
    let text = str_arg(args, "text")?;
    if role == Role::Worker && actor != worker_agent_id(task) {
        return Err(refuse(
            ErrorKind::Denied,
            format!("{actor} reports on its own task only, not on {task}"),
            "",
        ));
    }
    if !run_exists(w, task)? {
        return Err(refuse(ErrorKind::NotFound, format!("no task {task:?}"), ""));
    }
    let handed = handed(args, role, state, text)?;
    // Issue 2043: the read a worker's sandbox refused, named in its blocked report.
    let refused_read = match args.get(super::read_extend::ARG) {
        None | Some(Value::Null) => None,
        Some(Value::String(p)) if role == Role::Worker && state == "blocked" => {
            if p.trim().is_empty() || p.contains(['\n', '\r']) {
                return Err(usage(
                    "refused_read is the one path the sandbox refused, on one line",
                ));
            }
            Some(p.as_str())
        }
        Some(Value::String(_)) => {
            return Err(usage("refused_read is of a worker's blocked report only"));
        }
        Some(_) => return Err(usage("the argument refused_read is text")),
    };
    let refused_read = match refused_read {
        Some(p) => Some((
            p,
            super::read_extend::decide(w.conn(), task, p).map_err(internal)?,
        )),
        None => None,
    };
    let follow_up = role == Role::Worker && report_shape(w, task, state, text, &handed)?;
    // Issue 1908: a done report at a head whose latest CI failed is refused before it is stored.
    if state == "done"
        && role == Role::Worker
        && let Some((head, _)) = reported_head(w, task, text)
        && let Some((repo, pr)) = failed_ci_at(w, task, head)?
    {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "CI failed at {} ({repo}#{pr}), its latest result at that head, so this done \
                 report is not taken and no landing is asked for it. If a path under .github/ \
                 differs from the base because the base moved, bring the base in (a merge of the \
                 base); if your own commits after the test commit changed .github/, a later \
                 commit cannot undo that: report blocked. Otherwise fix the cause and commit, \
                 then report done naming the new head.",
                &head[..12]
            ),
            "if the failure is not of your change (a flaky job), report blocked naming it: a \
             rerun is the secretary's choice",
        ));
    }
    // A code task's done report carries the state of its review, recorded by the door (Issue 135).
    let review = if state == "done" && role == Role::Worker {
        last_review_clear(w, actor, task, text)?;
        review_state(w, actor, task)?
    } else {
        None
    };
    // A design-only run waiting for a landing (Issue 284): its worker's `blocked` is its design;
    // its `done`, whoever reports it, waits for the landing (else `close` could end it first).
    let ahead = match super::ahead::report(w.conn(), task, state).map_err(internal)? {
        super::ahead::Report::Design(..) if role != Role::Worker => super::ahead::Report::Plain,
        other => other,
    };
    if let super::ahead::Report::Refused(why) = &ahead {
        return Err(refuse(
            ErrorKind::Conflict,
            why.clone(),
            "you are woken on this conversation when what you wait for lands",
        ));
    }
    let mut body = text.to_string();
    for part in handed.note.map(|n| n.0).into_iter().chain(handed.lessons) {
        body.push_str(&format!("\n\n{part}"));
    }
    if let Some(r) = &review {
        body.push_str(&format!("\n\n[makiba] {}", review_line(r)));
    }
    if let super::ahead::Report::Design(line, _) = &ahead {
        body.push_str(&format!("\n\n{line}"));
    }
    if let Some((path, outcome)) = &refused_read {
        body.push_str(&format!("\n\n{}", outcome.line(path)));
    }
    let (saved, all_saved) = save_handed(w, actor, task, &handed, undo);
    if !saved.is_empty() {
        body.push_str(&format!("\n\n{}", saved.join("\n")));
    }
    let kind = format!("report_{state}");
    // Issue 1768: the command of makibad's own push, numbered before the report is stored so that
    // the report can name it; the report's message id goes in after.
    // Issue 1768: the head a worker's done report names.
    let reported = (state == "done" && role == Role::Worker)
        .then(|| reported_head(w, task, text))
        .flatten();
    let last = reported.map_or("", |r| r.1);
    let reported = reported.map(|r| r.0);
    // Issue 1980: a head that is the base, or held by a head already at origin, is not unpushed.
    // A push makibad makes of it (Issue 1873's lone test commit) is still made; only the refusal
    // of one it would not make is dropped, and the head is not owed.
    let covered = reported.is_some_and(|head| head_covered(w, task, head));
    let auto = match (state, role, reported) {
        ("done", Role::Worker, Some(head)) => auto_push(w, task, head, last)?,
        _ => Auto::Not,
    };
    let auto = match auto {
        Auto::Refused(_) if covered => Auto::Not,
        other => other,
    };
    let auto = match auto {
        Auto::First(command) => {
            body.push_str(&format!(
                "\n\n[makiba] makibad pushes the head this report names itself if it is the \
                 branch's test commit alone, or (Issue 1640) if its passed diff review carries to \
                 it with no blocker and no major, no yes of the person is awaited, a test is \
                 placed first wherever one could cover the change, no hold of the task stands and \
                 it changes nothing under skills/ or roles/ (push command {command}), and tells \
                 you either way; do not push it before that notice."
            ));
            Some(command)
        }
        // Issue 1780.
        Auto::Fix(command, repo, pr) => {
            body.push_str(&format!(
                "\n\n[makiba] makibad pushes the head this report names itself as a fix of \
                 {repo}#{pr} if its passed diff review carries to it and no yes of the person is \
                 awaited when the push starts (push command {command}), and tells you if it does \
                 not; do not push it before that notice."
            ));
            Some(command)
        }
        Auto::Refused(why) => {
            let head = reported.unwrap_or_default();
            body.push_str(&format!(
                "\n\n[makiba] makibad does not push the head {head} this report names: {why}. \
                 Push it as before when it should go."
            ));
            None
        }
        Auto::Not => None,
    };
    let id = store_message(
        w,
        actor,
        crate::spec::AGENT_SECRETARY,
        &kind,
        Some(task),
        &body,
    )?;
    if let Some(command) = auto {
        w.conn()
            .execute(
                "UPDATE commands SET args_json = json_set(args_json, '$.report', ?2) WHERE id = ?1",
                params![command, id],
            )
            .map_err(internal)?;
    }
    // A start report asks nothing of the secretary (Issue 1555).
    if state == "start" && role == Role::Worker {
        super::delivery::hold(w, id).map_err(internal)?;
    }
    // Every worker report is in the history (Issue 409), its review null when there is none.
    if role == Role::Worker {
        let mut payload = json!({"task": task, "state": state, "review": review});
        if let Some(h) = reported {
            payload["head"] = json!(h);
            // Read by `unpushed_head` and the `done_not_pushed` duty (Issue 1980).
            if covered {
                payload["head_covered"] = json!(true);
            }
        }
        // Issue 1808: a fast-forward line is no new work: the landing's close reads past it.
        if state == "done"
            && fast_forward_only(text)
            && ["note", "note_topic", "lessons", "nothing_open"]
                .iter()
                .all(|k| args.get(*k).is_none_or(Value::is_null))
        {
            payload["fast_forward_only"] = json!(true);
        }
        // Issue 2007: a later `nothing_open` of the task is refused, and no landing closes it.
        if follow_up {
            payload["follow_up"] = json!(true);
        }
        // Absent is not declared (Issue 1557): a note that could not be saved withdraws it, so
        // the secretary closes the task and saves it.
        if handed.nothing_open && all_saved {
            payload["nothing_open"] = json!(true);
        }
        // Issue 1782: a stop is met by an entry numbered after this one, not by the clock.
        if state == "blocked" {
            let max: i64 = w
                .conn()
                .query_row("SELECT coalesce(max(id), 0) FROM pending", [], |r| r.get(0))
                .map_err(internal)?;
            payload["pending_max"] = json!(max);
            // Issue 2057: the entry of this stop (added after its first blocked report) that
            // waits for its answer now. Recorded here: a withdrawal leaves no time to read later.
            let entry: Option<i64> = w
                .conn()
                .query_row(
                    "SELECT max(p.id) FROM pending p, runs r
                     WHERE r.task_id = ?1 AND p.run_id = r.id
                       AND p.status IN ('open','escalated')
                       AND p.id > (
                         SELECT min(json_extract(e.payload_json, '$.pending_max')) FROM events e
                         WHERE e.run_id = r.id AND e.kind = 'worker_reported'
                           AND e.id > coalesce((
                                 SELECT max(o.id) FROM events o
                                 WHERE o.run_id = r.id AND o.kind = 'worker_reported'
                                   AND json_extract(o.payload_json, '$.state') != 'blocked'), 0))",
                    [task],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            if let Some(id) = entry {
                payload["stop_entry"] = json!(id);
            }
        }
        // Issue 2043: what makibad did with the refused read; `duties` reads it.
        if let Some((_, outcome)) = &refused_read {
            payload["read_outcome"] = json!(outcome.word());
        }
        w.append_event(&NewEvent {
            kind: "worker_reported",
            actor: Some(actor),
            payload: Some(&payload),
            run_task_id: Some(task),
            ..Default::default()
        })
        .map_err(internal)?;
        // After `worker_reported`, so an entry it asks is numbered above its `pending_max`.
        if let Some((path, outcome)) = &refused_read {
            super::read_extend::record(w, task, id, path, outcome).map_err(internal)?;
        }
    }
    if let super::ahead::Report::Design(_, wait) = &ahead {
        super::ahead::design_reported(w, task, wait).map_err(internal)?;
    }
    if state == "done" {
        let from: Option<String> = w
            .conn()
            .query_row("SELECT status FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .optional()
            .map_err(internal)?;
        let moved = w
            .conn()
            .execute(
                "UPDATE runs SET status = 'review' WHERE task_id = ?1 AND status IN ('queued','in_use','suspended')",
                [task],
            )
            .map_err(internal)?;
        // The move into review: a range item's age in review starts here (Issue 414).
        if moved == 1 {
            let at: String = w
                .conn()
                .query_row(
                    "SELECT e.occurred_at FROM messages m JOIN events e ON e.id = m.event_id
                     WHERE m.id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            let payload = json!({"task_id": task, "message_id": id, "from": from});
            w.append_event(&NewEvent {
                kind: "run_in_review",
                actor: Some(actor),
                payload: Some(&payload),
                occurred_at: Some(&at),
                run_task_id: Some(task),
                ..Default::default()
            })
            .map_err(internal)?;
        }
    }
    // A worker that starts again from review (rework) is at work again, and counts again; so is
    // one sent a message while in review (`sent_back`, Issue 654).
    if state == "start" {
        w.conn()
            .execute(
                "UPDATE runs SET status = 'in_use' WHERE task_id = ?1 AND status = 'review'",
                [task],
            )
            .map_err(internal)?;
    }
    // The grant it ended goes to the first queued run (Issue 749), after the report has moved its
    // own run: the reporter may be that run, and the hand-off sends it back to work.
    if role == Role::Worker && state != "start" {
        suite_hand_off(w).map_err(internal)?;
    }
    Ok(json!({"id": id}))
}

/// `suite` (Issue 667, lines S-1 and S-2): the full-suite grant, one run at a time
/// (`super::suite`). `ask`, a worker on its own task: granted when no run holds it, recorded as
/// `suite_granted`; held already, answered so; else refused naming the holder, recorded as
/// `suite_refused` (an answer, not an error: an error would roll the record back). `release`: a
/// worker its own grant, the secretary or the person any, with a reason; recorded as
/// `suite_released`.
fn suite(w: &StateWriter, actor: &str, role: Role, args: &Value) -> Response {
    let state = str_arg(args, "state")?;
    let task = str_arg(args, "task")?;
    if !["ask", "release"].contains(&state) {
        return Err(usage(format!("state is ask or release, not {state:?}")));
    }
    if role == Role::Worker && actor != worker_agent_id(task) {
        return Err(refuse(
            ErrorKind::Denied,
            format!("{actor} asks for or releases the grant of its own task only, not of {task}"),
            "",
        ));
    }
    if !run_exists(w, task)? {
        return Err(refuse(ErrorKind::NotFound, format!("no task {task:?}"), ""));
    }
    if state == "ask" {
        if role != Role::Worker {
            return Err(usage(
                "only a run's worker asks for the full-suite grant; release takes a reason",
            ));
        }
        // A run that is over gets no grant: the ledger would not count it, so a second run
        // could be granted beside it while its terminal is still being torn down.
        let status: String = w
            .conn()
            .query_row("SELECT status FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .map_err(internal)?;
        if ["completed", "abandoned", "failed"].contains(&status.as_str()) {
            return Err(refuse(
                ErrorKind::Conflict,
                format!("task {task} is {status}: it gets no full-suite grant"),
                "",
            ));
        }
        // The first queued run is handed the grant before a later asker (Issue 749): its own ask
        // takes it at once, and another's ask hands it on and is then refused.
        let next = super::suite::next(w.conn()).map_err(internal)?;
        let answer = if next.as_deref() == Some(task) {
            super::suite::Ask::Grant
        } else {
            if next.is_some() {
                suite_hand_off(w).map_err(internal)?;
            }
            super::suite::ask(w.conn(), task).map_err(internal)?
        };
        return match answer {
            super::suite::Ask::Grant => {
                let payload = json!({"task_id": task});
                let event = w
                    .append_event(&NewEvent {
                        kind: "suite_granted",
                        actor: Some(actor),
                        payload: Some(&payload),
                        run_task_id: Some(task),
                        ..Default::default()
                    })
                    .map_err(internal)?;
                Ok(json!({
                    "granted": true,
                    "task": task,
                    "event": event,
                    "ends": "at your next done or blocked report, a release, or the run's close; a suite still running in your worktree holds it until it ends",
                }))
            }
            super::suite::Ask::Held(h) => Ok(json!({
                "granted": true,
                "already": true,
                "task": task,
                "event": h.event,
                "since": h.since,
            })),
            super::suite::Ask::Refused(h) => {
                let how = if h.granted { "granted" } else { "running" };
                // The refusal queues the asker (Issue 749): a run queued already keeps its place.
                let place = match super::suite::place(w.conn(), task).map_err(internal)? {
                    Some(p) => p,
                    None => super::suite::queued(w.conn()).map_err(internal)?.len() + 1,
                };
                let payload = json!({
                    "task_id": task,
                    "holder": h.task,
                    "holder_event": h.event,
                    "how": how,
                    "place": place,
                });
                w.append_event(&NewEvent {
                    kind: "suite_refused",
                    actor: Some(actor),
                    payload: Some(&payload),
                    run_task_id: Some(task),
                    ..Default::default()
                })
                .map_err(internal)?;
                let why = if h.granted {
                    format!("task {} holds the full-suite grant", h.task)
                } else {
                    format!("a suite still runs in the worktree of task {}", h.task)
                };
                let hint = format!(
                    "{why}; you are queued at place {place}. Do not run the full suite now and do not ask again: makibad gives you the grant when it is your turn and sends you a notice \"{SUITE_YOURS}\". Meanwhile go on with other work, or end the turn with a report: your place is kept until you release it (suite state release) or the run closes"
                );
                Ok(json!({
                    "granted": false,
                    "queued": true,
                    "place": place,
                    "holder": h.task,
                    "since": h.since,
                    "how": how,
                    "hint": hint,
                }))
            }
        };
    }
    let reason = match (role, args.get("reason").and_then(Value::as_str)) {
        (_, Some(r)) if !r.trim().is_empty() => r.trim().to_string(),
        (Role::Worker, _) => "released by its worker".to_string(),
        _ => {
            return Err(usage(
                "a release by the secretary or the person takes a reason (text)",
            ));
        }
    };
    let grant = super::suite::granted_to(w.conn(), task)
        .map_err(internal)?
        .map(|h| h.event);
    let queued = super::suite::place(w.conn(), task)
        .map_err(internal)?
        .is_some();
    let payload = json!({"task_id": task, "by": actor, "reason": reason, "grant": grant});
    let event = w
        .append_event(&NewEvent {
            kind: "suite_released",
            actor: Some(actor),
            payload: Some(&payload),
            run_task_id: Some(task),
            ..Default::default()
        })
        .map_err(internal)?;
    suite_hand_off(w).map_err(internal)?;
    Ok(json!({"released": grant.is_some(), "left_queue": queued, "task": task, "event": event}))
}

/// What makibad's notice to the worker handed the full-suite grant begins with (Issue 749).
const SUITE_YOURS: &str = "the full-suite grant is yours";

/// The full-suite grant handed to the first queued run when no run holds it (Issue 749, line
/// S-20, `super::suite::next`): a `suite_granted` by `makibad` (`handed` true), the run back from
/// review to `in_use`, and a notice to its worker. Called by the door after a release and a
/// worker's done or blocked report, before an ask, and by makibad's pass (a run's close, a suite
/// that ended, a restart). Returns the task handed it. Its marker is written by the caller once
/// the hand-off is committed (`super::suite::markers_agree`, Issue 1244), never here.
pub(super) fn suite_hand_off(w: &StateWriter) -> crate::db::Result<Option<String>> {
    let Some(task) = super::suite::next(w.conn())? else {
        return Ok(None);
    };
    let payload = json!({"task_id": task, "handed": true});
    w.append_event(&NewEvent {
        kind: "suite_granted",
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: Some(&task),
        ..Default::default()
    })?;
    // The notice starts a turn that runs the suite: a run in review is at work again and counts
    // again, as a message sends it back (`sent_back`, Issue 654).
    sent_back(w, &worker_agent_id(&task))?;
    notice(
        w,
        &worker_agent_id(&task),
        &task,
        &format!(
            "{SUITE_YOURS}: you were first in its queue. Run the full suite now; do not ask again. It ends at your next done or blocked report, a release (suite state release), or the run's close."
        ),
    )?;
    Ok(Some(task))
}

/// A message to the worker `recipient` of a run in `review` sends it back to work (Issue 654):
/// every message starts a turn of the worker that ends in a report, so the run is `in_use`, as
/// after a rework `start`, and counts again until its next `done`. Called where a message to a
/// worker is stored: `store_message`, and the transaction of `delivery::send_typed` that records
/// a typed one before it is typed (undone with `not_sent_back` when the base refuses it). Whether
/// the run moved.
pub(super) fn sent_back(w: &StateWriter, recipient: &str) -> crate::db::Result<bool> {
    let Some(task) = recipient.strip_prefix(crate::spec::WORKER_AGENT_PREFIX) else {
        return Ok(false);
    };
    let n = w.conn().execute(
        "UPDATE runs SET status = 'in_use' WHERE task_id = ?1 AND status = 'review'",
        [task],
    )?;
    Ok(n == 1)
}

/// The undoing of a `sent_back` that moved the run, for a typed message the base refused (nothing
/// was typed): the run is in review again, unless it has moved on since.
pub(super) fn not_sent_back(w: &StateWriter, recipient: &str) -> crate::db::Result<()> {
    if let Some(task) = recipient.strip_prefix(crate::spec::WORKER_AGENT_PREFIX) {
        w.conn().execute(
            "UPDATE runs SET status = 'review' WHERE task_id = ?1 AND status = 'in_use'",
            [task],
        )?;
    }
    Ok(())
}

/// `close` (spec section 12), the gate of Issue 36: refused without a `report_done` unless
/// `abandon`, or `limit` (Issue 320: a run whose current pull request merged, with a known limit
/// the person accepted); a run closed already is `done` again. A launch under way is failed.
/// Ending the terminal and removing the working folder are Issue 37's. The outcome is recorded in
/// `run_closed`'s payload (`status`, `reason`, `limit`), once: a retry of a failed teardown changes
/// neither it nor the run's status.
fn close(w: &StateWriter, actor: &str, role: Role, args: &Value) -> Response {
    let task = str_arg(args, "task_id")?;
    let abandon = args.get("abandon") == Some(&json!(true));
    let line = |name: &str| -> Result<Option<String>, DoorError> {
        match args.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(t)) if t.trim().is_empty() || t.contains(['\n', '\r']) => {
                Err(usage(format!("{name} is one line of text, not blank")))
            }
            Some(Value::String(t)) => Ok(Some(t.clone())),
            Some(_) => Err(usage(format!("the argument {name} is text"))),
        }
    };
    let limit = line("limit")?;
    let reason = line("reason")?;
    let pending = match args.get("pending") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_i64()
                .filter(|n| *n > 0)
                .ok_or_else(|| usage("pending is the id of a pending entry"))?,
        ),
    };
    if limit.is_some() && abandon {
        return Err(usage(
            "a close with a limit is a completion: it takes no abandon",
        ));
    }
    if limit.is_some() && reason.is_none() {
        return Err(usage("a limit takes a reason"));
    }
    if reason.is_some() && !abandon && limit.is_none() {
        return Err(usage("a reason is given with abandon or with a limit"));
    }
    if pending.is_some() && limit.is_none() && !abandon {
        return Err(usage(
            "pending names the person's yes to a limit or to an abandon: give the limit or abandon",
        ));
    }
    if pending.is_some() && abandon && reason.is_none() {
        return Err(usage(
            "an abandon with pending takes the reason the person said yes to",
        ));
    }
    // The newest close of the run that was accepted (an `already` answer is not one).
    let row: Option<(i64, bool, bool, Option<String>)> = w
        .conn()
        .query_row(
            &format!(
                "SELECT r.id,
                    EXISTS (SELECT 1 FROM events WHERE run_id = r.id AND kind = '{KIND_RUN_CLOSED}'),
                    EXISTS (SELECT 1 FROM messages WHERE run_id = r.id AND kind = '{KIND_REPORT_DONE}'),
                    (SELECT c.status FROM commands c WHERE c.verb = '{}'
                       AND {} = r.task_id
                       AND c.status IN ('accepted', 'done', 'failed')
                       AND {} IS NULL
                     ORDER BY c.id DESC LIMIT 1)
             FROM runs r WHERE r.task_id = ?1",
                close_command::VERB,
                close_command::task_id("c"),
                close_command::closed("c"),
            ),
            [task],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((run, closed, done, last)) = row else {
        return Err(refuse(ErrorKind::NotFound, format!("no task {task:?}"), ""));
    };
    // A close whose teardown failed is accepted again (Issue 37); any other close of a closed
    // run is `done` again.
    let retry = closed && last.as_deref() == Some("failed");
    if closed && !retry {
        return Ok(json!({"task_id": task, "closed": "already"}));
    }
    // Issue 2045: an abandon is the person's word: their own close, or their recorded yes.
    if abandon && (role != Role::Person || pending.is_some()) {
        abandon_yes(w, task, run, reason.as_deref().unwrap_or(""), pending)?;
    }
    let record = match (&limit, retry) {
        (Some(_), true) => {
            // A limit is recorded only by the close that writes `run_closed`.
            let had: bool = w
                .conn()
                .query_row(
                    &format!(
                        "SELECT EXISTS (SELECT 1 FROM events WHERE run_id = ?1
                           AND kind = '{KIND_RUN_CLOSED}'
                           AND json_type(payload_json, '$.limit') = 'object')"
                    ),
                    [run],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            if !had {
                return Err(refuse(
                    ErrorKind::Conflict,
                    format!("task {task:?} was closed without a limit"),
                    "close it again without one, or with --abandon",
                ));
            }
            Value::Null
        }
        (Some(finding), false) => accepted_limit(
            w,
            role,
            task,
            run,
            finding,
            reason.as_deref().unwrap_or(""),
            pending,
        )?,
        (None, _) => Value::Null,
    };
    if !closed && !done && !abandon && limit.is_none() {
        return Err(refuse(
            ErrorKind::Conflict,
            format!("task {task:?} has no done report"),
            "wait for the worker's report done, or close with --abandon (and a --reason); a \
             merged run with a limit the person accepted closes with --limit",
        ));
    }
    // Issue 2177: a pull request closed without a merge landed nothing of the task, so its close
    // is no completion. A retry of a failed teardown keeps the outcome the first close recorded.
    if !abandon && !closed && limit.is_none() {
        let dropped: bool = w
            .conn()
            .query_row(
                // The close of the run's current pull request, read from any run (Issue 491): not
                // when it merged, nor when any run registered or reopened it after its newest close.
                &format!(
                    "SELECT ({own} OR EXISTS (SELECT 1 FROM events x
                       WHERE x.kind = 'pr_closed' AND x.run_id != r.id
                         AND lower(json_extract(x.payload_json, '$.repo'))
                             = lower({repo})
                         AND json_extract(x.payload_json, '$.pr') = {pr}))
                       AND NOT EXISTS (SELECT 1 FROM events m WHERE m.kind = 'pr_merged'
                         AND lower(json_extract(m.payload_json, '$.repo')) = lower({repo})
                         AND json_extract(m.payload_json, '$.pr') = {pr})
                       AND NOT EXISTS (SELECT 1 FROM events y
                         WHERE y.kind IN ('pr_opened', 'fix_pushed', 'pr_reopened')
                           AND lower(json_extract(y.payload_json, '$.repo')) = lower({repo})
                           AND json_extract(y.payload_json, '$.pr') = {pr}
                           AND y.id > coalesce((SELECT max(c.id) FROM events c
                             WHERE c.kind = 'pr_closed'
                               AND lower(json_extract(c.payload_json, '$.repo')) = lower({repo})
                               AND json_extract(c.payload_json, '$.pr') = {pr}), 0))
                     FROM runs r WHERE r.id = ?1",
                    own = super::belt::pr_closed_sql("r"),
                    repo = super::belt::current_pr_sql("r", "repo"),
                    pr = super::belt::current_pr_sql("r", "pr"),
                ),
                [run],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if dropped {
            return Err(refuse(
                ErrorKind::Conflict,
                format!("the pull request of task {task:?} was closed without a merge"),
                "nothing of the task landed: close with --abandon and a --reason, or register the \
                 pull request that replaces it",
            ));
        }
    }
    if !abandon {
        unsaved_work(w, run)?;
    }
    let outcome = if (done || limit.is_some()) && !abandon {
        "completed"
    } else {
        "abandoned"
    };
    let abandon_reason = if abandon { reason.as_deref() } else { None };
    let store = || -> crate::db::Result<()> {
        if retry {
            return Ok(());
        }
        w.conn().execute(
            "UPDATE runs SET status = ?1, completed_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE id = ?2",
            params![outcome, run],
        )?;
        // Issue 1447: nobody merges the pull request of an abandoned run.
        if outcome == "abandoned" {
            withdraw_hand_merges(w, "the run was closed as abandoned", |e| {
                e.run_task.as_deref() == Some(task)
            })?;
        }
        // A launch under way would start a worker for a closed run (as `down` fails them).
        w.conn().execute(
            "UPDATE run_launch SET stage = 'failed', failed_reason = 'makiba close'
             WHERE run_id = ?1 AND stage NOT IN ('verified', 'failed')",
            [run],
        )?;
        finish_dispatch(
            w,
            task,
            Some((
                ErrorKind::Conflict,
                "the run was closed before its launch was verified",
            )),
        )?;
        // Issue 1372: the limit the person accepted is a pass of holder `limit`, claimed at once
        // (a retry returned above: only the close that writes `run_closed` writes it).
        let limit_pass = match &limit {
            Some(finding) => {
                let p = crate::stop_pass::limit_case(
                    task,
                    finding,
                    reason.as_deref().unwrap_or_default(),
                    pending,
                );
                let event = w.append_event(&NewEvent {
                    kind: "stop_passed",
                    actor: Some(crate::spec::AGENT_PERSON),
                    payload: Some(&json!({
                        "pending_id": pending, "holder": crate::stop_pass::HOLDER_LIMIT,
                        "case": p["case"], "case_sum": p["case_sum"], "note": null,
                    })),
                    run_task_id: Some(task),
                    ..Default::default()
                })?;
                Some((event, p["case_sum"].clone()))
            }
            None => None,
        };
        let closed_event = w.append_event(&NewEvent {
            kind: KIND_RUN_CLOSED,
            actor: Some(actor),
            payload: Some(&json!({
                "task_id": task, "status": outcome, "reason": abandon_reason, "limit": record,
            })),
            run_task_id: Some(task),
            ..Default::default()
        })?;
        // Issue 1754: the run's close ends its holds, and the questions of its holds for the
        // person go with them.
        withdraw_hold_questions(w, task)?;
        if let Some((event, sum)) = &limit_pass {
            w.append_event(&NewEvent {
                kind: "stop_pass_used",
                actor: Some("makibad"),
                payload: Some(&json!({
                    "pass_event": event, "holder": crate::stop_pass::HOLDER_LIMIT,
                    "case_sum": sum, "where": {"run_closed": closed_event},
                })),
                run_task_id: Some(task),
                ..Default::default()
            })?;
        }
        // Issue 727: the closed run's grant ends with this transaction; its marker goes once the
        // door has committed it (`Door::handle`, Issue 1104), before makibad's next pass.
        Ok(())
    };
    store().map_err(internal)?;
    let now: String = w
        .conn()
        .query_row("SELECT status FROM runs WHERE id = ?1", [run], |r| r.get(0))
        .map_err(internal)?;
    Ok(json!({"task_id": task, "status": now}))
}

/// makibad's own close of `task` at its landing (Issue 1557): `close` with no abandon and no
/// limit, so with every refusal the secretary would meet, and its command `accepted` for the
/// close pass to finish. The caller undoes what a failure wrote.
pub(super) fn close_by_makibad(w: &StateWriter, task: &str) -> Result<(), String> {
    let args = json!({"task_id": task});
    let r = close(w, "makibad", Role::Secretary, &args);
    match &r {
        Err(e) => Err(format!("{e:?}")),
        Ok(v) if v.get("closed").is_some() => Err("it was closed already".to_string()),
        Ok(_) => insert_command(w, "makibad", "close", &args, None, "accepted", &r)
            .map(|_| ())
            .ok_or_else(|| "its command could not be recorded".to_string()),
    }
}

/// The question the secretary asks the person for a limit of `task` (Issue 320), word for word:
/// the person's yes to it, with the reason as its `why`, is the person's word for that limit.
fn limit_question(task: &str, finding: &str) -> String {
    format!("Accept as a known limit of {task} and close it as completed: {finding}")
}

/// Issue 2045: `Ok` when the pending entry `pending` of the run `run` of `task` is the person's
/// own yes to `abandon_question` with `reason` as its `why` (the record an accepted limit is read
/// from), else the refusal: an abandon that is not the person's own close needs it. It counts
/// only as the newest answer to that question for the run (`newest_answered_sql`): the person's
/// later no decides over it. Issue 2201: the entry makibad made for a task's own stop (its
/// `by` and `stop_line` say so) counts with any reason: its `why` is makibad's long text, and
/// its `if_yes` promises the close.
fn abandon_yes(
    w: &StateWriter,
    task: &str,
    run: i64,
    reason: &str,
    pending: Option<i64>,
) -> Result<(), DoorError> {
    let question = abandon_question(task);
    let found = match pending {
        None => false,
        Some(id) => w
            .conn()
            .query_row(
                &format!(
                    "SELECT EXISTS (SELECT 1 FROM pending
                       WHERE id = ?1 AND run_id = ?2 AND kind = 'question' AND status = 'answered'
                         AND answer = 'yes' AND answered_by = ?3 AND question = ?4
                         AND (json_extract(context_json, '$.why') = ?5
                              OR (json_extract(context_json, '$.by') = 'makibad'
                                  AND json_extract(context_json, '$.stop_line') = ?6))
                         AND answered_at IS NOT NULL
                         AND id = {})",
                    newest_answered_sql("?2", "?4")
                ),
                params![
                    id,
                    run,
                    crate::spec::AGENT_PERSON,
                    question,
                    reason,
                    super::tracked_files::LINE
                ],
                |r| r.get(0),
            )
            .map_err(internal)?,
    };
    if found {
        return Ok(());
    }
    Err(refuse(
        ErrorKind::Conflict,
        format!("no recorded yes: the person has not answered yes to abandoning {task}"),
        format!(
            "pending add, for the task, the question {question:?} with the reason as why, \
             escalate it, have the person answer it in their own shell (makiba answer <id> yes), \
             and close with --abandon, --reason and --pending; or the person closes it with \
             makiba close {task} --abandon"
        ),
    ))
}

/// The record of a limit the person accepted for the run `run` of `task` (Issue 320), or the
/// refusal: the person's word (the person's own key, or the pending entry `pending` of the run
/// that the person answered yes, asking `limit_question` with `reason` as its `why`, made at or
/// after the worker's last diff review) and a `pr_merged` of the run's current pull request.
fn accepted_limit(
    w: &StateWriter,
    role: Role,
    task: &str,
    run: i64,
    finding: &str,
    reason: &str,
    pending: Option<i64>,
) -> Result<Value, DoorError> {
    let c = w.conn();
    // The worker's last diff review, read as `report` reads it.
    let review: Option<(i64, String, Value)> = c
        .query_row(
            "SELECT id, received_at, result_json FROM commands
             WHERE verb = 'review' AND actor = ?1 AND status = 'done'
               AND json_extract(result_json, '$.result.kind') = 'diff'
             ORDER BY id DESC LIMIT 1",
            [worker_agent_id(task)],
            |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?)),
        )
        .optional()
        .map_err(internal)?
        .map(|(id, at, text)| (id, at, serde_json::from_str(&text).unwrap_or(Value::Null)));
    let question = limit_question(task, finding);
    let no_word = || {
        refuse(
            ErrorKind::Conflict,
            format!(
                "no accepted limit: the person has not answered yes to the limit's question of {task}"
            ),
            format!(
                "pending add, for the task, the question {question:?} with the reason as why, \
                 escalate it, and close with --pending once the person answers yes"
            ),
        )
    };
    let answered_at: Option<String> = match pending {
        None if role == Role::Person => None,
        None => return Err(no_word()),
        Some(id) => {
            let entry: Option<(String, String)> = c
                .query_row(
                    "SELECT created_at, answered_at FROM pending
                     WHERE id = ?1 AND run_id = ?2 AND kind = 'question' AND status = 'answered'
                       AND answer = 'yes' AND answered_by = ?3 AND question = ?4
                       AND json_extract(context_json, '$.why') = ?5 AND answered_at IS NOT NULL",
                    params![id, run, crate::spec::AGENT_PERSON, question, reason],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(internal)?;
            let Some((created, answered)) = entry else {
                return Err(no_word());
            };
            if review.as_ref().is_some_and(|(_, at, _)| created < *at) {
                return Err(refuse(
                    ErrorKind::Conflict,
                    format!("pending entry {id} was asked before the last diff review of {task}"),
                    "ask the person again about the last review",
                ));
            }
            Some(answered)
        }
    };
    let merge: Option<(i64, Value)> = c
        .query_row(
            &format!(
                "SELECT e.id, e.payload_json FROM events e JOIN runs r ON r.id = e.run_id
                 WHERE e.run_id = ?1 AND e.kind = 'pr_merged' AND {}
                 ORDER BY e.id DESC LIMIT 1",
                super::belt::is_current_pr_sql(
                    "r",
                    "json_extract(e.payload_json, '$.repo')",
                    "json_extract(e.payload_json, '$.pr')"
                )
            ),
            [run],
            |r| Ok((r.get(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(internal)?
        .map(|(id, p)| (id, serde_json::from_str(&p).unwrap_or(Value::Null)));
    let Some((merge_id, merged)) = merge else {
        return Err(refuse(
            ErrorKind::Conflict,
            format!("task {task:?} has no merge of its current pull request recorded"),
            "close with --abandon and a --reason, or wait for the merge to be recorded",
        ));
    };
    let read = review.map(|(id, _, r)| {
        json!({
            "command_id": id,
            "head": r["result"]["head"],
            "findings": r["result"]["findings"],
        })
    });
    Ok(json!({
        "finding": finding,
        "reason": reason,
        "accepted_by": crate::spec::AGENT_PERSON,
        "pending_id": pending,
        "answered_at": answered_at,
        "review": read,
        "merge": {
            "event_id": merge_id,
            "repo": merged["repo"],
            "pr": merged["pr"],
            "merge_commit": merged["merge_commit"],
        },
    }))
}

/// Refuse a close (without `--abandon`) while a code worktree of the run holds unsaved work.
fn unsaved_work(w: &StateWriter, run: i64) -> Result<(), DoorError> {
    let rows: Vec<(String, String, String, String)> = w
        .conn()
        .prepare(
            "SELECT DISTINCT l.worktree, r.task_id, COALESCE(p.slug, ''),
                    COALESCE(r.branch, 'makiba/' || r.task_id)
             FROM run_launch l JOIN runs r ON r.id = l.run_id
             LEFT JOIN projects p ON p.id = r.project_id
             WHERE l.run_id = ?1 AND l.kind = 'code'",
        )
        .and_then(|mut st| {
            st.query_map([run], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<rusqlite::Result<_>>()
        })
        .map_err(internal)?;
    // The run's git folder is in the state folder, beside `state.db` (Issue 241).
    let state = w.conn().path().map(Path::new).and_then(Path::parent);
    let places = super::prepare::Places::from_env(state.unwrap_or(Path::new("")));
    for (p, task, project, branch) in &rows {
        let p = Path::new(p);
        if !p.exists() {
            continue;
        }
        let gitdir = super::run_repo::dir(&places.settings, task);
        let repo = places.repos.join(project);
        if let Some(why) = super::close::unsaved(&gitdir, p, &repo, branch) {
            return Err(refuse(
                ErrorKind::Conflict,
                why,
                "push the work (commit it first), or close with --abandon, which removes the \
                 worktree and keeps its branch in the project's repository",
            ));
        }
    }
    Ok(())
}

/// `pr opened|pushed|rerun` (spec section 12): the event, the older watches of the PR `superseded`
/// and the watch of the new head, as `prwatch::register` does in one transaction. `base_merge`:
/// the door found the pushed head to be a merge commit of the base onto the head recorded before
/// (Issues 358, 1194). makibad's own
/// update on its queue readiness judgement records its head through this too (`push.rs`, Issue
/// 475), in the transaction of the update's end.
pub(super) fn pr(w: &StateWriter, args: &Value, base_merge: bool) -> Response {
    let state = str_arg(args, "state")?;
    let kind = match state {
        "opened" => "pr_opened",
        "pushed" => "fix_pushed",
        "rerun" => "ci_rerun",
        _ => {
            return Err(usage(format!(
                "state is opened, pushed or rerun, not {state:?}"
            )));
        }
    };
    let repo = str_arg(args, "repo")?;
    let repo_ok = repo.split_once('/').is_some_and(|(o, n)| {
        let part = |s: &str| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        };
        part(o) && part(n)
    });
    if !repo_ok {
        return Err(usage(format!("repo is owner/name, not {repo:?}")));
    }
    let number = args
        .get("pr")
        .and_then(Value::as_i64)
        .filter(|n| *n > 0)
        .ok_or_else(|| usage("the argument pr (a pull request number) is missing"))?;
    let head = str_arg(args, "head")?;
    if head.len() != 40 || !head.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')) {
        return Err(usage(format!(
            "head is a full commit id (40 lowercase hex), not {head:?}"
        )));
    }
    let task = str_arg(args, "task")?;
    if !run_exists(w, task)? {
        return Err(refuse(ErrorKind::NotFound, format!("no task {task:?}"), ""));
    }
    head_on_branch(w, task, repo, number, head)?;
    if kind == "ci_rerun" {
        // Issue 375: the same head watched again after a rerun of its failed jobs. No new head
        // is recorded, so neither the check before CI nor the belt reads it.
        use super::prwatch::RerunRefused;
        let short = |h: &str| h[..h.len().min(12)].to_string();
        return match super::prwatch::rerun(w, task, repo, number, head).map_err(internal)? {
            Ok(r) => Ok(json!({"watch_id": r.watch_id, "status": r.status})),
            Err(RerunRefused::NotRecorded) => Err(refuse(
                ErrorKind::NotFound,
                format!("{repo}#{number} was never recorded at {}", short(head)),
                "record the head with pr opened or pushed; rerun watches a head already recorded",
            )),
            Err(RerunRefused::NotCurrent(current)) => Err(refuse(
                ErrorKind::Conflict,
                format!(
                    "the head recorded last for {repo}#{number} is {}, not {}; a rerun is watched only on the pull request's current head",
                    short(&current),
                    short(head)
                ),
                "",
            )),
            Err(RerunRefused::Passed) => Err(refuse(
                ErrorKind::Conflict,
                format!(
                    "CI already passed for {repo}#{number} at {}; there is nothing to rerun",
                    short(head)
                ),
                "",
            )),
        };
    }
    // Issue 431 [R1]: the run's current pull request stays current while makibad's merge act on it
    // awaits its landing, so the PR watch, which follows the current one, reads that landing.
    let current: Option<(Option<String>, Option<i64>)> = w
        .conn()
        .query_row(
            &format!(
                "SELECT {}, {} FROM runs r WHERE r.task_id = ?1",
                super::belt::current_pr_sql("r", "repo"),
                super::belt::current_pr_sql("r", "pr")
            ),
            [task],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(internal)?;
    let follows_it = matches!(&current, Some((Some(crepo), Some(cpr)))
        if crepo.eq_ignore_ascii_case(repo) && *cpr == number);
    if let Some((Some(crepo), Some(cpr))) = current
        && !(crepo.eq_ignore_ascii_case(repo) && cpr == number)
        && let Some(a) = act_awaiting(w.conn(), &crepo, cpr).map_err(internal)?
    {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "{crepo}#{cpr}, the current pull request of {task}, has a merge act of makibad awaiting its landing (attempt {}); {repo}#{number} was not recorded",
                a.attempt
            ),
            "wait for its landing, or for the queue to drop it",
        ));
    }
    // Issue 1976: a held task takes up no pull request whose merge act awaits its landing, so a
    // hold and an act in flight never stand together (as `merge_hold` refuses a hold over one).
    if !follows_it
        && let Some(hold) = super::auto_merge::kept_hold(w.conn(), task).map_err(internal)?
        && let Some(a) = act_awaiting(w.conn(), repo, number).map_err(internal)?
    {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "{repo}#{number} has a merge act of makibad awaiting its landing (attempt {}) and task {task} is held (hold {hold}); {repo}#{number} was not recorded",
                a.attempt
            ),
            "wait for the act's notice, or lift the hold first",
        ));
    }
    // Issue 431 [R4]: a queue entry makibad made is bound to its head; a new head recorded for the
    // pull request ends that queue act.
    let dequeued = match act_awaiting(w.conn(), repo, number).map_err(internal)? {
        Some(a) if kind == "fix_pushed" && a.queue && a.head != head => Some(a),
        _ => None,
    };
    let base_merge = base_merge && kind == "fix_pushed";
    let r = super::prwatch::register_with(w, kind, task, repo, number, head, base_merge)
        .map_err(internal)?;
    if let Some(a) = dequeued {
        merge_dequeued(w, task, repo, number, &a, "head recorded").map_err(internal)?;
    }
    // Issue 432: a pending merge of another head of this pull request, or of the pull request this
    // one replaces as the run's current one, is no longer what the person would approve.
    withdraw_merge_entries(
        w,
        task,
        repo,
        number,
        Some(head),
        true,
        &format!("a new head {} was recorded", &head[..12]),
    )
    .map_err(internal)?;
    // The belt (Issue 282): the stops of an older head go, and a fix that reaches the range's
    // `budget_fixes` is a stop of the task; a merge of the base is no fix (Issues 358, 1194). The
    // push is recorded whatever the count.
    super::belt::head_recorded(w, task, repo, number, head).map_err(internal)?;
    Ok(json!({"watch_id": r.watch_id, "status": r.status}))
}

/// Issue 1188: `pr` names the task whose branch holds the head. makibad's own push records of
/// `head` in `repo` (`branch_pushed`, `branch_updated`, through their run's project whose origin
/// names `repo`) that put it only on branches other than the run's refuse the call, naming the
/// task of the newest such record. No record of the head in `repo` lets it through here; the pull
/// request's head branch at GitHub is compared before, outside the lock (Issue 1189,
/// `pr_before_ci`, `pr_head_branch`). The run's branch is `makiba/<task>` when it has none, as
/// push.rs takes it.
fn head_on_branch(
    w: &StateWriter,
    task: &str,
    repo: &str,
    number: i64,
    head: &str,
) -> Result<(), DoorError> {
    let c = w.conn();
    let mine: String = c
        .query_row(
            "SELECT COALESCE(branch, 'makiba/' || task_id) FROM runs WHERE task_id = ?1",
            [task],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let rows: Vec<(String, Option<String>, Option<String>)> = c
        .prepare(
            "SELECT r.task_id, json_extract(e.payload_json, '$.branch'), p.origin_url
               FROM events e JOIN runs r ON r.id = e.run_id
               JOIN projects p ON p.id = r.project_id
              WHERE (e.kind = 'branch_pushed' AND json_extract(e.payload_json, '$.head') = ?1)
                 OR (e.kind = 'branch_updated' AND json_extract(e.payload_json, '$.new') = ?1)
              ORDER BY e.id DESC",
        )
        .and_then(|mut st| {
            st.query_map([head], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()
        })
        .map_err(internal)?;
    let here: Vec<(String, String)> = rows
        .into_iter()
        .filter(|(_, _, url)| {
            url.as_deref()
                .and_then(super::triage::owner_repo_from_url)
                .is_some_and(|r| r.eq_ignore_ascii_case(repo))
        })
        .filter_map(|(t, b, _)| Some((t, b?)))
        .collect();
    match here.first() {
        Some((owner, branch)) if !here.iter().any(|(_, b)| *b == mine) => Err(refuse(
            ErrorKind::Conflict,
            format!(
                "{repo}#{number}: the head {} was pushed on {branch}, the branch of {owner}, not on {mine}, the branch of {task}; nothing was recorded",
                &head[..12]
            ),
            format!("record it with task {owner}"),
        )),
        _ => Ok(()),
    }
}

/// The four headings of a raw note (skills/curate, roles/curator).
const NOTE_HEADINGS: [&str; 4] = [
    "## Facts",
    "## Judgment",
    "## Grounds",
    "## Where it applies",
];

/// Refuse a raw note that lacks one of the four headings.
fn note_headings(text: &str) -> Result<(), DoorError> {
    let missing: Vec<&str> = NOTE_HEADINGS
        .into_iter()
        .filter(|h| !text.lines().any(|l| l.trim_end() == *h))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    Err(usage(format!(
        "a raw note has the four headings {}; missing: {}",
        NOTE_HEADINGS.join(", "),
        missing.join(", ")
    )))
}

/// `note` (spec section 12, Issue 189): the secretary's raw note, saved by `makibad` as
/// `<knowledge>/raw/<date>-<topic>[-n].md`: `Task: <task_id>` first, then `Issue: <owner/name>#<n>`
/// if the run has an Issue on a GitHub project. The same idem returns the first file by replay.
// ponytail: makibad dying between the file's publication and the commit leaves the note without
// its record, so a retry of the same idem saves a second copy (never a lost note). A stored
// intent reconciled at start would close it.
pub(super) fn note(w: &StateWriter, actor: &str, args: &Value) -> Response {
    let task = str_arg(args, "task")?;
    let topic = str_arg(args, "topic")?;
    let text = str_arg(args, "text")?;
    kebab("topic", topic)?;
    note_headings(text)?;
    if !run_exists(w, task)? {
        return Err(refuse(ErrorKind::NotFound, format!("no task {task:?}"), ""));
    }
    let date: String = w
        .conn()
        .query_row("SELECT date('now', 'localtime')", [], |r| r.get(0))
        .map_err(internal)?;
    // Issue 546: the run's Issue, `<owner/name>#<n>`, from its `<slug>#<n>` and the project's
    // GitHub URL; none when it has no Issue or its project no such URL.
    let issues: Vec<String> = {
        let c = w.conn();
        let mut q = c
            .prepare(
                "SELECT j.value, p.origin_url FROM runs r
                   JOIN json_each(CASE WHEN json_valid(r.issue_refs) THEN r.issue_refs ELSE '[]' END) j
                   LEFT JOIN projects p ON p.slug = substr(j.value, 1, instr(j.value, '#') - 1)
                  WHERE r.task_id = ?1 ORDER BY j.key",
            )
            .map_err(internal)?;
        let rows = q
            .query_map([task], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .map_err(internal)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(internal)?;
        rows.into_iter()
            .filter_map(|(r, url)| {
                let (_, n) = r.rsplit_once('#')?;
                let repo = super::triage::owner_repo_from_url(url.as_deref()?)?;
                Some(format!("Issue: {repo}#{n}\n"))
            })
            .collect()
    };
    let mut body = format!("Task: {task}\n{}\n{text}", issues.concat());
    if !body.ends_with('\n') {
        body.push('\n');
    }
    let raw = super::curator::knowledge_dir().join("raw");
    let name = save_note(&raw, &format!("{date}-{topic}"), &body)
        .map_err(|e| internal(format!("cannot save the note in {}: {e}", raw.display())))?;
    let file = format!("raw/{name}");
    let payload = json!({"task_id": task, "file": file});
    if let Err(e) = w.append_event(&NewEvent {
        kind: "raw_note_saved",
        actor: Some(actor),
        payload: Some(&payload),
        run_task_id: Some(task),
        ..Default::default()
    }) {
        let _ = std::fs::remove_file(raw.join(&name));
        return Err(internal(e));
    }
    Ok(json!({"file": file}))
}

/// English kebab-case: a-z, 0-9, single dashes, at most 64.
fn kebab(what: &str, s: &str) -> Result<(), DoorError> {
    let ok = s.len() <= 64
        && s.split('-').all(|p| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        });
    if ok {
        Ok(())
    } else {
        Err(usage(format!(
            "{what} is English kebab-case (a-z, 0-9, single dashes, at most 64), not {s:?}"
        )))
    }
}

/// `candidate` (spec section 12, Issue 191): the person's decision on a skill candidate, written
/// by `makibad` into the entry of `pattern` in `<knowledge>/skill-candidates.md`. The file is
/// replaced whole; `undo` gets its old bytes for the door to put back if the record fails.
// ponytail: makibad dying between the rename and the commit leaves the decision in the file without
// its record; a retry is then `conflict`, which tells the truth about the file. A stored intent
// reconciled at start would close it.
fn candidate(
    w: &StateWriter,
    actor: &str,
    args: &Value,
    undo: &mut Vec<(PathBuf, Option<Vec<u8>>)>,
) -> Response {
    let pattern = str_arg(args, "pattern")?;
    let decision = str_arg(args, "decision")?;
    let reason = str_arg(args, "reason")?.trim();
    kebab("pattern", pattern)?;
    // The words of skills/curate.
    let status = match decision {
        "approved" | "rejected" | "deferred" => decision.to_string(),
        d => match d.strip_prefix("into-") {
            Some(skill) => {
                kebab("the skill of into-<skill>", skill)?;
                format!("merged-into-{skill}")
            }
            None => {
                return Err(usage(format!(
                    "decision is approved, rejected, deferred or into-<skill>, not {d:?}"
                )));
            }
        },
    };
    if reason.is_empty() || reason.chars().any(char::is_control) {
        return Err(usage("reason is one line of text, not blank"));
    }
    if curator_at_work(w)? {
        return Err(refuse(
            ErrorKind::Conflict,
            "the curator is at work and may be writing skill-candidates.md; nothing was written",
            "decide after its report, once it has ended",
        ));
    }
    let path = super::curator::knowledge_dir().join(CANDIDATES_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(refuse(
                ErrorKind::NotFound,
                format!("no {CANDIDATES_FILE}, so no pattern {pattern:?}"),
                "",
            ));
        }
        Err(e) => return Err(internal(format!("cannot read {}: {e}", path.display()))),
    };
    let decided: String = w
        .conn()
        .query_row("SELECT date('now', 'localtime')", [], |r| r.get(0))
        .map_err(internal)?;
    let new = decide_entry(&text, pattern, &status, &decided, reason)?;
    let payload =
        json!({"pattern": pattern, "status": status, "decided": decided, "reason": reason});
    w.append_event(&NewEvent {
        kind: "skill_candidate_decided",
        actor: Some(actor),
        payload: Some(&payload),
        ..Default::default()
    })
    .map_err(internal)?;
    replace_file(&path, new.as_bytes())
        .map_err(|e| internal(format!("cannot write {}: {e}", path.display())))?;
    undo.push((path, Some(text.into_bytes())));
    Ok(payload)
}

/// `goal` (spec section 12, Issue 271): `show`, `check` and `place` a project's goal ledger
/// (`docs/goals.md`). Only a draft the ledger's own parser accepts is written, and it is read back
/// with the loader the scan uses; the old file is kept beside it as `<repo>.md.prev`. The file is
/// written outside the transaction: `undo` gets its old bytes (none: it was absent) for the door
/// to put back if the record fails.
fn goal(
    w: &StateWriter,
    actor: &str,
    args: &Value,
    undo: &mut Vec<(PathBuf, Option<Vec<u8>>)>,
) -> Response {
    use crate::work_discovery::goals::{GoalStatus, load_goals, parse_ledger, split_slug};
    let action = str_arg(args, "action")?;
    let repo = str_arg(args, "repo")?;
    let Some((owner, name)) = split_slug(repo) else {
        return Err(usage(format!("repo is OWNER/NAME, not {repo:?}")));
    };
    let slug = format!("{owner}/{name}");
    let dir = crate::cli::goals_dir();
    let clauses = |c: &[crate::work_discovery::goals::Clause]| -> Vec<Value> {
        c.iter().map(|c| c.to_json()).collect()
    };
    let invalid = |e: String| usage(format!("the ledger is not valid: {e}"));
    let before = load_goals(&dir, &slug);
    let target = dir.join(&owner).join(format!("{name}.md"));
    match action {
        "show" => {
            let text = before
                .path
                .as_ref()
                .and_then(|p| std::fs::read_to_string(p).ok());
            let placed: Option<(String, String)> = w
                .conn()
                .query_row(
                    "SELECT actor, occurred_at FROM events WHERE kind = 'goal_ledger_placed'
                     AND json_extract(payload_json, '$.repo') = ?1 ORDER BY id DESC LIMIT 1",
                    [&slug],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(internal)?;
            let status = match before.status {
                GoalStatus::Ok => "ok",
                GoalStatus::Unset => "unset",
                GoalStatus::Error => "error",
            };
            Ok(
                json!({"repo": slug, "status": status, "text": text, "clauses": clauses(&before.clauses),
                      "error": before.error, "placed_by": placed.as_ref().map(|p| &p.0),
                      "placed_at": placed.as_ref().map(|p| &p.1)}),
            )
        }
        "check" | "place" => {
            let text = str_arg(args, "text")?;
            let parsed = parse_ledger(text).map_err(invalid)?;
            if action == "check" {
                return Ok(json!({"repo": slug, "status": "valid", "clauses": clauses(&parsed)}));
            }
            // A file under another case of the name, or in a folder of another case, is the
            // loader's error: it is not replaced behind the person's back.
            if before.path.as_deref().is_some_and(|p| p != target) {
                return Err(refuse(
                    ErrorKind::Conflict,
                    format!(
                        "the ledger of {slug} is at {:?}, not {}; nothing was written",
                        before.path.unwrap_or_default(),
                        target.display()
                    ),
                    "rename it by hand, the case of the name must be lower case",
                ));
            }
            if before
                .error
                .as_deref()
                .is_some_and(|e| e.starts_with("goals dir unreadable"))
            {
                return Err(internal(before.error.unwrap_or_default()));
            }
            let old = match std::fs::read(&target) {
                Ok(b) => Some(b),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(internal(format!("cannot read {}: {e}", target.display()))),
            };
            let payload = json!({
                "repo": slug, "clauses": parsed.len(), "bytes": text.len(),
                "by": actor,
                "previous_sha256": old.as_ref().map(|b| hex_sha256(b)),
                "previous_clauses": (before.status == GoalStatus::Ok).then_some(before.clauses.len()),
            });
            w.append_event(&NewEvent {
                kind: "goal_ledger_placed",
                actor: Some(actor),
                payload: Some(&payload),
                ..Default::default()
            })
            .map_err(internal)?;
            let io =
                |e: std::io::Error| internal(format!("cannot write {}: {e}", target.display()));
            std::fs::create_dir_all(target.parent().unwrap_or(&dir)).map_err(io)?;
            // Each file's old bytes (or absence) are noted before it is written, so a failure at
            // any step, or a record that does not stand, puts every file back.
            let prev = target.with_file_name(format!("{name}.md.prev"));
            let restore = |undo: &mut Vec<(PathBuf, Option<Vec<u8>>)>| {
                for (path, old) in undo.drain(..).rev() {
                    let _ = match old {
                        Some(old) => replace_file(&path, &old),
                        None => std::fs::remove_file(&path),
                    };
                }
            };
            if let Some(old) = &old {
                let was = std::fs::read(&prev).ok();
                undo.push((prev.clone(), was));
                if let Err(e) = replace_file(&prev, old) {
                    restore(undo);
                    return Err(io(e));
                }
            }
            undo.push((target.clone(), old.clone()));
            if let Err(e) = replace_file(&target, text.as_bytes()) {
                restore(undo);
                return Err(io(e));
            }
            let after = load_goals(&dir, &slug);
            if after.status != GoalStatus::Ok || after.clauses != parsed {
                // An error is not unsaved by the door: put the old files back here.
                restore(undo);
                return Err(internal(format!(
                    "the placed ledger does not read back ({}); it was not kept",
                    after.error.unwrap_or_default()
                )));
            }
            Ok(
                json!({"repo": slug, "status": "placed", "clauses": clauses(&after.clauses),
                      "previous": payload["previous_clauses"], "by": actor}),
            )
        }
        a => Err(usage(format!("action is show, check or place, not {a:?}"))),
    }
}

const CANDIDATES_FILE: &str = "skill-candidates.md";

/// Whether a curator may be writing the knowledge folder: a launch under way, or a curator key
/// not yet revoked (`makibad` revokes it when the curator reported or ended). The door's
/// transaction holds the write lock, so no launch can be added before the file is replaced.
fn curator_at_work(w: &StateWriter) -> Result<bool, DoorError> {
    w.conn()
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM run_launch
                            WHERE role = 'curator' AND stage NOT IN ('verified', 'failed'))
                 OR EXISTS (SELECT 1 FROM agents WHERE role = 'curator' AND revoked_at IS NULL)",
            [],
            |r| r.get(0),
        )
        .map_err(internal)
}

/// The lines of an entry of `skill-candidates.md` (skills/curate, roles/curator).
const CANDIDATE_KEYS: [&str; 8] = [
    "pattern", "date", "notes", "when", "skill", "status", "decided", "reason",
];

/// A line `<key>: <value>`, after leading spaces and an optional `- `: the key and the byte
/// offset just past its `:`.
fn candidate_field(line: &str) -> Option<(&str, usize)> {
    let body = line.trim_start();
    let body = body.strip_prefix("- ").unwrap_or(body);
    let (key, _) = body.split_once(':')?;
    let key = CANDIDATE_KEYS.into_iter().find(|k| *k == key)?;
    Some((key, line.len() - body.len() + key.len() + 1))
}

/// `text` with the `status`, `decided` and `reason` values of the one open entry of `pattern`
/// replaced; every other byte as it was. An entry is open while its status is `pending` or
/// `deferred` (held by the person, Issue 270); entries already decided stay beside it as history
/// when the pattern returned. A held entry is not held again.
fn decide_entry(
    text: &str,
    pattern: &str,
    status: &str,
    decided: &str,
    reason: &str,
) -> Result<String, DoorError> {
    let mut lines: Vec<String> = text.split_inclusive('\n').map(String::from).collect();
    let value = |line: &str, at: usize| line[at..].trim().to_string();
    let starts: Vec<usize> = (0..lines.len())
        .filter(|i| candidate_field(&lines[*i]).is_some_and(|(k, _)| k == "pattern"))
        .collect();
    let ours: Vec<(usize, usize)> = starts
        .iter()
        .enumerate()
        .filter(|(_, i)| {
            let (_, at) = candidate_field(&lines[**i]).unwrap();
            let v = value(&lines[**i], at);
            v.strip_prefix('`')
                .and_then(|v| v.strip_suffix('`'))
                .unwrap_or(&v)
                == pattern
        })
        .map(|(n, i)| (*i, starts.get(n + 1).copied().unwrap_or(lines.len())))
        .collect();
    if ours.is_empty() {
        return Err(refuse(
            ErrorKind::NotFound,
            format!("no entry of pattern {pattern:?} in {CANDIDATES_FILE}"),
            "",
        ));
    }
    // Each entry's three lines (the line and the offset past its key), and its status as written.
    let mut entries: Vec<(Vec<(usize, usize)>, String)> = Vec::new();
    for (from, to) in &ours {
        let mut at = Vec::new();
        for key in ["status", "decided", "reason"] {
            let Some(found) = (*from..*to).find_map(|i| {
                candidate_field(&lines[i])
                    .filter(|(k, _)| *k == key)
                    .map(|(_, at)| (i, at))
            }) else {
                return Err(refuse(
                    ErrorKind::Conflict,
                    format!(
                        "an entry of pattern {pattern:?} has no {key} line; nothing was written"
                    ),
                    "",
                ));
            };
            at.push(found);
        }
        let was = value(&lines[at[0].0], at[0].1);
        entries.push((at, was));
    }
    let open: Vec<&(Vec<(usize, usize)>, String)> = entries
        .iter()
        .filter(|(_, was)| was == "pending" || was == "deferred")
        .collect();
    let (at, was) = match open[..] {
        [] => {
            return Err(refuse(
                ErrorKind::Conflict,
                format!(
                    "the entry of pattern {pattern:?} is decided already: {}",
                    entries.last().map_or("", |(_, was)| was)
                ),
                "",
            ));
        }
        [one] => one,
        _ => {
            return Err(refuse(
                ErrorKind::Conflict,
                format!(
                    "{} open entries of pattern {pattern:?} in {CANDIDATES_FILE}; nothing was written",
                    open.len()
                ),
                "the curator must merge them into one",
            ));
        }
    };
    if status == "deferred" && was == "deferred" {
        return Err(refuse(
            ErrorKind::Conflict,
            format!("the entry of pattern {pattern:?} is deferred already"),
            "decide it with approved, rejected or into-<skill>",
        ));
    }
    let set: Vec<(usize, usize, &str)> = at
        .iter()
        .zip([status, decided, reason])
        .map(|((i, at), new)| (*i, *at, new))
        .collect();
    for (i, at, new) in set {
        let line = &lines[i];
        let body = line.trim_end_matches(['\n', '\r']);
        let end = &line[body.len()..];
        lines[i] = format!("{} {new}{end}", &line[..at]);
    }
    Ok(lines.concat())
}

/// Replace `path` whole: `bytes` go to a dot file beside it, flushed, then renamed over it, so a
/// reader sees the old file or the new one, never a part.
fn replace_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let staged = path.with_file_name(format!(".{name}-{}", random_key()?));
    let r = (|| {
        let mut f = std::fs::File::create(&staged)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&staged, path)
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    r
}

/// Write `body` whole to a staging file (a dot name, which the curator's count skips), then
/// publish it under the first free `<stem>.md`, `<stem>-2.md`, ... by a hard link, which never
/// replaces a file. A name in `raw/archive/` is not free. Returns the name.
fn save_note(raw: &Path, stem: &str, body: &str) -> std::io::Result<String> {
    std::fs::create_dir_all(raw)?;
    let staged = raw.join(format!(".note-{}", random_key()?));
    std::fs::write(&staged, body)?;
    let r = publish_note(raw, stem, &staged);
    let _ = std::fs::remove_file(&staged);
    r
}

fn publish_note(raw: &Path, stem: &str, staged: &Path) -> std::io::Result<String> {
    let archived = |name: &str| raw.join("archive").join(name).try_exists();
    for n in 1..=1000 {
        let name = match n {
            1 => format!("{stem}.md"),
            n => format!("{stem}-{n}.md"),
        };
        if archived(&name)? {
            continue;
        }
        match std::fs::hard_link(staged, raw.join(&name)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
        // The curator moved `raw/<name>` to the archive between the check and the link.
        if archived(&name)? {
            let _ = std::fs::remove_file(raw.join(&name));
            continue;
        }
        return Ok(name);
    }
    Err(std::io::Error::other(format!("no free name for {stem}")))
}

/// `push` (Issue 190): accepted for a run that has a code worktree; `makibad` pushes it on a
/// thread of its own (push.rs) and ends the command `done` or `failed` with a notice.
fn push(w: &StateWriter, args: &Value) -> Response {
    let task = str_arg(args, "task")?;
    // Issue 307: `head`, the branch's test commit pushed alone (push.rs checks it is that).
    if let Some(h) = args.get("head").filter(|h| !h.is_null()) {
        let ok = h.as_str().is_some_and(|h| {
            h.len() == 40 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        });
        if !ok {
            return Err(usage(format!(
                "head is a full commit id (40 lowercase hex), not {h}"
            )));
        }
    }
    let worktree: Option<Option<String>> = w
        .conn()
        .query_row(
            "SELECT (SELECT worktree FROM run_launch WHERE run_id = r.id AND kind = 'code'
                     ORDER BY id DESC LIMIT 1)
             FROM runs r WHERE r.task_id = ?1",
            [task],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    match worktree {
        None => Err(refuse(ErrorKind::NotFound, format!("no task {task:?}"), "")),
        Some(None) => Err(refuse(
            ErrorKind::Conflict,
            format!("task {task:?} has no code worktree to push"),
            "",
        )),
        Some(Some(_)) => Ok(json!({"task": task, "status": "accepted"})),
    }
}

/// `update` (Issue 183): `base` a valid branch name, then accepted as `push` is; `makibad` merges
/// `origin/<base>` into the branch and pushes it on a thread of its own (push.rs).
fn update(w: &StateWriter, args: &Value) -> Response {
    let base = str_arg(args, "base")?;
    let valid = !base.starts_with('-')
        && std::process::Command::new("git")
            .args(["check-ref-format", "--branch", base])
            .stdin(std::process::Stdio::null())
            .output()
            .is_ok_and(|o| o.status.success());
    if !valid {
        return Err(refuse(
            ErrorKind::Usage,
            format!("{base:?} is not a branch name"),
            "",
        ));
    }
    push(w, args).map(|mut v| {
        v["base"] = base.into();
        v
    })
}

fn show(w: &StateWriter, actor: &str, args: &Value) -> Response {
    let id = args
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| usage("the argument id (a message id) is missing"))?;
    let row: Option<(String, String, String, String)> = w
        .conn()
        .query_row(
            "SELECT sender, recipient, kind, body FROM messages WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((from, to, kind, body)) = row else {
        return Err(refuse(ErrorKind::NotFound, format!("no message {id}"), ""));
    };
    if actor != from && actor != to {
        return Err(refuse(
            ErrorKind::Denied,
            format!("only the sender and the recipient of message {id} may read it"),
            "",
        ));
    }
    Ok(json!({"id": id, "from": from, "to": to, "kind": kind, "body": body}))
}

/// `config` (spec section 12, Issue 48). A set is a `config_set` event in the command's own
/// transaction. `config` is the person's verb alone, so each set is told to the secretary in the same transaction (Issue
/// 612); a project's artifact language has its own notice, which says what to do with it.
/// `left_out` is `read_paths_left_out`'s: it joins the answer, and the notice names its paths
/// (Issue 2118).
fn config(w: &StateWriter, actor: &str, args: &Value, left_out: Option<Value>) -> Response {
    let mut r = config_value(w, actor, args)?;
    if let Some(left_out) = left_out {
        r["left_out"] = left_out;
    }
    let key = r["key"].as_str().unwrap_or_default();
    let own_notice = super::language::kind_of(key).is_some_and(|(_, per_project)| per_project);
    // Nor is a mark of what the person has looked at news for the secretary.
    let own_notice = own_notice || key == PHASE_SEEN_KEY;
    // The two settings of a level have a notice each (`set_asking`).
    let own_notice = own_notice || key == super::settings::ASKING_KEY;
    if args.get("action").and_then(Value::as_str) == Some("set") && !own_notice {
        let project = r["project"].as_str().filter(|p| !p.is_empty());
        let of = project
            .map(|p| format!(" of project {p}"))
            .unwrap_or_default();
        let value = r["value"].as_str().unwrap_or_default();
        let mut body = format!("The person set {key}{of} to {value:?}.");
        if let Some(applies) = r["applies"].as_str() {
            body.push_str(&format!(" It applies {applies}."));
        }
        let left: Vec<String> = r["left_out"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l["path"].as_str())
            .map(|p| format!("{p:?}"))
            .collect();
        if !left.is_empty() {
            body.push_str(&format!(
                " Its launch leaves these out, so its Bash will not get them: {}.",
                left.join(", ")
            ));
        }
        // Issue 2122: the plain words written before the change are not shown until they are
        // added again.
        if key == "conversation_language" {
            let stale: Vec<String> = super::language::stale_entries(w.conn())
                .map_err(internal)?
                .into_iter()
                .map(|(id, task)| format!("#{id} (task {task})"))
                .collect();
            if !stale.is_empty() {
                body.push_str(&format!(
                    " Pending entries {} hold plain words in another language, so the person is shown their English question: add plain again in {value:?} with pending add (the same task and question) for each.",
                    stale.join(", ")
                ));
            }
        }
        person_act(w, None, &body).map_err(internal)?;
    }
    Ok(r)
}

fn config_value(w: &StateWriter, actor: &str, args: &Value) -> Response {
    let key = str_arg(args, "key")?;
    if key == super::project::READS_KEY {
        return read_paths(w, args);
    }
    if super::settings::find(key).is_none() {
        return Err(usage(format!(
            "no setting {key:?}; the settings are {}",
            super::settings::keys().join(", ")
        )));
    }
    let action = str_arg(args, "action")?;
    if !["get", "set"].contains(&action) {
        return Err(usage(format!("action is get or set, not {action:?}")));
    }
    if key == super::project::OWNERS_KEY {
        return allowed_owners(w, actor, action, args);
    }
    if key == super::project::HOSTS_KEY {
        return network_hosts(w, actor, action, args);
    }
    if key == crate::hooks::secretary_reads::PATHS_KEY {
        return secretary_read_paths(w, actor, action, args);
    }
    if key == super::call::KEY {
        return notify_command(w, actor, action, args);
    }
    if key == super::required_checks::KEY {
        return required_checks(w, actor, action, args);
    }
    if key == PHASE_KEY {
        return phase_setting(w, actor, action, args);
    }
    if key == PHASE_SEEN_KEY {
        return phase_seen(w, actor, action, args);
    }
    if key == super::settings::ASKING_KEY {
        return asking_setting(w, actor, action, args);
    }
    if key == super::gate::MODE_KEY {
        return mode_setting(w, actor, action, args);
    }
    if key == super::settings::TRIAGE_LANE_KEY {
        return triage_lane_setting(w, actor, action, args);
    }
    if key == super::settings::CAPACITY_KEY || key == super::settings::RENEW_IDLE_KEY {
        return number_setting(w, key, actor, action, args);
    }
    let Some((kind, per_project)) = super::language::kind_of(key) else {
        return match action {
            "get" => Ok(json!({"key": key, "value": null})),
            _ => Err(internal(format!(
                "config set {key} is not built yet (its environment variable sets it)"
            ))),
        };
    };
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty());
    let project = match (project, per_project) {
        (Some(p), true) => {
            plain_name("project", p)?;
            p
        }
        (None, true) => {
            return Err(usage(format!(
                "{key} is a project's: name it with --project"
            )));
        }
        (Some(_), false) => {
            return Err(usage(format!("{key} is the organization's: no --project")));
        }
        (None, false) => "",
    };
    let shown = |v: Option<&str>| json!({"key": key, "project": project, "value": v});
    if action == "get" {
        let v = super::language::get(w.conn(), project, key).map_err(internal)?;
        return Ok(shown(v.as_deref()));
    }
    let value = str_arg(args, "value")?;
    if super::language::sentence(kind, value).is_none() {
        return Err(usage(format!(
            "{key} is one of {}, not {value:?}",
            super::language::codes(kind).join(", ")
        )));
    }
    let store = || -> crate::db::Result<()> {
        w.append_event(&NewEvent {
            kind: "config_set",
            actor: Some(actor),
            payload: Some(&json!({"project": project, "key": key, "value": value})),
            ..Default::default()
        })?;
        // The secretary opens the project's pull requests and issues (skills makiba:pull-request, makiba:issue).
        if per_project {
            notice_untasked(
                w,
                crate::spec::AGENT_SECRETARY,
                &format!(
                    "The artifact language of project {project} is now {value}: write its pull requests and issues in it."
                ),
            )?;
        }
        Ok(())
    };
    store().map_err(internal)?;
    Ok(shown(Some(value)))
}

/// A set's `expect` (Issue 1426): the value the caller read, `""` for unset. When given, a stored
/// value that differs is refused (`conflict`) and nothing is set: the compare and the append are
/// one transaction under the door's lock, so a set made in between is not replaced unseen.
fn expected(w: &StateWriter, project: &str, key: &str, args: &Value) -> Result<(), DoorError> {
    let Some(expect) = args.get("expect").filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let expect = expect
        .as_str()
        .ok_or_else(|| usage("expect is the value read, as text"))?;
    let now = super::language::get(w.conn(), project, key)
        .map_err(internal)?
        .unwrap_or_default();
    if now == expect {
        return Ok(());
    }
    Err(refuse(
        ErrorKind::Conflict,
        format!("{key} changed since it was read: {now:?}; nothing set"),
        "",
    ))
}

/// `config get|set max_concurrent_workers` (Issue 1740) and `renew_idle_minutes` (Issue 1978): the
/// organization's, a number from 1. Stored as `config_set`; the dispatcher, the belt, the triage
/// and the reads take the first at each use (`dispatch::stored_capacity`), the secretary's renewal
/// the second.
fn number_setting(w: &StateWriter, key: &str, actor: &str, action: &str, args: &Value) -> Response {
    if args
        .get("project")
        .and_then(Value::as_str)
        .is_some_and(|p| !p.is_empty())
    {
        return Err(usage(format!("{key} is the organization's: no --project")));
    }
    let shown = |v: Option<&str>| json!({"key": key, "project": "", "value": v});
    if action == "get" {
        let v = super::language::get(w.conn(), "", key).map_err(internal)?;
        return Ok(shown(v.as_deref()));
    }
    let value = str_arg(args, "value")?;
    let Some(n) = super::dispatch::capacity_value(value) else {
        return Err(usage(format!(
            "{key} is a whole number from 1, not {value:?}"
        )));
    };
    let value = n.to_string();
    w.append_event(&NewEvent {
        kind: "config_set",
        actor: Some(actor),
        payload: Some(&json!({"project": "", "key": key, "value": value})),
        ..Default::default()
    })
    .map_err(internal)?;
    Ok(shown(Some(&value)))
}

/// `config get|set allowed_repo_owners` (Issue 184): the organization's, a comma list of GitHub
/// owners whose repositories the secretary may have fetched. Stored as `config_set`.
fn allowed_owners(w: &StateWriter, actor: &str, action: &str, args: &Value) -> Response {
    let key = super::project::OWNERS_KEY;
    if args
        .get("project")
        .and_then(Value::as_str)
        .is_some_and(|p| !p.is_empty())
    {
        return Err(usage(format!("{key} is the organization's: no --project")));
    }
    let shown = |v: Option<&str>| json!({"key": key, "project": "", "value": v});
    if action == "get" {
        let v = super::language::get(w.conn(), "", key).map_err(internal)?;
        return Ok(shown(v.as_deref()));
    }
    let value = str_arg(args, "value")?;
    expected(w, "", key, args)?;
    let Some(value) = super::project::owners_value(value) else {
        return Err(usage(format!(
            "{key} is a comma list of GitHub owners, not {value:?}"
        )));
    };
    w.append_event(&NewEvent {
        kind: "config_set",
        actor: Some(actor),
        payload: Some(&json!({"project": "", "key": key, "value": value})),
        ..Default::default()
    })
    .map_err(internal)?;
    Ok(shown(Some(&value)))
}

/// `config get|set notify_command` (Issue 272): the organization's, the absolute path of the
/// person's command that calls the person back (docs/design/person-call.md); empty is off. A path
/// an agent could write is refused (`call::check_set`). Stored as `config_set`.
fn notify_command(w: &StateWriter, actor: &str, action: &str, args: &Value) -> Response {
    let key = super::call::KEY;
    if args
        .get("project")
        .and_then(Value::as_str)
        .is_some_and(|p| !p.is_empty())
    {
        return Err(usage(format!("{key} is the organization's: no --project")));
    }
    let shown = |v: Option<&str>| json!({"key": key, "project": "", "value": v});
    if action == "get" {
        let v = super::language::get(w.conn(), "", key).map_err(internal)?;
        return Ok(shown(v.as_deref()));
    }
    let value = str_arg(args, "value")?;
    let state = w
        .conn()
        .path()
        .and_then(|p| Path::new(p).parent().map(Path::to_path_buf))
        .unwrap_or_default();
    super::call::check_set(w.conn(), value, &state).map_err(usage)?;
    w.append_event(&NewEvent {
        kind: "config_set",
        actor: Some(actor),
        payload: Some(&json!({"project": "", "key": key, "value": value})),
        ..Default::default()
    })
    .map_err(internal)?;
    Ok(shown(Some(value)))
}

/// `config get|set network_hosts --project <slug>` (Issue 244): the hosts a project's workers may
/// reach, a comma list of host names, never GitHub's. Stored as `config_set`; a launch reads it
/// when its settings are written, so a running worker keeps the list it was launched with.
fn network_hosts(w: &StateWriter, actor: &str, action: &str, args: &Value) -> Response {
    let key = super::project::HOSTS_KEY;
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| usage(format!("{key} is a project's: name it with --project")))?;
    plain_name("project", project)?;
    let shown = |v: Option<&str>| json!({"key": key, "project": project, "value": v});
    if action == "get" {
        let v = super::language::get(w.conn(), project, key).map_err(internal)?;
        return Ok(shown(v.as_deref()));
    }
    let value = super::project::hosts_value(str_arg(args, "value")?).map_err(usage)?;
    expected(w, project, key, args)?;
    w.append_event(&NewEvent {
        kind: "config_set",
        actor: Some(actor),
        payload: Some(&json!({"project": project, "key": key, "value": value})),
        ..Default::default()
    })
    .map_err(internal)?;
    let mut v = shown(Some(&value));
    v["applies"] = json!(
        "at the next launch of each worker of the project (makiba down, then makiba up, relaunches running ones)"
    );
    Ok(v)
}

/// `config get read_paths --project <slug>` (Issue 1996): the project's kept list of folders under
/// home its workers may read, read by slug whether or not the project is registered yet. No verb
/// sets it: makibad writes it at `setup apply`, from the reviewed tool groups only.
fn read_paths(w: &StateWriter, args: &Value) -> Response {
    let key = super::project::READS_KEY;
    if str_arg(args, "action")? != "get" {
        return Err(refuse(
            ErrorKind::Denied,
            format!("{key} is written by makibad only: makiba setup drafts it"),
            "",
        ));
    }
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| usage(format!("{key} is a project's: name it with --project")))?;
    plain_name("project", project)?;
    let v = super::language::get(w.conn(), project, key).map_err(internal)?;
    Ok(json!({"key": key, "project": project, "value": v}))
}

/// `config get|set secretary_read_paths` (Issue 2011): the folders of the person's the secretary
/// may read, a comma list of absolute paths (`secretary_reads::paths_value`). Stored as
/// `config_set`; the secretary's hook reads the newest at each read, so its file tools take it at
/// once. Its Bash's sandbox reads the paths once, at launch (Issue 2064): an added path reaches
/// Bash at the next launch, and a revoked one renews the secretary at once
/// (`secretary::renew_for_revocation`), in this transaction.
/// `config` is the person's verb alone: the secretary never names a path itself.
fn secretary_read_paths(w: &StateWriter, actor: &str, action: &str, args: &Value) -> Response {
    let key = crate::hooks::secretary_reads::PATHS_KEY;
    if args
        .get("project")
        .and_then(Value::as_str)
        .is_some_and(|p| !p.is_empty())
    {
        return Err(usage(format!("{key} is the organization's: no --project")));
    }
    let shown = |v: Option<&str>| json!({"key": key, "project": "", "value": v});
    if action == "get" {
        let v = super::language::get(w.conn(), "", key).map_err(internal)?;
        return Ok(shown(v.as_deref()));
    }
    let value =
        crate::hooks::secretary_reads::paths_value(str_arg(args, "value")?).map_err(usage)?;
    expected(w, "", key, args)?;
    let old = super::language::get(w.conn(), "", key)
        .map_err(internal)?
        .unwrap_or_default();
    let new = crate::hooks::secretary_reads::named(&value);
    let revoked: Vec<String> = crate::hooks::secretary_reads::named(&old)
        .into_iter()
        .filter(|p| !new.contains(p))
        .map(|p| p.display().to_string())
        .collect();
    w.append_event(&NewEvent {
        kind: "config_set",
        actor: Some(actor),
        payload: Some(&json!({"project": "", "key": key, "value": value})),
        ..Default::default()
    })
    .map_err(internal)?;
    if !revoked.is_empty() {
        super::secretary::renew_for_revocation(w).map_err(internal)?;
    }
    let mut v = shown(Some(&value));
    v["applies"] = json!(read_paths_applies(!revoked.is_empty()));
    v["revoked"] = json!(revoked);
    Ok(v)
}

/// Issue 2096: the `left_out` of a request `args` that sets the secretary's read paths: those its
/// next launch leaves out of what its Bash may read, each with why, as that launch decides it
/// (`prepare::secretary_left_out`); `null` when that cannot be told, so the set stands either
/// way, a revocation too. `None` for any other request, or a value the verb refuses.
fn read_paths_left_out(w: &StateWriter, base: &dyn Base, args: &Value) -> Option<Value> {
    use crate::hooks::secretary_reads;
    let text = |name: &str| args.get(name).and_then(Value::as_str);
    if text("key") != Some(secretary_reads::PATHS_KEY) || text("action") != Some("set") {
        return None;
    }
    let named = secretary_reads::named(&secretary_reads::paths_value(text("value")?).ok()?);
    let left = w
        .opened()
        .and_then(|db| super::prepare::secretary_left_out(&named, db, &base.worker_denies()));
    let Some(left) = left else {
        return Some(Value::Null);
    };
    Some(
        left.into_iter()
            .map(|l| {
                let mut record = json!({"path": l.path, "why": l.why, "reason": l.reason});
                if let Some(entry) = l.entry {
                    record["entry"] = json!(entry);
                }
                record
            })
            .collect(),
    )
}

/// When a change of `secretary_read_paths` reaches the secretary (Issue 2064): its file tools at
/// once, its Bash at its next launch, which a revocation begins at once.
fn read_paths_applies(revoked: bool) -> &'static str {
    if revoked {
        "at once to the secretary's Read, Grep and Glob; to its Bash when the secretary is renewed, which this change began: makibad ends the running secretary without waiting for it to be idle, and its Bash may read the revoked paths until then"
    } else {
        "at once to the secretary's Read, Grep and Glob; to its Bash at the secretary's next launch (makiba down --secretary and makiba up launch it now)"
    }
}

/// `config get|set required_checks --project <slug>` (Issue 621): the checks the project's
/// default branch is expected to require, a comma list of check names. Stored as `config_set`;
/// the merge verb compares it with the newest read of the branch (`required_checks::refusal`).
fn required_checks(w: &StateWriter, actor: &str, action: &str, args: &Value) -> Response {
    let key = super::required_checks::KEY;
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| usage(format!("{key} is a project's: name it with --project")))?;
    plain_name("project", project)?;
    let shown = |v: Option<&str>| json!({"key": key, "project": project, "value": v});
    if action == "get" {
        let v = super::language::get(w.conn(), project, key).map_err(internal)?;
        return Ok(shown(v.as_deref()));
    }
    let value = super::required_checks::value(str_arg(args, "value")?).map_err(usage)?;
    expected(w, project, key, args)?;
    w.append_event(&NewEvent {
        kind: "config_set",
        actor: Some(actor),
        payload: Some(&json!({"project": project, "key": key, "value": value})),
        ..Default::default()
    })
    .map_err(internal)?;
    let mut v = shown(Some(&value));
    v["applies"] = json!("to the next merge request, against the newest read of the branch");
    Ok(v)
}

/// Issue 621: the refusal of a merge into a default branch that does not require a check of its
/// project's expected set, in the open transaction.
fn required_checks_refusal(w: &StateWriter, repo: &str) -> Result<Option<String>, DoorError> {
    super::required_checks::refusal(w.conn(), repo).map_err(internal)
}

// ---- the kept proposal (Issue 1580) ------------------------------------------------------------

/// The kinds of note a proposal may hold.
const SETUP_NOTES: &[&str] = &[
    "other_name",
    "taken",
    "invalid",
    "refused",
    "unread",
    "cut",
    "more",
];

/// The newest proposal of each repository (compared ignoring case) that no `setup_applied` names,
/// oldest first. Each is its record with `read`, its event's id.
fn setup_kept(conn: &Connection) -> rusqlite::Result<Vec<Value>> {
    let mut q = conn.prepare(
        "SELECT id, payload_json, actor FROM events WHERE kind = 'setup_proposed' ORDER BY id",
    )?;
    let rows = q.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })?;
    let mut newest: std::collections::BTreeMap<String, (i64, Value)> =
        std::collections::BTreeMap::new();
    for row in rows {
        let (id, payload, actor) = row?;
        let mut record: Value = serde_json::from_str(&payload).unwrap_or_default();
        record["read"] = id.into();
        // Issue 1584: the secretary asked for this read, so no shell showed it.
        if actor.as_deref() == Some(AGENT_SECRETARY) {
            record["asked_by"] = AGENT_SECRETARY.into();
        }
        newest.insert(
            super::setup::text(&record, "repo").to_ascii_lowercase(),
            (id, record),
        );
    }
    let mut out: Vec<(i64, Value)> = Vec::new();
    for (id, record) in newest.into_values() {
        let applied: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'setup_applied'
                              AND json_extract(payload_json, '$.read') = ?1)",
            [id],
            |r| r.get(0),
        )?;
        if !applied {
            out.push((id, record));
        }
    }
    out.sort_by_key(|(id, _)| *id);
    Ok(out.into_iter().map(|(_, r)| r).collect())
}

/// The newest value of the setting, `""` when unset.
fn setup_setting(conn: &Connection, project: &str, key: &str) -> rusqlite::Result<String> {
    Ok(super::language::get(conn, project, key)?.unwrap_or_default())
}

/// Why the kept proposal can no longer be applied as it shows: `changed` (a setting it sets, or
/// the registration it was built on, is another now) or `fetching` (its project is being
/// fetched). The screen, its confirmation and the door's apply all ask this.
fn setup_blocked(conn: &Connection, record: &Value) -> rusqlite::Result<Option<&'static str>> {
    let repo = super::setup::text(record, "repo").to_ascii_lowercase();
    let slug = super::setup::text(record, "slug");
    let owners = setup_setting(conn, "", super::project::OWNERS_KEY)?;
    let owners_differ = if record["add_owner"] == json!(true) {
        owners != super::setup::text(record, "owners_read")
    } else {
        !super::setup::parts(&owners).contains(&super::setup::owner_of(record).as_str())
    };
    let hosts_differ = !super::setup::new_hosts(record).is_empty()
        && setup_setting(conn, slug, super::project::HOSTS_KEY)?
            != super::setup::text(record, "hosts_read");
    // Issue 1996: as for hosts, the kept list must still be the one the proposal was read with.
    let reads_differ = !super::setup::new_reads(record).is_empty()
        && setup_setting(conn, slug, super::project::READS_KEY)?
            != super::setup::text(record, "reads_read");
    if owners_differ || hosts_differ || reads_differ {
        return Ok(Some("changed"));
    }
    if slug.is_empty() {
        return Ok(None);
    }
    let register = record["register"] == json!(true);
    let fetching: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM commands WHERE verb = 'project' AND status = 'accepted'
                          AND json_extract(args_json, '$.slug') = ?1)",
        [slug],
        |r| r.get(0),
    )?;
    if fetching {
        return Ok(Some("fetching"));
    }
    let mut q = conn.prepare(
        "SELECT slug, origin_url FROM projects WHERE status = 'active' AND origin_url IS NOT NULL",
    )?;
    let projects = q
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let of_repo = |url: &str| super::triage::owner_repo_from_url(url).as_deref() == Some(&repo);
    // Two slugs may hold one repository, so the question is about the record's own pair. A
    // proposal to register waits for neither the repository nor the slug to be held.
    let differs = if register {
        projects.iter().any(|(s, url)| s == slug || of_repo(url))
    } else {
        !projects.iter().any(|(s, url)| s == slug && of_repo(url))
    };
    Ok(differs.then_some("changed"))
}

/// What the screen lists: each kept proposal that has something to apply, or a project name still
/// to be chosen, with `blocked` ([`setup_blocked`], null when it can be applied).
pub fn setups(conn: &Connection) -> rusqlite::Result<Vec<Value>> {
    let mut out = Vec::new();
    for mut record in setup_kept(conn)? {
        if super::setup::item_lines(&record).is_empty()
            && super::setup::after_lines(&record).is_empty()
            && !record["slug"].is_null()
        {
            continue;
        }
        record["blocked"] = json!(setup_blocked(conn, &record)?);
        out.push(record);
    }
    Ok(out)
}

/// The record a `propose` keeps, built from the fields it knows, each checked: what `apply` writes
/// comes from it alone, and repository text in it is escaped.
pub(super) fn setup_checked(args: &Value) -> Result<Value, DoorError> {
    let bad = |what: &str| usage(format!("setup propose: {what}"));
    let repo = super::setup::text(args, "repo");
    if super::project::parse_repo(repo).is_none() {
        return Err(bad("repo is OWNER/NAME of a GitHub repository"));
    }
    let slug = args["slug"].as_str();
    if let Some(s) = slug {
        plain_name("slug", s)?;
    }
    let flag = |k: &str| args[k].as_bool().ok_or_else(|| bad("a flag is missing"));
    let (register, add_owner) = (flag("register")?, flag("add_owner")?);
    let list = |k: &str| args[k].as_array().ok_or_else(|| bad("a list is missing"));
    let mut hosts = Vec::new();
    for h in list("hosts")? {
        let host = super::setup::text(h, "host");
        super::project::host_ok(host).map_err(usage)?;
        let sources: Vec<Value> = h["sources"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|s| {
                let mut kept = super::setup::source(
                    &super::setup::shown(super::setup::text(s, "kind")),
                    &super::setup::shown(super::setup::text(s, "path")),
                );
                if let Some(n) = s["n"].as_u64() {
                    kept["n"] = n.into();
                }
                kept
            })
            .collect();
        hosts.push(json!({"host": host, "sources": sources}));
    }
    if slug.is_none() && (register || !hosts.is_empty()) {
        return Err(bad("a project and its hosts need a slug"));
    }
    // Issue 1996: the tool groups makibad drafted, by name only; the door maps each to its paths
    // at the apply. A record without them (kept before, or by an older setup) drafts nothing.
    let mut reads = Vec::new();
    for r in args["reads"].as_array().into_iter().flatten() {
        let group = super::setup::text(r, "group");
        if crate::agents::read_scope::paths_of(group).is_none() {
            return Err(bad("an unknown tool group"));
        }
        let sources: Vec<String> = r["sources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .take(16)
            .map(super::setup::shown)
            .collect();
        reads.push(json!({"group": group, "sources": sources}));
    }
    if slug.is_none() && !reads.is_empty() {
        return Err(bad("a project's tool groups need a slug"));
    }
    let mut notes = Vec::new();
    for n in list("notes")? {
        let kind = super::setup::text(n, "kind");
        if !SETUP_NOTES.contains(&kind) {
            return Err(bad("an unknown note"));
        }
        let mut note = json!({"kind": kind});
        for k in ["x", "path"] {
            if let Some(v) = n[k].as_str() {
                note[k] = super::setup::shown(v).into();
            }
        }
        notes.push(note);
    }
    let mut record = json!({
        "repo": repo,
        "slug": slug,
        "slug_why": args["slug_why"].as_str().map(super::setup::shown),
        "register": register,
        "ci_reported": args["ci_reported"] == json!(true),
        "add_owner": add_owner,
        "owners_read": super::setup::shown(super::setup::text(args, "owners_read")),
        "hosts_read": super::setup::shown(super::setup::text(args, "hosts_read")),
        "hosts": hosts,
        "notes": notes,
    });
    if !reads.is_empty() {
        record["reads"] = reads.into();
        record["reads_read"] = super::setup::shown(super::setup::text(args, "reads_read")).into();
    }
    if let Some(w @ ("no_ci" | "publish_only")) = args["ci_words"].as_str() {
        record["ci_words"] = w.into();
    }
    setup_after_checked(args, &mut record)?;
    Ok(record)
}

/// Issue 1865: the fields of a proposal that [`super::setup::after_lines`] reads, each checked:
/// the default branch as read, the checks it requires, the missing history rules, and the pull
/// request with the commit it is made from. A proposal without the branch keeps none of them.
fn setup_after_checked(args: &Value, record: &mut Value) -> Result<(), DoorError> {
    let bad = |what: &str| usage(format!("setup propose: {what}"));
    let Some(branch) = args["branch"].as_str() else {
        return Ok(());
    };
    // Diff review round 1: what git refuses in a branch name is refused, nothing else (`+` and
    // letters beyond ASCII are names GitHub's default branch may have); it is shown escaped and
    // sent in a path escaped.
    let ref_char = |c: char| !c.is_control() && !c.is_whitespace() && !"~^:?*[\\".contains(c);
    if branch.is_empty()
        || branch.len() > 255
        || branch.starts_with('-')
        || !branch.chars().all(ref_char)
    {
        return Err(bad("the branch is not a plain branch name"));
    }
    record["branch"] = branch.into();
    if let Some(why) = args["pull_unread"].as_str() {
        let why: String = super::setup::shown(why).chars().take(512).collect();
        record["pull_unread"] = why.into();
    }
    let checks = &args["checks"];
    if !checks.is_null() {
        let value = super::setup::text(checks, "value");
        let kept =
            |n: &&str| !n.contains(',') && super::required_checks::value(n).as_deref() == Ok(*n);
        let names = super::setup::parts(value);
        if names.is_empty() || !names.iter().all(kept) || !checks["had"].is_string() {
            return Err(bad("the checks are not names required_checks keeps"));
        }
        record["checks"] = json!({"value": value, "had": super::setup::text(checks, "had")});
    }
    if args["ruleset"] == json!(true) {
        record["ruleset"] = true.into();
    }
    let pull = &args["pull"];
    if pull.is_null() {
        return Ok(());
    }
    let token =
        |v: &str, ok: &dyn Fn(char) -> bool| !v.is_empty() && v.len() <= 128 && v.chars().all(ok);
    let commit = super::setup::text(args, "commit");
    let commit_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    if !token(commit, &commit_char) {
        return Err(bad("the commit is not a plain id"));
    }
    let signers = match &pull["signers"] {
        Value::Null => Value::Null,
        Value::String(id) if token(id, &|c: char| c.is_ascii_graphic()) => json!(id),
        _ => return Err(bad("the signers file's id is not a plain id")),
    };
    let trust_list = match &pull["trust_list"] {
        Value::Null => Value::Null,
        Value::Array(list) => {
            let mut paths = Vec::new();
            for p in list {
                match p.as_str() {
                    Some(p) if super::design_approval::plain(p) && !p.starts_with('#') => {
                        paths.push(p)
                    }
                    _ => return Err(bad("a trust path is not a plain path")),
                }
            }
            json!(paths)
        }
        _ => return Err(bad("the trust list is not a list")),
    };
    let line = match super::setup::text(pull, "line") {
        l @ ("missing" | "unknown" | "present") => l,
        _ => return Err(bad("the signers line is missing, unknown or present")),
    };
    record["commit"] = commit.into();
    record["pull"] = json!({"trust_list": trust_list, "signers": signers, "line": line});
    Ok(())
}

/// Issue 1584: the door's half of the secretary's `project` with `prepare`: refuse at once, or
/// record the command `setup`, `accepted`, which `makibad`'s project pass carries out. The
/// `project` request itself is recorded `done`: nothing here is a registration.
fn setup_request(w: &StateWriter, role: Role, actor: &str, args: &Value) -> Response {
    if role != Role::Secretary {
        return Err(refuse(
            ErrorKind::Denied,
            "only the secretary asks for a preparation",
            "the person prepares a repository with makiba setup",
        ));
    }
    let repo = str_arg(args, "repo")?;
    if super::project::parse_repo(repo).is_none() {
        return Err(usage(format!(
            "repo is OWNER/NAME of a GitHub repository, not {repo:?}"
        )));
    }
    if !args["hosts"].is_null() {
        return Err(usage("a preparation takes no hosts: makibad reads them"));
    }
    let slug = match &args["slug"] {
        Value::Null => None,
        _ => Some(str_arg(args, "slug")?),
    };
    if let Some(s) = slug {
        plain_name("slug", s)?;
    }
    let under_way: bool = w
        .conn()
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM commands WHERE verb = 'setup' AND status = 'accepted'
                              AND lower(json_extract(args_json, '$.repo')) = lower(?1))",
            [repo],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if under_way {
        return Err(refuse(
            ErrorKind::Conflict,
            format!("{repo} is being prepared already"),
            "wait for the notice that it is ready",
        ));
    }
    let answer = json!({"repo": repo, "slug": slug, "status": "accepted"});
    let request = json!({"repo": repo, "slug": slug});
    let accepted: Response = Ok(answer.clone());
    insert_command(w, actor, "setup", &request, None, "accepted", &accepted)
        .ok_or_else(|| internal("the setup command was not recorded"))?;
    Ok(answer)
}

/// Keep the checked proposal `record` that `makibad` read at the secretary's request: its read
/// number.
pub(super) fn keep_asked_setup(w: &StateWriter, record: &Value) -> crate::db::Result<i64> {
    w.append_event(&NewEvent {
        kind: "setup_proposed",
        actor: Some(AGENT_SECRETARY),
        payload: Some(record),
        ..Default::default()
    })
}

/// The kept proposal `read` of the request's repository: `stale` when it is not the current one,
/// `conflict` when the request names another slug or it can no longer be applied as it shows.
fn setup_asked_read(w: &StateWriter, args: &Value) -> Result<Value, DoorError> {
    let repo = super::setup::text(args, "repo");
    let read = args["read"]
        .as_i64()
        .ok_or_else(|| usage("the argument read (a number) is missing"))?;
    let word = crate::shell::word(&super::setup::shown(repo));
    let again = format!("run makiba setup {word} again");
    let record = setup_kept(w.conn())
        .map_err(internal)?
        .into_iter()
        .find(|r| {
            r["read"] == json!(read) && super::setup::text(r, "repo").eq_ignore_ascii_case(repo)
        })
        .ok_or_else(|| {
            let repo = super::setup::shown(repo);
            let why = format!("setup read {read} of {repo} is not current: {again}");
            refuse(ErrorKind::Stale, why, "")
        })?;
    let conflict = |why: String| refuse(ErrorKind::Conflict, format!("{why}: {again}"), "");
    if let Some(slug) = args["slug"].as_str()
        && record["slug"] != json!(slug)
    {
        let slug = super::setup::shown(slug);
        return Err(conflict(format!(
            "setup read {read} is not of the slug {slug}"
        )));
    }
    match setup_blocked(w.conn(), &record).map_err(internal)? {
        Some("fetching") => Err(conflict(format!(
            "project {} is being fetched already",
            super::setup::text(&record, "slug")
        ))),
        Some(_) => Err(conflict(format!(
            "settings changed since setup read {read} was made; nothing set"
        ))),
        None => Ok(record),
    }
}

/// The answer `v` names to how much the person is asked (Issue 1726), as `setup::ASKING` holds it.
fn asking_of(v: &Value) -> Option<(&'static str, &'static str, &'static str)> {
    super::setup::ASKING
        .into_iter()
        .find(|(name, ..)| *v == json!(name))
}

/// Set the project's `settings`, what an answer stands for, as `config set` does.
fn set_asking(
    w: &StateWriter,
    actor: &str,
    project: &str,
    settings: &[(&str, &str)],
) -> crate::db::Result<()> {
    for (key, value) in settings {
        w.append_event(&NewEvent {
            kind: "config_set",
            actor: Some(actor),
            payload: Some(&json!({"project": project, "key": key, "value": value})),
            ..Default::default()
        })?;
        let body = format!("The person set {key} of project {project} to {value:?}.");
        person_act(w, None, &body)?;
    }
    Ok(())
}

/// At the registration of `repo` as project `slug`: while its `merge_approval_mode` was never set,
/// set what the person last answered in `setup` for this repository under this name. The answer is
/// in the `project` command `setup` recorded; only one the person's key sent and the door took counts, whatever
/// another's request holds. A fetch that failed keeps it for the next. A phase the person set since
/// the answer stays.
pub(super) fn set_kept_asking(w: &StateWriter, slug: &str, repo: &str) -> crate::db::Result<()> {
    if super::language::get(w.conn(), slug, super::gate::MODE_KEY)?.is_some() {
        return Ok(());
    }
    let person = crate::spec::AGENT_PERSON;
    let sent: Vec<(i64, String)> = {
        let mut q = w.conn().prepare(
            "SELECT id, args_json FROM commands WHERE verb = 'project' AND actor = ?1
             ORDER BY id DESC",
        )?;
        q.query_map([person], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    let mut answer = None;
    for (id, args) in sent {
        let a: Value = serde_json::from_str(&args).unwrap_or_default();
        let here =
            a["slug"] == json!(slug) && super::setup::text(&a, "repo").eq_ignore_ascii_case(repo);
        let Some(found) = asking_of(&a["asking"]).filter(|_| here) else {
            continue;
        };
        // Both a request the door refused and a fetch that failed end `failed`: only the event of
        // its receipt tells them apart.
        let accepted: bool = w.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'command_received'
               AND json_extract(payload_json, '$.command_id') = ?1
               AND json_extract(payload_json, '$.status') = 'accepted')",
            [id],
            |r| r.get(0),
        )?;
        if accepted {
            answer = Some((found, a["read"].clone()));
            break;
        }
    }
    let Some(((_, mode, phase), read)) = answer else {
        return Ok(());
    };
    let mut settings = vec![(super::gate::MODE_KEY, mode)];
    if !phase_set_since(w.conn(), slug, &read)? {
        settings.push((PHASE_KEY, phase));
    }
    set_asking(w, person, slug, &settings)
}

/// Whether the phase of `project` was set after the setup read `read` was kept; with no read, at
/// any time.
fn phase_set_since(conn: &Connection, project: &str, read: &Value) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'config_set' AND id > ?1
           AND json_extract(payload_json, '$.project') = ?2
           AND json_extract(payload_json, '$.key') = ?3)",
        params![read.as_i64().unwrap_or_default(), project, PHASE_KEY],
        |r| r.get(0),
    )
}

/// Whether the person set how much they are asked on `project` while `setup` asked: its mode, or
/// its phase since the read `read` was kept.
fn asking_changed(conn: &Connection, project: &str, read: &Value) -> rusqlite::Result<bool> {
    Ok(
        super::language::get(conn, project, super::gate::MODE_KEY)?.is_some()
            || phase_set_since(conn, project, read)?,
    )
}

/// Issue 1996: the `read_paths` value a kept read sets, `None` when it drafts no new group: the
/// spellings it was read with, then each entry of its groups (`read_scope::GROUPS`) not already
/// there. A group no table names, or an entry `read_scope::crossing` refuses in makibad's home as
/// it stands now, refuses the whole read.
fn setup_reads(record: &Value) -> Result<Option<String>, DoorError> {
    use crate::agents::read_scope;
    let groups = super::setup::new_reads(record);
    if groups.is_empty() {
        return Ok(None);
    }
    let home = read_scope::home().ok_or_else(|| {
        refuse(
            ErrorKind::Unavailable,
            "no home folder is known: the tool groups' folders are read in it; nothing set",
            "",
        )
    })?;
    let mut value: Vec<String> = super::setup::parts(super::setup::text(record, "reads_read"))
        .into_iter()
        .map(String::from)
        .collect();
    for g in groups {
        let entries = read_scope::paths_of(g).ok_or_else(|| {
            refuse(
                ErrorKind::Conflict,
                format!("{g:?} is no tool group; nothing set"),
                "",
            )
        })?;
        for e in entries {
            let s = read_scope::spelled(e);
            if let Some(why) = read_scope::crossing(&s, &home) {
                return Err(refuse(
                    ErrorKind::Conflict,
                    format!("{why}; nothing set"),
                    "",
                ));
            }
            if !value.contains(&s) {
                value.push(s);
            }
        }
    }
    Ok(Some(value.join(",")))
}

/// The door's `setup` (the person's alone: no other role lists the verb), in its transaction:
/// `propose` keeps a record and answers its read number, `show` answers a current one, `apply`
/// sets what it holds. An error rolls all of it back.
fn setup_verb(w: &StateWriter, actor: &str, args: &Value) -> Response {
    let event = |kind: &str, payload: &Value| {
        w.append_event(&NewEvent {
            kind,
            actor: Some(actor),
            payload: Some(payload),
            ..Default::default()
        })
        .map_err(internal)
    };
    match super::setup::text(args, "action") {
        "propose" => {
            let read = event("setup_proposed", &setup_checked(args)?)?;
            // Issue 1726: this door takes `asking` at `apply`. A command asks only a door that does.
            // Issue 1868: its `required_checks` set compares `expect`; a command proposes the
            // checks only to a door that does.
            Ok(json!({"read": read, "asking": true, "checks_expect": true}))
        }
        "show" => setup_asked_read(w, args),
        "apply" => {
            let record = setup_asked_read(w, args)?;
            let (repo, slug) = (
                super::setup::text(&record, "repo"),
                super::setup::text(&record, "slug"),
            );
            let asking = match &args["asking"] {
                Value::Null => None,
                v => Some(asking_of(v).ok_or_else(|| usage("no such asking"))?),
            };
            if asking.is_some()
                && asking_changed(w.conn(), slug, &record["read"]).map_err(internal)?
            {
                let why = "how much you are asked was set since this setup began; nothing set";
                return Err(refuse(ErrorKind::Conflict, why, ""));
            }
            // A project name still to be chosen has nothing to set it on.
            // Issue 1865: a read whose items are all applied after the door's (`setup::after_lines`)
            // is applied here with nothing set.
            if super::setup::item_lines(&record).is_empty()
                && super::setup::after_lines(&record).is_empty()
                && (asking.is_none() || slug.is_empty())
            {
                return Err(refuse(ErrorKind::Conflict, "nothing to apply", ""));
            }
            // Issue 1996: the tool groups' paths, each asked against the lines in makibad's home
            // as it stands now, before anything is set: one that crosses refuses the whole read.
            let reads = setup_reads(&record)?;
            let set = |key: &str, project: Option<&str>, value: String, had: &str| {
                let mut args = json!({"action": "set", "key": key, "value": value, "expect": had});
                if let Some(p) = project {
                    args["project"] = p.into();
                }
                config(w, actor, &args, None)
            };
            if record["add_owner"] == json!(true) {
                let had = super::setup::text(&record, "owners_read");
                let value = super::setup::with(had, &[&super::setup::owner_of(&record)]);
                set(super::project::OWNERS_KEY, None, value, had)?;
            }
            if record["register"] == json!(true) {
                let accepted: Response = Ok(super::project::accept(
                    w,
                    Role::Person,
                    actor,
                    slug,
                    repo,
                    None,
                )?);
                // The `project` command `makibad`'s fetch pass carries out.
                let ci_reported = record["ci_reported"] == json!(true);
                let mut request = json!({"slug": slug, "repo": repo, "ci_reported": ci_reported});
                // Issue 1726: set once the project is registered (`set_kept_asking`).
                if let Some((name, ..)) = asking {
                    request["asking"] = name.into();
                    request["read"] = record["read"].clone();
                }
                insert_command(w, actor, "project", &request, None, "accepted", &accepted)
                    .ok_or_else(|| internal("the project command was not recorded"))?;
            } else if let Some((_, mode, phase)) = asking {
                let settings = [(super::gate::MODE_KEY, mode), (PHASE_KEY, phase)];
                set_asking(w, actor, slug, &settings).map_err(internal)?;
            }
            let new = super::setup::new_hosts(&record);
            if !new.is_empty() {
                let had = super::setup::text(&record, "hosts_read");
                set(
                    super::project::HOSTS_KEY,
                    Some(slug),
                    super::setup::with(had, &new),
                    had,
                )?;
            }
            if let Some(value) = reads {
                let had = super::setup::text(&record, "reads_read");
                if setup_setting(w.conn(), slug, super::project::READS_KEY).map_err(internal)?
                    != had
                {
                    let why = format!(
                        "{} of {slug} changed since this setup read it; nothing set",
                        super::project::READS_KEY
                    );
                    return Err(refuse(ErrorKind::Conflict, why, ""));
                }
                super::project::set_reads(w, actor, slug, &value).map_err(internal)?;
            }
            let read = &record["read"];
            event("setup_applied", &json!({"repo": repo, "read": read}))?;
            Ok(json!({"repo": repo, "read": read}))
        }
        other => Err(usage(format!(
            "action is propose, show or apply, not {other:?}"
        ))),
    }
}

// ---- the acceptance gate (Issue 47) ------------------------------------------------------------

/// What the gate reads from `state.db` for one PR.
#[derive(Default)]
struct GateRows {
    /// `(status, head_oid)` of the PR's latest `ci_completed`.
    latest_ci: Option<(String, String)>,
    /// The heads with a failed `ci_completed` for the PR.
    failed: std::collections::BTreeSet<String>,
    pin: Option<super::gate::Pin>,
    projects: Vec<(String, Option<String>)>,
    task: Option<String>,
    review: ReviewRows,
    /// The other open pull requests of the repository (Issue 331), as `prwatch::followed` reads
    /// them; read again when the verdict is recorded, a difference there is "ask again".
    others: Vec<OpenPr>,
    /// The merge orders the person set on the PR (Issue 338); the copy read again inside the
    /// verdict's transaction is the one judged.
    orders: Vec<super::gate::After>,
    /// Issue 592: the PR's `acceptance_approved` events, oldest first, and the ids and heads of
    /// its `merge_attempted` events; read again when the verdict is recorded, a difference there
    /// is "ask again".
    approvals: Vec<(i64, Value)>,
    attempts: Vec<(i64, String)>,
    /// Issue 663: the newest answered `tests` stop makibad wrote for the PR on its task's run (id,
    /// answer, who answered, context); read again when the verdict is recorded, a difference
    /// there is "ask again".
    tests_answer: Option<(i64, String, String, Value)>,
    /// Issue 843: the pending entries of the PR's task that the person answered yes and that name,
    /// in `edits_tests`, the existing test files the design edits (id, paths), oldest first; read
    /// again when the verdict is recorded, a difference there is "ask again".
    design_tests: Vec<(i64, Vec<String>)>,
    /// Issue 1530: what `state.db` says of a repository without CI.
    no_ci: NoCiRows,
    /// Issue 1759: the person's newest approval of a landing of the PR, when it is the newest
    /// answer the person gave to a merge entry of the PR; read again when the verdict is
    /// recorded, a difference there is "ask again".
    merge_yes: Option<MergeYes>,
}

/// Issue 1759: the person's approval of a landing (`merge_attempted` with `approved_by` person
/// and the merge entry the person approved), which may carry to a later head.
#[derive(Clone, Debug, PartialEq)]
struct MergeYes {
    /// The attempt's event and the head it was made at.
    attempt: i64,
    head: String,
    /// The merge entry the person approved, its method and the warnings it showed.
    pending: i64,
    method: String,
    warnings: Vec<String>,
}

/// Issue 1530: the conditions of a repository without CI that `state.db` answers. All are read
/// again when the verdict is recorded; a difference there is "ask again" for a verdict `no_ci`.
#[derive(Default, PartialEq)]
struct NoCiRows {
    /// The newest watch result of the PR (`ci_completed` or `ci_watch_failed`): its kind, head
    /// and reason.
    watch: Option<(String, Option<String>, Option<String>)>,
    /// A `ci_completed` was ever recorded for the repository, on any pull request.
    had_ci: bool,
    /// Per active project: slug, recorded default branch, and why a required check stands.
    projects: Vec<(String, Option<String>, Option<String>)>,
}

impl NoCiRows {
    /// Why the records do not show a repository without CI at `head` (conditions a and b).
    fn not_watched(&self, head: &str) -> Option<&'static str> {
        let no_checks = matches!(&self.watch, Some((kind, Some(h), Some(reason)))
            if kind == "ci_watch_failed" && h == head && reason.starts_with("no_checks:"));
        if !no_checks {
            Some("the newest CI watch result of the pull request is not `no_checks:` at this head")
        } else if self.had_ci {
            Some("a ci_completed was recorded for this repository")
        } else {
            None
        }
    }
}

fn no_ci_rows(c: &Connection, repo: &str, pr: i64) -> rusqlite::Result<NoCiRows> {
    let watch = c
        .query_row(
            "SELECT kind, json_extract(payload_json, '$.head_oid'),
                    json_extract(payload_json, '$.reason') FROM events
             WHERE kind IN ('ci_completed', 'ci_watch_failed')
               AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
               AND json_extract(payload_json, '$.pr') = ?2
             ORDER BY id DESC LIMIT 1",
            params![repo, pr],
            |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    // The rest is read only where a watch ended without a result.
    if !matches!(&watch, Some((kind, ..)) if kind == "ci_watch_failed") {
        return Ok(NoCiRows {
            watch,
            ..Default::default()
        });
    }
    let had_ci = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'ci_completed'
           AND lower(json_extract(payload_json, '$.repo')) = lower(?1))",
        [repo],
        |r| r.get(0),
    )?;
    let named: Vec<(String, Option<String>)> = c
        .prepare("SELECT slug, default_branch FROM projects WHERE status = 'active'")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut projects = Vec::new();
    for (slug, branch) in named {
        let set = super::required_checks::expected(c, &slug)?.is_some_and(|e| !e.is_empty());
        // The newest good read of the default branch; none is no evidence either way.
        let read = super::required_checks::surface(c, &slug)["read"]
            .as_array()
            .is_some_and(|r| !r.is_empty());
        let required = if set {
            Some(format!(
                "project {slug}'s {} expects a required check",
                super::required_checks::KEY
            ))
        } else {
            read.then(|| "the default branch has a required check".to_string())
        };
        projects.push((slug, branch, required));
    }
    Ok(NoCiRows {
        watch,
        had_ci,
        projects,
    })
}

/// Issue 663: the person's own yes to a `tests` stop that recorded what it asked (the edited
/// tests, `tests`, and the Issue 513 lines, `helpers`); a stop written before Issue 663 has
/// neither and approves nothing that carries.
struct TestsApproval {
    id: i64,
    head: String,
    tests: Vec<String>,
    helpers: Vec<String>,
}

/// What changed in the rows the gate judged from while it ran (read again in the verdict's
/// transaction): the reason to ask again, or `None`.
fn changed_while_gate_ran(
    rows: &GateRows,
    now: &GateRows,
    v: &super::gate::Verdict,
) -> Option<&'static str> {
    if now.latest_ci != rows.latest_ci {
        Some("the PR's CI result changed while the gate ran; ask again")
    } else if is_no_ci(&v.result) && now.no_ci != rows.no_ci {
        Some("what the records say of CI for the repository changed while the gate ran; ask again")
    } else if rows.pin.is_none()
        && let Some(p) = &now.pin
        && Some(&p.digest) != v.manifest_digest.as_ref()
    {
        Some("another verdict pinned a different test commit while the gate ran - ask the person")
    } else if now.task != rows.task || now.review != rows.review {
        Some("the PR's task or its reviews changed while the gate ran; ask again")
    } else if now.others != rows.others {
        Some("the open pull requests of the repository changed while the gate ran; ask again")
    } else if now.tests_answer != rows.tests_answer || now.design_tests != rows.design_tests {
        Some("the answers to the PR's tests stops changed while the gate ran; ask again")
    } else if now.approvals != rows.approvals
        || now.attempts != rows.attempts
        || now.merge_yes != rows.merge_yes
    {
        Some(
            "the PR's acceptance approvals or merge attempts changed while the gate ran; ask again",
        )
    } else {
        None
    }
}

/// Issue 1530: the warning of a verdict `no_ci`.
const NO_CI_WARNING: &str = "this repository has no CI: nothing but the worker has run this change";

/// The verdicts of a pull request that goes on without CI (Issues 1530 and 1539).
fn is_no_ci(verdict: &str) -> bool {
    verdict == "no_ci" || verdict == "no_ci_publish"
}

/// A warning of the gate: the English line, which the approval is bound to, and the parts it was
/// made of (Issue 1603), which `crate::warning_words` words in the person's language. Each
/// function that composes a line gives both.
pub(crate) struct Warned {
    pub(crate) line: String,
    pub(crate) part: Value,
}

/// The one warning of such a verdict. Issue 1539: for a repository whose workflows only publish
/// it says what the person's yes also says, and names each with its id, so that the yes is of
/// those contents (`merge approve` compares the warnings).
pub(crate) fn no_ci_warning(result: &str, publishes: &[String]) -> Warned {
    if result == "no_ci" {
        return Warned {
            line: NO_CI_WARNING.to_string(),
            part: json!({"key": "no_ci"}),
        };
    }
    let files = publishes.join(", ");
    Warned {
        line: format!(
            "nothing checked this change before landing: only the worker has run it. Approving also says that this repository's automation only publishes ({files})"
        ),
        part: json!({"key": "no_ci_publish", "files": files}),
    }
}

/// The warning of a review state that asks the person (`none`, `not-established`, `blockers`).
pub(crate) fn review_warning(r: &Value) -> Warned {
    let head: String = r["head"]
        .as_str()
        .map(|s| s[..s.len().min(12)].to_string())
        .unwrap_or_default();
    let part = match r["state"].as_str().unwrap_or_default() {
        "none" => json!({"key": "review_none", "head": head}),
        "blockers" => json!({"key": "review_blockers", "head": head,
                             "reader": r["reader"].as_str().unwrap_or("?"),
                             "n": r["findings"]["blocker"].to_string()}),
        "not-established" => json!({"key": "review_not_established", "head": head,
                                    "reason": r["reason"].as_str().unwrap_or("no reason")}),
        _ => Value::Null,
    };
    Warned {
        line: gate_review_line(r),
        part,
    }
}

/// The warning of Issue 282: the existing tests `edited`.
pub(crate) fn edited_warning(edited: &[String]) -> Warned {
    let files = edited.join(", ");
    Warned {
        line: format!(
            "tests that were there before the test commit and are edited (after it and not declared, or in the test commit itself): {files}"
        ),
        part: json!({"key": "tests_edited", "files": files}),
    }
}

/// The warning of Issue 592: the failure set of an acceptance that failed by construction, with
/// the pending entry that approved it when one did.
pub(crate) fn failed_warning(failures: &[String], approved_in: Option<i64>) -> Warned {
    let records = failures.join("; ");
    match approved_in {
        None => Warned {
            line: super::gate::acceptance_warning(failures),
            part: json!({"key": "acceptance_ask", "records": records}),
        },
        Some(pending) => Warned {
            line: format!(
                "acceptance failed by construction, approved in pending {pending}: {records}"
            ),
            part: json!({"key": "acceptance_approved", "id": pending.to_string(),
                         "records": records}),
        },
    }
}

/// The warning of Issue 1535: the pull request changes the list of safety tests.
pub(crate) fn safety_list_warning() -> Warned {
    let file = super::design_approval::TRUST_FILE;
    Warned {
        line: format!("the pull request changes the list of safety tests ({file})"),
        part: json!({"key": "safety_list", "file": file}),
    }
}

/// The warning of Issue 2053: the pull request drops tests `src/lines.rs` named.
pub(crate) fn safety_names_warning() -> Warned {
    let file = super::design_approval::LINES_FILE;
    Warned {
        line: format!("the pull request drops tests from the list of safety tests ({file})"),
        part: json!({"key": "safety_names", "file": file}),
    }
}

/// The warning of Issue 282: a range approved under another mode than the one now.
pub(crate) fn range_warning(id: i64, approved: &str, mode: &str) -> Warned {
    Warned {
        line: format!(
            "range {id} was approved under merge_approval_mode {approved} and the mode now is {mode}"
        ),
        part: json!({"key": "range_mode", "id": id.to_string(), "approved": approved,
                     "mode": mode}),
    }
}

/// How many times a `merge` request or approval runs the gate while only the open pull requests of
/// the repository change under it (Issue 1506).
const GATE_RUNS: u32 = 3;

/// Issue 1506: whether the list of the other open pull requests is all that changed while the gate
/// ran. `changed_while_gate_ran` names the first change alone, so it is asked again with the list
/// made equal. `rows` is as it was given when this returns.
fn only_open_prs_changed(rows: &mut GateRows, now: &GateRows, v: &super::gate::Verdict) -> bool {
    if rows.others == now.others {
        return false;
    }
    let seen = std::mem::replace(&mut rows.others, now.others.clone());
    let only = changed_while_gate_ran(rows, now, v).is_none();
    rows.others = seen;
    only
}

/// A verdict whose rows changed while the gate ran is `rejected` with `why`. Issue 663: whatever
/// changed, the carry of a `tests` approval was judged from rows that no longer stand, so neither
/// the reason nor `acceptance_gate` names it.
fn ask_again(v: &mut super::gate::Verdict, why: &str) {
    v.result = "rejected".into();
    v.reason = why.into();
    v.tests_carried = None;
    v.merge_carried = None;
    v.tests_designed = None;
    v.declared_designed = None;
    v.owner_lift = false;
    v.protected_path = false;
}

impl GateRows {
    fn tests_approval(&self) -> Option<TestsApproval> {
        let (id, answer, by, c) = self.tests_answer.as_ref()?;
        if answer != "yes" || !crate::spec::approved_for_the_person(by) {
            return None;
        }
        let c = PendingContext::of(c.clone());
        Some(TestsApproval {
            id: *id,
            head: c.head()?.to_string(),
            tests: c.tests()?,
            helpers: c.helpers()?,
        })
    }
}

/// One other open pull request of the repository (Issue 331, merge-order.md 3.3): its task,
/// number and generations, so that a registration, a close or a reopen while the gate ran is seen.
#[derive(Clone, Debug, PartialEq)]
struct OpenPr {
    task: String,
    pr: i64,
    gen_reg: i64,
    gen_close: i64,
}

/// What the gate read of the PR's task's reviews (Issue 263): the kind of its newest launch and
/// its worker's newest diff review row (`commands.id`, the answer), and its newest passed diff
/// review row that names a head (Issue 557: a round is passed only when its reader read the change,
/// Issue 280; an attempt that read nothing, with or without a head, must not hide the head an
/// earlier review read; for code too since Issue 564). Read again when the verdict is recorded; a
/// difference there is "ask again".
#[derive(Clone, Default, PartialEq)]
struct ReviewRows {
    kind: Option<String>,
    row: Option<(i64, Value)>,
    read: Option<(i64, Value)>,
}

fn same_pr(p: &Value, repo: &str, pr: i64) -> bool {
    p["pr"].as_i64() == Some(pr)
        && p["repo"]
            .as_str()
            .is_some_and(|r| r.eq_ignore_ascii_case(repo))
}

/// The newest diff review of `task`'s worker, its command's id and its answer; with `read`, the
/// newest one that passed and names the head its reader read (Issue 564). Read by the merge gate
/// and by the first push's check (Issue 1487).
pub(crate) fn newest_diff_review(
    c: &Connection,
    task: &str,
    read: bool,
) -> rusqlite::Result<Option<(i64, Value)>> {
    let headed = if read {
        " AND json_extract(result_json, '$.result.verdict') = 'passed'
          AND json_type(result_json, '$.result.head') = 'text'"
    } else {
        ""
    };
    let row: Option<(i64, Option<String>)> = c
        .query_row(
            &format!(
                "SELECT id, json_extract(result_json, '$.result') FROM commands
                 WHERE verb = 'review' AND actor = ?1 AND status = 'done'
                   AND json_extract(result_json, '$.result.kind') = 'diff'{headed}
                 ORDER BY id DESC LIMIT 1"
            ),
            [crate::spec::worker_agent_id(task)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.and_then(|(id, t)| Some((id, serde_json::from_str(&t?).ok()?))))
}

/// The numbers of `open_others`, for a reader of what a hand-merge request waits for.
pub(crate) fn open_other_numbers(
    c: &Connection,
    repo: &str,
    pr: i64,
) -> rusqlite::Result<Vec<i64>> {
    Ok(open_others(c, repo, pr)?
        .into_iter()
        .map(|o| o.pr)
        .collect())
}

/// Issue 331: the other pull requests makibad follows in this repository, not read closed.
fn open_others(c: &Connection, repo: &str, pr: i64) -> rusqlite::Result<Vec<OpenPr>> {
    Ok(super::prwatch::followed(c, None)
        .map_err(|e| match e {
            crate::db::Error::Sqlite(e) => e,
            other => rusqlite::Error::InvalidParameterName(other.to_string()),
        })?
        .into_iter()
        .filter(|f| f.repo.eq_ignore_ascii_case(repo) && f.pr != pr && !f.closed)
        .map(|f| OpenPr {
            task: f.task,
            pr: f.pr,
            gen_reg: f.gen_reg,
            gen_close: f.gen_close,
        })
        .collect())
}

/// Issue 1663: whether a `merge_order` refusal of `repo#pr` passes by itself once other pull
/// requests land: it waits only for open pull requests that do not hold it in return. They hold
/// each other, and the person is asked, when one it waits for may add a check too, or when this
/// pull request is reached from one it waits for through the orders the person set and the waits
/// the gate recorded last at each one's head. A read refused on what it answered, and an order
/// after an Issue or after a pull request that is not open, are asked as well.
fn order_waits(
    w: &StateWriter,
    repo: &str,
    pr: i64,
    order: &super::gate::MergeOrder,
    open: &[OpenPr],
) -> rusqlite::Result<bool> {
    let is_open = |n: i64| open.iter().any(|o| o.pr == n);
    if order.not_read.len() != order.unavailable.len()
        || order.waits_for.iter().any(|x| x.check_adding)
        || order
            .after
            .iter()
            .any(|o| o.after != "pr" || !is_open(o.number))
    {
        return Ok(false);
    }
    let mut next: Vec<i64> = order
        .waits_for
        .iter()
        .map(|x| x.pr)
        .chain(order.not_read.iter().map(|x| x.0))
        .chain(order.after.iter().map(|o| o.number))
        .collect();
    if next.is_empty() {
        return Ok(false);
    }
    let mut seen = std::collections::BTreeSet::new();
    while let Some(n) = next.pop() {
        if n == pr {
            return Ok(false);
        }
        if !seen.insert(n) || !is_open(n) {
            continue;
        }
        next.extend(
            super::gate::person_orders(w.conn(), repo, n)?
                .iter()
                .filter(|o| !o.landed && o.after == "pr")
                .map(|o| o.number),
        );
        let head = super::belt::recorded_head(w, repo, n)
            .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?;
        let last: Option<String> = w
            .conn()
            .query_row(
                "SELECT payload_json FROM events WHERE kind = 'acceptance_gate'
                   AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
                   AND json_extract(payload_json, '$.pr') = ?2
                   AND json_extract(payload_json, '$.head') = ?3
                 ORDER BY id DESC LIMIT 1",
                params![repo, n, head],
                |r| r.get(0),
            )
            .optional()?;
        let last: Value = last
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        next.extend(
            last["merge_order"]["waits_for"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x["pr"].as_i64()),
        );
    }
    Ok(true)
}

fn gate_rows(w: &StateWriter, repo: &str, pr: i64) -> rusqlite::Result<GateRows> {
    let c = w.conn();
    let ci = ci_rows(c, repo, pr)?;
    let payloads = |kind: &str| -> rusqlite::Result<Vec<(i64, Value)>> {
        let mut st =
            c.prepare("SELECT id, payload_json FROM events WHERE kind = ?1 ORDER BY id")?;
        let rows = st.query_map([kind], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, text) = row?;
            if let Some(v) = text.and_then(|t| serde_json::from_str::<Value>(&t).ok())
                && same_pr(&v, repo, pr)
            {
                out.push((id, v));
            }
        }
        Ok(out)
    };
    let text = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().to_string();
    let pin = payloads("acceptance_gate")?
        .into_iter()
        .find(|(_, v)| v["manifest_digest"].is_string())
        .map(|(id, v)| super::gate::Pin {
            id,
            commit: text(&v, "manifest_commit"),
            paths: v["paths"].clone(),
            digest: text(&v, "manifest_digest"),
        });
    let projects = c
        .prepare("SELECT slug, origin_url FROM projects WHERE status = 'active' ORDER BY slug")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let task: Option<String> = c
        .query_row(
            "SELECT r.task_id FROM pr_watches p JOIN runs r ON r.id = p.run_id
             WHERE lower(p.repo) = lower(?1) AND p.pr = ?2 ORDER BY p.id DESC LIMIT 1",
            params![repo, pr],
            |r| r.get(0),
        )
        .optional()?;
    let mut review = ReviewRows::default();
    if let Some(t) = &task {
        review.kind = c
            .query_row(
                "SELECT l.kind FROM runs r JOIN run_launch l ON l.run_id = r.id
                 WHERE r.task_id = ?1 ORDER BY l.id DESC LIMIT 1",
                [t],
                |r| r.get(0),
            )
            .optional()?;
        review.row = newest_diff_review(c, t, false)?;
        review.read = newest_diff_review(c, t, true)?;
    }
    let others = open_others(c, repo, pr)?;
    // Issue 338: the merge orders the person set on this pull request, from the ledger only.
    let orders = super::gate::person_orders(c, repo, pr)?;
    let approvals = payloads("acceptance_approved")?;
    let attempted = payloads("merge_attempted")?;
    let merge_yes = merge_yes(c, repo, pr, &attempted)?;
    let attempts = attempted
        .into_iter()
        .map(|(id, v)| (id, text(&v, "head")))
        .collect();
    // Issue 663: the newest answer decides, whatever it was.
    let tests_answer = match &task {
        None => None,
        Some(t) => c
            .query_row(
                "SELECT p.id, p.answer, p.answered_by, p.context_json FROM pending p
                   JOIN runs r ON r.id = p.run_id
                 WHERE r.task_id = ?1 AND p.kind = 'question' AND p.status = 'answered'
                   AND json_extract(p.context_json, '$.by') = 'makibad'
                   AND json_extract(p.context_json, '$.stop_line') = 'tests'
                   AND json_extract(p.context_json, '$.pr') = ?2
                 ORDER BY p.id DESC LIMIT 1",
                params![t, format!("{}#{pr}", repo.to_lowercase())],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                        r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                        r.get::<_, PendingContext>(3)?,
                    ))
                },
            )
            .optional()?
            .map(|(id, a, by, ctx)| (id, a, by, ctx.value().clone())),
    };
    // Issue 843: the person's yes to an entry of the task that names the existing tests it edits.
    let design_tests = match &task {
        None => Vec::new(),
        Some(t) => {
            let mut st = c.prepare(
                "SELECT p.id, json_extract(p.context_json, '$.edits_tests') FROM pending p
                   JOIN runs r ON r.id = p.run_id
                 WHERE r.task_id = ?1 AND p.kind = 'question' AND p.status = 'answered'
                   AND p.answer = 'yes' AND p.answered_by IN (?2, ?3)
                   AND coalesce(json_extract(p.context_json, '$.by'), '') != 'makibad'
                   AND json_type(p.context_json, '$.edits_tests') = 'array'
                 ORDER BY p.id",
            )?;
            // Issue 1201: the operator's yes counts as the person's here.
            st.query_map(
                params![t, crate::spec::AGENT_PERSON, crate::spec::AGENT_OPERATOR],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .map(|(id, list)| {
                let paths: Vec<String> = serde_json::from_str(&list).unwrap_or_default();
                (id, paths)
            })
            .collect()
        }
    };
    Ok(GateRows {
        latest_ci: ci
            .last()
            .map(|(_, v)| (text(v, "status"), text(v, "head_oid"))),
        failed: failed_of(&ci),
        pin,
        projects,
        task,
        review,
        others,
        orders,
        approvals,
        attempts,
        tests_answer,
        design_tests,
        no_ci: no_ci_rows(c, repo, pr)?,
        merge_yes,
    })
}

/// Issue 1759: the person's newest approval of a landing of `repo#pr`: the newest of its
/// `attempted` events (oldest first) made on a merge entry the person approved, when that entry
/// is the newest merge entry of the PR the person answered (a later refusal ends it).
fn merge_yes(
    c: &Connection,
    repo: &str,
    pr: i64,
    attempted: &[(i64, Value)],
) -> rusqlite::Result<Option<MergeYes>> {
    let Some((attempt, a)) = attempted
        .iter()
        .rfind(|(_, a)| a["approved_by"] == "person" && a["pending_id"].is_i64())
    else {
        return Ok(None);
    };
    let newest: Option<(i64, Option<String>, PendingContext)> = c
        .query_row(
            "SELECT id, answer, context_json FROM pending
             WHERE kind = 'merge' AND status = 'answered' AND answered_by = 'person'
               AND lower(json_extract(context_json, '$.repo')) = lower(?1)
               AND json_extract(context_json, '$.pr') = ?2
             ORDER BY id DESC LIMIT 1",
            params![repo, pr],
            |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, PendingContext>(2)?)),
        )
        .optional()?;
    let Some((pending, answer, context)) = newest else {
        return Ok(None);
    };
    if Some(pending) != a["pending_id"].as_i64() || answer.as_deref() != Some("approved") {
        return Ok(None);
    }
    let (Some(head), Some(method)) = (a["head"].as_str(), context.method()) else {
        return Ok(None);
    };
    Ok(Some(MergeYes {
        attempt: *attempt,
        head: head.to_string(),
        pending,
        method: method.to_string(),
        warnings: context.warnings(),
    }))
}

/// The id of the newest record of `repo#pr` (`pr_opened` or `fix_pushed`, which every
/// `prwatch::register` writes, also when it takes up an older watch row again), if any.
pub(super) fn newest_watch(w: &StateWriter, repo: &str, pr: i64) -> rusqlite::Result<Option<i64>> {
    w.conn().query_row(
        "SELECT max(id) FROM events WHERE kind IN ('pr_opened', 'fix_pushed')
           AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
           AND json_extract(payload_json, '$.pr') = ?2",
        params![repo, pr],
        |r| r.get(0),
    )
}

/// The head of the newest record of `repo#pr` (`pr_opened` or `fix_pushed`), if any.
pub(super) fn newest_head(
    w: &StateWriter,
    repo: &str,
    pr: i64,
) -> rusqlite::Result<Option<String>> {
    w.conn()
        .query_row(
            "SELECT json_extract(payload_json, '$.head_oid') FROM events
             WHERE kind IN ('pr_opened', 'fix_pushed')
               AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
               AND json_extract(payload_json, '$.pr') = ?2
             ORDER BY id DESC LIMIT 1",
            params![repo, pr],
            |r| r.get(0),
        )
        .optional()
        .map(Option::flatten)
}

/// The heads of the failed `ci_completed` events among `ci` (one pull request's).
fn failed_of(ci: &[(i64, Value)]) -> std::collections::BTreeSet<String> {
    ci.iter()
        .filter(|(_, v)| v["status"] == json!("failed"))
        .filter_map(|(_, v)| v["head_oid"].as_str().map(String::from))
        .collect()
}

/// The `ci_completed` payloads of `repo#pr`, oldest first.
fn ci_rows(c: &Connection, repo: &str, pr: i64) -> rusqlite::Result<Vec<(i64, Value)>> {
    let mut st =
        c.prepare("SELECT id, payload_json FROM events WHERE kind = 'ci_completed' ORDER BY id")?;
    let rows = st.query_map([], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, text) = row?;
        if let Some(v) = text.and_then(|t| serde_json::from_str::<Value>(&t).ok())
            && same_pr(&v, repo, pr)
        {
            out.push((id, v));
        }
    }
    Ok(out)
}

/// The heads with a failed `ci_completed` for `repo#pr`: what the merge gate takes as the failed
/// run at a test commit (`GateRows::failed`), and what Issue 307's check before CI reads.
pub(crate) fn failed_heads(
    c: &Connection,
    repo: &str,
    pr: i64,
) -> rusqlite::Result<std::collections::BTreeSet<String>> {
    Ok(failed_of(&ci_rows(c, repo, pr)?))
}

/// Issue 307, before `pr opened|pushed` is recorded (outside the door's lock: it reads GitHub and
/// git). Let through only what the merge gate can never pass: a repository that is no project's,
/// or a project clone whose origin does not name it (the gate fetches only through such an
/// origin). Otherwise the pull request is read and fetched as the gate does, and
/// `gate::before_ci` judges the head against the failed runs recorded for this pull request; what
/// cannot be read refuses. Let through, the answer says whether `head` is a merge commit of the
/// base onto `prev`, the head recorded last (Issues 358, 1194: also one that resolved a
/// conflict); unchecked, it is not.
#[allow(clippy::too_many_arguments)]
pub(super) fn pr_before_ci(
    projects: &[(String, Option<String>)],
    failed: &std::collections::BTreeSet<String>,
    repo: &str,
    pr: i64,
    head: &str,
    prev: Option<&str>,
    mine: Option<&str>,
) -> Result<bool, Before> {
    use super::gate;
    let Some(clone) = read_clone(projects, repo) else {
        return Ok(false);
    };
    let why = |e: gate::Reject| {
        Before::Ci(format!(
            "{repo}#{pr} cannot be checked before CI (Issue 307): {}; nothing was recorded",
            e.0
        ))
    };
    let program = super::gh::program();
    let (_url, base_branch, _, head_branch) = gate::pr_view_branch_read(&program, repo, pr)
        .map_err(gate::Reject::from)
        .map_err(why)?;
    // Issue 1189: the task named is the one whose branch the pull request is from.
    if mine.is_some_and(|m| m != head_branch) {
        return Err(Before::Branch(head_branch));
    }
    let (base, fetched) = gate::fetch(&clone, repo, pr, &base_branch).map_err(why)?;
    if fetched != head {
        return Err(Before::Ci(format!(
            "{repo}#{pr} has the head {fetched} at origin, not {head}; record the head the pull request has (once makibad's push notice names it)"
        )));
    }
    gate::before_ci(
        &clone,
        &base,
        head,
        &|sha| failed.contains(sha),
        &format!("for {repo}#{pr}"),
    )
    .map_err(|e| Before::Ci(e.0))?;
    Ok(prev.is_some_and(|p| p != head && gate::merge_of_base_onto(&clone, &base, p, head)))
}

/// Why `pr` was refused by what it read outside the door's lock.
pub(super) enum Before {
    /// Issue 307's check before CI, or a read it needs that failed.
    Ci(String),
    /// Issue 1189: the pull request's head branch at GitHub, which is not the task's.
    Branch(String),
}

/// The project clone the `pr` verb reads `repo` through: a project's clone whose `origin` names
/// it. None: GitHub is not read (the merge gate can never pass such a pull request).
fn read_clone(projects: &[(String, Option<String>)], repo: &str) -> Option<PathBuf> {
    use super::gate;
    let repos = super::prepare::Places::from_env(Path::new("")).repos;
    let clone = gate::clone_of(projects, &repos, &repo.to_lowercase())?;
    gate::origin_of(&clone, repo).ok()?;
    Some(clone)
}

/// Issue 1189, for `pr rerun`: the pull request's head branch at GitHub, read as `pr_before_ci`
/// reads it and for the same repositories (None for the others). A read that fails refuses.
fn pr_head_branch(
    projects: &[(String, Option<String>)],
    repo: &str,
    pr: i64,
) -> Result<Option<String>, String> {
    if read_clone(projects, repo).is_none() {
        return Ok(None);
    }
    let program = super::gh::program();
    match super::gate::pr_view_branch_read(&program, repo, pr) {
        Ok((_, _, _, branch)) => Ok(Some(branch)),
        Err(e) => Err(format!(
            "{repo}#{pr}: its head branch cannot be read: {}; nothing was recorded",
            super::gate::Reject::from(e).0
        )),
    }
}

/// The active projects (slug, origin URL), as the `pr` verb's reads outside the lock take them.
pub(super) fn active_projects(w: &StateWriter) -> rusqlite::Result<Vec<(String, Option<String>)>> {
    w.conn()
        .prepare("SELECT slug, origin_url FROM projects WHERE status = 'active' ORDER BY slug")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}

/// The run's branch: `makiba/<task>` when it has none, as push.rs takes it. None: no such run.
fn run_branch(c: &Connection, task: &str) -> rusqlite::Result<Option<String>> {
    c.query_row(
        "SELECT COALESCE(branch, 'makiba/' || task_id) FROM runs WHERE task_id = ?1",
        [task],
        |r| r.get(0),
    )
    .optional()
}

/// Issue 1189: the refusal of a `pr` whose task's branch `mine` is not `branch`, the pull
/// request's head branch at GitHub; it names the newest run of a project of `repo` on `branch`.
fn branch_refusal(
    w: &StateWriter,
    args: &Value,
    repo: &str,
    pr: i64,
    mine: Option<&str>,
    branch: &str,
) -> Result<DoorError, DoorError> {
    let task = args.get("task").and_then(Value::as_str).unwrap_or_default();
    let runs: Vec<(String, Option<String>)> = w
        .conn()
        .prepare(
            "SELECT r.task_id, p.origin_url FROM runs r JOIN projects p ON p.id = r.project_id
              WHERE COALESCE(r.branch, 'makiba/' || r.task_id) = ?1 ORDER BY r.id DESC",
        )
        .and_then(|mut st| {
            st.query_map([branch], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()
        })
        .map_err(internal)?;
    let owner = runs.into_iter().find_map(|(t, url)| {
        url.as_deref()
            .and_then(super::triage::owner_repo_from_url)
            .is_some_and(|r| r.eq_ignore_ascii_case(repo))
            .then_some(t)
    });
    Ok(refuse(
        ErrorKind::Conflict,
        format!(
            "{repo}#{pr}: its head branch at GitHub is {branch}, not {}, the branch of {task}; nothing was recorded",
            mine.unwrap_or_default()
        ),
        owner.map_or(String::new(), |o| format!("record it with task {o}")),
    ))
}

/// `(repo, pr, head)` of a `gate` request.
/// The argument `repo` as the gate takes it: `owner/name`, each part letters, digits, `.`, `_`
/// or `-` (shared by `merge` action `order`, Issue 338).
fn repo_arg(args: &Value) -> Result<&str, DoorError> {
    let repo = str_arg(args, "repo")?;
    let ok = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    if !repo.split_once('/').is_some_and(|(o, n)| ok(o) && ok(n)) {
        return Err(usage(format!("repo is owner/name, not {repo:?}")));
    }
    Ok(repo)
}

fn gate_args(args: &Value) -> Result<(String, i64, String), DoorError> {
    let repo = repo_arg(args)?;
    let pr = args["pr"]
        .as_i64()
        .filter(|n| *n > 0)
        .ok_or_else(|| usage("the argument pr (a number) is missing"))?;
    let head = str_arg(args, "head")?;
    if head.len() != 40
        || !head
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(usage(
            "head is the full 40-character commit id, in lowercase",
        ));
    }
    Ok((repo.to_string(), pr, head.to_string()))
}

/// What the gate found outside the door's lock: refused before the git checks, a read of GitHub
/// that still failed after its tries (Issue 512: nothing about the pull request), or the verdict.
enum Found {
    Before(String),
    Unavailable(String),
    Ran(Box<super::gate::Verdict>, bool, Value),
}

/// The review state of the PR's head `head` (Issue 263), from the task's last diff review: `state`
/// is `passed`, `blockers` (passed, with blockers found: not a pass), `none`, `stale`,
/// `not-established` or `not-required` (only Markdown or `docs/` changed). A review of another
/// head is carried to this one only when the PR's own changes are byte-equal (a join commit of
/// the base, a rebase); otherwise it is stale. Issue 564: for code, the head the PR is held to is
/// that of the newest passed diff review that names one (its reader read the change), so a later
/// attempt that read nothing does not hide it; with none, the last diff review's. Issue 557: a
/// docs-only PR needs no review, but when its task's worker ran a passed diff review of a head, a
/// head after it is held the same way (stale unless carried), whatever that review found.
fn gate_review(rows: &GateRows, clone: &Path, base: &str, head: &str, docs: bool) -> Value {
    let mut r = json!({"state": "not-established", "head": head});
    if docs {
        r["state"] = json!("not-required");
        if rows.task.is_some()
            && let Some((_, l)) = &rows.review.read
        {
            r["reviewed_head"] = l["head"].clone();
            if let Some(rh) = l["head"].as_str()
                && rh != head
            {
                carry(&mut r, clone, base, rh, head, true);
            }
        }
        return r;
    }
    let rv = &rows.review;
    if rows.task.is_none() {
        r["reason"] = json!("no task of makiba is tied to this PR by a watch");
        return r;
    }
    match rv.kind.as_deref() {
        None => {
            r["reason"] = json!("the PR's task has no launched run");
            return r;
        }
        Some("code") => {}
        Some(_) => {
            r["reason"] =
                json!("the PR's task is not a code task, and the PR changes more than docs");
            return r;
        }
    }
    let Some((_, l)) = &rv.row else {
        r["state"] = json!("none");
        return r;
    };
    // Issue 564: the stale check judges from the newest passed round that names a head, as for
    // docs (Issue 557), so a later attempt that read nothing cannot hide the head a reader read;
    // with no such round, from the newest row as before.
    let (judged, passed) = match &rv.read {
        Some((_, p)) => (p, true),
        None => (l, l["verdict"] == json!("passed")),
    };
    r["reviewed_head"] = judged["head"].clone();
    if let Some(rh) = judged["head"].as_str()
        && rh != head
    {
        carry(&mut r, clone, base, rh, head, passed);
    }
    if r["state"] == json!("stale") {
        return r;
    }
    for k in ["reader", "round", "allowed", "findings", "reason", "tests"] {
        if !l[k].is_null() {
            r[k] = l[k].clone();
        }
    }
    r["state"] = json!(match l["verdict"].as_str() {
        Some("passed") if l["findings"]["blocker"].as_i64().unwrap_or(0) > 0 => "blockers",
        Some("passed") => "passed",
        _ => "not-established",
    });
    // Issue 1849: a carry over a resolved merge vouches for no test edit and no refactor claim.
    let resolved = !r["resolved"].is_null();
    // Issue 1694: the verdict is the round's whose head the state was judged from.
    if r["state"] == json!("passed")
        && !resolved
        && l["head"] == judged["head"]
        && l["same_checks"] == json!(true)
    {
        r["same_checks"] = json!(true);
    }
    // Issue 1103: the round judged from was asked to check a refactor-only claim.
    if passed && !resolved && judged["refactor_claimed"] == json!(true) {
        r["refactor_claimed"] = json!(true);
    }
    r
}

/// Issue 344: a review of `rh` is carried to `head` only over clean merges of the base (and, for
/// code, only a passed one: `passed`). Issue 857: `rh` must be an ancestor of `head`, and the own
/// changes need not be byte-equal (a clean merge brings nothing beyond the base, even into a file
/// the pull request changes); `same_changes` still says whether they are. Not carried, `r` becomes
/// `stale` and names the commits no review read.
fn carry(r: &mut Value, clone: &Path, base: &str, rh: &str, head: &str, passed: bool) {
    // Issue 1849: also over merges of the base that resolved only their conflicts; those are
    // named in `resolved`, and nothing the reader alone vouched for is carried over them.
    let after = super::gate::after_review_resolved(clone, base, rh, head);
    let merges_only = matches!(&after, Ok((_, not_merges)) if not_merges.is_empty());
    let carried = merges_only && passed && super::gate::descends(clone, rh, head);
    if carried {
        match super::gate::after_review(clone, base, rh, head) {
            Ok((_, strict)) if strict.is_empty() => {}
            Ok((_, strict)) => r["resolved"] = json!(strict),
            Err(e) => r["resolved"] = json!([e.0]),
        }
    }
    let same = carried && super::gate::same_changes(clone, base, rh, head);
    if !carried {
        r["state"] = json!("stale");
        match after {
            Ok((all, not_merges)) => {
                let unread = if not_merges.is_empty() {
                    all
                } else {
                    not_merges
                };
                r["unread"] = json!(unread);
            }
            Err(e) => r["unread_error"] = json!(e.0),
        }
    }
    r["same_changes"] = json!(same);
}

/// The line the gate's answer carries for a review state.
fn gate_review_line(r: &Value) -> String {
    let short = |v: &Value| {
        v.as_str()
            .map(|s| s[..s.len().min(12)].to_string())
            .unwrap_or_default()
    };
    let head = short(&r["head"]);
    match r["state"].as_str().unwrap_or_default() {
        "blockers" => format!(
            "review of {head}: passed by {} but with {} blocker(s) found",
            r["reader"].as_str().unwrap_or("?"),
            r["findings"]["blocker"]
        ),
        "stale" => {
            let unread: Vec<String> = r["unread"]
                .as_array()
                .map(|a| a.iter().map(short).collect())
                .unwrap_or_default();
            let named = match unread.len() {
                0 => "unknown".to_string(),
                n if n > 20 => format!("{}, and {} more", unread[..20].join(", "), n - 20),
                _ => unread.join(", "),
            };
            format!(
                "review of {head}: stale (the last diff review read {}; commits no diff review read: {named})",
                short(&r["reviewed_head"])
            )
        }
        "not-required" => {
            format!("review of {head}: not required (only Markdown or docs/ changed)")
        }
        "passed" if r["same_changes"] == json!(true) => format!(
            "{} (read {}, same changes)",
            review_line(r),
            short(&r["reviewed_head"])
        ),
        "passed" if r["same_changes"] == json!(false) => format!(
            "{} (read {}, only clean merges of the base since)",
            review_line(r),
            short(&r["reviewed_head"])
        ),
        _ => review_line(r),
    }
}

/// The warning of the merge order, with its parts (Issue 1603).
pub(crate) fn order_warning(repo: &str, pr: i64, m: &super::gate::MergeOrder) -> Warned {
    let short = |sha: &str| sha[..sha.len().min(7)].to_string();
    let waits: Vec<Value> = m
        .waits_for
        .iter()
        .map(|w| {
            json!({"n": w.pr.to_string(), "task": w.task, "commit": short(&w.test_commit),
                   "files": w.declared.join(", ")})
        })
        .collect();
    let unread: Vec<Value> = m
        .not_read
        .iter()
        .map(|(n, t, why)| json!({"n": n.to_string(), "task": t, "why": why}))
        .collect();
    let mutual: Vec<String> = m
        .waits_for
        .iter()
        .filter(|w| w.check_adding)
        .map(|w| format!("#{}", w.pr))
        .collect();
    Warned {
        line: merge_order_line(repo, pr, m),
        part: json!({
            "key": "order", "pr": format!("{repo}#{pr}"),
            "paths": &m.paths[..m.paths.len().min(10)],
            "more": (m.paths.len() > 10).then(|| (m.paths.len() - 10).to_string()),
            "waits": waits, "unread": unread,
            "mutual": (!mutual.is_empty()).then(|| mutual.join(", ")),
        }),
    }
}

/// The line of the merge order (Issue 331): the check paths, the open pull requests that hold
/// the pull request and those that could not be read.
fn merge_order_line(repo: &str, pr: i64, m: &super::gate::MergeOrder) -> String {
    let paths = if m.paths.len() > 10 {
        format!(
            "{}, and {} more",
            m.paths[..10].join(", "),
            m.paths.len() - 10
        )
    } else {
        m.paths.join(", ")
    };
    let mut line = format!(
        "{repo}#{pr} changes {paths} (it may add or tighten a check over tests/); open pull requests have test commits whose declared tests cannot change"
    );
    let waiting: Vec<String> = m
        .waits_for
        .iter()
        .map(|w| {
            format!(
                "#{} (task {}, test commit {}: {})",
                w.pr,
                w.task,
                &w.test_commit[..w.test_commit.len().min(7)],
                w.declared.join(", ")
            )
        })
        .collect();
    if !waiting.is_empty() {
        line = format!("{line}: {}", waiting.join(", "));
    }
    if !m.not_read.is_empty() {
        let unread: Vec<String> = m
            .not_read
            .iter()
            .map(|(n, t, why)| format!("#{n} (task {t}: {why})"))
            .collect();
        line = format!(
            "{line}; not read, so held as if waiting: {}",
            unread.join(", ")
        );
    }
    let mutual: Vec<String> = m
        .waits_for
        .iter()
        .filter(|w| w.check_adding)
        .map(|w| format!("#{}", w.pr))
        .collect();
    if !mutual.is_empty() {
        line = format!(
            "{line}; {} may add a check too: the two hold each other, and the person decides their order",
            mutual.join(", ")
        );
    }
    line
}

/// The gate's reads of GitHub and git: no lock is held while they run.
fn gate_outside(rows: &GateRows, repo: &str, pr: i64, head: &str) -> Found {
    use super::gate;
    let program = super::gh::program();
    let (url, base_branch, view_head) = match gate::pr_view_read(&program, repo, pr) {
        Ok(v) => v,
        Err(gate::Fault::Refused(why)) => return Found::Before(why),
        Err(gate::Fault::Unavailable(why)) => return Found::Unavailable(why),
    };
    if view_head != head {
        return Found::Before(format!(
            "the PR head is {}, not {}; wait for CI on the current head",
            &view_head[..view_head.len().min(12)],
            &head[..12]
        ));
    }
    let latest_ci = rows
        .latest_ci
        .as_ref()
        .map(|(s, h)| (s.as_str(), h.as_str()));
    let latest = rows
        .latest_ci
        .as_ref()
        .map_or("none".to_string(), |(s, h)| {
            format!("{s} at {}", &h[..h.len().min(12)])
        });
    let no_pass = format!(
        "no passed ci_completed for {repo}#{pr} at {} (latest: {latest})",
        &head[..12]
    );
    // Issue 592: a head whose CI failed there is judged on, as one whose acceptance check may
    // have failed by construction (`gate::evaluate_failed`); its refusal starts with today's.
    let failed_here = latest_ci == Some(("failed", head));
    // Issue 1530: with no CI result at the head, the pull request goes on only as one of a
    // repository without CI, and every condition of that reading holds.
    let no_result = latest_ci != Some(("passed", head)) && !failed_here;
    let refused = |which: &str| {
        Found::Before(format!(
            "{no_pass}; record the head with the pr tool and wait for the CI notice. Not taken as a repository without CI: {which}; if it has none, the person merges it in the GitHub web UI"
        ))
    };
    if no_result && let Some(which) = rows.no_ci.not_watched(head) {
        return refused(which);
    }
    let repos = super::prepare::Places::from_env(Path::new("")).repos;
    let Some(clone) = gate::clone_of(&rows.projects, &repos, &repo.to_lowercase()) else {
        return Found::Before(format!(
            "no project's repository in {} is {repo}",
            repos.display()
        ));
    };
    let project = rows
        .no_ci
        .projects
        .iter()
        .find(|(slug, ..)| clone.file_name().is_some_and(|n| n == slug.as_str()));
    if no_result && project.and_then(|(_, b, _)| b.as_deref()) != Some(base_branch.as_str()) {
        return refused(&format!(
            "the base {base_branch} is not the project's recorded default branch"
        ));
    }
    let (base, fetched) = match gate::fetch_read(&clone, repo, pr, &base_branch) {
        Ok(ids) => ids,
        Err(gate::Fault::Refused(why)) => return Found::Before(why),
        Err(gate::Fault::Unavailable(why)) => return Found::Unavailable(why),
    };
    if fetched != head {
        return Found::Before(format!(
            "the PR head moved while fetching ({} -> {}); ask again",
            &head[..12],
            &fetched[..fetched.len().min(12)]
        ));
    }
    let mut v = gate::Verdict {
        base: base.clone(),
        head: head.to_string(),
        github_repo: gate::github_repo_of(&url, repo, pr),
        ..Default::default()
    };
    let mut ci = gate::Ci::new(&program);
    let failed = |sha: &str| Ok(rows.failed.contains(sha));
    // Issue 592: the newest acceptance approval of this head, of any method, is the one judged.
    // Issue 1801: with none of this head, the newest of an earlier head that this head carries
    // (only clean merges of the base after it, the set's paths and the checker as they were).
    let approval = rows
        .approvals
        .iter()
        .rfind(|(_, a)| a["head"].as_str() == Some(head))
        .or_else(|| {
            if no_result || failed_here {
                return None;
            }
            rows.approvals.iter().rev().find(|(_, a)| {
                a["head"].as_str().is_some_and(|signed| {
                    gate::acceptance_carries(&clone, &base, signed, head, &approval_set(a))
                })
            })
        });
    let judged = if no_result {
        let required = project.and_then(|(.., r)| r.clone());
        let pin = rows.pin.as_ref();
        let branch = &base_branch;
        match gate::without_ci(&clone, &base, head, branch, repo, required, pin, &mut ci) {
            Ok(gate::WithoutCi::Plain) => {
                v.result = "no_ci".into();
                v.reason = no_pass.clone();
                Ok(())
            }
            Ok(gate::WithoutCi::Publishing(files)) => {
                v.result = "no_ci_publish".into();
                v.reason = no_pass.clone();
                v.publishes = files;
                Ok(())
            }
            Ok(gate::WithoutCi::No(which)) => return refused(&which),
            Err(e) => match ci.unavailable() {
                Some(why) => return Found::Unavailable(why.to_string()),
                None => return refused(&e.0),
            },
        }
    } else if failed_here {
        gate::evaluate_failed(&clone, &base, head, repo, rows.pin.as_ref(), &mut ci, &mut v)
            .and_then(|()| match &v.github_repo {
                Some(_) => Ok(()),
                None => Err(gate::Reject(format!(
                    "the pull request's url {url:?} does not name {repo}#{pr} on GitHub, so no approval text can name it"
                ))),
            })
            .map_err(|e| gate::Reject(format!("{no_pass}; not failed by construction: {}", e.0)))
    } else if let Some((id, a)) = approval {
        let set = approval_set(a);
        let pending = a["pending_id"].as_i64().unwrap_or_default();
        gate::evaluate_approved(
            &clone,
            &base,
            head,
            repo,
            rows.pin.as_ref(),
            &mut ci,
            &set,
            (*id, pending),
            &mut v,
        )
    } else {
        // Issue 1169: the person's yes naming the declared test lifts condition (a) for it.
        gate::evaluate_designed(
            &clone,
            &base,
            head,
            repo,
            rows.pin.as_ref(),
            &mut ci,
            &failed,
            &rows.design_tests,
            &mut v,
        )
    };
    if let Err(e) = judged {
        // A read of GitHub that still failed is the cause of the error: not a refusal (Issue 512).
        // The verdict goes on, so that the test commit found is recorded (the pin) and the rules
        // on the content still apply; `judge` answers `unavailable` only if none refuses.
        v.result = if ci.unavailable().is_some() {
            "unavailable"
        } else {
            "rejected"
        }
        .into();
        v.reason = e.0;
    }
    // The tests edited after the test commit (Issue 282). A comparison that cannot be made is
    // never read as "none edited".
    match gate::edited_tests(&clone, &base, head, v.manifest_commit.as_deref(), &v.paths) {
        Ok(mut edited) => {
            // Issue 1757: the release-version test moved to the next release, exactly as
            // Cargo.toml says, is no edited test to ask about.
            if edited.iter().any(|p| p == gate::RELEASE_TEST)
                && gate::release_bump(&clone, &base, head)
            {
                edited.retain(|p| p != gate::RELEASE_TEST);
            }
            v.edited_tests = edited;
        }
        Err(e) if v.result != "rejected" => {
            v.result = "rejected".into();
            v.reason = format!(
                "the tests at head could not be compared with those before the test commit: {}",
                e.0
            );
        }
        Err(_) => {}
    }
    // Issue 513: helpers changed after the test commit and helpers the base changed after it,
    // with the diff stat of the first and of the declared paths the base merged in. A comparison that
    // cannot be made is never read as "none".
    if let Some(m) = v.manifest_commit.clone() {
        let read = gate::helper_changes(&clone, &base, head, &m, &v.paths).and_then(|(c, b)| {
            v.helpers_changed = c;
            v.base_helpers = b;
            let own: Vec<&gate::Change> = v
                .helpers_changed
                .iter()
                .chain(v.merged_tests.iter())
                .collect();
            gate::diff_stat(&clone, &m, head, &own)
        });
        match read {
            Ok(stats) => {
                v.helper_stats = stats;
            }
            Err(e) => {
                v.helpers_changed.clear();
                v.base_helpers.clear();
                if v.result != "rejected" {
                    v.result = "rejected".into();
                    v.reason = format!(
                        "the test helpers at head and at the base could not be compared with those of the test commit: {}",
                        e.0
                    );
                }
            }
        }
    }
    // Issue 843 (design-tests-approval.md): the person's yes to entries of the task that name the
    // existing tests it edits covers this head when every edited test is among them. The content
    // is not bound: the yes was given at design, before any.
    if !v.edited_tests.is_empty()
        && v.edited_tests
            .iter()
            .all(|p| rows.design_tests.iter().any(|(_, l)| l.contains(p)))
    {
        let ids: Vec<i64> = rows
            .design_tests
            .iter()
            .filter(|(_, l)| v.edited_tests.iter().any(|p| l.contains(p)))
            .map(|(id, _)| *id)
            .collect();
        v.tests_designed = Some(ids);
    }
    // Issue 663: the person's yes to a `tests` stop of an earlier head holds for this one when the
    // head would be asked the same thing again over clean merges of the base: the same Issue 513
    // lines (their object ids bind the contents), the edited tests among those approved with the
    // same own change. A git that fails is "does not hold": the stop is asked as before. Issue
    // 686: it holds at the approved head itself too, when what is asked there now (judged again
    // against the base as it is) is among what was approved.
    // Issue 867: the edited tests the person approved at design are not asked in the stop (the
    // door's `stop_edited`), so they are not compared with its tests either.
    let asked: &[String] = if v.tests_designed.is_some() {
        &[]
    } else {
        &v.edited_tests
    };
    if let Some(a) = rows.tests_approval()
        && (!v.edited_tests.is_empty() || !helper_lines(&v).is_empty())
        && helper_lines(&v) == asked_before(&a.helpers)
        && ((a.head == head && asked.iter().all(|p| a.tests.contains(p)))
            || gate::tests_carry(&clone, &base, &a.head, head, &a.tests, asked))
    {
        v.tests_carried = Some((a.id, a.head));
    }
    // Issue 1759: the person's approval of a landing at an earlier head carries to this one when
    // only merges of the base came after it and the branch's own change is the same patch.
    if let Some(y) = &rows.merge_yes
        && gate::approval_carries(&clone, &base, &y.head, head)
    {
        v.merge_carried = Some((y.pending, y.head.clone()));
    }
    // Issue 1535: whether what this head asks about its tests is only about everyday test files,
    // and whether it changes the list that says which are not.
    let asked_files: Vec<&str> = v
        .edited_tests
        .iter()
        .map(String::as_str)
        .chain(v.helpers_changed.iter().map(|c| c.path.as_str()))
        .collect();
    let everyday =
        v.merged_tests.is_empty() && gate::everyday_only(&clone, &base, head, &asked_files);
    v.everyday = everyday;
    match gate::own_paths(&clone, &base, head) {
        Ok(own) => {
            use super::design_approval::{TRUST_FILE, drops_lines_name};
            v.list_changed = own.iter().any(|p| p == TRUST_FILE);
            // Not asked of `own`, which is read against one merge base alone.
            v.names_dropped = drops_lines_name(&clone, &base, head);
        }
        Err(e) if v.result != "rejected" => {
            v.result = "rejected".into();
            v.reason = format!(
                "the gate could not read whether this pull request changes the list of safety tests: {}",
                e.0
            );
        }
        Err(_) => {}
    }
    // The merge order (Issue 331): read here, with no lock held, as every fetch of the gate. A
    // read that fails is never read as "not check-adding".
    let others: Vec<(String, i64)> = rows.others.iter().map(|o| (o.task.clone(), o.pr)).collect();
    let mut seen = std::collections::BTreeSet::new();
    let others: Vec<(String, i64)> = others
        .into_iter()
        .filter(|(_, n)| seen.insert(*n))
        .collect();
    match gate::merge_order(&program, &clone, repo, &base, &base_branch, head, &others) {
        // A pull request that could not be read from GitHub (Issue 512) is kept in the order:
        // `judge` decides what it means once every rule on the content has been applied.
        Ok(m) => v.merge_order = m,
        Err(e) if v.result != "rejected" => {
            v.result = "rejected".into();
            v.reason = format!(
                "the gate could not read whether this pull request may add a check over tests/: {}",
                e.0
            );
        }
        Err(_) => {}
    }
    // The language check (Issue 339): a read that fails is never read as "no change".
    match gate::language_change(&clone, &base, head) {
        Ok(l) => v.language_change = l,
        Err(e) if v.result != "rejected" => {
            v.result = "rejected".into();
            v.reason = format!(
                "the gate could not read whether this pull request changes the language check: {}",
                e.0
            );
        }
        Err(_) => {}
    }
    let docs = gate::docs_only(&clone, &base, head);
    let review = gate_review(rows, &clone, &base, head, docs);
    // Issue 1103: a pull request with no test commit that changes only tests, or that declares a
    // refactor the passed diff review of this head was asked to check (and leaves `.github/`
    // alone), lands under acceptance as a docs-only one does; every later rule still applies.
    if v.result == "no_manifest" && !docs {
        if gate::test_only(&clone, &base, head) {
            v.without_test = Some("test_only");
        } else if review["refactor_claimed"] == json!(true)
            && gate::refactor_declared(&clone, &base, head).is_some()
            && gate::leaves_github(&clone, &base, head)
        {
            v.without_test = Some("refactor_only");
        }
    }
    let docs_pass = v.result == "no_manifest" && (docs || v.without_test.is_some());
    Found::Ran(Box::new(v), docs_pass, review)
}

impl Door {
    /// `gate` (spec section 12): the acceptance gate for one PR at one head. GitHub and git are
    /// read with the door's lock released; the rows it judged from are read again, and its verdict
    /// recorded, in one short transaction.
    fn gate(
        &self,
        w: MutexGuard<'_, StateWriter>,
        actor: &str,
        args: &Value,
        idem: Option<&str>,
    ) -> Response {
        let fail = |w: &StateWriter, r: Response| {
            let _ = record(w, actor, "gate", args, idem, &r);
            r
        };
        let (repo, pr, head) = match gate_args(args) {
            Ok(a) => a,
            Err(e) => return fail(&w, Err(e)),
        };
        let rows = match gate_rows(&w, &repo, pr) {
            Ok(r) => r,
            Err(e) => return fail(&w, Err(internal(e))),
        };
        drop(w);
        let found = gate_outside(&rows, &repo, pr, &head);
        let w = self.writer();
        if let Err(e) = begin_as(&w, "door gate") {
            return Err(internal(e));
        }
        let judged = match self.judge(&w, actor, &repo, pr, &head, &rows, found, "gate") {
            Ok(j) => j,
            Err(e) => return fail(&w, Err(e)),
        };
        let r: Response = Ok(judged.answer);
        if !record(&w, actor, "gate", args, idem, &r) || w.conn().is_autocommit() {
            let _ = w.rollback();
            return Err(internal(
                "the request could not be recorded; nothing was done",
            ));
        }
        if let Err(e) = w.commit() {
            let _ = w.rollback();
            return Err(internal(e));
        }
        r
    }

    /// Issue 1611 (queue-ready.md section 17): the gate for `repo#pr` at `head`, asked by makibad
    /// before the PR watch updates that head because of a landing. What it judged (the verdict, a
    /// hand-merge request and its notice) is committed, as one act, only when `keep` says so inside
    /// that transaction; otherwise nothing is written.
    pub(super) fn judge_for_hand(
        &self,
        repo: &str,
        pr: i64,
        head: &str,
        keep: impl Fn(&StateWriter) -> crate::db::Result<bool>,
    ) -> Result<(), String> {
        let args = json!({"repo": repo, "pr": pr, "head": head});
        let (w, rows, found) = match self.gate_for_merge(
            self.writer(),
            "pr watch hand",
            ("makibad", &args, None),
            (repo, pr, head),
        ) {
            Ok(g) => g,
            Err(r) => return r.map(drop).map_err(|e| format!("{e:?}")),
        };
        self.judge(&w, "makibad", repo, pr, head, &rows, found, "gate")
            .map_err(|e| format!("{e:?}"))?;
        let done = keep(&w).and_then(|keep| if keep { w.commit() } else { w.rollback() });
        done.map_err(|e| {
            let _ = w.rollback();
            e.to_string()
        })
    }

    /// The gate's reads for a `merge` request or approval: the rows read, then GitHub and git with
    /// the lock released. Returns the lock with the transaction `label` begun, for `judge`, or the
    /// answer to give at once. Issue 1506: when all that changed meanwhile is the list of the other
    /// open pull requests, nothing is recorded and the gate runs again on the rows as they are now,
    /// at most `GATE_RUNS` times in all; `judge` refuses a change that is still there.
    #[allow(clippy::type_complexity)]
    fn gate_for_merge<'a>(
        &'a self,
        mut w: MutexGuard<'a, StateWriter>,
        label: &str,
        (actor, args, idem): (&str, &Value, Option<&str>),
        (repo, pr, head): (&str, i64, &str),
    ) -> Result<(MutexGuard<'a, StateWriter>, GateRows, Found), Response> {
        let mut rows = match gate_rows(&w, repo, pr) {
            Ok(r) => r,
            Err(e) => {
                let r = Err(internal(e));
                let _ = record(&w, actor, "merge", args, idem, &r);
                return Err(r);
            }
        };
        let mut run = 1;
        loop {
            drop(w);
            let found = gate_outside(&rows, repo, pr, head);
            w = self.writer();
            // The same request may have been recorded while the lock was released.
            if let Some(idem) = idem
                && let Some(first) = replay(&w, actor, idem).map_err(|e| Err(internal(e)))?
            {
                return Err(first);
            }
            if let Err(e) = begin_as(&w, label) {
                return Err(Err(internal(e)));
            }
            let Found::Ran(v, ..) = &found else {
                return Ok((w, rows, found));
            };
            if run == GATE_RUNS {
                return Ok((w, rows, found));
            }
            let again = (|| -> rusqlite::Result<Option<GateRows>> {
                if open_others(w.conn(), repo, pr)? == rows.others {
                    return Ok(None);
                }
                let now = gate_rows(&w, repo, pr)?;
                Ok(only_open_prs_changed(&mut rows, &now, v).then_some(now))
            })();
            match again {
                Ok(None) => return Ok((w, rows, found)),
                Ok(Some(now)) => {
                    if let Err(e) = w.rollback() {
                        return Err(Err(internal(e)));
                    }
                    rows = now;
                    run += 1;
                }
                Err(e) => {
                    let _ = w.rollback();
                    return Err(Err(internal(e)));
                }
            }
        }
    }

    /// The gate's judgment (Issue 431: shared by `gate` and `merge`), inside the transaction the
    /// caller began with `BEGIN IMMEDIATE`: the rows it judged from read again, the verdict, the
    /// `acceptance_gate` row (with `via`, the verb that judged), the belt's stop and fill, and the
    /// withdrawal of an older stop. On an error the transaction is rolled back and nothing stands.
    #[allow(clippy::too_many_arguments)]
    fn judge(
        &self,
        w: &StateWriter,
        actor: &str,
        repo: &str,
        pr: i64,
        head: &str,
        rows: &GateRows,
        found: Found,
        via: &str,
    ) -> Result<Judged, DoorError> {
        let (repo, head) = (repo.to_string(), head.to_string());
        let now = match gate_rows(w, &repo, pr) {
            Ok(r) => r,
            Err(e) => {
                let _ = w.rollback();
                return Err(internal(e));
            }
        };
        // Issue 1547: the mode of the project of the task, else of the repository's project.
        let mode = (|| -> rusqlite::Result<&'static str> {
            let project = match now.task.as_deref() {
                Some(t) => super::gate::project_of(w.conn(), t)?,
                None => {
                    let repos = super::prepare::Places::from_env(Path::new("")).repos;
                    super::gate::clone_of(&now.projects, &repos, &repo.to_lowercase())
                        .and_then(|c| c.file_name().map(|n| n.to_string_lossy().into_owned()))
                }
            };
            super::gate::project_mode(w.conn(), project.as_deref())
        })();
        let mode = match mode {
            Ok(m) => m,
            Err(e) => {
                let _ = w.rollback();
                return Err(internal(e));
            }
        };
        let mut review = None;
        let mut warn = false;
        // Each WARNING the gate adds, as its own line (Issue 432: a pending merge entry shows them).
        let mut warnings: Vec<String> = Vec::new();
        // Issue 1603: beside each, in the same order, the parts it was made of.
        let mut parts: Vec<Value> = Vec::new();
        let (mut verdict, reason, mut allow, event) = match found {
            Found::Before(why) => ("rejected".to_string(), why, false, None),
            Found::Unavailable(why) => (
                "unavailable".to_string(),
                format!("GitHub could not be read: {why}"),
                false,
                None,
            ),
            Found::Ran(mut v, docs, rv) => {
                // What changed while the gate ran: a new CI result, or a first pin of another test.
                if let Some(why) = changed_while_gate_ran(rows, &now, &v) {
                    ask_again(&mut v, why);
                }
                // A CI read that failed (Issue 512) is held as allowed while the rules on the
                // content run; if none refuses, it becomes `unavailable` below.
                let allow = v.result == "passed"
                    || v.result == "unavailable"
                    // Issues 1530 and 1539: allowed under both modes, with the warning below.
                    || is_no_ci(&v.result)
                    || (v.result == "no_manifest" && (mode == "human" || docs));
                let reason = if v.result == "no_manifest" && !allow {
                    format!(
                        "{}: a PR without a declared acceptance test needs the person under merge_approval_mode acceptance (only a docs-only, test-only, or reviewed refactor-only change passes); the person merges it in the GitHub web UI",
                        v.reason
                    )
                } else if v.result == "no_manifest"
                    && let Some(kind) = v.without_test
                {
                    let what = match kind {
                        "test_only" => "a test-only change".to_string(),
                        _ => format!(
                            "a refactor-only change ({} trailer) the passed diff review was asked to check",
                            super::gate::REFACTOR
                        ),
                    };
                    format!(
                        "{}; {what}: lands without an acceptance test (Issue 1103)",
                        v.reason
                    )
                } else {
                    v.reason.clone()
                };
                review = Some(rv);
                (v.result.clone(), reason, allow, Some(v))
            }
        };
        // Issue 263: a code PR whose head has no passed, blocker-free diff review. Under
        // acceptance no person is asked, so it is refused; under human the person decides and the
        // hook asks them. An earlier refusal keeps its own verdict; the review line is appended.
        let mut reason = reason;
        if let Some(rv) = &review {
            let Warned { line, part } = review_warning(rv);
            let state = rv["state"].as_str().unwrap_or_default();
            let bad = ["none", "stale", "not-established", "blockers"].contains(&state);
            // Issue 344: a head the last diff review did not read is refused under either mode.
            if allow && state == "stale" {
                allow = false;
                verdict = "review_missing".into();
                reason = format!(
                    "{line}; an unreviewed head is not merged under either merge_approval_mode: have the worker run a diff review round at this head ({}) ({reason})",
                    unread_round_rule()
                );
            } else if allow && bad && mode == "acceptance" {
                allow = false;
                verdict = "review_missing".into();
                reason = format!(
                    "{line}; merge_approval_mode acceptance lets no code pull request land without a passed diff review of this head: the person merges it in the GitHub web UI"
                );
            } else if allow && bad {
                warn = true;
                parts.push(part);
                warnings.push(line.clone());
                reason = format!("{reason}; WARNING {line}: the person decides this landing");
            } else {
                reason = format!("{reason}; {line}");
            }
        }
        // Issue 282: a test that was there before the test commit, is not declared and differs at
        // head (belt.md section 5, line 5); Issue 1233: or is declared and the test commit itself
        // changed it. Under acceptance no person is asked, so it is refused; under human the hook
        // asks them. An earlier refusal keeps its verdict and names the files.
        let edited: Vec<String> = event
            .as_ref()
            .map(|v| v.edited_tests.clone())
            .unwrap_or_default();
        let (lists, list_parts): (Vec<String>, Vec<Value>) = event
            .as_ref()
            .map(|v| helper_warnings(&v.helpers_changed, &v.merged_tests))
            .unwrap_or_default()
            .into_iter()
            .map(|w| (w.line, w.part))
            .unzip();
        // Issue 843: the person's design-stage yes that names every edited test.
        let designed: Option<Vec<i64>> = event.as_ref().and_then(|v| v.tests_designed.clone());
        // Issue 663: the person's yes to these test edits at this head or an earlier one holds for
        // this one (`gate::tests_carry`): no new stop asks it again. Issue 686: under acceptance it
        // lifts the `tests_edited` refusal of the edits it names, and nothing else.
        let carried: Option<(i64, String)> = event
            .as_ref()
            .and_then(|v| v.tests_carried.clone())
            .filter(|_| !edited.is_empty() || !lists.is_empty());
        // Issue 1535 (docs/design/phase.md): in a project in phase early, under acceptance, the
        // edits of everyday test files on a head whose diff review left no blocker and no major
        // go on and are noted. All of what the head asks about its tests, or none of it. Not where
        // nothing checked the change (`no_ci`): the person is asked there, and is shown it all.
        let early = mode == "acceptance"
            && event
                .as_ref()
                .is_some_and(|v| v.everyday && !is_no_ci(&v.result))
            && review.as_ref().is_some_and(|rv| {
                rv["state"] == "passed"
                    && rv["resolved"].is_null()
                    && rv["findings"]["blocker"].as_i64() == Some(0)
                    && rv["findings"]["major"].as_i64() == Some(0)
            });
        let early = early
            && match task_phase(w.conn(), now.task.as_deref()) {
                Ok(p) => p == PHASE_EARLY,
                Err(e) => {
                    let _ = w.rollback();
                    return Err(internal(e));
                }
            };
        // Issue 1694: in any phase, under acceptance, the edits of everyday tests that another
        // model's diff review of the head, with no blocker and no major, found to check the same
        // go on and are noted. Not with a helper change or a merged test to ask about.
        let same = !early
            && mode == "acceptance"
            && !edited.is_empty()
            && event.as_ref().is_some_and(|v| {
                v.everyday && v.helpers_changed.is_empty() && !is_no_ci(&v.result)
            })
            && review.as_ref().is_some_and(|rv| {
                rv["state"] == "passed"
                    && rv["findings"]["blocker"].as_i64() == Some(0)
                    && rv["findings"]["major"].as_i64() == Some(0)
                    && rv["same_checks"] == json!(true)
                    && rv["reader"] != json!(super::review::FRESH)
            });
        let same_through: Vec<String> = if same && carried.is_none() && designed.is_none() {
            edited.clone()
        } else {
            Vec::new()
        };
        // What goes on by the phase alone: not what the person approved already.
        let mut let_through: Vec<String> = Vec::new();
        if early && carried.is_none() {
            if designed.is_none() {
                let_through.extend(edited.iter().cloned());
            }
            if let Some(v) = &event {
                let_through.extend(v.helpers_changed.iter().map(|c| c.path.clone()));
            }
            let_through.sort();
            let_through.dedup();
        }
        // Issue 1765: why each is listed, as far as makiba knows: an edited test, or a changed helper.
        let mut let_why = serde_json::Map::new();
        if !let_through.is_empty() {
            if designed.is_none() {
                for p in &edited {
                    let_why.insert(p.clone(), json!("test_edited"));
                }
            }
            if let Some(v) = &event {
                for c in &v.helpers_changed {
                    let_why.insert(c.path.clone(), json!("helper_changed"));
                }
            }
        }
        if !edited.is_empty() {
            let Warned { line, part } = edited_warning(&edited);
            if allow
                && mode == "acceptance"
                && (carried.is_some() || designed.is_some() || early || same)
            {
                reason = format!("{reason}; {line}");
            } else if allow && mode == "acceptance" {
                allow = false;
                verdict = "tests_edited".into();
                reason = format!(
                    "{line}; merge_approval_mode acceptance lets no pull request that edits an existing test land without the person: the person merges it in the GitHub web UI ({reason})"
                );
            } else if allow {
                warn = true;
                parts.push(part);
                warnings.push(line.clone());
                reason = format!("{reason}; WARNING {line}: the person decides this landing");
            } else {
                reason = format!("{reason}; {line}");
            }
        }
        // Issue 513 (docs/design/helper-fix.md, option D): a helper changed after the test commit
        // or a declared path the base merged in cleanly needs the person's key under either mode.
        // A helper the base changed is shown below and asks nothing (Issue 1499). Each line names the object ids it was
        // judged from, so an approval shown other contents is refused (`shown_warnings`). Issue
        // 728: under acceptance the person's yes carried here recorded these very lines (the carry
        // holds only when they are the same word for word), so it stands for them: no warning.
        for (line, part) in lists.iter().zip(&list_parts) {
            if allow && mode == "acceptance" && (carried.is_some() || early) {
                reason = format!("{reason}; {line}");
            } else if allow {
                warn = true;
                parts.push(part.clone());
                warnings.push(line.clone());
                reason = format!("{reason}; WARNING {line}: the person decides this landing");
            } else {
                reason = format!("{reason}; {line}");
            }
        }
        if let Some(ids) = &designed {
            let ids: Vec<String> = ids.iter().map(i64::to_string).collect();
            reason = format!(
                "{reason}; the person approved editing these tests in pending entry {}",
                ids.join(", ")
            );
        }
        // Issue 1169: the declared tests changed after the test commit that the person's yes named.
        if let Some((paths, ids)) = event.as_ref().and_then(|v| v.declared_designed.as_ref()) {
            let ids: Vec<String> = ids.iter().map(i64::to_string).collect();
            reason = format!(
                "{reason}; the declared test(s) {} changed after the test commit: the person approved editing them in pending entry {}",
                paths.join(", "),
                ids.join(", ")
            );
        }
        if let Some((id, at)) = &carried {
            reason = if *at == head {
                format!(
                    "{reason}; the person approved these test edits in pending entry {id} at this head"
                )
            } else {
                format!(
                    "{reason}; the person approved these test edits in pending entry {id} at {}; every commit since is a clean merge of the base and the branch's own change to them is the same",
                    &at[..at.len().min(12)]
                )
            };
        }
        if allow && !let_through.is_empty() {
            reason = format!(
                "{reason}; phase early: these edits of everyday tests go on and are noted: {}",
                let_through.join(", ")
            );
        }
        if allow && !same_through.is_empty() {
            reason = format!(
                "{reason}; the diff review found that these edits of everyday tests check the same: they go on and are noted: {}",
                same_through.join(", ")
            );
        }
        // Issue 1535: the list of safety tests says what an early project is not asked about, so a
        // change to it is the person's to decide, in either phase and mode.
        // Issue 2053: so is a change that drops a test from it through `src/lines.rs`.
        let list_warnings = event.as_ref().map_or_else(Vec::new, |v| {
            let changed = v.list_changed.then(safety_list_warning);
            let dropped = v.names_dropped.then(safety_names_warning);
            changed.into_iter().chain(dropped).collect()
        });
        for Warned { line, part } in list_warnings {
            if allow {
                warn = true;
                parts.push(part);
                warnings.push(line.clone());
                reason = format!("{reason}; WARNING {line}: the person decides this landing");
            } else {
                reason = format!("{reason}; {line}");
            }
        }
        // Issue 592: a head whose acceptance failed by construction needs the person's signed
        // approval of its failure set (the ask), and a head landing on one names it; either is a
        // warning under both modes, so the person's key decides unless the approval authorizes.
        let failures: Vec<String> = event
            .as_ref()
            .map(|v| v.acceptance_failures.clone())
            .unwrap_or_default();
        let approved_in = event.as_ref().and_then(|v| v.approved_in);
        let mut approved_line = None;
        if !failures.is_empty() {
            let Warned { line, part } =
                failed_warning(&failures, approved_in.map(|(_, pending)| pending));
            if allow {
                warn = true;
                parts.push(part);
                warnings.push(line.clone());
                reason = format!("{reason}; WARNING {line}: the person decides this landing");
            } else {
                reason = format!("{reason}; {line}");
            }
            if approved_in.is_some() {
                approved_line = Some(line);
            }
        }
        // Issue 1530: a repository without CI is a warning under both modes, so only the person's
        // key lands it.
        if let Some(v) = event.as_ref().filter(|v| is_no_ci(&v.result)) {
            let Warned { line, part } = no_ci_warning(&v.result, &v.publishes);
            if allow {
                warn = true;
                reason = format!("{reason}; WARNING {line}: the person decides this landing");
                parts.push(part);
                warnings.push(line);
            } else {
                reason = format!("{reason}; {line}");
            }
        }
        let stats: Vec<String> = event
            .as_ref()
            .filter(|_| !lists.is_empty())
            .map(|v| v.helper_stats.clone())
            .unwrap_or_default();
        // Issue 331 (docs/design/merge-order.md 3.3): a pull request that may add or tighten a
        // check over tests/ waits while other open pull requests have test commits, whose declared
        // tests cannot change. Under acceptance no person is asked, so it is refused; under human
        // the person decides. An earlier refusal keeps its verdict and has the line appended.
        let mut order = event
            .as_ref()
            .map(|v| v.merge_order.clone())
            .unwrap_or_default();
        // Issue 338: the orders the person set, as read inside this transaction, whose pull
        // request or Issue has not landed.
        order.after = now.orders.iter().filter(|o| !o.landed).cloned().collect();
        // An order not known because GitHub could not be read (Issue 512), decided last.
        let mut order_unread: Option<String> = None;
        if order.holds() {
            let Warned { line, part } = order_warning(&repo, pr, &order);
            // Issue 512: with nothing known to hold it, an order that could not be read from
            // GitHub is not known; after every rule on the content, that is all that stands.
            if allow && let Some(why) = order.not_known() {
                // Decided after the last rule on the content, below; the line names it meanwhile.
                order_unread = Some(why);
                reason = format!("{reason}; {line}");
            } else if allow && mode == "acceptance" {
                allow = false;
                verdict = "merge_order".into();
                reason = format!(
                    "{line}; it waits until they land or are closed, or the person decides: the person merges it in the GitHub web UI ({reason})"
                );
            } else if allow {
                warn = true;
                parts.push(part);
                warnings.push(line.clone());
                reason = format!("{reason}; WARNING {line}: the person decides this landing");
            } else {
                reason = format!("{reason}; {line}");
            }
        }
        // Issue 338 (docs/design/merge-order.md section 6): an order the person set holds the pull
        // request until its pull request or Issue has landed, under either mode: the person
        // decided already, so neither a later secretary nor an approval with the key passes it.
        // An earlier refusal keeps its verdict and has the line appended.
        if order.person_holds() {
            let clauses: Vec<String> = order
                .after
                .iter()
                .map(|o| {
                    format!(
                        "{repo}#{pr} merges only after {} has landed (order {}, recorded by {}: {})",
                        o.named(),
                        o.event_id,
                        o.by,
                        o.reason
                    )
                })
                .collect();
            let line = format!("the person set a merge order: {}", clauses.join("; "));
            if allow {
                allow = false;
                verdict = "merge_order".into();
                reason = format!(
                    "{line}; it has not landed, so this one waits; no check makes an exception: if the person decides otherwise, they merge it in the GitHub web UI ({reason})"
                );
            } else {
                reason = format!("{reason}; {line}");
            }
        }
        // Issue 339: a change to the language check lands, under either mode, only with the
        // person's own yes to the question naming each file at head, the newest answer of that
        // question on the run deciding; a file that is not a regular one is never approved. An
        // earlier refusal keeps its verdict and has the line appended.
        let language: Vec<super::gate::LanguageEntry> = event
            .as_ref()
            .map(|v| v.language_change.clone())
            .unwrap_or_default();
        let mut language_q: Option<String> = None;
        let mut language_ok: Option<i64> = None;
        if !language.is_empty() {
            let paths: Vec<&str> = language.iter().map(|e| e.path.as_str()).collect();
            let line = if language.iter().all(|e| e.approvable()) {
                let q = language_question(&repo, pr, &language);
                language_ok = match language_approval(w, now.task.as_deref(), &q) {
                    Ok(a) => a,
                    Err(e) => {
                        let _ = w.rollback();
                        return Err(internal(e));
                    }
                };
                let line = format!(
                    "the pull request changes the language check ({}) and the person has not approved it: the person answers yes to the question {q:?} with their own makiba answer <id> yes (a range task's stop asks it; else add it with mcp__makiba__pending for the task and escalate it), then ask merge again",
                    paths.join(", ")
                );
                language_q = Some(q);
                line
            } else {
                format!(
                    "the pull request changes the language check ({}) and one of them at head is not a regular file, which no answer approves: the person lands it in the GitHub web UI",
                    paths.join(", ")
                )
            };
            if language_ok.is_none() {
                if allow {
                    allow = false;
                    verdict = "language_check".into();
                    reason = format!("{line} ({reason})");
                } else {
                    reason = format!("{reason}; {line}");
                }
            }
        }
        // Issue 512: a read of GitHub that still failed (a CI read, or an open pull request this
        // one must be ordered after), with no rule on the content refusing: the acceptance or the
        // order is not known, and that is all that stands.
        if allow && let Some(why) = order_unread {
            allow = false;
            verdict = "unavailable".into();
            reason = format!(
                "GitHub could not be read: the gate could not read an open pull request it must order this one after: {why} ({reason})"
            );
        } else if allow && verdict == "unavailable" {
            allow = false;
            reason = format!("GitHub could not be read: {reason}");
        }
        // Issue 282: a range task's pull request lands without the person only when the range was
        // approved under acceptance and the mode read now is acceptance too. The checks above are
        // those of the mode read now; a pair that is not both only adds the question to the person.
        let range = match now.task.as_deref().map(|t| super::belt::approval_of(w, t)) {
            None => None,
            Some(Ok(r)) => r,
            Some(Err(e)) => {
                let _ = w.rollback();
                return Err(internal(e));
            }
        };
        // Issue 948 (docs/design/stop-pass.md section 5.1): the person's pass of this very case (the
        // pull request, head, verdict and reason a `gate:` stop of a range task shows), on a head
        // whose newest CI passed there. A query names it and claims nothing; a merge request is
        // allowed by it, and its attempt claims it (`merge_attempt`). A read of GitHub that
        // failed, edited tests, the Issue 513 lines, the language question and an acceptance that
        // failed by construction keep their own ways: a refusal that still waits for one of them,
        // whatever its verdict, is no case to pass, and its stop carries none.
        let passable = !allow
            && range.is_some()
            && verdict != "unavailable"
            && verdict != "tests_edited"
            && !(verdict == "language_check" && language_q.is_some())
            && (edited.is_empty() || carried.is_some() || designed.is_some() || early || same)
            && (lists.is_empty() || carried.is_some() || early)
            && (language.is_empty() || language_ok.is_some())
            && (failures.is_empty() || approved_in.is_some())
            && now.latest_ci.as_ref() == Some(&("passed".to_string(), head.clone()));
        let mut pass: Option<(i64, i64, String)> = None;
        let mut pass_waits: Option<i64> = None;
        if passable {
            let case = crate::stop_pass::gate_case(&repo, pr, &head, &verdict, &reason);
            let sum = case["case_sum"].as_str().unwrap_or_default().to_string();
            let found = match gate_pass(w.conn(), &sum) {
                Ok(f) => f,
                Err(e) => {
                    let _ = w.rollback();
                    return Err(internal(e));
                }
            };
            if let Some((event, pending)) = found {
                if via == "merge" {
                    allow = true;
                    pass = Some((event, pending, sum));
                } else {
                    pass_waits = Some(event);
                }
            }
        }
        if let Some((id, range_mode)) = &range {
            let approved = range_mode.as_deref().unwrap_or("human");
            if allow && !(approved == "acceptance" && mode == "acceptance") {
                warn = true;
                let Warned { line, part } = range_warning(*id, approved, mode);
                reason = format!("{reason}; WARNING {line}: the person decides this landing");
                parts.push(part);
                warnings.push(line);
            }
        }
        // Issue 1663: a refusal that passes by itself once other pull requests land is asked of
        // nobody: no stop, no count toward the pause, and makibad asks again.
        let waits = !allow
            && verdict == "merge_order"
            && (language.is_empty() || language_ok.is_some())
            && match order_waits(w, &repo, pr, &order, &now.others) {
                Ok(yes) => yes,
                Err(e) => {
                    let _ = w.rollback();
                    return Err(internal(e));
                }
            };
        // Issue 1833: a refusal of a range task's pull request whose only reason is a review no
        // diff round has read at this head needs no judgment of the person: makibad sends the
        // worker back for that one round, once per head, and asks nobody. Any other reason beside
        // it, or a run that cannot be told, keeps the stop (the stale review is listed in it).
        let stale_only = !allow
            && range.is_some()
            && verdict == "review_missing"
            && review.as_ref().is_some_and(|rv| rv["state"] == "stale")
            && event
                .as_ref()
                .is_some_and(|v| v.result == "passed" || v.result == "no_manifest")
            && edited.is_empty()
            && lists.is_empty()
            && failures.is_empty()
            && language.is_empty()
            && !order.holds()
            && !order.person_holds()
            && !event
                .as_ref()
                .is_some_and(|v| v.list_changed || v.names_dropped);
        let mut asked_back = false;
        if stale_only && let Some(t) = now.task.as_deref() {
            // The id of the newest command when the worker was asked at this head, if it was:
            // a review turn of the worker since then that left the head unread asks the person.
            let before: rusqlite::Result<Option<(i64, i64)>> = w.conn().query_row(
                "SELECT min(json_extract(payload_json, '$.review_round_asked')),
                        min(json_extract(payload_json, '$.review_round_asked_msg')) FROM events
                  WHERE kind = 'acceptance_gate'
                   AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
                   AND json_extract(payload_json, '$.pr') = ?2
                   AND json_extract(payload_json, '$.head') = ?3
                   AND json_extract(payload_json, '$.review_round_asked') IS NOT NULL",
                params![repo, pr, head],
                |r| {
                    let a: Option<i64> = r.get(0)?;
                    let m: Option<i64> = r.get(1)?;
                    Ok(a.map(|a| (a, m.unwrap_or(0))))
                },
            );
            asked_back = match before {
                Ok(Some((asked_at, asked_msg))) => {
                    let turned: rusqlite::Result<bool> = w.conn().query_row(
                        "SELECT EXISTS (SELECT 1 FROM commands WHERE verb = 'review'
                           AND actor = ?1 AND id > ?2 AND status != 'accepted'
                           AND coalesce(json_extract(args_json, '$.kind'),
                                        json_extract(result_json, '$.result.kind')) = 'diff')
                         OR EXISTS (SELECT 1 FROM messages WHERE sender = ?1 AND id > ?3
                           AND kind IN ('report_done', 'report_blocked'))",
                        params![crate::spec::worker_agent_id(t), asked_at, asked_msg],
                        |r| r.get(0),
                    );
                    match (turned, super::push::worker_open(w, t)) {
                        (Ok(turned), Ok(open)) => open && !turned,
                        (Err(e), _) => {
                            let _ = w.rollback();
                            return Err(internal(e));
                        }
                        (_, Err(e)) => {
                            let _ = w.rollback();
                            return Err(internal(e));
                        }
                    }
                }
                Ok(None) => match super::push::tell_worker(
                    w,
                    t,
                    &format!(
                        "The merge gate refused {repo}#{pr} at {head} only because no diff round \
                         has read that head. Run one diff round at this head with the review \
                         tool ({}), then report done.",
                        unread_round_rule()
                    ),
                ) {
                    Ok(told) => told,
                    Err(e) => {
                        let _ = w.rollback();
                        return Err(internal(e));
                    }
                },
                Err(e) => {
                    let _ = w.rollback();
                    return Err(internal(e));
                }
            };
        }
        // Every answer is a record: a refusal decided before the git checks too (no base, no
        // manifest: it is never the PR's pin).
        let mut payload = match &event {
            Some(v) => json!({
                "repo": repo, "pr": pr, "base": v.base, "head": v.head, "result": v.result,
                "reason": v.reason, "mode": mode, "allow": allow,
            }),
            None => json!({
                "repo": repo, "pr": pr, "base": null, "head": head, "result": verdict,
                "reason": reason, "mode": mode, "allow": allow,
            }),
        };
        // The answer's verdict (Issue 512): `unavailable` is no refusal, and the pause of two
        // refusals in a row does not count it; `result` stays the acceptance result.
        payload["verdict"] = json!(verdict);
        if asked_back {
            // The newest command's and message's ids when the worker was first asked at this
            // head: a review command or a report of the worker after them is its turn.
            let at: rusqlite::Result<(i64, i64)> = w.conn().query_row(
                "SELECT coalesce(min(json_extract(payload_json, '$.review_round_asked')),
                                 (SELECT coalesce(max(id), 0) FROM commands)),
                        coalesce(min(json_extract(payload_json, '$.review_round_asked_msg')),
                                 (SELECT coalesce(max(id), 0) FROM messages)) FROM events
                  WHERE kind = 'acceptance_gate'
                   AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
                   AND json_extract(payload_json, '$.pr') = ?2
                   AND json_extract(payload_json, '$.head') = ?3
                   AND json_extract(payload_json, '$.review_round_asked') IS NOT NULL",
                params![repo, pr, head],
                |r| Ok((r.get(0)?, r.get(1)?)),
            );
            match at {
                Ok((at, msg)) => {
                    payload["review_round_asked"] = json!(at.max(1));
                    payload["review_round_asked_msg"] = json!(msg);
                }
                Err(e) => {
                    let _ = w.rollback();
                    return Err(internal(e));
                }
            }
        }
        if let Some(v) = &event {
            if let Some(m) = &v.manifest_commit {
                payload["manifest_commit"] = json!(m);
                payload["paths"] = json!(v.paths);
            }
            if let Some(d) = &v.manifest_digest {
                payload["manifest_digest"] = json!(d);
            }
            // Issue 730: the structured cause the belt reads for the pause.
            if v.owner_lift && v.result == "rejected" {
                payload["owner_lift"] = json!(true);
            }
            // Issue 1103: the kind of change that lands without a failing test.
            if let Some(k) = v.without_test
                && v.result == "no_manifest"
            {
                payload["without_test"] = json!(k);
            }
        }
        if !edited.is_empty() {
            payload["edited_tests"] = json!(edited);
        }
        if !failures.is_empty() {
            payload["acceptance_failures"] = json!(failures);
        }
        if let Some((id, at)) = &carried {
            payload["tests_approved"] = json!({"pending_id": id, "head": at});
        }
        if let Some((event, pending)) = approved_in {
            payload["approved_in"] = json!({"event": event, "pending_id": pending});
        }
        if !language.is_empty() {
            payload["language_check"] = json!({
                "paths": language.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
                "question": language_q, "approved": language_ok,
            });
        }
        if let Some(v) = &event {
            for (key, list) in [
                ("helpers_changed", &v.helpers_changed),
                ("merged_tests", &v.merged_tests),
                ("base_helpers", &v.base_helpers),
            ] {
                if !list.is_empty() {
                    payload[key] = json!(list.iter().map(|c| &c.path).collect::<Vec<_>>());
                }
            }
        }
        if order.holds() || order.person_holds() {
            payload["merge_order"] = json!({
                "paths": order.paths,
                "waits_for": order.waits_for.iter().map(|w| json!({
                    "pr": w.pr, "task": w.task, "test_commit": w.test_commit,
                    "declared": w.declared, "check_adding": w.check_adding,
                })).collect::<Vec<_>>(),
                "not_read": order.not_read.iter().map(|(n, t, why)| json!({
                    "pr": n, "task": t, "why": why,
                })).collect::<Vec<_>>(),
            });
            if order.person_holds() {
                payload["merge_order"]["after"] = json!(
                    order
                        .after
                        .iter()
                        .map(|o| json!({
                            "event_id": o.event_id, "after": o.after, "number": o.number,
                            "reason": o.reason, "by": o.by,
                        }))
                        .collect::<Vec<_>>()
                );
            }
            if waits {
                payload["merge_order"]["waits"] = json!(true);
            }
        }
        if let Some(t) = &now.task {
            payload["task"] = json!(t);
        }
        if let Some((id, range_mode)) = &range {
            payload["range_id"] = json!(id);
            payload["range_mode"] = json!(range_mode);
        }
        if let Some(rv) = &review {
            payload["review"] = rv.clone();
        }
        payload["via"] = json!(via);
        if let Some((event, pending, _)) = &pass {
            payload["pass"] = json!({"event": event, "pending_id": pending});
        } else if let Some(event) = pass_waits {
            payload["pass"] = json!(event);
        }
        let written = w.append_event(&NewEvent {
            kind: "acceptance_gate",
            actor: Some(actor),
            payload: Some(&payload),
            run_task_id: now.task.as_deref(),
            ..Default::default()
        });
        let event_id = match written {
            Ok(id) => id,
            Err(e) => {
                let _ = w.rollback();
                return Err(internal(format!(
                    "the verdict (this PR's pin) could not be recorded: {e}"
                )));
            }
        };
        // The belt: a refusal, or edited tests, on a range task's pull request is a stop written
        // here, then the pause rule, then the fill (belt.md 3.4), all with the verdict's record.
        let mut pending_id = None;
        // Issue 843: edited tests the person approved at design are no stop of their own.
        // Issue 1535: nor are those an early project lets through, with their helpers.
        let stop_edited: &[String] = if designed.is_some() || early || same {
            &[]
        } else {
            &edited
        };
        let stop_lists: &[String] = if early { &[] } else { &lists };
        // Issue 1447: the cause of a refusal only the person's own merge on GitHub passes, at the
        // recorded head whose CI and diff review passed (`belt::WEB_UI_ONLY`'s test, and a
        // protected path changed): it asks for that merge. A range's edited tests ask their own
        // question, whose yes lands them. Issue 1616: so is a change to the language check with a
        // file that is not a regular one, which no answer approves (a merge order it would be
        // refused under besides is named as what goes first).
        let web_only_language = language.iter().any(|e| !e.approvable());
        let recorded = match super::belt::recorded_head(w, &repo, pr) {
            Ok(h) => h.as_deref() == Some(head.as_str()),
            Err(e) => {
                let _ = w.rollback();
                return Err(internal(e));
            }
        };
        // Issue 1574: outside a range a merge order does not hold the request back, which names
        // what goes first; an order with a pull request that could not be read is not known.
        let order_known =
            payload["merge_order"].is_null() || (range.is_none() && order.not_read.is_empty());
        let cause = event.as_ref().and_then(|v| {
            let clear = !allow
                && recorded
                && now.latest_ci.as_ref() == Some(&("passed".to_string(), head.clone()))
                && review.as_ref().is_some_and(|rv| rv["state"] == "passed")
                && order_known
                && (language.is_empty() || language_ok.is_some() || web_only_language)
                && (failures.is_empty() || approved_in.is_some());
            match (verdict.as_str(), v.result.as_str()) {
                _ if !clear => None,
                ("no_manifest", "no_manifest") => Some("no_test"),
                ("tests_edited", "passed" | "no_manifest") if range.is_none() => {
                    Some("tests_edited")
                }
                ("rejected", _) if v.owner_lift => Some("approved_changed"),
                ("rejected", _) if v.protected_path => Some("protected_path"),
                ("language_check" | "merge_order", "passed" | "no_manifest")
                    if web_only_language =>
                {
                    Some("protected_path")
                }
                _ => None,
            }
        });
        let after_prs: Vec<i64> = order.waits_for.iter().map(|w| w.pr).collect();
        let hand = match (now.task.as_deref(), cause) {
            (Some(task), Some(cause)) => Some(super::belt::HandMerge {
                task,
                repo: &repo,
                pr,
                head: &head,
                cause,
                reason: &reason,
                gate_event: Some(event_id),
                after_prs: &after_prs,
            }),
            _ => None,
        };
        // A request for this head goes once the gate allows it, and makibad's own when the gate
        // refuses it for another cause (a read that failed says nothing).
        let gone = if allow {
            withdraw_hand_merges(w, "the gate allows that head", |e| {
                e.of(&repo, pr) && e.context.head() == Some(head.as_str())
            })
        } else if hand.is_none() && verdict != "unavailable" {
            withdraw_hand_merges(w, "the gate refuses that head for another cause", |e| {
                e.of(&repo, pr)
                    && e.context.head() == Some(head.as_str())
                    && e.context.cause() != Some("told")
            })
        } else {
            Ok(())
        };
        if let Err(e) = gone {
            let _ = w.rollback();
            return Err(internal(format!(
                "the hand-merge request could not be withdrawn: {e}"
            )));
        }
        if let Some(h) = hand.as_ref().filter(|_| range.is_none()) {
            let ordered: Vec<String> = order.after.iter().map(super::gate::After::named).collect();
            match super::belt::hand_alone(w, h, &ordered) {
                Ok(id) => pending_id = Some(id),
                Err(e) => {
                    let _ = w.rollback();
                    return Err(internal(format!(
                        "the hand-merge request could not be recorded: {e}"
                    )));
                }
            }
        }
        if let Some(t) = now
            .task
            .as_deref()
            .filter(|_| range.is_some() && !waits && !asked_back)
            && (!allow || !stop_edited.is_empty() || !stop_lists.is_empty())
        {
            let stop = super::belt::GateStop {
                task: t,
                repo: &repo,
                pr,
                head: &head,
                allow,
                refused: !allow && verdict != "tests_edited",
                unavailable: verdict == "unavailable",
                reason: &reason,
                edited_tests: stop_edited,
                helpers: stop_lists,
            };
            // A refusal for the language check asks the gate's own question (Issue 339), so the
            // person's answer to the stop is the approval.
            let case = Some(verdict.as_str()).filter(|_| passable);
            let asked = match language_q
                .as_deref()
                .filter(|_| verdict == "language_check")
            {
                Some(q) => super::belt::language_stop(w, &stop, q),
                None if let Some(h) = &hand => super::belt::hand_refused(w, &stop, case, h),
                // Issue 663: a `tests` stop the person already answered yes at an earlier head.
                None => match &carried {
                    Some((id, _)) if !stop.refused && !stop.unavailable => {
                        super::belt::tests_carried(w, &stop, *id)
                    }
                    _ => super::belt::refused_stop(w, &stop, case),
                },
            };
            let stopped = asked.and_then(|id| super::belt::fill(w, &self.agent).map(|_| id));
            match stopped {
                Ok(id) => pending_id = id,
                Err(e) => {
                    let _ = w.rollback();
                    return Err(internal(format!("the stop could not be recorded: {e}")));
                }
            }
        }
        // An allowance of a head refused before: its gate stop is withdrawn with this verdict, and
        // its tests stop too when no edited test is reported any more. Issue 1663: a refusal that
        // waits by itself withdraws the gate stop too, whose reason it no longer gives.
        if (allow || waits || asked_back)
            && range.is_some()
            && let Err(e) = super::belt::gate_allowed(
                w,
                &repo,
                pr,
                &head,
                allow && stop_edited.is_empty() && stop_lists.is_empty(),
            )
        {
            let _ = w.rollback();
            return Err(internal(format!("the stop could not be withdrawn: {e}")));
        }
        // Issue 1499: shown, and no part of what a stop asks or a pass is bound to.
        let noted = event.as_ref().and_then(|v| base_helpers_line(v));
        if let Some(line) = &noted {
            reason = format!("{reason}; {line}");
        }
        let mut answer = json!({"verdict": verdict, "allow": allow, "reason": reason,
                                "mode": mode, "repo": repo, "pr": pr, "head": head});
        if let Some(rv) = &review {
            answer["review"] = rv.clone();
            answer["warn"] = json!(warn);
        } else if warn {
            answer["warn"] = json!(warn);
        }
        if let Some((_, range_mode)) = &range {
            answer["range_mode"] = json!(range_mode);
        }
        if let Some(id) = pending_id {
            answer["pending_id"] = json!(id);
        }
        if let Some(event) = pass_waits {
            answer["pass"] = json!(event);
        }
        if waits {
            answer["waits"] = json!(true);
        }
        Ok(Judged {
            answer,
            allow,
            warn,
            warnings,
            parts,
            noted,
            stats,
            verdict,
            reason,
            mode,
            review,
            event: event_id,
            ask: allow && !failures.is_empty() && approved_in.is_none(),
            failures,
            approved_in,
            approved_line,
            github_repo: event.as_ref().and_then(|v| v.github_repo.clone()),
            tests_approved: carried,
            pass,
            language: language_ok,
            let_through,
            let_why,
            same_through,
            merge_carried: event
                .as_ref()
                .and_then(|v| v.merge_carried.as_ref())
                .and(now.merge_yes.as_ref())
                .filter(|y| {
                    event.as_ref().and_then(|v| v.merge_carried.as_ref())
                        == Some(&(y.pending, y.head.clone()))
                })
                .cloned(),
        })
    }
}

/// The question the person answers for a change to the language check of `repo`#`pr` (Issue
/// 339), word for word: each file of `language` with its mode and object id at head. The
/// repository is written in lower case, as the gate matches repositories in any case, so that
/// one approval holds however the repository was named.
fn language_question(repo: &str, pr: i64, language: &[super::gate::LanguageEntry]) -> String {
    let words: Vec<String> = language.iter().map(|e| e.words()).collect();
    format!(
        "{LANGUAGE_PREFIX}{}#{pr}: {}",
        repo.to_lowercase(),
        words.join(", ")
    )
}

/// The words `language_question` begins with.
const LANGUAGE_PREFIX: &str = "Approve the change to the language check of ";

/// The repository and pull request of a question `language_question` wrote, read back exactly
/// (Issue 1371): the prefix, a lower-case repository, `#`, the number in its own digits, `: ` and
/// a file list that is not empty. `None` for any other text.
fn language_subject(question: &str) -> Option<(String, i64)> {
    let rest = question.strip_prefix(LANGUAGE_PREFIX)?;
    let (subject, files) = rest.split_once(": ")?;
    let (repo, number) = subject.rsplit_once('#')?;
    let pr: i64 = number.parse().ok()?;
    let exact = !repo.is_empty()
        && repo == repo.to_lowercase()
        && pr.to_string() == number
        && !files.is_empty();
    exact.then(|| (repo.to_string(), pr))
}

/// The pending entry that approves `question` on the run of `task` (Issue 339): the newest
/// answered entry of that question there decides, and it approves only when the person answered
/// it yes with their own key (a relayed answer is the secretary's).
/// Issue 1521: the newest by the door's own record of what answered it (the `answer`, or the
/// `pending escalate` at which makibad answered a design itself), never by `answered_at`: a wall
/// clock that steps back would put the person's older yes over their newer no. Nor by the entry's
/// id: two entries of one question may be answered in either order. An answered entry with no such
/// record counts as the newest.
fn language_approval(
    w: &StateWriter,
    task: Option<&str>,
    question: &str,
) -> rusqlite::Result<Option<i64>> {
    let Some(task) = task else {
        return Ok(None);
    };
    let newest: Option<(i64, Option<String>, Option<String>)> = w
        .conn()
        .query_row(
            "SELECT p.id, p.answer, p.answered_by FROM pending p JOIN runs r ON r.id = p.run_id
             WHERE r.task_id = ?1 AND p.kind = 'question' AND p.status = 'answered'
               AND p.question = ?2
             ORDER BY (SELECT max(c.id) FROM commands c
                        WHERE c.status IN ('accepted', 'done')
                          AND (c.verb = 'answer' OR (c.verb = 'pending'
                               AND json_extract(c.args_json, '$.action') = 'escalate'))
                          AND json_extract(c.args_json, '$.id') = p.id) DESC NULLS FIRST,
                      p.id DESC LIMIT 1",
            params![task, question],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(newest.and_then(|(id, answer, by)| {
        (answer.as_deref() == Some("yes") && by.as_deref() == Some(crate::spec::AGENT_PERSON))
            .then_some(id)
    }))
}

/// What `Door::judge` decided and recorded (the `acceptance_gate` row `event`), in the open
/// transaction.
struct Judged {
    /// The answer `gate` gives.
    answer: Value,
    allow: bool,
    warn: bool,
    /// Each warning of `warn`, one line each.
    warnings: Vec<String>,
    /// The parts of each of `warnings`, in the same order (Issue 1603).
    parts: Vec<Value>,
    /// The line of the helpers the base changed (Issue 1499): shown, asking nothing.
    noted: Option<String>,
    /// The `git diff --stat` lines of the paths of the Issue 513 warnings, for the entry's text.
    stats: Vec<String>,
    verdict: String,
    reason: String,
    mode: &'static str,
    review: Option<Value>,
    event: i64,
    /// Issue 592: the verdict asks the person to sign an acceptance approval of `failures`.
    ask: bool,
    /// The failure set of a head whose acceptance failed by construction (`gate::Verdict`).
    failures: Vec<String>,
    /// The `acceptance_approved` event and pending entry the head is judged on, and its warning.
    approved_in: Option<(i64, i64)>,
    approved_line: Option<String>,
    /// GitHub's spelling of the repository, which the approval text names.
    github_repo: Option<String>,
    /// Issue 686: the person's answered `tests` stop the verdict rests on and the head it was
    /// given at (`acceptance_gate`'s `tests_approved`), which an attempt names too.
    tests_approved: Option<(i64, String)>,
    /// Issue 948: the person's pass (`stop_passed` event, its entry, the case's sum) that allowed
    /// this merge request; its attempt claims it.
    pass: Option<(i64, i64, String)>,
    /// Issue 1371: the pending entry whose yes approved the change to the language check
    /// (`acceptance_gate`'s `language_check.approved`); an attempt claims its pass.
    language: Option<i64>,
    /// Issue 1535: the everyday test files this verdict lets through by the project's phase; an
    /// attempt that needs no person's key records them (`merge_attempted`'s `phase_passed`).
    let_through: Vec<String>,
    /// Issue 1765: the reason of each path of `let_through` (`phase_passed_why`).
    let_why: serde_json::Map<String, Value>,
    /// Issue 1694: the edited tests this verdict lets through by the diff review's verdict;
    /// recorded as `let_through` is (`merge_attempted`'s `same_checks_passed`).
    same_through: Vec<String>,
    /// Issue 1759: the person's approval of a landing at an earlier head that carries to this
    /// head (`gate::approval_carries`), as read inside the verdict's transaction.
    merge_carried: Option<MergeYes>,
}

// ---- the project's phase (Issue 1535, docs/design/phase.md) ------------------------------------

/// The setting and its two values; unset is `stable`.
pub(super) const PHASE_KEY: &str = "phase";
pub(super) const PHASE_EARLY: &str = "early";
const PHASE_STABLE: &str = "stable";
/// The person's mark of what they have looked at (Issue 1545): the id of a `pr_merged` event;
/// the pull requests whose first landing record is at or before it are seen.
pub(super) const PHASE_SEEN_KEY: &str = "phase_seen";

/// The project's phase, `stable` when unset.
pub(crate) fn project_phase(c: &Connection, project: &str) -> rusqlite::Result<String> {
    Ok(super::language::get(c, project, PHASE_KEY)?.unwrap_or_else(|| PHASE_STABLE.into()))
}

/// Issue 1545: the landed pull requests the phase let through, of every period, that the person has
/// not marked seen: one row per pull request, oldest first. `mark` is the id of its first
/// `pr_merged` event, what `phase_seen` is set to.
pub(crate) fn phase_unseen(c: &Connection, project: &str) -> rusqlite::Result<Vec<Value>> {
    let seen: i64 = super::language::get(c, project, PHASE_SEEN_KEY)?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    // Every status read runs this, so each landing finds its attempt by the primary key: CROSS JOIN
    // keeps the landings outside, where a search for each attempt's landings would read them all.
    let mut landed = c.prepare(
        "SELECT json_extract(a.payload_json, '$.repo'), json_extract(a.payload_json, '$.pr'),
                json_extract(a.payload_json, '$.phase_passed'), m.id,
                json_extract(m.payload_json, '$.title'),
                json_extract(a.payload_json, '$.phase_passed_why')
         FROM events m
         CROSS JOIN events a ON a.id = json_extract(m.payload_json, '$.attempt')
         JOIN runs r ON r.task_id = json_extract(a.payload_json, '$.task_id')
         JOIN projects p ON p.id = r.project_id
         WHERE m.kind = 'pr_merged' AND a.kind = 'merge_attempted' AND p.slug = ?1
           AND json_extract(a.payload_json, '$.phase_passed') IS NOT NULL
         ORDER BY m.id",
    )?;
    let mut rows = landed.query(params![project])?;
    let mut known = std::collections::HashSet::new();
    let mut by_pr: Vec<(String, i64, Value, i64, Value)> = Vec::new();
    while let Some(r) = rows.next()? {
        let (repo, pr, paths, mark): (String, i64, String, i64) =
            (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
        let paths = serde_json::from_str::<Value>(&paths).unwrap_or(Value::Null);
        // Issue 1765: the pull request's title, and why each path is listed where it was recorded.
        let title: Option<String> = r.get(4)?;
        let why: Option<String> = r.get(5)?;
        let extra = json!({"pr_title": title,
            "why": why.and_then(|w| serde_json::from_str::<Value>(&w).ok())});
        // A pull request that more than one run follows has one landing record per run: the first
        // stands for it, so a later one does not bring back what was marked.
        if known.insert((repo.clone(), pr)) {
            by_pr.push((repo, pr, paths, mark, extra));
        }
    }
    Ok(by_pr
        .into_iter()
        .filter(|(_, _, _, mark, _)| *mark > seen)
        .map(|(repo, pr, paths, mark, extra)| {
            let mut row = json!({"repo": repo, "pr": pr, "paths": paths, "mark": mark});
            for k in ["pr_title", "why"] {
                if !extra[k].is_null() {
                    row[k] = extra[k].clone();
                }
            }
            row
        })
        .collect())
}

/// The phase of the project of `task`; `stable` with no task.
fn task_phase(c: &Connection, task: Option<&str>) -> rusqlite::Result<String> {
    let Some(task) = task else {
        return Ok(PHASE_STABLE.into());
    };
    let project: Option<String> = c
        .query_row(
            "SELECT p.slug FROM runs r JOIN projects p ON p.id = r.project_id WHERE r.task_id = ?1",
            [task],
            |r| r.get(0),
        )
        .optional()?;
    let set = match project {
        Some(p) => super::language::get(c, &p, PHASE_KEY)?,
        None => None,
    };
    Ok(set.unwrap_or_else(|| PHASE_STABLE.into()))
}

/// What the project's current early period, or its last one when it is stable, let through and has
/// landed: one row per pull request whose landing the PR watch tied to an attempt that carries
/// `phase_passed`. A period starts at the first `early` set after a `stable` one; an attempt
/// belongs to the period it was made in, whenever it landed.
fn phase_let_through(c: &Connection, project: &str) -> rusqlite::Result<Vec<Value>> {
    let mut sets = c.prepare(
        "SELECT id, json_extract(payload_json, '$.value') FROM events
         WHERE kind = 'config_set' AND json_extract(payload_json, '$.project') = ?1
           AND json_extract(payload_json, '$.key') = ?2
         ORDER BY id",
    )?;
    let mut open: Option<i64> = None;
    let mut last: Option<(i64, i64)> = None;
    let rows = sets.query_map(params![project, PHASE_KEY], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (id, value) = row?;
        if value == PHASE_EARLY {
            open.get_or_insert(id);
        } else if let Some(start) = open.take() {
            last = Some((start, id));
        }
    }
    let Some((start, end)) = open.map(|s| (s, i64::MAX)).or(last) else {
        return Ok(Vec::new());
    };
    let mut landed = c.prepare(
        "SELECT json_extract(a.payload_json, '$.repo'), json_extract(a.payload_json, '$.pr'),
                json_extract(a.payload_json, '$.phase_passed'),
                json_extract(m.payload_json, '$.merged_at')
         FROM events a
         JOIN events m ON m.kind = 'pr_merged'
           AND json_extract(m.payload_json, '$.attempt') = a.id
         JOIN runs r ON r.task_id = json_extract(a.payload_json, '$.task_id')
         JOIN projects p ON p.id = r.project_id
         WHERE a.kind = 'merge_attempted' AND a.id > ?2 AND a.id < ?3 AND p.slug = ?1
           AND json_extract(a.payload_json, '$.phase_passed') IS NOT NULL
         ORDER BY m.id",
    )?;
    let rows = landed.query_map(params![project, start, end], |r| {
        let paths: String = r.get(2)?;
        Ok(json!({
            "repo": r.get::<_, String>(0)?,
            "pr": r.get::<_, i64>(1)?,
            "paths": serde_json::from_str::<Value>(&paths).unwrap_or(Value::Null),
            "landed_at": r.get::<_, Option<String>>(3)?,
        }))
    })?;
    rows.collect()
}

/// `config get|set phase --project <slug>` (Issue 1535): how much the person is asked about the
/// project's work, `early` or `stable`. `config` is the person's verb alone, so no agent sets it.
/// A read, and a set to `stable`, answer with what was let through (`phase_let_through`).
fn phase_setting(w: &StateWriter, actor: &str, action: &str, args: &Value) -> Response {
    let key = PHASE_KEY;
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| usage(format!("{key} is a project's: name it with --project")))?;
    plain_name("project", project)?;
    let value = if action == "get" {
        super::language::get(w.conn(), project, key)
            .map_err(internal)?
            .unwrap_or_else(|| PHASE_STABLE.into())
    } else {
        let value = str_arg(args, "value")?;
        if ![PHASE_EARLY, PHASE_STABLE].contains(&value) {
            return Err(usage(format!(
                "{key} is one of {PHASE_EARLY}, {PHASE_STABLE}, not {value:?}"
            )));
        }
        w.append_event(&NewEvent {
            kind: "config_set",
            actor: Some(actor),
            payload: Some(&json!({"project": project, "key": key, "value": value})),
            ..Default::default()
        })
        .map_err(internal)?;
        value.to_string()
    };
    let mut answer = json!({"key": key, "project": project, "value": value});
    if action == "get" || value == PHASE_STABLE {
        answer["let_through"] = json!(phase_let_through(w.conn(), project).map_err(internal)?);
    }
    Ok(answer)
}

/// `config get|set phase_seen --project <slug>` (Issue 1545): the person's alone, as `config` is.
fn phase_seen(w: &StateWriter, actor: &str, action: &str, args: &Value) -> Response {
    let key = PHASE_SEEN_KEY;
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| usage(format!("{key} is a project's: name it with --project")))?;
    plain_name("project", project)?;
    if action == "get" {
        let value = super::language::get(w.conn(), project, key).map_err(internal)?;
        return Ok(json!({"key": key, "project": project, "value": value}));
    }
    let value = str_arg(args, "value")?;
    let newest: i64 = w
        .conn()
        .query_row("SELECT COALESCE(MAX(id), 0) FROM events", [], |r| r.get(0))
        .map_err(internal)?;
    // A mark past the newest event would hide what has not happened yet.
    let Some(given) = value
        .parse::<i64>()
        .ok()
        .filter(|v| (0..=newest).contains(v))
    else {
        return Err(usage(format!("{key} is an event id, not {value:?}")));
    };
    // The mark only moves forward: a line shown earlier and run later brings nothing back. Read
    // and written in the command's one transaction.
    let before = super::language::get(w.conn(), project, key)
        .map_err(internal)?
        .and_then(|v| v.parse::<i64>().ok());
    let value = before.map_or(given, |b| b.max(given)).to_string();
    w.append_event(&NewEvent {
        kind: "config_set",
        actor: Some(actor),
        payload: Some(&json!({"project": project, "key": key, "value": value})),
        ..Default::default()
    })
    .map_err(internal)?;
    Ok(json!({"key": key, "project": project, "value": value}))
}

/// Refuses a `project` that is not active: a mistyped one would look set while the real one keeps
/// landing under its old mode.
fn active_project(w: &StateWriter, project: &str) -> Result<(), DoorError> {
    let registered: bool = w
        .conn()
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM projects WHERE slug = ?1 AND status = 'active')",
            [project],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if registered {
        return Ok(());
    }
    Err(refuse(
        ErrorKind::NotFound,
        format!("no active project {project:?}"),
        "",
    ))
}

/// `config get|set asking --project <slug>` (Issue 1729): how much the person is asked, one of
/// `setup::ASKING`. A set sets the two settings the level stands for.
fn asking_setting(w: &StateWriter, actor: &str, action: &str, args: &Value) -> Response {
    let key = super::settings::ASKING_KEY;
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| usage(format!("{key} is a project's: name it with --project")))?;
    plain_name("project", project)?;
    let value = if action == "get" {
        let mode = super::gate::project_mode(w.conn(), Some(project)).map_err(internal)?;
        super::settings::asking_level(w.conn(), project, mode).map_err(internal)?
    } else {
        let value = str_arg(args, "value")?;
        let Some((level, mode, phase)) = asking_of(&json!(value)) else {
            let levels = super::setup::ASKING.map(|(name, ..)| name).join(", ");
            return Err(usage(format!("{key} is one of {levels}, not {value:?}")));
        };
        active_project(w, project)?;
        let settings = [(super::gate::MODE_KEY, mode), (PHASE_KEY, phase)];
        set_asking(w, actor, project, &settings).map_err(internal)?;
        level
    };
    Ok(json!({"key": key, "project": project, "value": value}))
}

/// `config get|set triage_lane --project <slug>` (Issue 2151): whether makibad keeps a triage lane
/// of the project running, `on` or `off` (off when never set). Setting it `on` is the person's
/// approval of the lane in place of `range approve`, so, as only the person proposes a lane by hand
/// (`belt::range_checked`), only the person's own key sets it: `config` has no agent role, and the
/// operator, who has the person's role with a key of its own, is refused here. An `on` records the
/// project's merge approval mode, which the lanes it starts are approved under; it starts the lane
/// in this transaction, or answers why it is held. An `off` ends the lanes the setting started.
fn triage_lane_setting(w: &StateWriter, actor: &str, action: &str, args: &Value) -> Response {
    let key = super::settings::TRIAGE_LANE_KEY;
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| usage(format!("{key} is a project's: name it with --project")))?;
    plain_name("project", project)?;
    if action == "get" {
        let value = super::language::get(w.conn(), project, key)
            .map_err(internal)?
            .unwrap_or_else(|| super::settings::TRIAGE_LANE_DEFAULT.into());
        return Ok(json!({"key": key, "project": project, "value": value}));
    }
    if actor != crate::spec::AGENT_PERSON {
        return Err(refuse(
            ErrorKind::Denied,
            format!("only the person sets {key}, with the person key"),
            format!("the person runs makiba config set {key} in their own shell"),
        ));
    }
    let value = str_arg(args, "value")?;
    if !["on", "off"].contains(&value) {
        return Err(usage(format!("{key} is one of on, off, not {value:?}")));
    }
    active_project(w, project)?;
    let mut payload = json!({"project": project, "key": key, "value": value});
    if value == "on" {
        let mode = super::gate::project_mode(w.conn(), Some(project)).map_err(internal)?;
        payload["approval_mode"] = json!(mode);
    }
    w.append_event(&NewEvent {
        kind: "config_set",
        actor: Some(actor),
        payload: Some(&payload),
        ..Default::default()
    })
    .map_err(internal)?;
    let held = if value == "on" {
        super::belt::keep_setting_lanes(w).map_err(internal)?;
        super::belt::setting_held(w, project).map_err(internal)?
    } else {
        super::belt::end_setting_lanes(w, project, actor).map_err(internal)?;
        None
    };
    Ok(json!({"key": key, "project": project, "value": value, "held": held}))
}

/// `config get|set merge_approval_mode --project <slug>` (Issue 1547). A project with no setting
/// answers null and follows makibad's environment.
fn mode_setting(w: &StateWriter, actor: &str, action: &str, args: &Value) -> Response {
    let key = super::gate::MODE_KEY;
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| usage(format!("{key} is a project's: name it with --project")))?;
    plain_name("project", project)?;
    let value = if action == "get" {
        super::language::get(w.conn(), project, key).map_err(internal)?
    } else {
        let value = str_arg(args, "value")?;
        if !["human", "acceptance"].contains(&value) {
            return Err(usage(format!(
                "{key} is one of human, acceptance, not {value:?}"
            )));
        }
        active_project(w, project)?;
        w.append_event(&NewEvent {
            kind: "config_set",
            actor: Some(actor),
            payload: Some(&json!({"project": project, "key": key, "value": value})),
            ..Default::default()
        })
        .map_err(internal)?;
        Some(value.to_string())
    };
    Ok(json!({"key": key, "project": project, "value": value}))
}

// ---- merge (Issue 431, docs/design/merge-act.md) ------------------------------------------------

/// The events that end an attempt of makibad's merge: its outcomes.
pub(super) const MERGE_OUTCOMES: &str =
    "'merge_done', 'merge_enqueued', 'merge_failed', 'merge_unknown'";

/// A merge act of makibad that awaits its landing (merge-act.md section 7): the newest attempt of
/// the pull request is open, or ended `merge_done` (or `merge_unknown` observed `merged`) with no
/// `pr_merged` of the pull request after the attempt; or it ended `merge_enqueued` (or
/// `merge_unknown` observed `enqueued`), a queue act, with no `merge_dequeued`, `pr_merged` or
/// `pr_closed` of the pull request after the attempt. The attempt's id is the boundary, so a
/// landing read before the outcome was written still ends the act.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Awaiting {
    pub attempt: i64,
    pub head: String,
    pub queue: bool,
}

/// The act of `repo#pr` awaiting its landing, if any: the one reader of the `merge` verb's checks
/// and of the `pr` verb's.
pub(super) fn act_awaiting(
    c: &Connection,
    repo: &str,
    pr: i64,
) -> rusqlite::Result<Option<Awaiting>> {
    act_awaiting_for(c, repo, pr, None)
}

/// `act_awaiting` for the run `run` (the PR watch's `followed`, Issue 434): only a `pr_merged` of
/// that run ends the act, since each run that follows the pull request records its own landing;
/// with `None`, a `pr_merged` of any run does.
pub(super) fn act_awaiting_for(
    c: &Connection,
    repo: &str,
    pr: i64,
    run: Option<i64>,
) -> rusqlite::Result<Option<Awaiting>> {
    let of_pr = "lower(json_extract(payload_json, '$.repo')) = lower(?1)
                 AND json_extract(payload_json, '$.pr') = ?2";
    let newest: Option<(i64, Option<String>)> = c
        .query_row(
            &format!(
                "SELECT id, json_extract(payload_json, '$.head') FROM events
                 WHERE kind = 'merge_attempted' AND {of_pr} ORDER BY id DESC LIMIT 1"
            ),
            params![repo, pr],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((attempt, head)) = newest else {
        return Ok(None);
    };
    let outcome: Option<(String, Option<String>)> = c
        .query_row(
            &format!(
                "SELECT kind, json_extract(payload_json, '$.observed') FROM events
                 WHERE kind IN ({MERGE_OUTCOMES}) AND json_extract(payload_json, '$.attempt') = ?1
                 ORDER BY id LIMIT 1"
            ),
            [attempt],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let queue = match outcome.as_ref().map(|(k, o)| (k.as_str(), o.as_deref())) {
        None | Some(("merge_done", _)) | Some(("merge_unknown", Some("merged"))) => false,
        Some(("merge_enqueued", _)) | Some(("merge_unknown", Some("enqueued"))) => true,
        Some(_) => return Ok(None),
    };
    let ends = if queue {
        "'pr_merged', 'pr_closed', 'merge_dequeued'"
    } else {
        "'pr_merged'"
    };
    let ended: bool = c.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM events WHERE kind IN ({ends}) AND id > ?3 AND {of_pr}
               AND (kind != 'pr_merged' OR ?4 IS NULL OR run_id = ?4))"
        ),
        params![repo, pr, attempt, run],
        |r| r.get(0),
    )?;
    Ok((!ended).then(|| Awaiting {
        attempt,
        head: head.unwrap_or_default(),
        queue,
    }))
}

/// End the queue act `a` of `repo#pr` and tell the secretary, in the caller's transaction. `why`:
/// `head recorded` (another head of the pull request was recorded, by the `pr` verb or the
/// outcome writer), or, from the PR watch (Issue 434), `head moved` (GitHub shows another head),
/// `closed` (read closed) or `left the queue` (read out of the queue with a removal on its
/// timeline).
pub(super) fn merge_dequeued(
    w: &StateWriter,
    task: &str,
    repo: &str,
    pr: i64,
    a: &Awaiting,
    why: &str,
) -> crate::db::Result<()> {
    merge_dequeued_with(w, task, repo, pr, &a.head, Some(a.attempt), why, None)
}

/// End a stay of `repo#pr` in the merge queue at `head` and tell the secretary, in the caller's
/// transaction: makibad's queue act (`attempt` its id) or, with `attempt` `None`, a stay the PR
/// watch recorded for a pull request queued outside makibad (Issue 476, `merge_queue_entered`).
/// `reason` is GitHub's reason for the removal that ended it (`left the queue`), when read.
#[allow(clippy::too_many_arguments)]
pub(super) fn merge_dequeued_with(
    w: &StateWriter,
    task: &str,
    repo: &str,
    pr: i64,
    head: &str,
    attempt: Option<i64>,
    why: &str,
    reason: Option<&str>,
) -> crate::db::Result<()> {
    w.append_event(&NewEvent {
        kind: "merge_dequeued",
        actor: Some("makibad"),
        payload: Some(
            &json!({"repo": repo, "pr": pr, "head": head, "attempt": attempt,
                              "why": why, "reason": reason}),
        ),
        run_task_id: Some(task),
        ..Default::default()
    })?;
    let whose = if attempt.is_some() {
        "makibad's merge queue act for"
    } else {
        "The merge queue entry, queued outside makibad, of"
    };
    notice(
        w,
        crate::spec::AGENT_SECRETARY,
        task,
        &match why {
            "left the queue" => format!(
                "{repo}#{pr} at {head} left the merge queue without landing ({}); it is still open. {}. Read why on the pull request; fix the cause (for a conflict, update the branch and record the new head), then ask again with merge.",
                reason.map_or("GitHub gave no reason".to_string(), |r| format!(
                    "GitHub's reason: {r}"
                )),
                if attempt.is_some() {
                    "makibad had enqueued it"
                } else {
                    "It was queued outside makibad"
                }
            ),
            "head moved" => format!(
                "{whose} {repo}#{pr} at {head} has ended: GitHub shows another head of the pull request, and the queue entry was bound to the old one. Record the new head with makiba pr pushed; once CI passes at it, ask again with merge."
            ),
            "closed" => format!(
                "{whose} {repo}#{pr} at {head} has ended: the pull request was closed without landing."
            ),
            _ => format!(
                "{whose} {repo}#{pr} at {head} has ended: a new head of the pull request was recorded, and the queue entry was bound to the old one. Once CI passes at the new head, ask again with merge."
            ),
        },
    )?;
    Ok(())
}

/// End a queue act (`attempt`) or a stay queued outside makibad (`attempt` `None`) of `repo#pr` at
/// `head` that makibad took out of the merge queue because GitHub marked its entry `UNMERGEABLE`
/// (Issue 575, docs/design/queue-unmergeable.md), in the caller's transaction: `merge_dequeued`
/// with `why` `unmergeable`, and the secretary told which entries ahead (`ahead`) it waits for.
/// The event's id.
#[allow(clippy::too_many_arguments)]
pub(super) fn merge_dequeued_unmergeable(
    w: &StateWriter,
    task: &str,
    repo: &str,
    pr: i64,
    head: &str,
    attempt: Option<i64>,
    ahead: &[i64],
    base: &str,
) -> crate::db::Result<i64> {
    let id = w.append_event(&NewEvent {
        kind: "merge_dequeued",
        actor: Some("makibad"),
        payload: Some(
            &json!({"repo": repo, "pr": pr, "head": head, "attempt": attempt,
                              "why": "unmergeable", "reason": null, "ahead": ahead}),
        ),
        run_task_id: Some(task),
        ..Default::default()
    })?;
    // Issue 1807: with a code worktree, makibad updates the branch itself when the wait ends.
    let itself = super::prwatch::run_base(w.conn(), task)?.is_some_and(|(_, wt)| wt);
    let (act, rest) = if itself {
        (
            format!("makibad updates the branch with {base} itself"),
            "Do not queue it or call update meanwhile.",
        )
    } else {
        (
            format!("tells you to update the branch with {base}"),
            "makibad does not update it itself. Do not queue it meanwhile.",
        )
    };
    let then = if ahead.is_empty() {
        let who = if itself { "" } else { "makibad " };
        format!("It has no entry ahead of it; once GitHub shows it out of the queue, {who}{act}")
    } else {
        let named: Vec<String> = ahead.iter().map(|n| format!("#{n}")).collect();
        format!(
            "It waits for {} to land or leave the queue, then {act}",
            named.join(", ")
        )
    };
    let sep = if itself { "." } else { ";" };
    notice(
        w,
        crate::spec::AGENT_SECRETARY,
        task,
        &format!(
            "makibad took {repo}#{pr} at {head} out of the merge queue: GitHub marked its entry UNMERGEABLE (it conflicts with an entry ahead of it). {then}{sep} {rest}"
        ),
    )?;
    Ok(id)
}

/// The `merge` verb's check, before the gate and again in its final transaction: the pull request
/// is the current one of a run the PR watch follows (`prwatch::followed`), and it has no act
/// awaiting its landing nor a hold that stands (Issue 1976). The run's task.
fn merge_check(w: &StateWriter, repo: &str, pr: i64) -> Result<String, DoorError> {
    let followed = super::prwatch::followed(w.conn(), None).map_err(internal)?;
    let Some(task) = followed
        .into_iter()
        .find(|f| f.pr == pr && f.repo.eq_ignore_ascii_case(repo))
        .map(|f| f.task)
    else {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "{repo}#{pr} is not a pull request makibad follows (the current pull request of an open run, or of a run closed less than a day ago); nothing was judged or sent"
            ),
            "record the pull request with pr first; a pull request makibad does not follow is merged by the person in the GitHub web UI",
        ));
    };
    if let Some(a) = act_awaiting(w.conn(), repo, pr).map_err(internal)? {
        let what = if a.queue {
            "is in the merge queue by makibad's act"
        } else {
            "has a merge act of makibad that has not landed yet"
        };
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "{repo}#{pr} {what} (attempt {}); nothing was judged or sent",
                a.attempt
            ),
            "wait for the act's notice, the landing, or the queue dropping it",
        ));
    }
    // Issue 1976: no merge, whoever asks, while a hold stands on any run that follows it.
    if let Some(h) = hold_stands(w.conn(), repo, pr).map_err(internal)? {
        return Err(h.refusal);
    }
    // Issue 475 (docs/design/queue-ready.md section 6): no act under an update, nor on a head the
    // PR watch judged not ready for the queue: to be updated, or held behind a pull request that
    // conflicts with it (Issue 573, docs/design/queue-overlap.md section 3.8).
    if let Some(command) = super::prwatch::update_running(w.conn(), &task).map_err(internal)? {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "{repo}#{pr} is not ready for the queue: the update command {command} of {task} is running; nothing was judged or sent"
            ),
            "wait for the update's notice and the new head's notices",
        ));
    }
    if let Some((_, u)) = readiness_refusal(w.conn(), repo, pr, &task).map_err(internal)? {
        return Err(u.refusal);
    }
    Ok(task)
}

/// `merge_check`'s readiness rule for `repo#pr` followed by `task`: the run's newest head, when its
/// newest `queue_readiness` is `update` or `hold`, with that record and the refusal it makes.
/// Issue 2042: `refuse_request` reads it again to record such a refusal as `refuse_unready` does.
fn readiness_refusal(
    c: &Connection,
    repo: &str,
    pr: i64,
    task: &str,
) -> crate::db::Result<Option<(String, Unready)>> {
    let Some(head) = super::prwatch::newest_head(c, task)? else {
        return Ok(None);
    };
    let Some(r) = super::prwatch::newest_readiness(c, repo, pr, &head)? else {
        return Ok(None);
    };
    if !matches!(r.verdict.as_str(), "update" | "hold") {
        return Ok(None);
    }
    let refusal = refuse(
        ErrorKind::Conflict,
        format!(
            "{repo}#{pr} at {} is not ready for the queue (makibad's queue_readiness {}: {}); nothing was judged or sent",
            &head[..head.len().min(7)],
            r.id,
            r.reason.as_deref().unwrap_or("update")
        ),
        "wait for its update and the new head's notices; a conflict the update could not resolve goes to the worker",
    );
    let u = Unready {
        readiness: Some(r.id),
        verdict: Some(r.verdict),
        refusal,
    };
    Ok(Some((head, u)))
}

/// Issue 2042: whether `e` is `merge_check`'s readiness refusal of `repo#pr`, read again as
/// `merge_check` reads it (the run it finds, its newest head): that run's task, the head and the
/// record. `None` when it is another refusal, or the record changed since.
fn readiness_refused(
    c: &Connection,
    repo: &str,
    pr: i64,
    e: &DoorError,
) -> Option<(String, String, Unready)> {
    let task = super::prwatch::followed(c, None)
        .ok()?
        .into_iter()
        .find(|f| f.pr == pr && f.repo.eq_ignore_ascii_case(repo))?
        .task;
    let (head, u) = readiness_refusal(c, repo, pr, &task).ok()??;
    (u.refusal == *e).then_some((task, head, u))
}

/// Issue 1976: a hold that stands on a pull request, and the refusal of a merge it makes.
struct HoldStands {
    hold: i64,
    task: String,
    head: String,
    refusal: DoorError,
}

/// Issue 1976: the hold that stands on `repo#pr`, if any: on any run that follows it (several runs
/// may follow one pull request; a hold belongs to its run), at that run's newest head, as
/// `auto_merge::standing_hold` reads it for makibad's own request. The refusal names the hold and
/// what ends it.
fn hold_stands(c: &Connection, repo: &str, pr: i64) -> crate::db::Result<Option<HoldStands>> {
    for f in super::prwatch::followed(c, None)? {
        if f.pr != pr || !f.repo.eq_ignore_ascii_case(repo) {
            continue;
        }
        let Some(head) = super::prwatch::newest_head(c, &f.task)? else {
            continue;
        };
        let Some(hold) = super::auto_merge::standing_hold(c, &f.task, repo, pr, &head)? else {
            continue;
        };
        let payload: Value = c
            .query_row(
                "SELECT payload_json FROM events WHERE id = ?1",
                [hold],
                |r| r.get::<_, Option<String>>(0),
            )?
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let by = payload["by"].as_str().unwrap_or("unknown");
        let reason = payload["reason"].as_str().unwrap_or("no reason given");
        let hint = if let Some(entry) = payload["pending_id"].as_i64() {
            let no: bool = c
                .query_row(
                    "SELECT status = 'answered' FROM pending WHERE id = ?1",
                    [entry],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(false);
            if no {
                format!(
                    "the person answered no to pending entry {entry}; to ask again, hold it for the person with a new question (merge, action hold, for_person true), whose yes lifts it; a landing or the run's close also ends it"
                )
            } else {
                format!(
                    "the hold ends only at the person's yes to pending entry {entry}, or its withdrawal"
                )
            }
        } else if let (Some(after), Some(number)) = (
            payload["until"]["after"].as_str(),
            payload["until"]["number"].as_i64(),
        ) {
            let what = if after == "pr" {
                "pull request"
            } else {
                "Issue"
            };
            let of = payload["until"]["repo"].as_str().unwrap_or(repo);
            format!("the hold ends when {what} {of}#{number} lands, or when it is lifted")
        } else {
            "the hold ends when it is lifted (merge, action lift) or the pull request lands"
                .to_string()
        };
        return Ok(Some(HoldStands {
            hold,
            task: f.task,
            head,
            refusal: refuse(
                ErrorKind::Conflict,
                format!(
                    "{repo}#{pr} is held (hold {hold}, by {by}: {reason}); nothing was judged or sent"
                ),
                hint,
            ),
        }));
    }
    Ok(None)
}

/// Issue 1976: record the refusal `e` of a merge request (not makibad's own) and, when it is a
/// hold's, a `merge_request_held` that names its command, in one transaction: such a command is
/// not the head's merge request for makibad (`auto_merge::requested`, `again_due`), so makibad
/// asks for the head after the lift. Issue 2042: when it is `merge_check`'s readiness refusal (an
/// `update` or `hold` verdict), it is recorded by `refuse_unready`, so makibad asks for the head
/// once it is told ready.
fn refuse_request(
    w: &StateWriter,
    actor: &str,
    args: &Value,
    idem: Option<&str>,
    repo: &str,
    pr: i64,
    e: DoorError,
) -> Response {
    let r: Response = Err(e.clone());
    let held = match hold_stands(w.conn(), repo, pr) {
        Ok(Some(h)) if h.refusal == e => h,
        _ => {
            if let Some((task, head, u)) = readiness_refused(w.conn(), repo, pr, &e) {
                return refuse_unready(w, actor, args, idem, &task, (repo, pr, &head), u);
            }
            let _ = record(w, actor, "merge", args, idem, &r);
            return r;
        }
    };
    if begin_as(w, "door merge held").is_err() {
        let _ = record(w, actor, "merge", args, idem, &r);
        return r;
    }
    let written = (|| -> crate::db::Result<()> {
        let Some(command) = insert_command(w, actor, "merge", args, idem, "rejected", &r) else {
            return Err(crate::db::Error::Sqlite(
                rusqlite::Error::QueryReturnedNoRows,
            ));
        };
        w.append_event(&NewEvent {
            kind: "merge_request_held",
            actor: Some(actor),
            payload: Some(
                &json!({"command_id": command, "task_id": held.task, "repo": repo,
                                  "pr": pr, "head": held.head, "hold": held.hold, "by": actor}),
            ),
            run_task_id: Some(&held.task),
            ..Default::default()
        })?;
        Ok(())
    })();
    match written.and_then(|()| w.commit()) {
        Ok(()) => {}
        Err(err) => {
            let _ = w.rollback();
            eprintln!("makibad: cannot record a held merge request of {actor}: {err}");
        }
    }
    r
}

/// Issue 2021 (stop line 8): why a merge request at `head` of `repo#pr` is refused for its
/// readiness: the newest `queue_readiness` at that head (its id and verdict, when there is one)
/// and the refusal.
struct Unready {
    readiness: Option<i64>,
    verdict: Option<String>,
    refusal: DoorError,
}

/// Issue 2021 (stop line 8): a merge request that is neither makibad's own nor the person's goes
/// on only at a head whose newest `queue_readiness` is `ready`, or under one of the line's
/// exceptions: (a) the newest is `unknown` (readiness could not judge it) and the request carries
/// the secretary's finding `found_ready`; (b) the newest CI watch result of the pull request is a
/// `ci_watch_failed` at the head whose reason starts `no_checks:` (the no-checks request); (c)
/// makibad itself asked for the head on the by-construction path (a request of its own whose
/// `auto.approvable` is set, auto_merge.rs). `None` when it goes on.
fn unready_refusal(
    c: &Connection,
    args: &Value,
    repo: &str,
    pr: i64,
    head: &str,
) -> Result<Option<Unready>, DoorError> {
    let newest = super::prwatch::newest_readiness(c, repo, pr, head).map_err(internal)?;
    let verdict = newest.as_ref().map(|r| r.verdict.as_str());
    if verdict == Some("ready") {
        return Ok(None);
    }
    let found = args
        .get("found_ready")
        .and_then(Value::as_str)
        .is_some_and(|t| !t.trim().is_empty());
    if verdict == Some("unknown") && found {
        return Ok(None);
    }
    let watch: Option<(String, Option<String>, Option<String>)> = c
        .query_row(
            "SELECT kind, json_extract(payload_json, '$.head_oid'),
                    json_extract(payload_json, '$.reason') FROM events
             WHERE kind IN ('ci_completed', 'ci_watch_failed')
               AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
               AND json_extract(payload_json, '$.pr') = ?2
             ORDER BY id DESC LIMIT 1",
            params![repo, pr],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(internal)?;
    if let Some((kind, Some(h), Some(reason))) = &watch
        && kind == "ci_watch_failed"
        && h.eq_ignore_ascii_case(head)
        && reason.starts_with("no_checks:")
    {
        return Ok(None);
    }
    let by_construction: bool = c
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM commands WHERE verb = 'merge' AND actor = 'makibad'
               AND coalesce(json_extract(args_json, '$.action'), 'request') = 'request'
               AND lower(json_extract(args_json, '$.repo')) = lower(?1)
               AND json_extract(args_json, '$.pr') = ?2
               AND lower(json_extract(args_json, '$.head')) = lower(?3)
               AND json_type(args_json, '$.auto.approvable') = 'integer')",
            params![repo, pr, head],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if by_construction {
        return Ok(None);
    }
    let what = match &newest {
        None => "none is recorded".to_string(),
        Some(r) => format!("the newest is queue_readiness {}: {}", r.id, r.verdict),
    };
    Ok(Some(Unready {
        readiness: newest.as_ref().map(|r| r.id),
        verdict: newest.as_ref().map(|r| r.verdict.clone()),
        refusal: refuse(
            ErrorKind::Conflict,
            format!(
                "{repo}#{pr} at {} has no queue-readiness record that says it can be queued ({what}); nothing was judged or sent",
                &head[..head.len().min(7)]
            ),
            "wait for the queue-readiness notice: makibad asks for a ready head itself. For a head makibad cannot judge, judge it by the readiness rule and ask again with found_ready (your finding)",
        ),
    }))
}

/// Issue 2021: record the refusal `u` of a merge request at `head` and a `merge_request_unready`
/// that names its command, in one transaction: such a command is not the head's merge request
/// for makibad (`auto_merge::requested`, `again_due`), so makibad asks for the head once it is
/// told ready.
#[allow(clippy::too_many_arguments)]
fn refuse_unready(
    w: &StateWriter,
    actor: &str,
    args: &Value,
    idem: Option<&str>,
    task: &str,
    (repo, pr, head): (&str, i64, &str),
    u: Unready,
) -> Response {
    let r: Response = Err(u.refusal.clone());
    if begin_as(w, "door merge unready").is_err() {
        let _ = record(w, actor, "merge", args, idem, &r);
        return r;
    }
    let written = (|| -> crate::db::Result<()> {
        let Some(command) = insert_command(w, actor, "merge", args, idem, "rejected", &r) else {
            return Err(crate::db::Error::Sqlite(
                rusqlite::Error::QueryReturnedNoRows,
            ));
        };
        w.append_event(&NewEvent {
            kind: "merge_request_unready",
            actor: Some(actor),
            payload: Some(
                &json!({"command_id": command, "task_id": task, "repo": repo,
                                  "pr": pr, "head": head, "readiness": u.readiness,
                                  "verdict": u.verdict, "by": actor}),
            ),
            run_task_id: Some(task),
            ..Default::default()
        })?;
        Ok(())
    })();
    match written.and_then(|()| w.commit()) {
        Ok(()) => {}
        Err(err) => {
            let _ = w.rollback();
            eprintln!("makibad: cannot record an unready merge request of {actor}: {err}");
        }
    }
    r
}

/// Each path with the object ids it was judged from (`none` for a missing entry).
fn change_list(items: &[super::gate::Change], names: &[&str]) -> String {
    items
        .iter()
        .map(|c| {
            let ids: Vec<String> = names
                .iter()
                .zip(&c.ids)
                .map(|(n, id)| format!("{n} {id}"))
                .collect();
            format!("{} ({})", c.path, ids.join(", "))
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// The paths and ids of `change_list` as a warning's parts (Issue 1603): `names` are the keys of
/// the places the ids were read at.
fn change_parts(items: &[super::gate::Change], names: &[&str]) -> Value {
    items
        .iter()
        .map(|c| {
            let ids: Vec<Value> = names
                .iter()
                .zip(&c.ids)
                .map(|(n, id)| json!([n, id]))
                .collect();
            json!({"path": c.path, "ids": ids})
        })
        .collect()
}

/// The warnings of Issue 513 that ask the person, one per non-empty list.
pub(crate) fn helper_warnings(
    helpers_changed: &[super::gate::Change],
    merged_tests: &[super::gate::Change],
) -> Vec<Warned> {
    let mut warnings = Vec::new();
    if !helpers_changed.is_empty() {
        warnings.push(Warned {
            line: format!(
                "test helpers changed after the test commit, which no rule can tell a fix from a weakening: {}",
                change_list(helpers_changed, &["test commit", "head"])
            ),
            part: json!({"key": "helpers_changed",
                         "changes": change_parts(helpers_changed, &["test_commit", "head"])}),
        });
    }
    if !merged_tests.is_empty() {
        warnings.push(Warned {
            line: format!(
                "declared tests that head holds as git's clean merge of the test commit and the base: {}",
                change_list(merged_tests, &["test commit", "base", "head"])
            ),
            part: json!({"key": "merged_tests",
                         "changes": change_parts(merged_tests, &["test_commit", "base", "head"])}),
        });
    }
    warnings
}

/// The warning lines of Issue 513 that ask the person, for verdict `v`, one per non-empty list, each path with the
/// object ids it was judged from (`none` for a missing entry).
fn helper_lines(v: &super::gate::Verdict) -> Vec<String> {
    helper_warnings(&v.helpers_changed, &v.merged_tests)
        .into_iter()
        .map(|w| w.line)
        .collect()
}

/// The lines a `tests` stop recorded, without those of `base_helpers_line`, which a stop written
/// before Issue 1499 may hold.
fn asked_before(recorded: &[String]) -> Vec<String> {
    recorded
        .iter()
        .filter(|l| !l.starts_with(BASE_HELPERS))
        .cloned()
        .collect()
}

/// How each form of `base_helpers_line` ever started.
const BASE_HELPERS: &str = "test helpers the base changed after the test commit was made";

/// The line of the helpers the base changed after the test commit (Issue 513): how many (Issue
/// 1445). Issue 1499: it is shown and asks nothing: what the base changed has landed already.
fn base_helpers_line(v: &super::gate::Verdict) -> Option<String> {
    let n = v.base_helpers.len();
    if n == 0 {
        return None;
    }
    Some(format!(
        "{BASE_HELPERS}: the base moved since then and changed {n} test file{}, which the declared test may load and was never shown failing with",
        if n == 1 { "" } else { "s" }
    ))
}

/// The text of a pending merge entry (Issue 432, merge-act.md section 5.1): exactly what
/// `makiba merge approve` prints, whose SHA-256 the approval carries as `shown`.
#[allow(clippy::too_many_arguments)]
fn merge_entry_text(
    repo: &str,
    pr: i64,
    task: &str,
    title: &str,
    head: &str,
    method: &str,
    reason: &str,
    warnings: &[String],
    stats: &[String],
    approval: Option<&str>,
    requested_by: &str,
) -> String {
    let mut text = format!(
        "Merge pull request {repo}#{pr}\nTask: {task} ({title})\nHead: {head}\nMethod: {method} (on a branch that requires the merge queue, the queue's own method applies)\nGate: {reason}\n"
    );
    for w in warnings {
        text.push_str(&format!("Warning: {w}\n"));
    }
    for line in stats {
        text.push_str(&format!("Diff: {line}\n"));
    }
    if let Some(a) = approval {
        text.push_str("Approval to sign:\n");
        text.push_str(a);
    }
    text.push_str(&format!("Requested by: {requested_by}\n"));
    text
}

/// The approval text (docs/design/acceptance-approval.md 4.2) the entry `id` asks the person to
/// sign for the gate's reading `j`, when `j` is an ask.
fn merge_entry_approval(j: &Judged, pr: i64, head: &str, id: i64) -> Option<String> {
    let repo = j.github_repo.as_deref().filter(|_| j.ask)?;
    Some(super::gate::approval_text(repo, pr, head, &j.failures, id))
}

/// The context of a pending merge entry for the gate's reading `j` (merge-act.md section 5.1):
/// with the entry's own `id` (Issue 592), the approval text of an ask, shown in its text.
#[allow(clippy::too_many_arguments)]
fn merge_entry_context(
    w: &StateWriter,
    j: &Judged,
    repo: &str,
    pr: i64,
    task: &str,
    head: &str,
    method: &str,
    requested_by: &str,
    id: Option<i64>,
) -> rusqlite::Result<Value> {
    let title: String = w
        .conn()
        .query_row("SELECT title FROM runs WHERE task_id = ?1", [task], |r| {
            r.get(0)
        })
        .optional()?
        .unwrap_or_default();
    let approval = id.and_then(|id| merge_entry_approval(j, pr, head, id));
    let text = merge_entry_text(
        repo,
        pr,
        task,
        &title,
        head,
        method,
        &j.reason,
        &j.warnings,
        &j.stats,
        approval.as_deref(),
        requested_by,
    );
    let mut context = json!({
        "repo": repo, "pr": pr, "head": head, "method": method, "mode": j.mode,
        "gate_event": j.event, "reason": j.reason, "warnings": j.warnings,
        "requested_by": requested_by, "text_sum": sha256_hex(&text), "text": text,
    });
    if let Some(a) = approval {
        context["approval"] = json!(a);
    }
    // Issue 1603: written with `warnings`, so a new reading replaces both together.
    if !j.parts.is_empty() {
        context["warning_parts"] = json!(j.parts);
    }
    Ok(context)
}

/// An open merge entry, as the door reads it.
struct MergeEntry {
    id: i64,
    run_task: Option<String>,
    context: PendingContext,
}

impl MergeEntry {
    /// Whether it is about `repo#pr`.
    fn of(&self, repo: &str, pr: i64) -> bool {
        self.context.pr() == Some(pr)
            && self
                .context
                .repo()
                .is_some_and(|r| r.eq_ignore_ascii_case(repo))
    }
}

/// The refusal of an answer or an approval of a hand-merge request (Issue 1447).
fn hand_refusal(id: i64, c: &PendingContext) -> DoorError {
    refuse(
        ErrorKind::Denied,
        c.hand_refusal(id),
        "the merge closes it; the secretary withdraws it with merge, action withdraw and its id",
    )
}

/// Whether a hand-merge request for `repo#pr` at `head` waits for the person (Issue 1589: the PR
/// watch then updates that head only on a conflict, where its base has a merge queue).
pub(super) fn hand_requested(
    c: &Connection,
    repo: &str,
    pr: i64,
    head: &str,
) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending WHERE status = 'escalated' AND kind = 'merge'
           AND json_extract(context_json, '$.hand') = 1
           AND lower(json_extract(context_json, '$.repo')) = lower(?1)
           AND json_extract(context_json, '$.pr') = ?2
           AND lower(json_extract(context_json, '$.head')) = lower(?3))",
        params![repo, pr, head],
        |r| r.get(0),
    )
}

/// The hand-merge requests that wait for the person (Issue 1447), oldest first.
fn hand_merges(w: &StateWriter) -> rusqlite::Result<Vec<MergeEntry>> {
    let mut st = w.conn().prepare(
        "SELECT p.id, r.task_id, p.context_json FROM pending p LEFT JOIN runs r ON r.id = p.run_id
         WHERE p.kind = 'merge' AND p.status = 'escalated'
           AND json_extract(p.context_json, '$.hand') = 1
         ORDER BY p.id",
    )?;
    st.query_map([], |r| {
        Ok(MergeEntry {
            id: r.get(0)?,
            run_task: r.get(1)?,
            context: r.get::<_, PendingContext>(2)?,
        })
    })?
    .collect()
}

/// Issue 1585: the hand-merge requests whose pull request is with GitHub now: a merge act of
/// makibad awaits its landing (`act_awaiting`), or it has an open stay in the merge queue that
/// makibad did not make (`prwatch::open_stay`). What the person is shown, counts or is called
/// about leaves them out; nothing is written, and the entries stand.
pub(crate) fn with_github(c: &Connection) -> rusqlite::Result<Vec<i64>> {
    // `context_json` has no CHECK, and the read surface must not fail on a row it cannot make
    // sense of: it is read leniently, as `pending[]` reads it, never by a typed SQL column.
    let merges: Vec<(i64, Option<String>)> = c
        .prepare(
            "SELECT id, context_json FROM pending WHERE kind = 'merge' AND status = 'escalated'",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::new();
    for (id, context) in merges {
        let context = PendingContext::lossy(context.as_deref().unwrap_or("{}"));
        let (true, Some(repo), Some(pr)) = (context.hand(), context.repo(), context.pr()) else {
            continue;
        };
        if act_awaiting(c, repo, pr)?.is_some() || super::prwatch::open_stay(c, repo, pr)?.is_some()
        {
            out.push(id);
        }
    }
    Ok(out)
}

/// makibad's withdrawal of the hand-merge requests `gone` picks, because `why` (Issue 1447), with
/// a notice to the secretary for each, in the caller's transaction.
fn withdraw_hand_merges(
    w: &StateWriter,
    why: &str,
    gone: impl Fn(&MergeEntry) -> bool,
) -> crate::db::Result<()> {
    let mut any = false;
    for e in hand_merges(w)?.into_iter().filter(gone) {
        w.conn().execute(
            "UPDATE pending SET status = 'withdrawn',
               context_json = json_set(context_json, '$.withdrawn_by', 'makibad')
             WHERE id = ?1",
            [e.id],
        )?;
        any = true;
        let c = &e.context;
        let head = c.head().unwrap_or_default();
        let again = if c.cause() != Some("told") {
            "when the pull request is ready again, ask again with merge"
        } else {
            "if it still needs the person, make it again with merge, action hand"
        };
        let body = format!(
            "makibad withdrew hand-merge request {} ({}#{} at {}): {why}; {again}.",
            e.id,
            c.repo().unwrap_or_default(),
            c.pr_text(),
            &head[..head.len().min(12)]
        );
        match &e.run_task {
            Some(task) => notice(w, crate::spec::AGENT_SECRETARY, task, &body)?,
            None => notice_untasked(w, crate::spec::AGENT_SECRETARY, &body)?,
        };
    }
    if any {
        super::park::settle(w)?;
    }
    Ok(())
}

/// The pull request `repo#pr` was read merged, whatever merged it: its hand-merge requests are
/// done (Issue 1447), in the caller's transaction.
pub(super) fn hand_merged(w: &StateWriter, repo: &str, pr: i64) -> crate::db::Result<()> {
    for e in hand_merges(w)?.into_iter().filter(|e| e.of(repo, pr)) {
        w.conn().execute(
            "UPDATE pending SET status = 'answered', answer = 'merged', answered_by = 'makibad',
               answered_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE id = ?1",
            [e.id],
        )?;
    }
    Ok(())
}

/// The pending entry `id` when it is of kind `merge`, whatever its status, and its status.
fn merge_entry(w: &StateWriter, id: i64) -> rusqlite::Result<Option<(MergeEntry, String)>> {
    w.conn()
        .query_row(
            "SELECT p.id, r.task_id, p.context_json, p.status FROM pending p
             LEFT JOIN runs r ON r.id = p.run_id WHERE p.id = ?1 AND p.kind = 'merge'",
            [id],
            |r| {
                Ok((
                    MergeEntry {
                        id: r.get(0)?,
                        run_task: r.get(1)?,
                        context: r.get::<_, PendingContext>(2)?,
                    },
                    r.get(3)?,
                ))
            },
        )
        .optional()
}

/// The open merge entries of `repo#pr`, oldest first.
fn open_merge_entries(w: &StateWriter, repo: &str, pr: i64) -> rusqlite::Result<Vec<MergeEntry>> {
    let mut st = w.conn().prepare(
        "SELECT p.id, r.task_id, p.context_json FROM pending p LEFT JOIN runs r ON r.id = p.run_id
         WHERE p.kind = 'merge' AND p.status = 'open'
           AND lower(json_extract(p.context_json, '$.repo')) = lower(?1)
           AND json_extract(p.context_json, '$.pr') = ?2
         ORDER BY p.id",
    )?;
    st.query_map(params![repo, pr], |r| {
        Ok(MergeEntry {
            id: r.get(0)?,
            run_task: r.get(1)?,
            context: r.get::<_, PendingContext>(2)?,
        })
    })?
    .collect()
}

/// Withdraw the open merge entry `e` because `why`, and tell the secretary, in the caller's
/// transaction. Conditional on `status = 'open'`: an entry answered meanwhile is left as it is.
/// Whether it was withdrawn.
fn withdraw_merge_entry(w: &StateWriter, e: &MergeEntry, why: &str) -> crate::db::Result<bool> {
    let changed = w.conn().execute(
        "UPDATE pending SET status = 'withdrawn' WHERE id = ?1 AND kind = 'merge' AND status = 'open'",
        [e.id],
    )?;
    if changed == 1 {
        let c = &e.context;
        let head = c.head().unwrap_or_default();
        let body = format!(
            "makibad withdrew pending merge entry {} ({}#{} at {}): {why}. Nothing was merged; when the pull request is ready again, ask again with merge.",
            e.id,
            c.repo().unwrap_or_default(),
            c.pr_text(),
            &head[..head.len().min(12)]
        );
        match &e.run_task {
            Some(task) => notice(w, crate::spec::AGENT_SECRETARY, task, &body)?,
            None => notice_untasked(w, crate::spec::AGENT_SECRETARY, &body)?,
        };
    }
    Ok(changed == 1)
}

/// makibad's withdrawal of the pending merge entries a record leaves behind (Issue 432,
/// merge-act.md section 5.1), in the caller's transaction: every open entry of `repo#pr` at a head
/// other than `keep_head` (every one when `None`), and with `others`, every open entry of `task`'s
/// run for another pull request (the run's current pull request is now `repo#pr`).
pub(super) fn withdraw_merge_entries(
    w: &StateWriter,
    task: &str,
    repo: &str,
    pr: i64,
    keep_head: Option<&str>,
    others: bool,
    why: &str,
) -> crate::db::Result<()> {
    for e in open_merge_entries(w, repo, pr)? {
        if keep_head.is_none_or(|h| e.context.head() != Some(h)) {
            withdraw_merge_entry(w, &e, why)?;
        }
    }
    // Issue 1447: the hand-merge requests of the same pull requests.
    withdraw_hand_merges(w, why, |e| {
        e.of(repo, pr) && keep_head.is_none_or(|h| e.context.head() != Some(h))
    })?;
    if others {
        let mut st = w.conn().prepare(
            "SELECT p.id, r.task_id, p.context_json FROM pending p JOIN runs r ON r.id = p.run_id
             WHERE r.task_id = ?1 AND p.kind = 'merge' AND p.status = 'open'
               AND NOT (lower(json_extract(p.context_json, '$.repo')) = lower(?2)
                        AND json_extract(p.context_json, '$.pr') = ?3)
             ORDER BY p.id",
        )?;
        let entries: Vec<MergeEntry> = st
            .query_map(params![task, repo, pr], |r| {
                Ok(MergeEntry {
                    id: r.get(0)?,
                    run_task: r.get(1)?,
                    context: r.get::<_, PendingContext>(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let replaced = format!("the run's pull request is now {repo}#{pr}");
        for e in entries {
            withdraw_merge_entry(w, &e, &replaced)?;
        }
        withdraw_hand_merges(w, &replaced, |e| {
            e.run_task.as_deref() == Some(task) && !e.of(repo, pr)
        })?;
    }
    Ok(())
}

// ---- pass (Issue 948, docs/design/stop-pass.md section 2) ---------------------------------------

/// `pass`: the person lets one stopped case past its holder, once. The entry `id` must carry a
/// `pass` object whose `case_sum` is `shown`, the sum `makiba pass` printed, and be open or
/// escalated; in one transaction it becomes `answered` (`passed`, by the person), `stop_passed`
/// is written and the secretary is told. The pass itself lets nothing through: the holder claims
/// it when it acts (`stop_pass_used`).
fn stop_pass(w: &StateWriter, actor: &str, args: &Value, idem: Option<&str>) -> Response {
    let fail = |r: Response| {
        let _ = record(w, actor, "pass", args, idem, &r);
        r
    };
    let Some(id) = args.get("id").and_then(Value::as_i64) else {
        return fail(Err(usage("the argument id (a pending id) is missing")));
    };
    let shown = match str_arg(args, "shown") {
        Ok(s) => s.to_string(),
        Err(e) => return fail(Err(e)),
    };
    if let Err(e) = begin_as(w, "door pass") {
        return Err(internal(e));
    }
    let r = stop_pass_in(w, id, &shown);
    if r.is_err() {
        let _ = w.rollback();
        return fail(r);
    }
    if !record(w, actor, "pass", args, idem, &r) || w.conn().is_autocommit() {
        let _ = w.rollback();
        return Err(internal(
            "the request could not be recorded; nothing was done",
        ));
    }
    if let Err(e) = w.commit() {
        let _ = w.rollback();
        return Err(internal(e));
    }
    r
}

fn stop_pass_in(w: &StateWriter, id: i64, shown: &str) -> Response {
    let row: Option<(String, String, PendingContext, Option<String>)> = w
        .conn()
        .query_row(
            "SELECT p.kind, p.status, p.context_json, r.task_id FROM pending p
               LEFT JOIN runs r ON r.id = p.run_id WHERE p.id = ?1",
            [id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get::<_, PendingContext>(2)?,
                    r.get(3)?,
                ))
            },
        )
        .optional()
        .map_err(internal)?;
    let Some((kind, status, context, task)) = row else {
        return Err(refuse(
            ErrorKind::NotFound,
            format!("no pending entry {id}"),
            "",
        ));
    };
    let Some(pass) = context.pass().cloned() else {
        let holder = context
            .shown("stop_line")
            .and_then(Value::as_str)
            .map_or(format!("a {kind} entry"), |l| format!("a stop of line {l}"));
        return Err(refuse(
            ErrorKind::Denied,
            format!("pending entry {id} is {holder}, whose holder gives no pass; nothing passed"),
            "",
        ));
    };
    let stale = |why: String| {
        refuse(
            ErrorKind::Stale,
            format!("pending entry {id} {why}; nothing passed"),
            "run makiba pass <id> again: it prints the entry as it is now",
        )
    };
    if status != "open" && status != "escalated" {
        return Err(stale(format!("is {status}")));
    }
    let sum = pass["case_sum"].as_str().unwrap_or_default().to_string();
    if sum != shown {
        return Err(stale("shows another case than the one printed".into()));
    }
    let changed = w
        .conn()
        .execute(
            "UPDATE pending SET status = 'answered', answer = 'passed', answered_by = 'person',
               answered_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
               context_json = json_set(context_json, '$.decided_by', 'person')
             WHERE id = ?1 AND status IN ('open', 'escalated')
               AND json_extract(context_json, '$.pass.case_sum') = ?2",
            params![id, sum],
        )
        .map_err(internal)?;
    if changed == 0 {
        return Err(stale("changed while it was passed".into()));
    }
    let holder = pass["holder"].as_str().unwrap_or_default().to_string();
    let event = w
        .append_event(&NewEvent {
            kind: "stop_passed",
            actor: Some(crate::spec::AGENT_PERSON),
            payload: Some(&json!({
                "pending_id": id, "holder": holder, "case": pass["case"], "case_sum": sum,
                "note": null,
            })),
            run_task_id: task.as_deref(),
            ..Default::default()
        })
        .map_err(internal)?;
    let case = &pass["case"];
    let body = if holder == crate::stop_pass::HOLDER_UP {
        format!(
            "The person passed makiba up's approval key stop, pending entry {id}, for the key {}: the next makiba up makes the key once if its scan is the one shown; another scan is a new stop.",
            case["key"].as_str().unwrap_or_default()
        )
    } else {
        let head = case["head"].as_str().unwrap_or_default();
        format!(
            "The person passed the merge gate's stop, pending entry {id}, {}#{} at {} ({}): ask merge again at this head; the gate lets that one merge through, once. A new head is judged anew.",
            case["repo"].as_str().unwrap_or_default(),
            case["pr"],
            &head[..head.len().min(12)],
            case["verdict"].as_str().unwrap_or_default()
        )
    };
    person_act(w, task.as_deref(), &body).map_err(internal)?;
    Ok(
        json!({"status": "passed", "pending_id": id, "event": event, "holder": holder,
              "case_sum": sum}),
    )
}

/// Issue 948 (stop-pass.md section 5.1): the person's unclaimed pass of the merge gate's case
/// `case_sum`, in the caller's transaction: the newest `stop_passed` of the person, holder `gate`,
/// with that sum, that no `stop_pass_used` names; with the entry it passed.
fn gate_pass(c: &Connection, case_sum: &str) -> rusqlite::Result<Option<(i64, i64)>> {
    c.query_row(
        "SELECT p.id, json_extract(p.payload_json, '$.pending_id') FROM events p
         WHERE p.kind = 'stop_passed' AND p.actor = 'person'
           AND json_extract(p.payload_json, '$.holder') = 'gate'
           AND json_extract(p.payload_json, '$.case_sum') = ?1
           AND NOT EXISTS (SELECT 1 FROM events u WHERE u.kind = 'stop_pass_used'
                             AND json_extract(u.payload_json, '$.pass_event') = p.id)
         ORDER BY p.id DESC LIMIT 1",
        [case_sum],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

/// Issue 1373: the unclaimed pass that the person's signed acceptance approval of entry `pending`
/// wrote, in the caller's transaction: the newest `stop_passed` of the person, holder
/// `acceptance`, of that entry, that no `stop_pass_used` names; with its case sum.
fn acceptance_pass(c: &Connection, pending: i64) -> rusqlite::Result<Option<(i64, String)>> {
    c.query_row(
        "SELECT p.id, json_extract(p.payload_json, '$.case_sum') FROM events p
         WHERE p.kind = 'stop_passed' AND p.actor = 'person'
           AND json_extract(p.payload_json, '$.holder') = ?1
           AND json_extract(p.payload_json, '$.pending_id') = ?2
           AND NOT EXISTS (SELECT 1 FROM events u WHERE u.kind = 'stop_pass_used'
                             AND json_extract(u.payload_json, '$.pass_event') = p.id)
         ORDER BY p.id DESC LIMIT 1",
        params![crate::stop_pass::HOLDER_ACCEPTANCE, pending],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

/// Commit the open transaction with the `merge` command of `status` and its answer `r`.
#[allow(clippy::too_many_arguments)]
fn merge_finish(
    w: &StateWriter,
    actor: &str,
    args: &Value,
    idem: Option<&str>,
    status: &str,
    r: Response,
) -> Response {
    if insert_command(w, actor, "merge", args, idem, status, &r).is_none()
        || w.conn().is_autocommit()
    {
        let _ = w.rollback();
        return Err(internal(
            "the request could not be recorded; nothing was done",
        ));
    }
    if let Err(e) = w.commit() {
        let _ = w.rollback();
        return Err(internal(e));
    }
    r
}

/// The attempt (`merge_attempted`, merge-act.md section 4.1) with its command `accepted`, in the
/// open transaction; the answer. `pending_id`: the entry the person approved. `approved_now`: the
/// merge entry the person's `merge approve` consumed in this transaction, with its printed text;
/// its pass (holder `merge`, Issue 951) is written before the attempt and claimed after it.
/// `authorized_pass`: the pass (event, case sum) of the signed acceptance approval that authorizes
/// this request (holder `acceptance`, Issue 1373), claimed after the attempt. `carried`: the
/// person's approval at an earlier head that answers this request (Issue 1759), recorded as
/// carried with the head it was given at.
#[allow(clippy::too_many_arguments)]
fn merge_attempt(
    w: &StateWriter,
    actor: &str,
    args: &Value,
    idem: Option<&str>,
    j: &Judged,
    (repo, pr, head, method): (&str, i64, &str, &str),
    task: &str,
    approved_by: Option<&str>,
    pending_id: Option<i64>,
    approved_now: Option<(i64, &str)>,
    authorized_pass: Option<(i64, String)>,
    carried: Option<&MergeYes>,
) -> Result<Value, String> {
    let provisional: Response = Err(internal("the attempt was not recorded"));
    let command = insert_command(w, actor, "merge", args, idem, "accepted", &provisional)
        .ok_or("the command could not be recorded")?;
    // Issue 951: the person's approval of the entry is a pass of holder `merge`, claimed at once.
    let merge_pass = match approved_now {
        Some((entry, text)) => {
            let p = crate::stop_pass::merge_case(repo, pr, head, text);
            let event = w
                .append_event(&NewEvent {
                    kind: "stop_passed",
                    actor: Some("person"),
                    payload: Some(&json!({
                        "pending_id": entry, "holder": crate::stop_pass::HOLDER_MERGE,
                        "case": p["case"], "case_sum": p["case_sum"], "note": null,
                    })),
                    run_task_id: Some(task),
                    ..Default::default()
                })
                .map_err(|e| e.to_string())?;
            Some((event, p["case_sum"].clone()))
        }
        None => None,
    };
    let mut payload = json!({
        "repo": repo, "pr": pr, "head": head, "method": method,
        "gate_event": j.event, "command": command, "approved_by": approved_by,
        "boot": super::merge::boot(), "task_id": task,
    });
    if let Some(id) = pending_id {
        payload["pending_id"] = json!(id);
    }
    if let Some(y) = carried {
        payload["approval_carried"] = json!({"pending_id": y.pending, "head": y.head,
                                             "attempt": y.attempt});
    }
    if let Some((id, at)) = &j.tests_approved {
        payload["tests_approved"] = json!({"pending_id": id, "head": at});
    }
    // Issue 1535: what went on without the person's key. An approval or a pass is the person's
    // decision, so nothing of it is listed as let through.
    if approved_by.is_none() && j.pass.is_none() && !j.let_through.is_empty() {
        payload["phase_passed"] = json!(j.let_through);
        payload["phase_passed_why"] = Value::Object(j.let_why.clone());
    }
    if approved_by.is_none() && j.pass.is_none() && !j.same_through.is_empty() {
        payload["same_checks_passed"] = json!(j.same_through);
    }
    // Issue 948: a pass is claimed once, in the attempt's transaction, before anything is sent.
    if let Some((event, _, _)) = &j.pass {
        let claimed: bool = w
            .conn()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'stop_pass_used'
                   AND json_extract(payload_json, '$.pass_event') = ?1)",
                [event],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if claimed {
            return Err(format!("the pass {event} was claimed already"));
        }
        payload["pass"] = json!(event);
    }
    let attempt = w
        .append_event(&NewEvent {
            kind: "merge_attempted",
            actor: Some(actor),
            payload: Some(&payload),
            run_task_id: Some(task),
            ..Default::default()
        })
        .map_err(|e| e.to_string())?;
    if let Some((event, _, sum)) = &j.pass {
        w.append_event(&NewEvent {
            kind: "stop_pass_used",
            actor: Some("makibad"),
            payload: Some(&json!({
                "pass_event": event, "holder": crate::stop_pass::HOLDER_GATE, "case_sum": sum,
                "where": {"merge_attempted": attempt},
            })),
            run_task_id: Some(task),
            ..Default::default()
        })
        .map_err(|e| e.to_string())?;
    }
    // Issue 1371: the person's yes that approved the change to the language check, recorded as
    // a pass of holder `language`, is claimed by the first attempt that lands by it. The verdict
    // read the answer itself: a pass missing or claimed already refuses nothing.
    if let Some(entry) = j.language {
        let unclaimed: Option<(i64, String)> = w
            .conn()
            .query_row(
                "SELECT p.id, json_extract(p.payload_json, '$.case_sum') FROM events p
                 WHERE p.kind = 'stop_passed' AND p.actor = 'person'
                   AND json_extract(p.payload_json, '$.holder') = ?1
                   AND json_extract(p.payload_json, '$.pending_id') = ?2
                   AND NOT EXISTS (SELECT 1 FROM events u WHERE u.kind = 'stop_pass_used'
                                     AND json_extract(u.payload_json, '$.pass_event') = p.id)
                 ORDER BY p.id DESC LIMIT 1",
                params![crate::stop_pass::HOLDER_LANGUAGE, entry],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if let Some((event, sum)) = unclaimed {
            w.append_event(&NewEvent {
                kind: "stop_pass_used",
                actor: Some("makibad"),
                payload: Some(&json!({
                    "pass_event": event, "holder": crate::stop_pass::HOLDER_LANGUAGE,
                    "case_sum": sum, "where": {"merge_attempted": attempt},
                })),
                run_task_id: Some(task),
                ..Default::default()
            })
            .map_err(|e| e.to_string())?;
        }
    }
    if let Some((event, sum)) = &merge_pass {
        w.append_event(&NewEvent {
            kind: "stop_pass_used",
            actor: Some("makibad"),
            payload: Some(&json!({
                "pass_event": event, "holder": crate::stop_pass::HOLDER_MERGE, "case_sum": sum,
                "where": {"merge_attempted": attempt},
            })),
            run_task_id: Some(task),
            ..Default::default()
        })
        .map_err(|e| e.to_string())?;
    }
    if let Some((event, sum)) = &authorized_pass {
        w.append_event(&NewEvent {
            kind: "stop_pass_used",
            actor: Some("makibad"),
            payload: Some(&json!({
                "pass_event": event, "holder": crate::stop_pass::HOLDER_ACCEPTANCE,
                "case_sum": sum, "where": {"merge_attempted": attempt},
            })),
            run_task_id: Some(task),
            ..Default::default()
        })
        .map_err(|e| e.to_string())?;
    }
    let mut answer = json!({"status": "accepted", "attempt": attempt, "repo": repo, "pr": pr,
                            "head": head, "method": method, "mode": j.mode});
    if let Some(noted) = &j.noted {
        answer["warnings"] = json!([noted]);
    }
    if let Some(id) = pending_id {
        answer["pending_id"] = json!(id);
    }
    if let Some(c) = payload.get("approval_carried") {
        answer["approval_carried"] = c.clone();
    }
    w.conn()
        .execute(
            // The provisional line was an error: its kind goes with it.
            "UPDATE commands SET result_json = ?1, error_kind = NULL WHERE id = ?2",
            params![line(&Ok(answer.clone())).to_string(), command],
        )
        .map_err(|e| e.to_string())?;
    Ok(answer)
}

/// Whether `s` has the form of an armored SSH signature (Issue 592): a `BEGIN SSH SIGNATURE`
/// line, base64 lines, an `END SSH SIGNATURE` line, at most 4096 bytes. Whose key made it is
/// checked by the acceptance job, from the base's `.github/acceptance-approvers`.
fn signature_form(s: &str) -> bool {
    let lines: Vec<&str> = s.strip_suffix('\n').unwrap_or(s).split('\n').collect();
    let base64 = |l: &&str| {
        !l.is_empty()
            && l.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=')
    };
    s.len() <= 4096
        && lines.len() >= 3
        && lines[0] == "-----BEGIN SSH SIGNATURE-----"
        && lines[lines.len() - 1] == "-----END SSH SIGNATURE-----"
        && lines[1..lines.len() - 1].iter().all(base64)
}

/// The refusal of an approval of an ask without the person's signature (Issue 592).
fn no_signature(id: i64) -> DoorError {
    usage(format!(
        "pending merge entry {id} asks the person to sign its acceptance approval: makiba merge approve {id} signs it with the approval key and sends the signature; nothing was approved"
    ))
}

/// The person's signed acceptance approval of entry `id` (Issue 592, docs/design/acceptance-
/// approval.md 4.4 (2)), in the open transaction that consumed the entry: `acceptance_approved`
/// with the comment makibad posts (the approval text, `---`, the signature; `approved_steps`, Issue
/// 1786, which also reruns the failed jobs), and one notice telling the secretary so. No attempt: the next
/// request at this head and method lands on it once the rerun passes. The answer.
#[allow(clippy::too_many_arguments)]
fn acceptance_approved(
    w: &StateWriter,
    actor: &str,
    j: &Judged,
    (repo, pr, head, method): (&str, i64, &str, &str),
    task: &str,
    id: i64,
    shown_warnings: &[String],
    text: &str,
    signature: &str,
) -> crate::db::Result<Value> {
    let comment = format!(
        "{text}---\n{}\n",
        signature.strip_suffix('\n').unwrap_or(signature)
    );
    let ask_line = super::gate::acceptance_warning(&j.failures);
    let warnings: Vec<&String> = shown_warnings.iter().filter(|x| **x != ask_line).collect();
    // Issue 1373: the person's signature of the approval text is a pass of holder `acceptance`,
    // claimed by the request this approval authorizes.
    let p = crate::stop_pass::acceptance_case(repo, pr, head, method, text);
    w.append_event(&NewEvent {
        kind: "stop_passed",
        actor: Some("person"),
        payload: Some(&json!({
            "pending_id": id, "holder": crate::stop_pass::HOLDER_ACCEPTANCE,
            "case": p["case"], "case_sum": p["case_sum"], "note": null,
        })),
        run_task_id: Some(task),
        ..Default::default()
    })?;
    let event = w.append_event(&NewEvent {
        kind: "acceptance_approved",
        actor: Some(actor),
        payload: Some(&json!({
            "repo": repo, "github_repo": j.github_repo, "pr": pr, "head": head,
            "method": method, "failures": super::gate::failures_digest(&j.failures),
            "set": j.failures, "warnings": warnings, "pending_id": id, "comment": comment,
            "gate_event": j.event, "task_id": task,
        })),
        run_task_id: Some(task),
        ..Default::default()
    })?;
    notice(
        w,
        crate::spec::AGENT_SECRETARY,
        task,
        // Issue 1786: makibad posts the comment and reruns the failed jobs itself
        // (`approved_steps`).
        &super::approved_steps::approval_notice(
            id,
            (repo, pr, head, method),
            &j.failures,
            &comment,
        ),
    )?;
    Ok(
        json!({"status": "approved", "event": event, "pending_id": id, "repo": repo, "pr": pr,
              "head": head, "method": method, "comment": comment, "mode": j.mode}),
    )
}

/// The failure set an `acceptance_approved` payload approved (its `set`).
fn approval_set(a: &Value) -> Vec<String> {
    a["set"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r.as_str().map(String::from))
        .collect()
}

/// Issue 592 (docs/design/acceptance-approval.md 4.4 (3)): the pending entry of the person's
/// acceptance approval that authorizes a request by `method` at `head`, read in the request's
/// transaction. Only the very approval the gate judged (`j.approved_in`: the newest of the head of
/// any method, or, with none of the head, the one of an earlier head the head carries, Issue 1801)
/// authorizes, and only when it was given for `method`, no attempt of the pull request at any head
/// came after it (any later `merge_attempted` spends it), and every warning of the verdict other
/// than the approved-in one was among the warnings the person was shown with it.
fn approved_landing(
    w: &StateWriter,
    j: &Judged,
    repo: &str,
    pr: i64,
    head: &str,
    method: &str,
) -> rusqlite::Result<Option<i64>> {
    let (Some((event, pending)), Some(line)) = (j.approved_in, j.approved_line.as_deref()) else {
        return Ok(None);
    };
    let of_pr = "lower(json_extract(payload_json, '$.repo')) = lower(?1)
                 AND json_extract(payload_json, '$.pr') = ?2";
    let newest: Option<(i64, Option<String>)> = w
        .conn()
        .query_row(
            &format!(
                "SELECT id, payload_json FROM events WHERE kind = 'acceptance_approved' AND {of_pr}
                   AND json_extract(payload_json, '$.head') = ?3
                 ORDER BY id DESC LIMIT 1"
            ),
            params![repo, pr, head],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    // Issue 1801: with no approval of the head, the carried one the gate judged, read by its id.
    let judged = match newest {
        Some(own) => Some(own),
        None => w
            .conn()
            .query_row(
                &format!(
                    "SELECT id, payload_json FROM events WHERE kind = 'acceptance_approved'
                       AND {of_pr} AND id = ?3"
                ),
                params![repo, pr, event],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?,
    };
    let Some((id, Some(payload))) = judged else {
        return Ok(None);
    };
    let a: Value = serde_json::from_str(&payload).unwrap_or_default();
    if id != event
        || a["method"].as_str() != Some(method)
        || a["pending_id"].as_i64() != Some(pending)
    {
        return Ok(None);
    }
    let spent: bool = w.conn().query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'merge_attempted' AND id > ?3
               AND {of_pr})"
        ),
        params![repo, pr, event],
        |r| r.get(0),
    )?;
    if spent {
        return Ok(None);
    }
    let shown: Vec<&str> = a["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if j.warnings
        .iter()
        .any(|x| x != line && !shown.contains(&x.as_str()))
    {
        return Ok(None);
    }
    Ok(Some(pending))
}

/// Issue 1948: the acceptance job's lines (`acceptance_check`) of the newest `ci_completed` of
/// `repo#pr`, when it is a failed result at `head` that recorded them.
fn recorded_acceptance_lines(
    c: &Connection,
    repo: &str,
    pr: i64,
    head: &str,
) -> rusqlite::Result<Option<Vec<String>>> {
    let newest: Option<(Option<String>, Option<String>, Option<String>)> = c
        .query_row(
            "SELECT json_extract(payload_json, '$.head_oid'),
                    json_extract(payload_json, '$.status'),
                    json_extract(payload_json, '$.acceptance_check') FROM events
             WHERE kind = 'ci_completed'
               AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
               AND json_extract(payload_json, '$.pr') = ?2
             ORDER BY id DESC LIMIT 1",
            params![repo, pr],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((Some(at), Some(status), Some(lines))) = newest else {
        return Ok(None);
    };
    if at != head || status != "failed" {
        return Ok(None);
    }
    let lines: Vec<String> = serde_json::from_str(&lines).unwrap_or_default();
    Ok((!lines.is_empty()).then_some(lines))
}

/// The answer's `status` and the command's status of a `merge` the gate did not allow: a read of
/// GitHub that still failed is `unavailable`, recorded `failed` (Issue 512); any other verdict is
/// `refused`, recorded `rejected`.
fn merge_refusal(verdict: &str) -> (&'static str, &'static str) {
    if verdict == "unavailable" {
        ("unavailable", "failed")
    } else {
        ("refused", "rejected")
    }
}

/// Whether `head` of `repo#pr` still waits for a merge request and has waited the set time
/// (`args.auto.after_ms`, the pass's) since the wait's start (Issues 844 and 872), on the
/// readiness record the pass counted (`args.auto.readiness`, Issue 924; not compared when the
/// args carry none): run in the final transaction of makibad's own request.
fn auto_still_waits(
    w: &StateWriter,
    args: &Value,
    repo: &str,
    pr: i64,
    head: &str,
) -> Result<(), DoorError> {
    // Issue 1867: a push of the branch began to wait after the pass started this request.
    if let Some(task) = args["auto"]["task"].as_str()
        && super::serial::push_held(w.conn(), task).map_err(internal)?
    {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "{repo}#{pr} at {head} no longer waits for a merge request; nothing was recorded"
            ),
            "",
        ));
    }
    // Issue 2078: a landing or a candidate's push recorded while the gate ran made the check of
    // the other open tasks' declared tests due again.
    if let Some(task) = args["auto"]["task"].as_str()
        && super::crosscheck::pending(w.conn(), task, repo, pr, head).map_err(internal)?
    {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "{repo}#{pr} at {head} waits for the check of the other open tasks' declared \
                 tests; nothing was recorded"
            ),
            "",
        ));
    }
    // Issue 1663: after a merge-order wait, read from that wait's record, not the one this
    // request's gate has just written.
    let after_gate = args["auto"]["after_gate"].as_i64();
    // Issue 1784: a head whose CI failed in `acceptance` alone waits on the record that said so.
    if let Some(record) = args["auto"]["approvable"].as_i64() {
        let held = super::auto_merge::failed_waiting(w.conn(), repo, pr, head).map_err(internal)?;
        return match held {
            Some(wt) if wt.readiness == record => Ok(()),
            _ => Err(refuse(
                ErrorKind::Conflict,
                format!(
                    "{repo}#{pr} at {head} no longer waits for a merge request on its failed acceptance; nothing was recorded"
                ),
                "",
            )),
        };
    }
    let Some(wt) =
        super::auto_merge::waiting(w.conn(), repo, pr, head, after_gate).map_err(internal)?
    else {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "{repo}#{pr} at {head} no longer waits for a merge request; nothing was recorded"
            ),
            "",
        ));
    };
    // Issue 1805: asked again after the same request that could not be run, by its method.
    let again = wt.again.as_ref();
    if args["auto"]["again_of"].as_i64() != again.map(|a| a.ended)
        || again.is_some_and(|a| args["method"].as_str() != Some(a.method.as_str()))
    {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "{repo}#{pr} at {head} no longer waits to be asked again after that request; nothing was recorded"
            ),
            "",
        ));
    }
    // Issue 924: a newer `ready` written while the gate ran is not the record the pass counted.
    if let Some(counted) = args["auto"]["readiness"].as_i64()
        && counted != wt.readiness
    {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "{repo}#{pr} at {head} waits on queue_readiness {}, not the counted {counted}; nothing was recorded",
                wt.readiness
            ),
            "",
        ));
    }
    let after_ms = args["auto"]["after_ms"].as_i64().unwrap_or(0);
    let waited: f64 = w
        .conn()
        .query_row(
            "SELECT (julianday('now') - julianday(?1)) * 86400000.0",
            [&wt.since],
            |q| q.get(0),
        )
        .map_err(internal)?;
    if waited < after_ms as f64 {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "{repo}#{pr} at {head} waits again since {} ({} of {after_ms} ms); nothing was recorded",
                wt.since, waited as i64
            ),
            "",
        ));
    }
    Ok(())
}

/// A refusal of a merge entry that is no longer the one shown, or no longer open.
fn merge_stale(id: i64, why: &str) -> DoorError {
    refuse(
        ErrorKind::Stale,
        format!("pending merge entry {id} {why}; nothing was merged"),
        "run makiba merge approve <id> again: it prints the entry as it is now",
    )
}

impl Door {
    /// `merge` (Issue 431, merge-act.md section 3): `request` runs the gate at `head` and, on an
    /// allowance that needs no person, commits the attempt (`merge_attempted`) with the gate's row
    /// and the command `accepted`; makibad's merge pass runs the act afterwards. A refusal answers
    /// the verdict and sends nothing. An allowance that needs the person (under human from the
    /// secretary, or with a warning) writes a pending entry of kind `merge` instead (Issue 432,
    /// section 5), which only the person's `approve` turns into an attempt; `refuse` and
    /// `withdraw` end it.
    ///
    /// `auto` (Issue 844, docs/design/auto-merge.md section 3): makibad's own request of a head
    /// that waited past the set time; its final transaction checks that the head still waits and
    /// records nothing when it no longer does.
    fn merge(
        &self,
        w: MutexGuard<'_, StateWriter>,
        actor: &str,
        role: Role,
        args: &Value,
        idem: Option<&str>,
        auto: bool,
    ) -> Response {
        let fail = |w: &StateWriter, r: Response| {
            let _ = record(w, actor, "merge", args, idem, &r);
            r
        };
        let action = match args.get("action") {
            None | Some(Value::Null) => "request",
            Some(a) => match a.as_str() {
                Some(
                    a @ ("request" | "order" | "approve" | "refuse" | "withdraw" | "hold" | "lift"
                    | "hand"),
                ) => a,
                _ => {
                    return fail(
                        &w,
                        Err(usage(
                            "action is request, order, approve, refuse, withdraw, hold, lift or hand",
                        )),
                    );
                }
            },
        };
        if ["approve", "refuse"].contains(&action) && role != Role::Person {
            return fail(
                &w,
                Err(refuse(
                    ErrorKind::Denied,
                    format!("only the person may {action} a pending merge"),
                    "the person approves it in their shell with makiba merge approve <id>",
                )),
            );
        }
        match action {
            "approve" => return self.merge_approve(w, actor, args, idem),
            "refuse" | "withdraw" => return merge_end(&w, actor, role, action, args, idem),
            "order" => return merge_order_set(&w, actor, role, args, idem),
            "hold" | "lift" | "hand" => return merge_hold(&w, actor, role, action, args, idem),
            _ => {}
        }
        let parsed = (|| -> Result<_, DoorError> {
            let (repo, pr, head) = gate_args(args)?;
            let method = match args.get("method") {
                None | Some(Value::Null) => "squash",
                Some(m) => m
                    .as_str()
                    .filter(|m| ["squash", "merge", "rebase"].contains(m))
                    .ok_or_else(|| usage("method is squash, merge or rebase"))?,
            };
            Ok((repo, pr, head, method.to_string()))
        })();
        let (repo, pr, head, method) = match parsed {
            Ok(p) => p,
            Err(e) => return fail(&w, Err(e)),
        };
        // Issue 872: a refusal of makibad's own request before the gate's verdict records
        // nothing, so it does not count as the head's merge request; makibad asks again once the
        // head waits again.
        let followed = match merge_check(&w, &repo, pr) {
            Ok(t) => t,
            Err(e) => {
                return if auto {
                    Err(e)
                } else {
                    refuse_request(&w, actor, args, idem, &repo, pr, e)
                };
            }
        };
        // Issue 2021 (stop line 8): a request that is neither makibad's own (bound by its own
        // readiness reading) nor made with the person's key goes on only at a head told ready, or
        // under one of the line's exceptions; refused before the gate, nothing judged or sent.
        let bound = !auto && role != Role::Person;
        if bound {
            match unready_refusal(w.conn(), args, &repo, pr, &head) {
                Ok(None) => {}
                Ok(Some(u)) => {
                    return refuse_unready(&w, actor, args, idem, &followed, (&repo, pr, &head), u);
                }
                Err(e) => return fail(&w, Err(e)),
            }
        }
        let gated = self.gate_for_merge(w, "door merge", (actor, args, idem), (&repo, pr, &head));
        let (w, rows, found) = match gated {
            Ok(g) => g,
            Err(r) => return r,
        };
        // Issue 2021: read again first in the transaction that records the request, before any of
        // its exits commits: a readiness or watch record committed while the lock was released is
        // the one judged, and the gate's row goes with the refusal.
        if bound {
            match unready_refusal(w.conn(), args, &repo, pr, &head) {
                Ok(None) => {}
                Ok(Some(u)) => {
                    let _ = w.rollback();
                    return refuse_unready(&w, actor, args, idem, &followed, (&repo, pr, &head), u);
                }
                Err(e) => {
                    let _ = w.rollback();
                    return fail(&w, Err(e));
                }
            }
        }
        // Issue 621: read in the transaction that records the request, so a read or a setting
        // committed while the lock was released is the one judged.
        match required_checks_refusal(&w, &repo) {
            Ok(None) => {}
            Ok(Some(reason)) => {
                let answer = json!({"status": "refused", "verdict": "required_checks_missing",
                                    "allow": false, "reason": reason, "repo": repo, "pr": pr,
                                    "head": head});
                return merge_finish(&w, actor, args, idem, "rejected", Ok(answer));
            }
            Err(e) => {
                let _ = w.rollback();
                return fail(&w, Err(e));
            }
        }
        let j = match self.judge(&w, actor, &repo, pr, &head, &rows, found, "merge") {
            Ok(j) => j,
            Err(e) => return fail(&w, Err(e)),
        };
        // Issue 844: makibad's own request stands only while the head still waits (a hold, a
        // request, a new head or readiness committed while the gate ran ends the wait), and
        // Issue 872: for the set time since the wait's start (a hold made and lifted while the
        // gate ran starts it again); else nothing of it is recorded. Checked before merge_check,
        // whose refusal is not recorded for makibad's request either.
        if auto && let Err(e) = auto_still_waits(&w, args, &repo, pr, &head) {
            let _ = w.rollback();
            return Err(e);
        }
        // Checked again with the lock: an act or a replacement recorded while the gate ran makes
        // the whole request nothing, the gate's row too.
        let task = match merge_check(&w, &repo, pr) {
            Ok(t) => t,
            Err(e) => {
                let _ = w.rollback();
                return if auto {
                    Err(e)
                } else {
                    refuse_request(&w, actor, args, idem, &repo, pr, e)
                };
            }
        };
        // Issue 1663: makibad's request after a merge-order wait that GitHub could not be read
        // for records nothing, so the head still waits and is asked again.
        if auto && args["auto"]["after_gate"].is_i64() && j.verdict == "unavailable" {
            let _ = w.rollback();
            return Err(refuse(ErrorKind::Conflict, j.reason, ""));
        }
        if !j.allow {
            let (status, recorded) = merge_refusal(&j.verdict);
            let mut answer = json!({"status": status, "verdict": j.verdict, "allow": false, "reason": j.reason,
                                    "mode": j.mode, "repo": repo, "pr": pr, "head": head});
            if let Some(waits) = j.answer.get("waits") {
                answer["waits"] = waits.clone();
            }
            if let Some(rv) = &j.review {
                answer["review"] = rv.clone();
            }
            // Issue 1948: the acceptance job's lines recorded with a failed CI result at this
            // head whose acceptance check was not approvable.
            match recorded_acceptance_lines(w.conn(), &repo, pr, &head) {
                Ok(Some(lines)) => {
                    answer["reason"] = json!(format!(
                        "{} The acceptance check's lines recorded with the CI result at {}: {}.",
                        j.reason,
                        &head[..head.len().min(12)],
                        super::prwatch::acceptance_lines_text(&lines)
                    ));
                    answer["acceptance_check"] = json!(lines);
                }
                Ok(None) => {}
                Err(e) => {
                    let _ = w.rollback();
                    return Err(internal(e));
                }
            }
            // The stop a read that failed made for the person (Issue 512).
            if j.verdict == "unavailable"
                && let Some(id) = j.answer.get("pending_id")
            {
                answer["pending_id"] = id.clone();
            }
            return merge_finish(&w, actor, args, idem, recorded, Ok(answer));
        }
        // Issue 592: a head landing on the person's acceptance approval lands by that one answer,
        // under both modes and whoever asks, when the approval authorizes this request.
        let authorized = match approved_landing(&w, &j, &repo, pr, &head, &method) {
            Ok(a) => a,
            Err(e) => {
                let _ = w.rollback();
                return Err(internal(e));
            }
        };
        // Issue 1373: the pass that approval wrote, claimed by the attempt below. Read only after
        // the landing was decided: a missing pass (an approval older than the record) refuses
        // nothing.
        let authorized_pass = match authorized.map(|p| acceptance_pass(w.conn(), p)) {
            None => None,
            Some(Ok(p)) => p,
            Some(Err(e)) => {
                let _ = w.rollback();
                return Err(internal(e));
            }
        };
        let asks_person =
            authorized.is_none() && (j.warn || (j.mode != "acceptance" && role != Role::Person));
        // Issue 1759: the person's approval of this change at an earlier head, which only merges of
        // the base followed, answers this request, by the same method and with no warning the
        // person was not shown then; never a signature this head needs, nor while a hold for the
        // person's answer stands.
        let carried = match j.merge_carried.as_ref().filter(|y| {
            asks_person
                && !j.ask
                && y.method == method
                && j.warnings.iter().all(|x| y.warnings.contains(x))
        }) {
            None => None,
            Some(y) => match super::auto_merge::person_hold(w.conn(), &task) {
                Ok(None) => Some(y.clone()),
                Ok(Some(_)) => None,
                Err(e) => {
                    let _ = w.rollback();
                    return Err(internal(e));
                }
            },
        };
        if asks_person && carried.is_none() {
            // Issue 432: the person's key decides. The same request again is the same entry; one
            // at another head or with another method replaces it.
            let written = (|| -> crate::db::Result<i64> {
                for e in open_merge_entries(&w, &repo, pr)? {
                    let c = &e.context;
                    if c.head() == Some(head.as_str()) && c.method() == Some(method.as_str()) {
                        // Issue 592: an entry whose approval text is not the reading's (none
                        // before and one now, or another set) takes the new reading in place.
                        let by = c.requested_by().unwrap_or(actor).to_string();
                        let fresh = merge_entry_context(
                            &w,
                            &j,
                            &repo,
                            pr,
                            &task,
                            &head,
                            &method,
                            &by,
                            Some(e.id),
                        )?;
                        if fresh["approval"] != *c.approval_raw() {
                            w.conn().execute(
                                "UPDATE pending SET context_json = ?1
                                 WHERE id = ?2 AND kind = 'merge' AND status = 'open'
                                   AND json_extract(context_json, '$.text_sum') = ?3",
                                params![fresh.to_string(), e.id, c.text_sum()],
                            )?;
                        }
                        return Ok(e.id);
                    }
                    withdraw_merge_entry(
                        &w,
                        &e,
                        "the secretary asked again at another head or with another method",
                    )?;
                }
                let context =
                    merge_entry_context(&w, &j, &repo, pr, &task, &head, &method, actor, None)?;
                w.conn().execute(
                    "INSERT INTO pending (run_id, kind, question, context_json)
                     VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'merge', ?2, ?3)",
                    params![
                        task,
                        format!(
                            "Merge {repo}#{pr} at {} by {method}?",
                            &head[..head.len().min(12)]
                        ),
                        context.to_string()
                    ],
                )?;
                let id = w.conn().last_insert_rowid();
                // The approval text names the entry's own id, known only now.
                let full =
                    merge_entry_context(&w, &j, &repo, pr, &task, &head, &method, actor, Some(id))?;
                if full != context {
                    w.conn().execute(
                        "UPDATE pending SET context_json = ?1 WHERE id = ?2",
                        params![full.to_string(), id],
                    )?;
                }
                Ok(id)
            })();
            let id = match written {
                Ok(id) => id,
                Err(e) => {
                    let _ = w.rollback();
                    return Err(internal(format!(
                        "the pending merge could not be recorded; nothing was done: {e}"
                    )));
                }
            };
            let answer = json!({"status": "pending", "pending_id": id, "repo": repo, "pr": pr,
                                "head": head, "method": method, "mode": j.mode,
                                "warnings": j.warnings});
            return merge_finish(&w, actor, args, idem, "done", Ok(answer));
        }
        let approved_by = if authorized.is_some() || carried.is_some() {
            Some("person")
        } else {
            (role == Role::Person).then_some("person")
        };
        let pending_id = authorized.or(carried.as_ref().map(|y| y.pending));
        // A pending merge of this pull request is superseded by the act that runs now: left open,
        // it could be approved after this attempt ended, for a request nobody makes any more.
        let attempted = withdraw_merge_entries(
            &w,
            &task,
            &repo,
            pr,
            None,
            false,
            "makibad's merge of the pull request was asked again and runs now without the entry",
        )
        .map_err(|e| e.to_string())
        .and_then(|()| {
            merge_attempt(
                &w,
                actor,
                args,
                idem,
                &j,
                (&repo, pr, &head, &method),
                &task,
                approved_by,
                pending_id,
                None,
                authorized_pass,
                carried.as_ref(),
            )
        });
        let answer = match attempted {
            Ok(a) => a,
            Err(e) => {
                let _ = w.rollback();
                return Err(internal(format!(
                    "the attempt could not be recorded; nothing was done: {e}"
                )));
            }
        };
        if w.conn().is_autocommit() {
            return Err(internal(
                "the request could not be recorded; nothing was done",
            ));
        }
        if let Err(e) = w.commit() {
            let _ = w.rollback();
            return Err(internal(e));
        }
        Ok(answer)
    }

    /// makibad's own merge request of `head` of `repo#pr` (Issue 844, docs/design/auto-merge.md
    /// section 3): the `merge` verb's `request` as the secretary's, by the actor `makibad`, with
    /// the default method and one idem per head; `auto` is kept in the command's arguments for
    /// the record the pass writes from the ledger.
    pub fn merge_by_makibad(&self, repo: &str, pr: i64, head: &str, auto: Value) -> Response {
        // Issue 1805: asked again after a request that could not be run, by that request's method.
        let method = auto["method"].as_str().unwrap_or("squash").to_string();
        let args = json!({"action": "request", "repo": repo, "pr": pr, "head": head,
                          "method": method, "auto": auto});
        let idem = match args["auto"]["again_of"].as_i64() {
            Some(ended) => super::auto_merge::again_idem(repo, pr, head, ended),
            None => super::auto_merge::idem(repo, pr, head, args["auto"]["after_gate"].as_i64()),
        };
        let w = self.writer();
        self.merge(w, "makibad", Role::Secretary, &args, Some(&idem), true)
    }

    /// `merge approve` (Issue 432, merge-act.md section 5.2), the person only: the gate runs again
    /// at the entry's head, and in the final transaction one conditional update consumes the entry
    /// only while it is open and holds the text the person was shown; the attempt is written only
    /// when that update changed the row. A refusal, a withdrawal or another approval committed
    /// while the gate ran leaves it unchanged: `stale`, and nothing is written.
    fn merge_approve(
        &self,
        w: MutexGuard<'_, StateWriter>,
        actor: &str,
        args: &Value,
        idem: Option<&str>,
    ) -> Response {
        let fail = |w: &StateWriter, r: Response| {
            let _ = record(w, actor, "merge", args, idem, &r);
            r
        };
        let parsed = (|| -> Result<(i64, String, Option<String>), DoorError> {
            // Issue 592: the person's signature of the entry's approval text, made in their own
            // process with the approval key; makibad checks its form only.
            let signature = match args.get("signature") {
                None | Some(Value::Null) => None,
                Some(s) => Some(
                    s.as_str()
                        .filter(|s| signature_form(s))
                        .ok_or_else(|| {
                            usage(
                                "signature is an armored SSH signature (-----BEGIN SSH SIGNATURE----- ... -----END SSH SIGNATURE-----, at most 4096 bytes)",
                            )
                        })?
                        .to_string(),
                ),
            };
            Ok((
                id_arg(args)?,
                str_arg(args, "shown")?.to_string(),
                signature,
            ))
        })();
        let (id, shown, signature) = match parsed {
            Ok(p) => p,
            Err(e) => return fail(&w, Err(e)),
        };
        let first = match merge_entry(&w, id) {
            Ok(e) => e,
            Err(e) => return fail(&w, Err(internal(e))),
        };
        let Some((entry, status)) = first else {
            return fail(
                &w,
                Err(refuse(
                    ErrorKind::NotFound,
                    format!("no pending merge entry {id}"),
                    "",
                )),
            );
        };
        if entry.context.hand() {
            return fail(&w, Err(hand_refusal(id, &entry.context)));
        }
        // A first check: it only saves a gate run; the final transaction decides.
        if status != "open" {
            return fail(&w, Err(merge_stale(id, &format!("is {status}"))));
        }
        if entry.context.text_sum() != Some(shown.as_str()) {
            return fail(&w, Err(merge_stale(id, "is not the text that was printed")));
        }
        if entry.context.approval().is_some() && signature.is_none() {
            return fail(&w, Err(no_signature(id)));
        }
        let c = &entry.context;
        // The text the person was shown: its sum is `shown`, which the final update checks again.
        let printed = c.text().unwrap_or_default().to_string();
        let (Some(repo), Some(pr), Some(head), Some(method)) = (
            c.repo().map(String::from),
            c.pr(),
            c.head().map(String::from),
            c.method().map(String::from),
        ) else {
            return fail(
                &w,
                Err(internal(format!(
                    "pending merge entry {id} names no pull request"
                ))),
            );
        };
        let shown_warnings: Vec<String> = c.warnings();
        let requested_by = c.requested_by().unwrap_or(actor).to_string();
        if let Err(e) = merge_check(&w, &repo, pr) {
            return fail(&w, Err(e));
        }
        let gated = self.gate_for_merge(
            w,
            "door merge_approve",
            (actor, args, idem),
            (&repo, pr, &head),
        );
        let (w, rows, found) = match gated {
            Ok(g) => g,
            Err(r) => return r,
        };
        // Issue 621: as for a request, in the transaction that would record the attempt.
        match required_checks_refusal(&w, &repo) {
            Ok(None) => {}
            Ok(Some(reason)) => {
                let _ = w.rollback();
                return fail(
                    &w,
                    Err(refuse(
                        ErrorKind::Conflict,
                        format!("{reason}; pending merge entry {id} stays open"),
                        "approve it again once the branch requires the checks again",
                    )),
                );
            }
            Err(e) => {
                let _ = w.rollback();
                return fail(&w, Err(e));
            }
        }
        let j = match self.judge(&w, actor, &repo, pr, &head, &rows, found, "merge") {
            Ok(j) => j,
            Err(e) => return fail(&w, Err(e)),
        };
        let task = match merge_check(&w, &repo, pr) {
            Ok(t) => t,
            Err(e) => {
                let _ = w.rollback();
                return fail(&w, Err(e));
            }
        };
        // The entry read again with the lock: refused, withdrawn, approved or changed while the gate
        // ran, it is no longer the one this approval names, whatever the gate said; nothing stands.
        let now: rusqlite::Result<Option<(String, Option<String>)>> = w
            .conn()
            .query_row(
                "SELECT status, json_extract(context_json, '$.text_sum') FROM pending
                 WHERE id = ?1 AND kind = 'merge'",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional();
        match now {
            Ok(Some((status, sum))) if status == "open" && sum.as_deref() == Some(&shown) => {}
            Ok(_) => {
                let _ = w.rollback();
                return fail(
                    &w,
                    Err(merge_stale(
                        id,
                        "was answered or changed while the gate ran",
                    )),
                );
            }
            Err(e) => {
                let _ = w.rollback();
                return Err(internal(e));
            }
        }
        if !j.allow {
            // The entry stays open: the person may approve it again once the cause is dealt with.
            let what = if j.verdict == "unavailable" {
                "GitHub could not be read, so the gate could not judge"
            } else {
                "The gate refused"
            };
            let told = notice(
                &w,
                crate::spec::AGENT_SECRETARY,
                &task,
                &format!(
                    "{what} the person's approval of pending merge entry {id} ({repo}#{pr} at {}): {}. The entry stays open; deal with the cause, then the person approves it again.",
                    &head[..head.len().min(12)],
                    j.reason
                ),
            );
            if let Err(e) = told {
                let _ = w.rollback();
                return Err(internal(e));
            }
            let (status, recorded) = merge_refusal(&j.verdict);
            let mut answer = json!({"status": status, "verdict": j.verdict, "allow": false, "reason": j.reason,
                                    "mode": j.mode, "repo": repo, "pr": pr, "head": head,
                                    "pending_id": id});
            if let Some(rv) = &j.review {
                answer["review"] = rv.clone();
            }
            return merge_finish(&w, actor, args, idem, recorded, Ok(answer));
        }
        // Issue 592: an ask is answered by the person's signature of the approval text the entry
        // showed, which is the one the reading names; another text is a new reading.
        // An entry that showed no approval or another one is refreshed first, so that the next
        // `makiba merge approve` sees the text to sign; only then is a missing signature refused.
        let approval = merge_entry_approval(&j, pr, &head, id);
        let other_text = j.ask && approval.as_deref() != c.approval();
        if other_text || j.warnings.iter().any(|x| !shown_warnings.contains(x)) {
            // A warning the person was not shown: the entry takes the new reading, and the person
            // approves what they are shown next, nothing else.
            let replaced = merge_entry_context(
                &w,
                &j,
                &repo,
                pr,
                &task,
                &head,
                &method,
                &requested_by,
                Some(id),
            )
            .map_err(crate::db::Error::from)
            .and_then(|context| {
                Ok(w.conn().execute(
                    "UPDATE pending SET context_json = ?1
                     WHERE id = ?2 AND kind = 'merge' AND status = 'open'
                       AND json_extract(context_json, '$.text_sum') = ?3",
                    params![context.to_string(), id, shown],
                )?)
            });
            if let Err(e) = replaced {
                let _ = w.rollback();
                return Err(internal(e));
            }
            return merge_finish(
                &w,
                actor,
                args,
                idem,
                "rejected",
                Err(merge_stale(
                    id,
                    if other_text {
                        "now asks to sign another approval text than the printed one"
                    } else {
                        "now has a warning the printed text did not show"
                    },
                )),
            );
        }
        if j.ask && signature.is_none() {
            let _ = w.rollback();
            return fail(&w, Err(no_signature(id)));
        }
        let consumed = w.conn().execute(
            "UPDATE pending SET status = 'answered', answer = 'approved', answered_by = 'person',
               answered_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
               context_json = json_set(context_json, '$.decided_by', 'person')
             WHERE id = ?1 AND kind = 'merge' AND status = 'open'
               AND json_extract(context_json, '$.text_sum') = ?2",
            params![id, shown],
        );
        match consumed {
            Ok(1) => {}
            Ok(_) => {
                // Refused, withdrawn, approved or changed while the gate ran: nothing stands.
                let _ = w.rollback();
                return fail(
                    &w,
                    Err(merge_stale(
                        id,
                        "was answered or changed while the gate ran",
                    )),
                );
            }
            Err(e) => {
                let _ = w.rollback();
                return Err(internal(e));
            }
        }
        if let (true, Some(text), Some(sig)) = (j.ask, approval, signature) {
            let approved = acceptance_approved(
                &w,
                actor,
                &j,
                (&repo, pr, &head, &method),
                &task,
                id,
                &shown_warnings,
                &text,
                &sig,
            );
            return match approved {
                Ok(answer) => merge_finish(&w, actor, args, idem, "done", Ok(answer)),
                Err(e) => {
                    let _ = w.rollback();
                    Err(internal(format!(
                        "the approval could not be recorded; nothing was done: {e}"
                    )))
                }
            };
        }
        let attempted = merge_attempt(
            &w,
            actor,
            args,
            idem,
            &j,
            (&repo, pr, &head, &method),
            &task,
            Some("person"),
            Some(id),
            Some((id, &printed)),
            None,
            None,
        );
        let answer = match attempted {
            Ok(a) => a,
            Err(e) => {
                let _ = w.rollback();
                return Err(internal(format!(
                    "the attempt could not be recorded; nothing was done: {e}"
                )));
            }
        };
        if w.conn().is_autocommit() {
            return Err(internal(
                "the request could not be recorded; nothing was done",
            ));
        }
        if let Err(e) = w.commit() {
            let _ = w.rollback();
            return Err(internal(e));
        }
        Ok(answer)
    }
}

/// `merge` action `order` (Issue 338, docs/design/merge-order.md section 6): the person's order
/// "`repo#pr` merges only after `after_pr` or `after_issue` has landed", relayed by the secretary
/// or given by the person, recorded as `merge_order_set` in one transaction with its command. The
/// same order again is the first one. Refused (`conflict`) while the pull request has a merge act
/// of makibad awaiting its landing: that act runs without a new judgement, so the order could not
/// hold it.
fn merge_order_set(
    w: &StateWriter,
    actor: &str,
    role: Role,
    args: &Value,
    idem: Option<&str>,
) -> Response {
    let fail = |r: Response| {
        let _ = record(w, actor, "merge", args, idem, &r);
        r
    };
    let parsed = (|| -> Result<(String, i64, &'static str, i64, String), DoorError> {
        let repo = repo_arg(args)?;
        let number = |k: &str| -> Result<Option<i64>, DoorError> {
            match args.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => v
                    .as_i64()
                    .filter(|n| *n > 0)
                    .map(Some)
                    .ok_or_else(|| usage(format!("{k} is a positive number"))),
            }
        };
        let pr = number("pr")?
            .ok_or_else(|| usage("the argument pr (a pull request number) is missing"))?;
        let (after, n) = match (number("after_pr")?, number("after_issue")?) {
            (Some(n), None) => ("pr", n),
            (None, Some(n)) => ("issue", n),
            _ => {
                return Err(usage(
                    "an order names exactly one of after_pr (a pull request) and after_issue (an Issue) of the same repository",
                ));
            }
        };
        if after == "pr" && n == pr {
            return Err(usage("a pull request cannot wait for itself"));
        }
        let reason = args
            .get("reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .ok_or_else(|| {
                usage("the argument reason (the person's decision, as text) is missing")
            })?;
        Ok((repo.to_string(), pr, after, n, reason.to_string()))
    })();
    let (repo, pr, after, number, reason) = match parsed {
        Ok(p) => p,
        Err(e) => return fail(Err(e)),
    };
    if let Err(e) = begin_as(w, "door merge_order_set") {
        return Err(internal(e));
    }
    let done = (|| -> Result<Response, rusqlite::Error> {
        if let Some(a) = act_awaiting(w.conn(), &repo, pr)? {
            return Ok(Err(refuse(
                ErrorKind::Conflict,
                format!(
                    "{repo}#{pr} has a merge act of makibad awaiting its landing (attempt {}); an order cannot hold it",
                    a.attempt
                ),
                "tell the person: the merge was already sent",
            )));
        }
        let project = if after == "issue" {
            let projects: Vec<(String, Option<String>)> = w
                .conn()
                .prepare(
                    "SELECT slug, origin_url FROM projects WHERE status = 'active' ORDER BY slug",
                )?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let found: Vec<String> = projects
                .into_iter()
                .filter(|(_, url)| {
                    url.as_deref()
                        .and_then(super::triage::owner_repo_from_url)
                        .is_some_and(|r| r.eq_ignore_ascii_case(&repo))
                })
                .map(|(slug, _)| slug)
                .collect();
            match found.as_slice() {
                [slug] => Some(slug.clone()),
                [_, _, ..] => {
                    return Ok(Err(refuse(
                        ErrorKind::Conflict,
                        format!(
                            "more than one active project records {repo} ({}): the Issue's project cannot be told",
                            found.join(", ")
                        ),
                        "tell the person; an order after a pull request (after_pr) needs no project",
                    )));
                }
                [] => {
                    return Ok(Err(refuse(
                        ErrorKind::NotFound,
                        format!("no active project's recorded repository is {repo}"),
                        "an Issue is matched through the runs of its project",
                    )));
                }
            }
        } else {
            None
        };
        let existing = super::gate::person_orders(w.conn(), &repo, pr)?
            .into_iter()
            .find(|o| o.after == after && o.number == number);
        let (event_id, landed) = match existing {
            Some(o) => (o.event_id, o.landed),
            None => {
                let task: Option<String> = w
                    .conn()
                    .query_row(
                        "SELECT r.task_id FROM pr_watches p JOIN runs r ON r.id = p.run_id
                         WHERE lower(p.repo) = lower(?1) AND p.pr = ?2 ORDER BY p.id DESC LIMIT 1",
                        params![repo, pr],
                        |r| r.get(0),
                    )
                    .optional()?;
                let payload = json!({"repo": repo, "pr": pr, "after": after, "number": number,
                                     "project": project, "reason": reason, "by": actor});
                let id = w
                    .append_event(&NewEvent {
                        kind: "merge_order_set",
                        actor: Some(actor),
                        payload: Some(&payload),
                        run_task_id: task.as_deref(),
                        ..Default::default()
                    })
                    .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?;
                let landed =
                    super::gate::order_landed(w.conn(), &repo, after, number, project.as_deref())?;
                // Issue 612: a new order of the person is told to the secretary; the same order
                // again writes nothing, and the secretary's own order is not told back.
                if role == Role::Person {
                    let what = if after == "pr" {
                        "pull request"
                    } else {
                        "Issue"
                    };
                    person_act(
                        w,
                        task.as_deref(),
                        &format!(
                            "The person ordered that {repo}#{pr} merges only after {what} #{number} has landed: {reason}"
                        ),
                    )
                    .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?;
                }
                (id, landed)
            }
        };
        Ok(Ok(
            json!({"status": "recorded", "event_id": event_id, "repo": repo, "pr": pr,
                     "after": after, "number": number, "landed": landed}),
        ))
    })();
    match done {
        Ok(Ok(v)) => merge_finish(w, actor, args, idem, "done", Ok(v)),
        Ok(Err(e)) => {
            let _ = w.rollback();
            fail(Err(e))
        }
        Err(e) => {
            let _ = w.rollback();
            Err(internal(e))
        }
    }
}

/// What a `merge` hold or lift names.
enum Held {
    Task(String),
    Pr(String, i64),
}

/// `merge hold` and `merge lift` (Issue 844, docs/design/auto-merge.md section 4), the secretary
/// or the person: a hold keeps makibad from asking for the merge of the task's pull request
/// itself until it is lifted, the pull request lands or the run closes (Issue 1556); a lift ends
/// the hold that stands. Both name the pull request (`repo`, `pr`) or the task (`task`, before
/// any pull request too). `merge hand` (Issue 1447): a hold, and a hand-merge request to the
/// person at the pull request's newest head. A hold `for_person` (Issue 1754) carries the question
/// the person answers: the escalated pending entry of the task is made with it, in the same
/// transaction, and only the person's yes to that entry (or its withdrawal) lifts that hold.
/// An ordinary hold may name what it waits for with `after_pr` or `after_issue` (Issue 1810), as
/// an order does; makibad lifts it when that lands (`lift_holds_landed`).
fn merge_hold(
    w: &StateWriter,
    actor: &str,
    role: Role,
    action: &str,
    args: &Value,
    idem: Option<&str>,
) -> Response {
    let fail = |r: Response| {
        let _ = record(w, actor, "merge", args, idem, &r);
        r
    };
    type Parsed = (
        Held,
        Option<String>,
        Option<Value>,
        Option<(&'static str, i64)>,
    );
    let parsed = (|| -> Result<Parsed, DoorError> {
        let given = |k: &str| args.get(k).is_some_and(|v| !v.is_null());
        let for_person = match args.get("for_person") {
            None | Some(Value::Null) | Some(Value::Bool(false)) => false,
            Some(Value::Bool(true)) => true,
            Some(_) => return Err(usage("the argument for_person is true or false")),
        };
        if for_person && action != "hold" {
            return Err(usage(format!("{action} takes no for_person")));
        }
        // Issue 1810: what an ordinary hold waits for, as an order names it; its landing lifts
        // the hold.
        let number = |k: &str| -> Result<Option<i64>, DoorError> {
            match args.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => v
                    .as_i64()
                    .filter(|n| *n > 0)
                    .map(Some)
                    .ok_or_else(|| usage(format!("{k} is a positive number"))),
            }
        };
        let until = match (number("after_pr")?, number("after_issue")?) {
            (None, None) => None,
            (Some(n), None) => Some(("pr", n)),
            (None, Some(n)) => Some(("issue", n)),
            _ => {
                return Err(usage(
                    "a hold names at most one of after_pr (a pull request) and after_issue (an Issue) of the same repository",
                ));
            }
        };
        if until.is_some() && (for_person || action != "hold") {
            return Err(usage(if for_person {
                "a hold for the person waits for the person's answer and names no after_pr or after_issue".to_string()
            } else {
                format!("{action} takes no after_pr or after_issue")
            }));
        }
        let target = if given("task") {
            if action == "hand" {
                return Err(usage("hand takes repo and pr, not task"));
            }
            if given("repo") || given("pr") {
                return Err(usage(format!(
                    "{action} takes task, or repo and pr, not both"
                )));
            }
            Held::Task(str_arg(args, "task")?.to_string())
        } else {
            let repo = repo_arg(args)?;
            let pr = args
                .get("pr")
                .and_then(Value::as_i64)
                .filter(|n| *n > 0)
                .ok_or_else(|| usage("the argument pr (a pull request number) is missing"))?;
            Held::Pr(repo.to_string(), pr)
        };
        let reason = args
            .get("reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(str::to_string);
        if action == "hold" && reason.is_none() {
            return Err(usage(
                "the argument reason (why the pull request is held) is missing",
            ));
        }
        if action == "hand" && reason.as_ref().is_none_or(|r| r.lines().count() != 1) {
            return Err(usage(
                "the argument reason (one line: why the person must merge the pull request by hand) is missing",
            ));
        }
        // Issue 1754: the question of a hold for the person, as `pending add` takes it.
        let question = if for_person {
            let mut context = context_arg(args)?;
            let missing: Vec<&str> = CONTEXT_PARTS
                .into_iter()
                .filter(|p| context.get(p).is_none())
                .collect();
            if !missing.is_empty() {
                return Err(usage(format!(
                    "a hold for the person takes its question: {} is missing",
                    missing.join(", ")
                )));
            }
            if let Value::Object(m) = &mut context {
                m.extend(super::belt::stop_fields(args)?);
                if let Some(plain) = written_plain(w.conn(), args)? {
                    m.insert("plain".into(), plain);
                }
                match args.get("owner") {
                    None | Some(Value::Null) | Some(Value::Bool(false)) => {}
                    Some(Value::Bool(true)) => {
                        m.insert("owner".into(), json!(true));
                    }
                    Some(_) => return Err(usage("the argument owner is true or false")),
                }
            }
            Some(context)
        } else {
            None
        };
        Ok((target, reason, question, until))
    })();
    let (target, reason, question, until) = match parsed {
        Ok(p) => p,
        Err(e) => return fail(Err(e)),
    };
    if let Err(e) = begin_as(w, "door merge_hold") {
        return Err(internal(e));
    }
    let done = (|| -> crate::db::Result<Response> {
        let followed = super::prwatch::followed(w.conn(), None)?;
        // The task, and its pull request at its newest head where there is one.
        let (task, at): (String, Option<(String, i64, String)>) = match &target {
            Held::Task(task) => {
                let status: Option<String> = w
                    .conn()
                    .query_row("SELECT status FROM runs WHERE task_id = ?1", [task], |r| {
                        r.get(0)
                    })
                    .optional()?;
                let Some(status) = status else {
                    return Ok(Err(refuse(
                        ErrorKind::NotFound,
                        format!("no task {task:?}"),
                        "",
                    )));
                };
                if ["completed", "abandoned"].contains(&status.as_str()) {
                    return Ok(Err(refuse(
                        ErrorKind::Conflict,
                        format!("{task} is closed; nothing was recorded"),
                        "",
                    )));
                }
                let at = match followed.iter().find(|f| !f.closed && &f.task == task) {
                    Some(f) => super::prwatch::newest_head(w.conn(), task)?
                        .map(|head| (f.repo.clone(), f.pr, head)),
                    None => None,
                };
                (task.clone(), at)
            }
            Held::Pr(repo, pr) => {
                let Some(f) = followed
                    .iter()
                    .find(|f| !f.closed && f.pr == *pr && f.repo.eq_ignore_ascii_case(repo))
                else {
                    return Ok(Err(refuse(
                        ErrorKind::Conflict,
                        format!(
                            "{repo}#{pr} is not a pull request makibad follows; nothing was recorded"
                        ),
                        "makibad asks for the merge only of pull requests it follows",
                    )));
                };
                let Some(head) = super::prwatch::newest_head(w.conn(), &f.task)? else {
                    return Ok(Err(refuse(
                        ErrorKind::Conflict,
                        format!("{repo}#{pr} has no recorded head; nothing was recorded"),
                        "",
                    )));
                };
                (f.task.clone(), Some((repo.clone(), *pr, head)))
            }
        };
        let named = match (&target, &at) {
            (Held::Pr(..), Some((repo, pr, head))) => {
                format!("{repo}#{pr} at {}", &head[..head.len().min(7)])
            }
            _ => format!("task {task}"),
        };
        // The pull request form answers with the pull request, the task form with the task.
        let answer = |mut v: Value| {
            match (&target, &at) {
                (Held::Pr(..), Some((repo, pr, head))) => {
                    v["repo"] = json!(repo);
                    v["pr"] = json!(pr);
                    v["head"] = json!(head);
                }
                _ => v["task"] = json!(task),
            }
            v
        };
        let payload = |mut v: Value| {
            v["task_id"] = json!(task);
            v["reason"] = json!(reason);
            v["by"] = json!(actor);
            if let (Held::Pr(..), Some((repo, pr, head))) = (&target, &at) {
                v["repo"] = json!(repo);
                v["pr"] = json!(pr);
                v["head"] = json!(head);
            }
            v
        };
        // Issue 1976: no hold (nor a hand-merge request, which holds) over an act of makibad that
        // awaits its landing: the act may be sent already, and a hold could not stop it. With
        // `merge_check` refusing an attempt while a hold stands, a hold and an act in flight never
        // stand together.
        if action != "lift"
            && let Some((repo, pr, _)) = &at
            && let Some(a) = act_awaiting(w.conn(), repo, *pr)?
        {
            return Ok(Err(refuse(
                ErrorKind::Conflict,
                format!(
                    "{repo}#{pr} has a merge act of makibad awaiting its landing (attempt {}); it may be sent already, and a hold cannot stop it; nothing was recorded",
                    a.attempt
                ),
                "wait for its notice; if it is in the merge queue and must not land, tell the person",
            )));
        }
        if let Some(context) = &question {
            let reason = reason.as_deref().unwrap_or_default();
            // A hold recorded before Issue 1556 is first held over by an ordinary hold, so that it
            // never stands under a hold for the person.
            if let Some((repo, pr, head)) = &at
                && super::auto_merge::ordinary_hold(w.conn(), &task)?.is_none()
                && super::auto_merge::old_hold(w.conn(), &task, repo, *pr, head)?.is_some()
            {
                return Ok(Err(refuse(
                    ErrorKind::Conflict,
                    format!("{named} has a hold recorded before Issue 1556; nothing was recorded"),
                    "hold the task first with an ordinary hold, which records a kept hold over the old one",
                )));
            }
            // The task's hold for the person that stands: the same question still open is that
            // hold; another one waits until it is answered or withdrawn.
            if let Some((hold, id)) = super::auto_merge::person_hold(w.conn(), &task)? {
                let (status, asked): (String, String) = w.conn().query_row(
                    "SELECT status, question FROM pending WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                if ["open", "escalated"].contains(&status.as_str()) {
                    if asked == reason {
                        return Ok(Ok(answer(
                            json!({"status": "held", "hold": hold, "pending_id": id}),
                        )));
                    }
                    return Ok(Err(refuse(
                        ErrorKind::Conflict,
                        format!(
                            "{named} is held for the person's answer to pending entry {id}; nothing was recorded"
                        ),
                        "withdraw that entry first (pending, action withdraw), which lifts its hold",
                    )));
                }
            }
            w.conn().execute(
                "INSERT INTO pending (run_id, kind, question, context_json)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'question', ?2, ?3)",
                params![task, reason, context.to_string()],
            )?;
            let id = w.conn().last_insert_rowid();
            // The checks `pending escalate` runs: the entry reaches the person whole or not at all.
            if let Err(e) = missing_context(w.conn(), id) {
                return Ok(Err(e));
            }
            let missing = super::belt::stop_parts_missing(w.conn(), id)?;
            if !missing.is_empty() {
                return Ok(Err(refuse(
                    ErrorKind::Usage,
                    format!(
                        "{task} is a range task: a hold for the person takes {}",
                        missing.join(" and ")
                    ),
                    "stop_kind is design, scope, order, naming or other; recommend_answer is yes, no or none",
                )));
            }
            if role == Role::Secretary
                && let Err(e) = missing_plain(w.conn(), id)
            {
                return Ok(Err(e));
            }
            let hold = w.append_event(&NewEvent {
                kind: "merge_held",
                actor: Some(actor),
                payload: Some(&payload(json!({"keep": true, "pending_id": id}))),
                run_task_id: Some(&task),
                ..Default::default()
            })?;
            w.conn().execute(
                "UPDATE pending SET status = 'escalated',
                   context_json = json_set(context_json, '$.hold', ?1) WHERE id = ?2",
                params![hold, id],
            )?;
            super::belt::stopped(w, "makibad", id)?;
            return Ok(Ok(answer(
                json!({"status": "held", "hold": hold, "pending_id": id}),
            )));
        }
        let kept = super::auto_merge::ordinary_hold(w.conn(), &task)?;
        // Issue 1810: what the hold waits for, in the held pull request's repository (before any
        // pull request, the task's project's), with the project an Issue is matched through.
        let until = match until {
            None => None,
            Some((after, number)) => {
                let (own, url): (String, Option<String>) = w.conn().query_row(
                    "SELECT p.slug, p.origin_url FROM runs r JOIN projects p ON p.id = r.project_id
                     WHERE r.task_id = ?1",
                    [&task],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                let repo = match &at {
                    Some((repo, ..)) => Some(repo.clone()),
                    None => url.as_deref().and_then(super::triage::owner_repo_from_url),
                };
                let Some(repo) = repo else {
                    return Ok(Err(refuse(
                        ErrorKind::Conflict,
                        format!(
                            "project {own} of task {task} records no repository; nothing was recorded"
                        ),
                        "hold it with no after_pr or after_issue, and lift it yourself",
                    )));
                };
                // An Issue is matched through the runs of the project whose recorded repository
                // is `repo`, as an order's is (the task's own project when it is one of them).
                let project = if after == "issue" {
                    let found: Vec<String> = w
                        .conn()
                        .prepare(
                            "SELECT slug, origin_url FROM projects WHERE status = 'active'
                             ORDER BY slug",
                        )?
                        .query_map([], |r| {
                            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                        .into_iter()
                        .filter(|(_, url)| {
                            url.as_deref()
                                .and_then(super::triage::owner_repo_from_url)
                                .is_some_and(|r| r.eq_ignore_ascii_case(&repo))
                        })
                        .map(|(slug, _)| slug)
                        .collect();
                    if found.contains(&own) {
                        own
                    } else if let [slug] = found.as_slice() {
                        slug.clone()
                    } else {
                        return Ok(Err(refuse(
                            ErrorKind::Conflict,
                            format!(
                                "the project of Issue {repo}#{number} cannot be told ({} active projects record {repo}); nothing was recorded",
                                found.len()
                            ),
                            "hold it with no after_issue, and lift it yourself",
                        )));
                    }
                } else {
                    own
                };
                if after == "pr" && at.as_ref().is_some_and(|(_, pr, _)| *pr == number) {
                    return Ok(Err(usage("a pull request cannot wait for itself")));
                }
                let what = if after == "pr" {
                    "pull request"
                } else {
                    "Issue"
                };
                if super::gate::order_landed(w.conn(), &repo, after, number, Some(&project))? {
                    return Ok(Err(refuse(
                        ErrorKind::Conflict,
                        format!("{what} {repo}#{number} has landed already; nothing was recorded"),
                        "a hold that waits for it would never be lifted",
                    )));
                }
                Some(json!({"after": after, "number": number, "repo": repo, "project": project}))
            }
        };
        if action != "lift" {
            // Issue 1810: the hold that stands is taken again only when it waits for the same
            // thing. A hold that names nothing is recorded over a named one, so the landing that
            // one waits for does not lift it; a named hold is not put over one that names nothing.
            let mut reuse = kept;
            if let Some(id) = kept {
                let standing: Option<String> = w.conn().query_row(
                    "SELECT json_extract(payload_json, '$.until') FROM events WHERE id = ?1",
                    [id],
                    |r| r.get(0),
                )?;
                let standing = standing.and_then(|s| serde_json::from_str::<Value>(&s).ok());
                match (&standing, &until) {
                    (None, None) => {}
                    (Some(_), None) => reuse = None,
                    (s, Some(new)) => {
                        let repo = |v: &Value| v["repo"].as_str().map(str::to_ascii_lowercase);
                        let same = s.as_ref().is_some_and(|s| {
                            s["after"] == new["after"]
                                && s["number"] == new["number"]
                                && s["project"] == new["project"]
                                && repo(s).is_some()
                                && repo(s) == repo(new)
                        });
                        if !same {
                            return Ok(Err(refuse(
                                ErrorKind::Conflict,
                                format!(
                                    "{named} has a hold already (event {id}) that does not wait for this; nothing was recorded"
                                ),
                                "lift that hold first, then hold it again",
                            )));
                        }
                    }
                }
            }
            // A hold recorded before Issue 1556 ends at the next head: one that stays is
            // recorded over it.
            let hold = match reuse {
                Some(id) => id,
                None => {
                    let mut held = json!({"keep": true});
                    if let Some(until) = &until {
                        held["until"] = until.clone();
                    }
                    let id = w.append_event(&NewEvent {
                        kind: "merge_held",
                        actor: Some(actor),
                        payload: Some(&payload(held)),
                        run_task_id: Some(&task),
                        ..Default::default()
                    })?;
                    if role == Role::Person {
                        person_act(
                            w,
                            Some(&task),
                            &format!(
                                "{} held {named}: makibad does not ask for its merge itself while the hold stands: {}",
                                who(actor),
                                reason.as_deref().unwrap_or_default()
                            ),
                        )?;
                    }
                    id
                }
            };
            if action == "hand"
                && let Some((repo, pr, head)) = &at
            {
                let h = super::belt::HandMerge {
                    task: &task,
                    repo,
                    pr: *pr,
                    head,
                    cause: "told",
                    reason: reason.as_deref().unwrap_or_default(),
                    gate_event: None,
                    after_prs: &[],
                };
                let (id, _) = super::belt::hand_merge(w, &h, json!({}))?;
                return Ok(Ok(answer(
                    json!({"status": "asked", "pending_id": id, "hold": hold}),
                )));
            }
            let mut held = json!({"status": "held", "hold": hold});
            if let Some(until) = &until {
                held["until"] = json!({"after": until["after"], "number": until["number"],
                                       "repo": until["repo"], "project": until["project"]});
            }
            return Ok(Ok(answer(held)));
        }
        // A lift ends the ordinary hold; a hold for the person ends only by its entry (Issue
        // 1754).
        let standing = match (&at, kept) {
            (_, Some(id)) => Some(id),
            (Some((repo, pr, head)), None) => {
                super::auto_merge::old_hold(w.conn(), &task, repo, *pr, head)?
            }
            (None, None) => None,
        };
        let for_person = super::auto_merge::person_hold(w.conn(), &task)?;
        let Some(hold) = standing else {
            if let Some((_, id)) = for_person {
                // An entry answered no keeps its hold: neither an answer nor a withdrawal of it
                // is taken any more, so only a new question ends the hold before a landing.
                let answered: bool = w.conn().query_row(
                    "SELECT status = 'answered' FROM pending WHERE id = ?1",
                    [id],
                    |r| r.get(0),
                )?;
                if answered {
                    return Ok(Err(refuse(
                        ErrorKind::Denied,
                        format!(
                            "{named} stays held: the person answered no to pending entry {id}; nothing was recorded"
                        ),
                        "to ask again, hold it for the person with a new question (merge, action hold, for_person true), whose yes lifts it; a landing or the run's close also ends it",
                    )));
                }
                return Ok(Err(refuse(
                    ErrorKind::Denied,
                    format!(
                        "{named} is held for the person's answer: only the person's yes to pending entry {id} lifts it; nothing was recorded"
                    ),
                    "the person answers the entry; withdraw it (pending, action withdraw) if the question no longer stands",
                )));
            }
            return Ok(Err(refuse(
                ErrorKind::NotFound,
                format!("no hold stands for {named}"),
                "",
            )));
        };
        w.append_event(&NewEvent {
            kind: "merge_hold_lifted",
            actor: Some(actor),
            payload: Some(&payload(json!({"hold": hold}))),
            run_task_id: Some(&task),
            ..Default::default()
        })?;
        if role == Role::Person {
            person_act(
                w,
                Some(&task),
                &format!("{} lifted the hold of {named}.", who(actor)),
            )?;
        }
        let mut lifted = json!({"status": "lifted", "hold": hold});
        if let Some((_, id)) = for_person {
            lifted["still_held_for"] = json!(id);
        }
        Ok(Ok(answer(lifted)))
    })();
    match done {
        Ok(Ok(v)) => merge_finish(w, actor, args, idem, "done", Ok(v)),
        Ok(Err(e)) => {
            let _ = w.rollback();
            fail(Err(e))
        }
        Err(e) => {
            let _ = w.rollback();
            Err(internal(e))
        }
    }
}

/// `merge refuse` (the person) and `merge withdraw` (the secretary or the person), Issue 432: the
/// entry ends by one conditional update on `status = 'open'`; an entry no longer open is `stale`.
/// Neither needs the pull request to be a current one (merge-act.md, the last review's follow-up 1).
fn merge_end(
    w: &StateWriter,
    actor: &str,
    role: Role,
    action: &str,
    args: &Value,
    idem: Option<&str>,
) -> Response {
    let fail = |r: Response| {
        let _ = record(w, actor, "merge", args, idem, &r);
        r
    };
    let id = match id_arg(args) {
        Ok(id) => id,
        Err(e) => return fail(Err(e)),
    };
    let reason = args
        .get("reason")
        .and_then(Value::as_str)
        .filter(|r| !r.trim().is_empty());
    if let Err(e) = begin_as(w, "door merge_end") {
        return Err(internal(e));
    }
    let ended = (|| -> Result<Response, crate::db::Error> {
        let Some((entry, _)) = merge_entry(w, id)? else {
            return Ok(Err(refuse(
                ErrorKind::NotFound,
                format!("no pending merge entry {id}"),
                "",
            )));
        };
        // Issue 1447: a hand-merge request has no answer; withdrawn here, it waits escalated.
        let hand = entry.context.hand();
        if hand && action == "refuse" {
            return Ok(Err(hand_refusal(id, &entry.context)));
        }
        let (to, answer) = if action == "refuse" {
            ("answered", Some("refused"))
        } else {
            ("withdrawn", None)
        };
        let changed = w.conn().execute(
            "UPDATE pending SET status = ?1, answer = ?2,
               answered_by = CASE WHEN ?2 IS NULL THEN answered_by ELSE 'person' END,
               answered_at = CASE WHEN ?2 IS NULL THEN answered_at
                                  ELSE strftime('%Y-%m-%dT%H:%M:%fZ','now') END,
               context_json = CASE WHEN ?2 IS NULL THEN context_json
                                   ELSE json_set(context_json, '$.decided_by', 'person') END
             WHERE id = ?3 AND kind = 'merge' AND status = ?4",
            params![to, answer, id, if hand { "escalated" } else { "open" }],
        )?;
        if changed != 1 {
            return Ok(Err(merge_stale(id, "is no longer open")));
        }
        if hand {
            super::park::settle(w)?;
        }
        let c = &entry.context;
        let head = c.head().unwrap_or_default();
        let what = format!(
            "{}#{} at {}",
            c.repo().unwrap_or_default(),
            c.pr_text(),
            &head[..head.len().min(12)]
        );
        let because = reason.map(|r| format!(": {r}")).unwrap_or_default();
        let body = if action == "refuse" {
            Some(format!(
                "The person refused the merge of {what} (pending merge entry {id}){because}. Do not ask again for this head unless the person says so."
            ))
        } else if role == Role::Person {
            Some(format!(
                "The person withdrew pending merge entry {id} ({what}){because}. Nothing was merged."
            ))
        } else {
            None
        };
        if let Some(body) = body {
            match &entry.run_task {
                Some(task) => notice(w, crate::spec::AGENT_SECRETARY, task, &body)?,
                None => notice_untasked(w, crate::spec::AGENT_SECRETARY, &body)?,
            };
        }
        let mut v = json!({"id": id, "status": to});
        if let Some(a) = answer {
            v["answer"] = json!(a);
        }
        Ok(Ok(v))
    })();
    match ended {
        Ok(r @ Ok(_)) => merge_finish(w, actor, args, idem, "done", r),
        Ok(r @ Err(_)) => {
            let _ = w.rollback();
            fail(r)
        }
        Err(e) => {
            let _ = w.rollback();
            Err(internal(e))
        }
    }
}

// ---- review (Issue 135) -------------------------------------------------------------------------

/// The rounds of `mode` (`diff` or `design`) a task has started; a row without a mode is `diff`.
fn rounds_used(w: &StateWriter, task: &str, mode: &str) -> rusqlite::Result<i64> {
    // Issue 2214: a round whose reader was unavailable is not counted.
    w.conn().query_row(
        "SELECT COUNT(*) FROM events WHERE kind = 'codex_round_started'
           AND json_extract(payload_json, '$.task') = ?1
           AND COALESCE(json_extract(payload_json, '$.mode'), 'diff') = ?2
           AND id NOT IN (SELECT json_extract(payload_json, '$.started') FROM events
                          WHERE kind = 'codex_round_unavailable'
                            AND json_extract(payload_json, '$.started') IS NOT NULL)",
        params![task, mode],
        |r| r.get(0),
    )
}

/// Issue 1936: when a head no diff round has read gets its round past the allowance, as the
/// review admission below decides it (Issue 1029, capped at `DIFF_CAP` by Issue 1394). The merge
/// gate's `review_missing` refusal and makibad's notice to the worker both say it.
fn unread_round_rule() -> String {
    format!(
        "a head no diff round has read gets one round even past the allowance, while the task has \
         had fewer than {} diff rounds; past that only an allowance the person said yes to lets \
         it run",
        super::review::DIFF_CAP
    )
}

/// Issue 1029: whether a diff round of `task` already started on `head`. Past the allowance, a
/// head no round has read still gets one round.
fn head_read(w: &StateWriter, task: &str, head: &str) -> rusqlite::Result<bool> {
    w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'codex_round_started'
           AND json_extract(payload_json, '$.task') = ?1
           AND COALESCE(json_extract(payload_json, '$.mode'), 'diff') = 'diff'
           AND json_extract(payload_json, '$.head') = ?2
           AND id NOT IN (SELECT json_extract(payload_json, '$.started') FROM events
                          WHERE kind = 'codex_round_unavailable'
                            AND json_extract(payload_json, '$.started') IS NOT NULL))",
        params![task, head],
        |r| r.get(0),
    )
}

/// A task's allowance of `mode` (`diff` or `design`): the last `codex_round_cap_changed` of that
/// mode (a row without a mode is `diff`), else the mode's default; `None` is unlimited. A design
/// allowance above `DESIGN_CAP` counts only when the person set it or it names their yes
/// (`pending`); any other reads as the cap (Issue 1651).
fn rounds_allowed(w: &StateWriter, task: &str, mode: &str) -> rusqlite::Result<Option<i64>> {
    let last: Option<(Value, bool)> = w
        .conn()
        .query_row(
            "SELECT json_extract(payload_json, '$.allowed'),
                    COALESCE(actor = ?3, 0) OR json_extract(payload_json, '$.pending') IS NOT NULL
             FROM events
             WHERE kind = 'codex_round_cap_changed' AND json_extract(payload_json, '$.task') = ?1
               AND COALESCE(json_extract(payload_json, '$.mode'), 'diff') = ?2
             ORDER BY id DESC LIMIT 1",
            params![task, mode, crate::spec::AGENT_PERSON],
            |r| {
                let v = match r.get::<_, Option<rusqlite::types::Value>>(0)? {
                    Some(rusqlite::types::Value::Integer(n)) => json!(n),
                    Some(rusqlite::types::Value::Text(t)) => json!(t),
                    _ => Value::Null,
                };
                Ok((v, r.get(1)?))
            },
        )
        .optional()?
        .filter(|(v, _)| !v.is_null());
    let design = mode == "design";
    Ok(match last {
        None if design => Some(super::review::DESIGN_ALLOWED),
        None => Some(super::review::DIFF_ALLOWED),
        Some((v, persons)) => match v.as_i64() {
            a if design && !persons && a.is_none_or(|a| a > super::review::DESIGN_CAP) => {
                Some(super::review::DESIGN_CAP)
            }
            a => a,
        },
    })
}

fn allowed_json(a: Option<i64>) -> Value {
    a.map_or(json!("unlimited"), |n| json!(n))
}

/// Issue 1394: refuses an allowance of `mode` of `allowed` (`None` is unlimited), above the mode's
/// cap, unless `pending` names an entry of `task` that the person themself answered yes, whose
/// `review_kind` is the mode (none is diff, Issue 1651) and whose `review_rounds` covers it. Another's answer, or the secretary's claim of who decided, is not
/// the person's.
fn cap_passed(
    w: &StateWriter,
    task: &str,
    mode: &str,
    allowed: Option<i64>,
    pending: Option<i64>,
) -> Result<(), DoorError> {
    type Entry = (
        Option<String>,
        String,
        Option<String>,
        Option<String>,
        Option<rusqlite::types::Value>,
        String,
    );
    let entry: Option<Entry> = match pending {
        None => None,
        Some(id) => w
            .conn()
            .query_row(
                "SELECT r.task_id, p.status, p.answer, p.answered_by,
                        json_extract(p.context_json, '$.review_rounds'),
                        COALESCE(json_extract(p.context_json, '$.review_kind'), 'diff')
                 FROM pending p LEFT JOIN runs r ON r.id = p.run_id WHERE p.id = ?1",
                [id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()
            .map_err(internal)?,
    };
    let why = match (pending, entry) {
        (None, _) => "the call names no pending entry".to_string(),
        (Some(id), None) => format!("there is no pending entry {id}"),
        (Some(id), Some((of, status, answer, by, rounds, kind))) => {
            use rusqlite::types::Value as Sql;
            if of.as_deref() != Some(task) {
                format!("pending entry {id} is not of task {task}")
            } else if status != "answered" {
                format!("pending entry {id} is {status}, not answered")
            } else if answer.as_deref() != Some("yes") {
                format!("pending entry {id} was not answered yes")
            } else if by.as_deref() != Some(crate::spec::AGENT_PERSON) {
                format!(
                    "pending entry {id} was answered by {}, not by the person",
                    by.as_deref().unwrap_or("nobody")
                )
            } else if rounds.is_some() && kind != mode {
                format!("pending entry {id} asks for {kind} rounds, not {mode} rounds")
            } else {
                match rounds {
                    Some(Sql::Text(t)) if t == "unlimited" => return Ok(()),
                    Some(Sql::Integer(n)) if allowed.is_some_and(|a| a <= n) => return Ok(()),
                    Some(Sql::Integer(n)) => {
                        format!(
                            "pending entry {id} asks for {n} rounds, not {}",
                            allowed_json(allowed)
                        )
                    }
                    _ => format!("pending entry {id} asks for no review rounds"),
                }
            }
        }
    };
    Err(refuse(
        ErrorKind::Denied,
        format!(
            "a {mode} allowance past {} {mode} rounds needs the person's yes: {why}",
            super::review::cap_of(mode)
        ),
        "add a pending entry of the task with review_rounds (the rounds in all, or unlimited) and, for design rounds, review_kind design; escalate it; the person's own yes to it raises the allowance to its number by itself",
    ))
}

/// `review` by the secretary or the person: set a task's diff or design allowance (`kind`, `diff`
/// when absent), with a reason. An allowance above its kind's cap set by another than the person
/// names the person's yes (`cap_passed`).
fn review_allowance(w: &StateWriter, actor: &str, args: &Value) -> Response {
    let task = str_arg(args, "task")
        .map_err(|_| usage("the secretary sets a task's allowance: task, allowed and reason"))?;
    let mode = match args.get("kind") {
        None | Some(Value::Null) => "diff",
        Some(Value::String(k)) if k == "diff" || k == "design" => k.as_str(),
        Some(_) => return Err(usage("kind is diff or design")),
    };
    let allowed = match &args["allowed"] {
        Value::String(s) if s == "unlimited" => None,
        v => Some(
            v.as_i64()
                .filter(|n| *n >= 0)
                .ok_or_else(|| usage("allowed is a whole number from 0, or \"unlimited\""))?,
        ),
    };
    let reason = args["reason"].as_str().map(str::trim).unwrap_or_default();
    if reason.is_empty() {
        return Err(usage("a reason is required"));
    }
    if !run_exists(w, task)? {
        return Err(refuse(ErrorKind::NotFound, format!("no task {task:?}"), ""));
    }
    let pending = match args.get("pending") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_i64()
                .ok_or_else(|| usage("pending is a pending entry's id"))?,
        ),
    };
    let capped = actor != crate::spec::AGENT_PERSON
        && allowed.is_none_or(|a| a > super::review::cap_of(mode));
    if capped {
        cap_passed(w, task, mode, allowed, pending)?;
    }
    let previous = rounds_allowed(w, task, mode).map_err(internal)?;
    let mut payload = json!({"task": task, "mode": mode, "allowed": allowed_json(allowed),
                             "previous": allowed_json(previous), "reason": reason});
    if capped {
        payload["pending"] = json!(pending);
    }
    w.append_event(&NewEvent {
        kind: "codex_round_cap_changed",
        actor: Some(actor),
        payload: Some(&payload),
        run_task_id: Some(task),
        ..Default::default()
    })
    .map_err(internal)?;
    Ok(json!({
        "task": task,
        "kind": mode,
        "allowed": allowed_json(allowed),
        "used": rounds_used(w, task, "diff").map_err(internal)?,
        "design_used": rounds_used(w, task, "design").map_err(internal)?,
    }))
}

/// `report done` is refused while the worker's last diff review found a blocker (Issue 135),
/// unless that review read a head no longer on the branch (Issue 2171).
fn last_review_clear(
    w: &StateWriter,
    actor: &str,
    task: &str,
    text: &str,
) -> Result<(), DoorError> {
    let last: Option<(Option<i64>, Option<String>)> = w
        .conn()
        .query_row(
            "SELECT json_extract(result_json, '$.result.findings.blocker'),
                    json_extract(result_json, '$.result.head') FROM commands
             WHERE verb = 'review' AND actor = ?1 AND status = 'done'
               AND json_extract(result_json, '$.result.kind') = 'diff'
             ORDER BY id DESC LIMIT 1",
            [actor],
            |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()
        .map_err(internal)?;
    let (blockers, reviewed) = last.unwrap_or_default();
    if let Some(reviewed) = reviewed
        && blockers.is_some_and(|n| n > 0)
        && reviewed_off_branch(w, task, text, &reviewed)
    {
        return Ok(());
    }
    match blockers {
        Some(n) if n > 0 => Err(refuse(
            ErrorKind::Conflict,
            format!("your last diff review found {n} blocker(s)"),
            "fix them, commit, and call review again; or report blocked with the findings",
        )),
        _ => Ok(()),
    }
}

/// Issue 2171: whether the commit `reviewed` is off the task's branch: an ancestor of neither the
/// worktree's HEAD nor the head the report names. Only git's own "not an ancestor" (exit 1) counts
/// as off; a run with no repository of its own, an unreadable HEAD or any other failure of git
/// answers false, so the findings still refuse the report.
fn reviewed_off_branch(w: &StateWriter, task: &str, text: &str, reviewed: &str) -> bool {
    let full_id =
        |s: &str| s.len() == 40 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !full_id(reviewed) {
        return false;
    }
    let Ok(run) = review_run(w, task) else {
        return false;
    };
    let Some(state) = w.conn().path().and_then(|p| Path::new(p).parent()) else {
        return false;
    };
    let gitdir = super::run_repo::dir(&super::prepare::Places::from_env(state).settings, task);
    if run.kind != "code" || !super::run_repo::is_run(&gitdir, &run.workplace) {
        return false;
    }
    let Some(head) = super::run_repo::commit(&gitdir, &run.workplace, "HEAD") else {
        return false;
    };
    let mut tips = vec![head];
    if let Some((named, _)) = reported_head(w, task, text)
        && !tips.iter().any(|t| t == named)
    {
        tips.push(named.to_string());
    }
    tips.iter().all(|tip| {
        let mut c = super::run_repo::git(&gitdir, &run.workplace);
        c.args(["merge-base", "--is-ancestor", reviewed, tip])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        matches!(c.status(), Ok(s) if s.code() == Some(1))
    })
}

/// The review state of a code task's reported head: `passed`, `not-established`, `none` (no diff
/// review) or `stale` (the last one read an older head), with the reader and the heads. `None` for
/// a task that is not a code run with a repository of its own.
fn review_state(w: &StateWriter, actor: &str, task: &str) -> Result<Option<Value>, DoorError> {
    let Ok(run) = review_run(w, task) else {
        return Ok(None);
    };
    let state_dir = w
        .conn()
        .path()
        .and_then(|p| Path::new(p).parent().map(Path::to_path_buf))
        .unwrap_or_default();
    let places = super::prepare::Places::from_env(&state_dir);
    let gitdir = super::run_repo::dir(&places.settings, task);
    if run.kind != "code" || !super::run_repo::is_run(&gitdir, &run.workplace) {
        return Ok(None);
    }
    let head = super::run_repo::commit(&gitdir, &run.workplace, "HEAD");
    let last: Option<String> = w
        .conn()
        .query_row(
            "SELECT json_extract(result_json, '$.result') FROM commands
             WHERE verb = 'review' AND actor = ?1 AND status = 'done'
               AND json_extract(result_json, '$.result.kind') = 'diff'
             ORDER BY id DESC LIMIT 1",
            [actor],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?
        .flatten();
    let last: Option<Value> = last.and_then(|t| serde_json::from_str(&t).ok());
    let state = match &last {
        None => "none",
        // Stale only when the review names a head and it is another; a review that ran on no
        // head (no reader could start) keeps its own verdict and reason.
        Some(l) if l["head"].is_string() && l["head"].as_str() != head.as_deref() => "stale",
        Some(l) => l["verdict"].as_str().unwrap_or("not-established"),
    };
    let mut r = json!({"state": state, "head": head});
    if let Some(l) = &last {
        for k in ["reader", "round", "allowed", "findings", "reason", "tests"] {
            if !l[k].is_null() {
                r[k] = l[k].clone();
            }
        }
        r["reviewed_head"] = l["head"].clone();
    }
    Ok(Some(r))
}

/// The line the secretary reads under a done report.
fn review_line(r: &Value) -> String {
    let short = |v: &Value| {
        v.as_str()
            .map(|s| s[..s.len().min(12)].to_string())
            .unwrap_or_default()
    };
    let head = short(&r["head"]);
    match r["state"].as_str().unwrap_or_default() {
        "passed" => format!(
            "review of {head}: passed by {} (round {} of {}), findings {}{}",
            r["reader"].as_str().unwrap_or("?"),
            r["round"],
            r["allowed"],
            r["findings"],
            // Issue 1427: whether the reader ran the tests.
            r["tests"]
                .as_str()
                .map(|t| format!("; {t}"))
                .unwrap_or_default()
        ),
        "none" => format!("review of {head}: none (no diff review was run)"),
        "stale" => format!(
            "review of {head}: stale (the last diff review read {})",
            short(&r["reviewed_head"])
        ),
        _ => format!(
            "review of {head}: not established ({})",
            r["reason"].as_str().unwrap_or("no reason")
        ),
    }
}

/// What a worker's review needs of its run.
struct ReviewRun {
    project: String,
    branch: String,
    kind: String,
    workplace: PathBuf,
}

fn review_run(w: &StateWriter, task: &str) -> Result<ReviewRun, DoorError> {
    w.conn()
        .query_row(
            "SELECT p.slug, COALESCE(p.default_branch, 'main'), l.kind, l.worktree
             FROM runs r JOIN projects p ON p.id = r.project_id
             JOIN run_launch l ON l.run_id = r.id
             WHERE r.task_id = ?1 ORDER BY l.id DESC LIMIT 1",
            [task],
            |r| {
                Ok(ReviewRun {
                    project: r.get(0)?,
                    branch: r.get(1)?,
                    kind: r.get(2)?,
                    workplace: PathBuf::from(r.get::<_, String>(3)?),
                })
            },
        )
        .optional()
        .map_err(internal)?
        .ok_or_else(|| {
            refuse(
                ErrorKind::NotFound,
                format!("no launched task {task:?}"),
                "",
            )
        })
}

/// Removes the task from the door's set of running reviews when the round ends, however.
struct Reviewing<'a>(&'a Mutex<std::collections::HashSet<String>>, String);

/// The fewest bytes a design note holds, trimmed (Issue 527): a placeholder such as `SEE_BELOW`
/// is below it, and so is a short note that is not a design (Issue 909).
const DESIGN_NOTE_MIN: usize = 200;

/// What a refused design note is told (Issue 527).
const SEES_ONLY: &str = "the reader sees only the committed head plus the note, so the whole design text must be the note; no round was spent";

/// The first path the design `note` names that exists in the worktree `workplace` but is not
/// among the paths the committed head `recorded` (Issue 527), as a path relative to the
/// worktree. A path is a run of path characters holding a `/` or a `.`, as Markdown links, code
/// spans, emphasis and line references (`a.rs:12`) leave it; a path the design will create does
/// not exist yet and is not named here.
fn unseen_path(
    note: &str,
    workplace: &Path,
    recorded: &std::collections::BTreeSet<String>,
) -> Option<String> {
    // A file the head records, or a folder holding one.
    let in_head = |rel: &str| {
        let folder = format!("{rel}/");
        recorded.contains(rel)
            || recorded
                .range(folder.clone()..)
                .next()
                .is_some_and(|f| f.starts_with(&folder))
    };
    let top = std::fs::canonicalize(workplace).unwrap_or_else(|_| workplace.to_path_buf());
    let path_char = |c: char| c.is_alphanumeric() || "._/-~+@%".contains(c);
    // What a token names: `Some(Ok(rel))` a path in the worktree not recorded at the head,
    // `Some(Err(()))` a path the head records (or a folder holding one), `None` nothing.
    let lookup = |t: &str| -> Option<Result<String, ()>> {
        // A bare word names a path only as a file in the worktree's top (`DESIGN`), so that a
        // word such as an untracked build folder's name stays prose.
        if !t.contains('/')
            && !t.contains('.')
            && !in_head(t)
            && !workplace
                .join(t)
                .symlink_metadata()
                .is_ok_and(|m| m.is_file())
        {
            return None;
        }
        // Issue 912: `..` is resolved as text first; a path that leaves the worktree (or the
        // root) names nothing in it.
        let p = Path::new(t);
        let mut resolved = PathBuf::new();
        for c in p.components() {
            match c {
                std::path::Component::Normal(s) => resolved.push(s),
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    if !resolved.pop() {
                        return None;
                    }
                }
                other => resolved.push(other),
            }
        }
        let rel = if p.is_absolute() {
            resolved
                .strip_prefix(workplace)
                .or_else(|_| resolved.strip_prefix(&top))
                .ok()?
        } else {
            resolved.as_path()
        };
        let mut parts = vec![];
        for c in rel.components() {
            match c {
                std::path::Component::Normal(s) => parts.push(s.to_str()?),
                _ => return None,
            }
        }
        let rel = parts.join("/");
        // A recorded path is the reader's, whether or not the worktree still holds it.
        if rel.is_empty() {
            None
        } else if in_head(&rel) {
            Some(Err(()))
        } else {
            workplace
                .join(&rel)
                .symlink_metadata()
                .is_ok()
                .then_some(Ok(rel))
        }
    };
    let unseen = |t: &str| lookup(t).and_then(Result::ok);
    // A code span as a whole first (it may hold a space), then each token as written, else,
    // when the token as written names no recorded path (Issue 912), without the Markdown
    // emphasis and strike marks around it (`_p_`, `__p__`, `~~p~~`), which are path
    // characters too.
    let spans = note.split('`').skip(1).step_by(2).map(str::trim);
    spans.clone().find_map(unseen).or_else(|| {
        note.split(|c: char| !path_char(c))
            .map(|t| t.trim_end_matches('.'))
            .find_map(|t| match lookup(t) {
                Some(Ok(rel)) => Some(rel),
                Some(Err(())) => None,
                None => unseen(t.trim_matches(['_', '~']).trim_end_matches('.')),
            })
    })
}

impl Drop for Reviewing<'_> {
    fn drop(&mut self) {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.1);
    }
}

impl Door {
    /// `review` by a worker (Issue 135): one round of `kind` (`diff` or `design`) on its own task.
    /// Checked and counted under the door's lock; the reader runs with the lock released.
    fn review(
        &self,
        w: MutexGuard<'_, StateWriter>,
        actor: &str,
        args: &Value,
        idem: Option<&str>,
    ) -> Response {
        let fail = |w: &StateWriter, r: Response| {
            let _ = record(w, actor, "review", args, idem, &r);
            r
        };
        if ["allowed", "reason"].iter().any(|k| args.get(*k).is_some()) {
            return fail(
                &w,
                Err(refuse(
                    ErrorKind::Denied,
                    "a worker reviews its own task and cannot set its allowance",
                    "only the secretary changes the allowance; report the remaining findings to it",
                )),
            );
        }
        let task = actor.strip_prefix("w-").unwrap_or(actor).to_string();
        // Issue 760: a worker's own task in `task` is read by the other fields; any other `task`
        // is refused by name, not as setting an allowance.
        match args.get("task") {
            None | Some(Value::Null) => {}
            Some(Value::String(t)) if *t == task => {}
            Some(t) => {
                return fail(
                    &w,
                    Err(refuse(
                        ErrorKind::Denied,
                        format!(
                            "a worker reviews only its own task: task names {t}, yours is {task:?}"
                        ),
                        "leave task out, or give your own",
                    )),
                );
            }
        }
        let design = match args["kind"].as_str() {
            Some("design") => true,
            Some("diff") => false,
            _ => return Err(usage("kind is diff or design")),
        };
        let note = args["note"].as_str().filter(|n| !n.trim().is_empty());
        if design && note.is_none() {
            return Err(usage("a design review needs the design as note"));
        }
        if design && note.is_some_and(|n| n.trim().len() < DESIGN_NOTE_MIN) {
            return Err(usage(format!(
                "a design note of fewer than {DESIGN_NOTE_MIN} bytes is not a design: {SEES_ONLY}"
            )));
        }
        if !design && note.is_some_and(|n| n.len() > super::review::QUESTION_MAX) {
            return Err(usage(format!(
                "a diff review's note is put to the reader as a question and takes at most {} bytes",
                super::review::QUESTION_MAX
            )));
        }
        // Issue 757: codex takes the prompt as one argument, which cannot hold a NUL byte.
        if !design && note.is_some_and(|n| n.contains('\0')) {
            return Err(usage(
                "a diff review's note is put to the reader as a question and cannot hold a NUL byte",
            ));
        }
        let mode = if design { "design" } else { "diff" };
        let run = match review_run(&w, &task) {
            Ok(r) => r,
            Err(e) => return fail(&w, Err(e)),
        };
        if run.kind != "code" {
            return Err(usage(
                "review is for code tasks; a document task has no repository",
            ));
        }
        if !self
            .reviewing
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(task.clone())
        {
            return fail(
                &w,
                Err(refuse(
                    ErrorKind::Conflict,
                    "a review of this task is running",
                    "wait for its answer",
                )),
            );
        }
        let _running = Reviewing(&self.reviewing, task.clone());
        drop(w);
        // Before a round is spent: which reader can run, and the snapshot it will read.
        let places = super::prepare::Places::from_env(&self.state);
        let plan = super::review::Plan::find(&self.review);
        let base_answer = |verdict: &str, reader: &str, reason: &str| json!({"verdict": verdict, "kind": mode, "reader": reader, "reason": reason});
        if let Some(why) = plan.none() {
            let w = self.writer();
            let why = super::review::scrub(why);
            return fail(&w, Ok(base_answer("not-established", "none", &why)));
        }
        let snap = match super::review::snapshot(
            &places,
            &task,
            &run.project,
            &run.branch,
            &run.workplace,
            note.filter(|_| design),
        ) {
            Ok(s) => s,
            Err(why) => {
                let w = self.writer();
                return fail(
                    &w,
                    Err(refuse(
                        ErrorKind::Conflict,
                        format!("the review could not be prepared: {why}"),
                        "no round was spent",
                    )),
                );
            }
        };
        // Issue 527: a design note pointing at a file the reader will not see spends no round.
        if let Some(n) = note.filter(|_| design) {
            let recorded = match super::review::recorded(&places, &task, &run.workplace, &snap.head)
            {
                Ok(r) => r,
                Err(why) => {
                    let w = self.writer();
                    return fail(
                        &w,
                        Err(refuse(
                            ErrorKind::Conflict,
                            format!("the review could not be prepared: {why}"),
                            "no round was spent",
                        )),
                    );
                }
            };
            if let Some(p) = unseen_path(n, &run.workplace, &recorded) {
                return Err(usage(format!(
                    "the design note names {p}, which is in the worktree but not in the committed head: {SEES_ONLY}"
                )));
            }
        }
        // Admission: count and record the round, or refuse it, in one short transaction.
        let (round, allowed, extra, started) = {
            let w = self.writer();
            if let Err(e) = begin_as(&w, "door review") {
                return Err(internal(e));
            }
            let counted = (|| -> rusqlite::Result<(i64, Option<i64>, bool)> {
                let used = rounds_used(&w, &task, mode)?;
                let allowed = rounds_allowed(&w, &task, mode)?;
                // Issue 1029: a diff round on a head no round has read is run past the
                // allowance, once; Issue 1394: not past `DIFF_CAP` rounds in all.
                let unread = !design && !head_read(&w, &task, &snap.head)?;
                Ok((used, allowed, unread))
            })();
            let (used, allowed, unread) = match counted {
                Ok(c) => c,
                Err(e) => {
                    let _ = w.rollback();
                    return Err(internal(e));
                }
            };
            // Issue 1394: an allowance above the cap is where the rounds stop.
            let mut over =
                allowed.is_some_and(|a| used >= a && (!unread || used >= super::review::DIFF_CAP));
            // Issue 1760: one extra design round makibad runs itself past the cap.
            let mut extra = None;
            if over && design {
                extra = match super::design_approval::extra_round(
                    w.conn(),
                    &places.repos,
                    &task,
                    &run.project,
                    note.unwrap_or_default(),
                    &snap.base,
                    used,
                    allowed,
                ) {
                    Ok(e) => e,
                    Err(e) => {
                        let _ = w.rollback();
                        return Err(internal(e));
                    }
                };
                over = extra.is_none();
            }
            let mut payload = json!({"task": task, "mode": mode, "allowed": allowed_json(allowed),
                                     "base": snap.base, "head": snap.head});
            if over {
                payload["used"] = json!(used);
            } else {
                payload["round"] = json!(used + 1);
            }
            if let Some(e) = &extra {
                payload["extra"] = e["reason"].clone();
                payload["extra_after"] = e["after"].clone();
            }
            // A diff round's note (its question) is recorded as a design's is (Issue 743).
            if let Some(n) = note {
                payload["note_sha256"] = json!(sha256_hex(n));
            }
            let written = w.append_event(&NewEvent {
                kind: if over {
                    "codex_round_denied"
                } else {
                    "codex_round_started"
                },
                actor: Some(actor),
                payload: Some(&payload),
                run_task_id: Some(&task),
                ..Default::default()
            });
            let r: Response = if over {
                Err(refuse(
                    ErrorKind::Conflict,
                    format!(
                        "REVIEW_ROUND_DENIED (kind={mode} used={used} allowed={}): do not call review again; report the remaining findings and your judgment to the secretary and stop",
                        allowed_json(allowed)
                    ),
                    if design && used >= super::review::DESIGN_CAP {
                        "no more design rounds without the person's yes: report to the secretary with your design and findings"
                    } else if design {
                        "only the secretary raises the allowance"
                    } else if used >= super::review::DIFF_CAP {
                        "no more diff rounds without the person's yes: report to the secretary with your findings so far"
                    } else {
                        "only the secretary raises the allowance; a new commit no diff round has read gets one more round"
                    },
                ))
            } else {
                Ok(Value::Null)
            };
            let recorded = r.is_ok() || record(&w, actor, "review", args, idem, &r);
            let started = written.as_ref().ok().copied();
            if written.is_err() || !recorded || w.commit().is_err() {
                let _ = w.rollback();
                return Err(internal("the round could not be recorded; nothing was run"));
            }
            r?;
            (used + 1, allowed, extra, started)
        };
        let a = super::review::run(
            &plan,
            &places,
            &snap,
            design,
            note.filter(|_| !design),
            &self.review_waits,
        );
        // Issue 2214: a round whose reader was still unavailable after its retries is answered
        // `unavailable` and is not counted: its `codex_round_unavailable` names its start, which
        // `rounds_used` and `head_read` then leave out. Should that record fail, the round stays
        // counted and is answered not established, as before.
        let w = self.writer();
        let uncounted = a.unavailable
            && !a.established
            && started.is_some_and(|started| {
                w.append_event(&NewEvent {
                    kind: "codex_round_unavailable",
                    actor: Some(actor),
                    payload: Some(&json!({
                        "task": task, "mode": mode, "round": round, "head": snap.head,
                        "started": started, "reason": a.reason,
                    })),
                    run_task_id: Some(&task),
                    ..Default::default()
                })
                .is_ok()
            });
        let findings = a
            .findings
            .map(|[b, ma, mi]| json!({"blocker": b, "major": ma, "minor": mi}));
        let mut answer = json!({
            "verdict": if a.established {
                "passed"
            } else if uncounted {
                "unavailable"
            } else {
                "not-established"
            },
            "kind": mode,
            "reader": a.reader,
            "round": round,
            "allowed": allowed_json(allowed),
            "base": snap.base,
            "head": snap.head,
            "findings": findings,
            "text": a.text,
            "attempts": a.attempts,
        });
        if uncounted {
            answer["counted"] = json!(false);
        }
        if let Some(e) = extra {
            answer["extra"] = e["reason"].clone();
        }
        if let Some(f) = a.fallback_reason {
            answer["fallback_reason"] = json!(f);
        }
        // Issue 1427: a passed diff round says whether its reader ran the tests.
        if let Some(t) = a.tests.filter(|_| !design) {
            answer["tests"] = json!(t);
        }
        // Issue 1694: the reader's verdict on the tests the change touches.
        if let Some(same) = a.same_checks {
            answer["same_checks"] = json!(same);
        }
        // Issue 1758: a design round's verdict on words the person reads.
        if let Some(adds) = a.adds_words {
            answer["adds_words"] = json!(adds);
        }
        // Issue 1103: the reader of this diff round was asked to check a refactor-only claim.
        if !design && snap.refactor.is_some() {
            answer["refactor_claimed"] = json!(true);
        }
        if let Some(r) = a.reason {
            answer["reason"] = json!(r);
        }
        fail(&w, Ok(answer))
    }
}

// ---- the entrances ----------------------------------------------------------------------------

/// Where the door listens (spec section 2).
pub struct Config {
    /// `None` with `MAKIBA_DOOR=none`: no socket is opened.
    pub socket: Option<PathBuf>,
    pub port: u16,
    pub person_key: PathBuf,
    /// `MAKIBA_LAUNCH_AGENT`: the agent module of the launches `dispatch` makes.
    pub agent: String,
}

/// The test seam of `dispatch` (spec section 2): `claude_code` unless the variable names `fake`.
pub const LAUNCH_AGENT_ENV: &str = "MAKIBA_LAUNCH_AGENT";

impl Config {
    pub fn from_env() -> Result<Config, String> {
        Ok(Config {
            socket: if crate::cli::door_off() {
                None
            } else {
                Some(crate::cli::door_path().ok_or(
                    "neither MAKIBA_DOOR nor XDG_RUNTIME_DIR is set: no place for the door",
                )?)
            },
            port: crate::cli::port()?,
            person_key: crate::cli::person_key_path(),
            agent: match std::env::var(LAUNCH_AGENT_ENV)
                .ok()
                .filter(|v| !v.is_empty())
            {
                None => "claude_code".into(),
                Some(a) if ["claude_code", "fake"].contains(&a.as_str()) => a,
                Some(a) => {
                    return Err(format!(
                        "{LAUNCH_AGENT_ENV} is claude_code or fake, not {a:?}"
                    ));
                }
            },
        })
    }
}

/// A door that listens. Dropping it removes the socket file; the listening threads end with the
/// process.
pub struct Running {
    pub socket: Option<PathBuf>,
    pub addr: SocketAddr,
    /// The endpoint file published at the socket's path with the test transport on (Issue 944).
    pub endpoint: Option<Published>,
    /// The started door's entries to reopen (Issue 629), for the tick.
    pub reopens: Reopens,
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(socket) = &self.socket {
            let _ = std::fs::remove_file(socket);
        }
        if let Some(endpoint) = &self.endpoint {
            endpoint.remove();
        }
    }
}

fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Bind the socket. A file already there is removed only when it is a socket of this user that
/// nothing answers on; anything else stops the start.
fn bind_socket(path: &Path) -> Result<UnixListener, String> {
    let shown = path.display();
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    match std::fs::symlink_metadata(path) {
        Ok(m) => {
            if !m.file_type().is_socket() || m.uid() != euid() {
                return Err(format!("{shown} exists and is not this user's socket"));
            }
            match UnixStream::connect(path) {
                Ok(_) => return Err(format!("something already answers on {shown}")),
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                    std::fs::remove_file(path)
                        .map_err(|e| format!("cannot remove the stale {shown}: {e}"))?;
                }
                Err(e) => return Err(format!("cannot tell whether {shown} is in use: {e}")),
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot look at {shown}: {e}")),
    }
    let l = UnixListener::bind(path).map_err(|e| format!("cannot bind {shown}: {e}"))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("cannot chmod {shown}: {e}"))?;
    Ok(l)
}

/// Start both entrances, after the person key exists (spec section 2).
pub fn start(cfg: &Config, db: &Path, base: Arc<dyn Base>, hub: Hub) -> Result<Running, String> {
    let w = StateWriter::open(db).map_err(|e| format!("cannot open {}: {e}", db.display()))?;
    super::person_key::ensure(&w, &cfg.person_key)?;
    let tcp = TcpListener::bind(("127.0.0.1", cfg.port))
        .map_err(|e| format!("cannot listen on 127.0.0.1:{}: {e}", cfg.port))?;
    let addr = tcp.local_addr().map_err(|e| e.to_string())?;
    // With `MAKIBA_PORT=0` the system chose the port: say which, so a test reads it from here
    // instead of choosing one that another process may take first (Issue 1174).
    eprintln!("makibad: the agents' door listens on {addr}");
    let (mut unix, mut test) = (None, None);
    match &cfg.socket {
        Some(path) if transport::test_endpoints_on() => test = Some(transport::listen(path)?),
        Some(path) => unix = Some(bind_socket(path)?),
        None => eprintln!("makibad: MAKIBA_DOOR=none: the door's socket is off"),
    }
    let door = Arc::new(Door::new(w, base, cfg.agent.clone()));
    let running = Running {
        socket: cfg.socket.clone().filter(|_| test.is_none()),
        addr,
        endpoint: test.as_ref().map(transport::Listener::published),
        reopens: door.reopens(),
    };
    let d = Arc::clone(&door);
    if let Some(unix) = unix {
        std::thread::spawn(move || {
            for s in unix.incoming().flatten() {
                let d = Arc::clone(&d);
                std::thread::spawn(move || serve_socket(&d, s.into()));
            }
        });
    }
    if let Some(test) = test {
        let d = Arc::clone(&door);
        std::thread::spawn(move || test.serve(move |s| serve_socket(&d, s)));
    }
    std::thread::spawn(move || {
        for s in tcp.incoming().flatten() {
            let (d, hub) = (Arc::clone(&door), hub.clone());
            std::thread::spawn(move || serve_http(&d, &hub, s));
        }
    });
    Ok(running)
}

/// The person's socket: refuse another user id before reading, then one line in, one out. A test
/// endpoint's connection (Issue 944) has no user id to check: it reaches here only after its
/// client proved the endpoint file's token (Issue 968, `transport::Listener::serve`), which only
/// a reader of that 0600 file can; the key check of `handle` remains.
fn serve_socket(door: &Door, mut s: Stream) {
    if matches!(s, Stream::Unix(_)) && s.peer_uid() != Some(euid()) {
        return;
    }
    let _ = s.set_read_timeout(Some(IO_LIMIT));
    let _ = s.set_write_timeout(Some(IO_LIMIT));
    let mut buf = Vec::new();
    let read = BufReader::new(&s)
        .take(LINE_MAX as u64 + 1)
        .read_until(b'\n', &mut buf);
    let r = match read {
        Err(e) => Err(usage(format!("cannot read the request: {e}"))),
        Ok(_) if buf.len() > LINE_MAX => Err(usage("the request is longer than 1 MiB")),
        Ok(_) => match serde_json::from_slice::<Value>(&buf) {
            Err(e) => Err(usage(format!("the request is not JSON: {e}"))),
            Ok(req) if req["v"] != json!(1) => Err(usage("the request's v is not 1")),
            Ok(req) => door.handle(
                req["key"].as_str(),
                req["verb"].as_str().unwrap_or_default(),
                req.get("args").cloned().unwrap_or_else(|| json!({})),
                req["idem"].as_str(),
                false,
            ),
        },
    };
    // Issue 340: the build makibad runs, so that a client of another build can say so.
    let mut answer = line(&r);
    if let Some(build) = super::exe::running_digest() {
        answer["build"] = build.into();
    }
    let _ = writeln!(s, "{answer}");
}

/// Does the connection ask for the channel path? Looks at its first bytes without taking them.
fn asks_channel(s: &TcpStream) -> bool {
    let want = format!("GET {} ", crate::channel::PATH);
    let want = want.as_bytes();
    let mut b = [0u8; 64];
    let until = Instant::now() + IO_LIMIT;
    loop {
        let n = match s.peek(&mut b) {
            Ok(0) | Err(_) => return false,
            Ok(n) => n,
        };
        if n >= want.len() || !want.starts_with(&b[..n]) {
            return b[..n].starts_with(want);
        }
        if Instant::now() > until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn respond(s: &mut TcpStream, status: &str, body: &str) {
    let kind = if body.is_empty() {
        ""
    } else {
        "Content-Type: application/json\r\n"
    };
    let _ = write!(
        s,
        "HTTP/1.1 {status}\r\n{kind}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.flush();
}

fn rpc_error(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// The agents' entrance: one HTTP request per connection, `POST /mcp` with one JSON-RPC message.
fn serve_http(door: &Door, hub: &Hub, mut s: TcpStream) {
    let _ = s.set_read_timeout(Some(IO_LIMIT));
    let _ = s.set_write_timeout(Some(IO_LIMIT));
    if asks_channel(&s) {
        hub.serve(s);
        return;
    }
    let Ok((mut buf, n)) = crate::channel::read_head(&mut s) else {
        return;
    };
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut req = httparse::Request::new(&mut headers);
    if !matches!(req.parse(&buf[..n]), Ok(httparse::Status::Complete(_))) {
        return respond(&mut s, "400 Bad Request", "");
    }
    if req.path != Some(MCP_PATH) {
        return respond(&mut s, "404 Not Found", "");
    }
    if req.method != Some("POST") {
        return respond(&mut s, "405 Method Not Allowed", "");
    }
    let header = |name: &str| {
        req.headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .and_then(|h| std::str::from_utf8(h.value).ok())
    };
    let Some(len) = header("content-length").and_then(|v| v.trim().parse::<usize>().ok()) else {
        return respond(&mut s, "411 Length Required", "");
    };
    if len > LINE_MAX {
        return respond(&mut s, "413 Content Too Large", "");
    }
    let token = header("authorization")
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_string);
    let mut body = buf.split_off(n);
    while body.len() < len {
        let mut chunk = [0u8; 8192];
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(k) => body.extend_from_slice(&chunk[..k]),
        }
    }
    body.truncate(len);
    let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
        let e = rpc_error(&Value::Null, -32700, "parse error");
        return respond(&mut s, "200 OK", &e.to_string());
    };
    let Some(id) = msg.get("id").cloned() else {
        // A notification or a response: nothing to answer.
        return respond(&mut s, "202 Accepted", "");
    };
    let answer = mcp(door, token.as_deref(), &id, &msg);
    respond(&mut s, "200 OK", &answer.to_string());
}

fn mcp(door: &Door, token: Option<&str>, id: &Value, msg: &Value) -> Value {
    let method = msg["method"].as_str().unwrap_or_default();
    let params = &msg["params"];
    let ok = |result: Value| json!({"jsonrpc": "2.0", "id": id, "result": result});
    if method == "tools/call" {
        let name = params["name"].as_str().unwrap_or_default();
        let mut args = params["arguments"].as_object().cloned().unwrap_or_default();
        let idem = args
            .remove("idem")
            .and_then(|v| v.as_str().map(str::to_string));
        let r = door.handle(token, name, Value::Object(args), idem.as_deref(), true);
        let (text, is_error) = match &r {
            Ok(v) => (v.to_string(), false),
            Err(e) => (error_json(e).to_string(), true),
        };
        return ok(json!({"content": [{"type": "text", "text": text}], "isError": is_error}));
    }
    let Some((_, role)) = door.caller(token) else {
        return rpc_error(id, -32001, "denied: no valid token");
    };
    match method {
        "initialize" => {
            let want = params["protocolVersion"].as_str().unwrap_or_default();
            let version = PROTOCOLS
                .iter()
                .find(|p| **p == want)
                .unwrap_or(&PROTOCOLS[0]);
            ok(json!({
                "protocolVersion": version,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "makiba", "version": env!("CARGO_PKG_VERSION")},
            }))
        }
        "ping" => ok(json!({})),
        "tools/list" => {
            let tools: Vec<Value> = tools_of(role).into_iter().map(tool).collect();
            ok(json!({"tools": tools}))
        }
        _ => rpc_error(id, -32601, "method not found"),
    }
}

/// A tool's definition: its name, what it does, and its arguments.
fn tool(v: Verb) -> Value {
    let text = json!({"type": "string"});
    let (description, mut props, required): (&str, Map<String, Value>, &[&str]) = match v {
        Verb::Send => (
            "Send a message to another agent. typed: type it into a worker's or the curator's terminal instead of the channel.",
            Map::from_iter([
                ("to".into(), text.clone()),
                ("text".into(), text.clone()),
                ("typed".into(), json!({"type": "boolean"})),
            ]),
            &["to", "text"],
        ),
        Verb::Report => (
            "Report on a task to the secretary: start, done or blocked, with text. A worker's done may pass note with note_topic (its lesson note) and lessons (its Lessons: line), which makibad saves, and nothing_open true (no follow-up proposed on this task and nothing left to decide or do): makibad then closes the task once it lands. A worker's blocked report may pass refused_read: the one path its sandbox or the hook worker-boundary refused to read that the task needs; makibad records it, refuses a path no read list reaches, adds by itself the build-tool place that holds it (a place of the fixed tool table) and relaunches the worker with it, and otherwise puts it to the person, whose yes alone adds it to the project's read list and relaunches the worker with it.",
            Map::from_iter([
                (
                    "state".into(),
                    json!({"type": "string", "enum": ["start", "done", "blocked"]}),
                ),
                ("task".into(), text.clone()),
                ("text".into(), text.clone()),
                ("note".into(), text.clone()),
                ("note_topic".into(), text.clone()),
                ("lessons".into(), text.clone()),
                ("nothing_open".into(), json!({"type": "boolean"})),
                ("refused_read".into(), text.clone()),
            ]),
            &["state", "task", "text"],
        ),
        Verb::Close => (
            "Close a task's run. Refused (conflict) before its done report unless abandon is true, which marks the run abandoned (give its reason). The secretary's abandon is refused (conflict) without pending: the entry the person answered yes themself whose question is \"Abandon <task_id> and close it as abandoned\" and whose why is the reason. A run whose current pull request merged, with a known limit the person accepted, closes as completed with limit (the review finding, one line), reason (one line) and pending: the entry the person answered yes whose question is \"Accept as a known limit of <task_id> and close it as completed: <limit>\" and whose why is the reason.",
            Map::from_iter([
                ("task_id".into(), text.clone()),
                ("abandon".into(), json!({"type": "boolean"})),
                ("reason".into(), text.clone()),
                ("limit".into(), text.clone()),
                ("pending".into(), json!({"type": "integer"})),
            ]),
            &["task_id"],
        ),
        Verb::Show => (
            "The full body of a message you sent or received, by its id.",
            Map::from_iter([("id".into(), json!({"type": "integer"}))]),
            &["id"],
        ),
        Verb::Pr => (
            "Record that a pull request was opened or a fix pushed, and have makibad watch the CI of that head. A new head replaces the watch of the older one. rerun: accepted, and the same as makibad's own watch of a rerun of the failed jobs, which it sees by itself; a new commit is pushed.",
            Map::from_iter([
                (
                    "state".into(),
                    json!({"type": "string", "enum": ["opened", "pushed", "rerun"]}),
                ),
                ("repo".into(), text.clone()),
                ("pr".into(), json!({"type": "integer"})),
                ("head".into(), text.clone()),
                ("task".into(), text.clone()),
            ]),
            &["state", "repo", "pr", "head", "task"],
        ),
        Verb::Push => (
            "Have makibad push a worker's branch: the run's worktree, on its branch, clean, pushed as its head to the same branch at origin, never forced. With head (the full id of the branch's test commit, the one with the Acceptance-Test trailer), that commit alone is pushed. A worker's first test commit, reported done, makibad pushes itself: no call is needed for it; so is a first head that is not a test commit when the report says makibad pushes it (its passed diff review carries to it with no blocker and no major, a test is placed first wherever one could cover the change, no hold of the task stands, nothing under skills/ or roles/ changes), and a fix head a worker reports done on an open pull request whose diff review passed with no blocker and no major, when the report says makibad pushes it. A head past the test commit is refused until a failed CI run is recorded at the test commit on a pull request of the branch, recorded by this task or by another task on the same branch of the project. Answers accepted. A new head of the run's open pull request makibad records itself, with no notice. Otherwise a notice tells you the head pushed (then record it with pr) or why it failed.",
            Map::from_iter([("task".into(), text.clone()), ("head".into(), text.clone())]),
            &["task"],
        ),
        Verb::Update => (
            "Have makibad bring a pushed worker branch up to date with its base: fetch, then merge origin/<base> into the run's worktree (a merge commit, never a rebase) and push it, never forced. Refused when the worktree has uncommitted changes, is on another branch, the branch is not at origin or moved there; a conflict is undone and its files named. Answers accepted; a notice tells you the new head or why it failed.",
            Map::from_iter([("task".into(), text.clone()), ("base".into(), text.clone())]),
            &["task", "base"],
        ),
        Verb::Inbox => (
            "Your unconfirmed messages, each in its wrapper, oldest first. Reading them confirms them.",
            Map::new(),
            &[],
        ),
        Verb::Dispatch => (
            "Dispatch a task: a queued run and its first launch. kind is code or document; project is required for code. The brief is the task text itself. issue: the Issue number the task works on, so that a range does not dispatch it again. model: the Claude Code model the task runs on; none: the Issue's line Model: opus or Model: sonnet, else the default. pattern and form, given together: the pattern and the form (check, rule, role-item or skill) of an approved skill candidate the task makes; makibad then saves the landing record when the task's pull request merges. design_first: true only when the person asked to see the task's design themselves (a trust boundary alone is no reason): makibad then refuses the task's test commit (Acceptance-Test), at the push and in the worker's commit hook, until a pending entry of the task with stop_kind design is answered yes by the person.",
            Map::from_iter([
                (
                    "kind".into(),
                    json!({"type": "string", "enum": ["code", "document"]}),
                ),
                ("task_id".into(), text.clone()),
                ("title".into(), text.clone()),
                ("brief".into(), text.clone()),
                ("project".into(), text.clone()),
                ("model".into(), text.clone()),
                ("branch".into(), text.clone()),
                ("issue".into(), json!({"type": "integer"})),
                ("design_first".into(), json!({"type": "boolean"})),
                ("pattern".into(), text.clone()),
                ("form".into(), text.clone()),
            ]),
            &["kind", "task_id", "title", "brief"],
        ),
        Verb::Status => (
            "The dispatcher's state, as the person's makiba status --json shows it.",
            Map::new(),
            &[],
        ),
        Verb::Peek => (
            "The last lines of a worker's screen, read by makibad (default 40, at most 1000).",
            Map::from_iter([
                ("task_id".into(), text.clone()),
                ("lines".into(), json!({"type": "integer"})),
            ]),
            &["task_id"],
        ),
        Verb::Pending => (
            "Keep the pending table of questions: add (task, question, and its context: background, if_yes, if_no, recommend, why), escalate or withdraw (id), list. An entry is escalated only with all five parts; recommend may say there is none, with the reason in why. add of the same open question fills in the parts given. The person is asked once: add is refused, with the entry's number, while an unanswered entry of the task asks about the same stop (a stop question makibad wrote, or your own escalated design or review-round question). stop_line (budget, tests, gate) names the stop your question is about, own says it is about none of them; a stop makibad writes later of that line takes your entry's place. For a range task's stop, add also stop_kind (design, scope, order, naming, other) and recommend_answer (yes, no or none), the recommendation as an answer. A design that edits existing tests names them in edits_tests (repository-relative paths, each also on the question's first line): the person's yes lets the merge gate pass edits of exactly those files. Set owner true only where the person has said the decision is theirs, or a rule requires it: the operator's answer to it is refused, and an add never clears the mark. A question that asks for more than 5 diff rounds or 3 design rounds of a task gives review_rounds (the rounds in all, or unlimited), named on the question's first line and in the plain question, and for design rounds review_kind design, the word design on the first line and no stop_kind design: only the person's own yes to it sets such an allowance, and that yes raises the task's allowance to the entry's number by itself. plain holds the question again in plain words, in the conversation language (question, if_yes, if_no, recommend, why, and background where the entry has one), and in language the code of the language they are written in (words in another are refused): what the person reads first; escalate needs it once a conversation language is set. count gives the answers of a period (from, to) by who decided and who entered them, and apart from them explain_asked, the person's requests for more explanation. explained (id, text, and optionally language and plain) records your explanation after the person asked for more explanation of an entry (makibad's notice says so): the entry stayed open with no answer; with plain it rewrites the plain words the entry holds, only where they were written for it, and the entry keeps its number. set_aside (id, reason) is the secretary's own: it sets aside the entry of a step auto mode refused for the secretary when nothing needs it, with a one-line reason; the entry leaves the person's list but stays listed with the reason, and the person can still answer or withdraw it. After the anomaly unasked_question (a turn of yours that ended with a question to the person and no pending entry), give add or escalate covers, the turn key the notice names; when an entry already holds that question, escalate with its id and covers links it (also an escalated or answered one) instead of making another; if no question to the person was meant, not_pending with covers and why no_question, or why no_task for a question no task can hold. shell_step records a step only the person's own shell can do, never only in the conversation: step setting (key, value, and project for a project's key) or step restart (how: down_up for makiba down && makiba up, which relaunches the workers, restart for makiba restart; after, the id of the setting or install step it must follow) or step install (version, a release like 0.6.0: the cargo install of that tag) or step setup (repo, OWNER/NAME: makiba setup OWNER/NAME; one step per project); an install or setup step may also give after, the id of any shell step it must follow; why (one line, in the conversation language) and optionally task. makibad builds the command, puts it on the person's screen, runs nothing and changes no setting; nobody answers it yes or no. makibad withdraws it and tells you when it sees it done: the setting reads the value back, or makibad started again (for down_up, after a makiba down and the makiba up that relaunched the runs), the installed makiba reads that version or a newer one, or that project's setup was applied; after an after, only once that step is done.",
            Map::from_iter(
                [
                    (
                        "action".into(),
                        json!({"type": "string", "enum": ["add", "escalate", "withdraw", "set_aside", "explained", "shell_step", "list", "count", "not_pending"]}),
                    ),
                    // Issue 2176: `shell_step`'s parts.
                    (
                        "step".into(),
                        json!({"type": "string", "enum": ["setting", "restart", "install", "setup"]}),
                    ),
                    // Issue 2217: `install`'s release and `setup`'s repository.
                    ("version".into(), text.clone()),
                    ("repo".into(), text.clone()),
                    ("key".into(), text.clone()),
                    ("value".into(), text.clone()),
                    ("project".into(), text.clone()),
                    (
                        "how".into(),
                        json!({"type": "string", "enum": ["down_up", "restart"]}),
                    ),
                    ("after".into(), json!({"type": "integer"})),
                    // Issue 2173: `explained`'s explanation and the language it is written in.
                    ("text".into(), text.clone()),
                    ("language".into(), text.clone()),
                    ("reason".into(), text.clone()),
                    ("covers".into(), text.clone()),
                    ("from".into(), text.clone()),
                    ("to".into(), text.clone()),
                    ("id".into(), json!({"type": "integer"})),
                    ("task".into(), text.clone()),
                    ("question".into(), text.clone()),
                    (
                        "stop_kind".into(),
                        json!({"type": "string", "enum": ["design", "scope", "order", "naming", "other"]}),
                    ),
                    (
                        "recommend_answer".into(),
                        json!({"type": "string", "enum": ["yes", "no", "none"]}),
                    ),
                    (
                        "stop_line".into(),
                        json!({"type": "string", "enum": ["budget", "tests", "gate", "own"]}),
                    ),
                    (
                        "edits_tests".into(),
                        json!({"type": "array", "items": {"type": "string"}}),
                    ),
                    (
                        "review_kind".into(),
                        json!({"type": "string", "enum": ["diff", "design"]}),
                    ),
                    (
                        "review_rounds".into(),
                        json!({"type": ["integer", "string"]}),
                    ),
                    ("owner".into(), json!({"type": "boolean"})),
                    ("plain".into(), plain_schema()),
                ]
                .into_iter()
                .chain(CONTEXT_PARTS.map(|p| (p.into(), text.clone()))),
            ),
            &["action"],
        ),
        Verb::Answer => (
            "Answer a pending entry yes or no. A question's answer goes to its worker (typed: typed into its terminal); a permission prompt gets one key (yes: the one-time yes, no: escape), only while the recorded prompt is still on the screen. decided_by says who decided it: person when you carry the person's answer, secretary when it is your own; it is a claim and opens nothing.",
            Map::from_iter([
                ("id".into(), json!({"type": "integer"})),
                (
                    "answer".into(),
                    json!({"type": "string", "enum": ["yes", "no"]}),
                ),
                ("note".into(), text.clone()),
                ("typed".into(), json!({"type": "boolean"})),
                (
                    "decided_by".into(),
                    json!({"type": "string", "enum": DECIDERS}),
                ),
            ]),
            &["id", "answer", "decided_by"],
        ),
        Verb::Renew => (
            "Ask to be replaced by a fresh secretary that resumes from the handover text. Wired in M6-5: refused until then.",
            Map::from_iter([("handover".into(), text.clone())]),
            &["handover"],
        ),
        Verb::Handover => (
            "Store a handover without being replaced: what was decided by word and the judgments in progress, for the secretary that makiba up launches next. Not empty, at most 32 KiB; refused while a renewal is under way. Call it when the person says the organization goes down.",
            Map::from_iter([("handover".into(), text.clone())]),
            &["handover"],
        ),
        Verb::Note => (
            "Save a raw note for the curator: makibad writes it to <knowledge>/raw/<date>-<topic>[-n].md with the line Task: <task> first, then the line Issue: <owner/name>#<n> when the run has an Issue on a GitHub project. topic is English kebab-case; text must have the four headings ## Facts, ## Judgment, ## Grounds, ## Where it applies. Returns the file.",
            Map::from_iter([
                ("task".into(), text.clone()),
                ("topic".into(), text.clone()),
                ("text".into(), text.clone()),
            ]),
            &["task", "topic", "text"],
        ),
        Verb::Project => (
            "Register a project and have makibad clone its GitHub repository, or fetch it and fast-forward its default branch when the clone exists (slug and repo). repo is OWNER/NAME only. Answers accepted; a notice says when it is done or why it failed. Dispatch into the project after that notice. With prepare true instead: have makibad read the repository, of any owner, and put up a proposal for the person to approve on the screen; slug is then optional (a name the person chose). It sets, copies and registers nothing, and only the person approves it; a notice says when it is ready or why it failed. Use it whenever the person asks to set up or prepare a repository.",
            Map::from_iter([
                ("slug".into(), text.clone()),
                ("repo".into(), text.clone()),
                ("prepare".into(), json!({"type": "boolean"})),
            ]),
            &["repo"],
        ),
        Verb::Candidate => (
            "Record the person's decision on a skill candidate: makibad writes status (approved, rejected, deferred, or merged-into-<skill> for into-<skill>), decided (today) and reason into the open entry of pattern (pending or deferred) in <knowledge>/skill-candidates.md, changing nothing else. deferred holds a pending entry; it is decided later with one of the other three. reason is one line. An unknown pattern is not_found; a pattern with no open entry, or a deferred entry deferred again, is conflict.",
            Map::from_iter([
                ("pattern".into(), text.clone()),
                ("decision".into(), text.clone()),
                ("reason".into(), text.clone()),
            ]),
            &["pattern", "decision", "reason"],
        ),
        Verb::Goal => (
            "Read, check or place a project's goal ledger (docs/goals.md). action show: the placed text, its clauses, who placed it and when, or unset, or the reason it cannot be read. action check: validate a draft in text with the ledger's own validator, writing nothing. action place: validate text, and only a valid one is written to the ledger folder (the previous ledger is kept beside it as <repo>.md.prev, one generation), then read back; an invalid draft is usage and nothing is written. repo is OWNER/NAME. Place only on the person's word.",
            Map::from_iter([
                (
                    "action".into(),
                    json!({"type": "string", "enum": ["show", "check", "place"]}),
                ),
                ("repo".into(), text.clone()),
                ("text".into(), text.clone()),
            ]),
            &["action", "repo"],
        ),
        Verb::Range => (
            "Ranges of work the person approves once; makibad then dispatches each range's next Issue itself when a slot frees. propose (project, issues and/or takes, at_once, budget_tasks, brief_head, replaces; budget_hours: hours from approval after which nothing new goes in; budget_fixes: fixes pushed to a task's pull request after its first head before it is a stop, default 3 (a head that is a merge commit of the base onto the head recorded before is no fix, also one that resolved a conflict); follow_ups: inside (default: an Issue created after the approval with a line Follow-up of #<n> naming an Issue of the range is in it, unless a line Needs host: names a host the project does not list or a line Stop line: names one) or ask; design_ahead: true lets a candidate whose open dependencies are range tasks with a pull request go in for its design only, parked until they land; design_first: true only when the person asked to see the designs themselves (a trust boundary alone is no reason): each task's test commit is refused, at the push and in the worker's commit hook, until a pending entry of the task with stop_kind design is answered yes by the person; model: the Claude Code model every task of the range runs on, a plain name such as sonnet, none for Claude Code's default, unless the Issue has a line Model: opus or Model: sonnet; lane: triage, the person's alone, makes a triage lane: at_once 1, beside the project's range, one worker on top of max_concurrent_workers, taking only Issues whose Goal clause names a clause of the project's goal ledger, in the ledger's order; issues and takes may be empty and only narrow it): a draft, read by makibad. pause, end (id), skip (id, issue, reason). words (project, words: a list of at most 100 of issue, for_title, title, summary) keeps, in makiba only, a title (one line, at most 120 characters) and a summary (at most 3 lines, 400 characters) of an Issue in the person's conversation language, shown to the person in place of its title on GitHub, which is for_title; a title changed since is shown as it is on GitHub. Its answer's missing lists the candidates (issue, title) that still have none for that title: pass that title as for_title; an empty words only asks. Refused as a conflict when the project's Issues are in the conversation language already. approve and resume are the person's alone (approve: id, read and approval_mode, the read and the merge approval mode shown; one that is no longer the newest read or the project's mode is stale). makibad pauses a range itself after two failed launches or two refused pull requests in a row, and writes the stops of the gate and the budgets as pending entries for the person.",
            Map::from_iter([
                (
                    "action".into(),
                    json!({"type": "string", "enum": ["propose", "approve", "pause", "resume", "end", "skip", "words"]}),
                ),
                ("id".into(), json!({"type": "integer"})),
                ("project".into(), text.clone()),
                (
                    "issues".into(),
                    json!({"type": "array", "items": {"type": "integer"}}),
                ),
                ("takes".into(), text.clone()),
                ("at_once".into(), json!({"type": "integer"})),
                ("budget_tasks".into(), json!({"type": "integer"})),
                ("budget_hours".into(), json!({"type": "number"})),
                ("budget_fixes".into(), json!({"type": "integer"})),
                (
                    "follow_ups".into(),
                    json!({"type": "string", "enum": ["inside", "ask"]}),
                ),
                ("design_ahead".into(), json!({"type": "boolean"})),
                ("design_first".into(), json!({"type": "boolean"})),
                ("model".into(), text.clone()),
                ("lane".into(), json!({"type": "string", "enum": ["triage"]})),
                ("brief_head".into(), text.clone()),
                ("replaces".into(), json!({"type": "integer"})),
                ("issue".into(), json!({"type": "integer"})),
                ("reason".into(), text.clone()),
                (
                    "words".into(),
                    json!({"type": "array", "items": {"type": "object", "properties": {
                        "issue": {"type": "integer"}, "for_title": {"type": "string"},
                        "title": {"type": "string"}, "summary": {"type": "string"}},
                        "required": ["issue", "for_title", "title", "summary"]}}),
                ),
                ("read".into(), json!({"type": "integer"})),
                (
                    "approval_mode".into(),
                    json!({"type": "string", "enum": ["human", "acceptance"]}),
                ),
            ]),
            &["action"],
        ),
        Verb::Review => (
            "A worker: have a second reader review your task, with kind design (the design as note) before code, again with the whole fixed design after a Blocker or Major, and with kind diff after your last commit, before report done; a note with kind diff is put to the reader as your question (at most 32 KiB) and the answer addresses it. makibad runs the reader (another model's program when usable, else the same model in a fresh session) on your committed head and answers with verdict (passed, not-established, or unavailable: the reader's model could not be reached after its retries, and that round is not counted), reader, round, allowed, findings (blocker, major, minor) and text. Rounds are capped: design 3, diff 3; over the cap it is refused with REVIEW_ROUND_DENIED, except that a diff round on a committed head no diff round has read is run once, while the task has had fewer than 5 diff rounds. No task has more than 3 design rounds or 5 diff rounds without the person's yes, except one extra design round makibad runs itself when round 3 left no Blocker, the note states a fix for each Major left under `Fixes:` (one `- ` line each), and its `Files:` touch no trust boundary and no existing test. A worker may name its task in task; when given, task must be the worker's own task, and another task is refused. The secretary: set a task's diff or design allowance with task, kind (diff when absent), allowed (a number or unlimited) and reason. A diff allowance above 5, a design allowance above 3, or unlimited, is refused unless pending names a pending entry of the task that the person themself answered yes, whose review_rounds covers it and whose review_kind is that kind (none is diff). The person's own yes to such an entry already raises the allowance to its review_rounds by itself.",
            Map::from_iter([
                (
                    "kind".into(),
                    json!({"type": "string", "enum": ["diff", "design"]}),
                ),
                ("note".into(), text.clone()),
                ("task".into(), text.clone()),
                ("allowed".into(), json!({"type": ["integer", "string"]})),
                ("reason".into(), text.clone()),
                ("pending".into(), json!({"type": "integer"})),
            ]),
            &[],
        ),
        Verb::Suite => (
            "A worker: ask makibad for the full-suite grant before you run the project's full suite (state ask, your task). One run holds it at a time: granted true, run the suite; granted false names the holder and queues you, with your place, so do not run the suite and do not ask again: makibad gives you the grant when it is your turn and sends you a notice \"the full-suite grant is yours\"; meanwhile go on with other work or end the turn with a report, and your place is kept until a release (state release) or the run's close. The grant ends at your next done or blocked report, at a release, or at the run's close; a suite still running in your worktree holds it until it ends. The hook full-suite refuses a full suite without it. The secretary or the person: release a stuck holder's grant with state release, task and reason.",
            Map::from_iter([
                (
                    "state".into(),
                    json!({"type": "string", "enum": ["ask", "release"]}),
                ),
                ("task".into(), text.clone()),
                ("reason".into(), text.clone()),
            ]),
            &["state", "task"],
        ),
        Verb::Transfer => (
            "The secretary: ask the person to let makibad copy a file you prepared into one task's kept folder, instead of widening any read list. file is a path under your folder (relative to it, or absolute); makibad opens it without following a link, refuses one that is not a regular file of at most 16 MiB, holds a copy of its bytes as they are now and puts one pending entry to the person (a belt stop for a task of a range); only the person answers it, never typed. On the person's yes makibad copies those bytes to .makiba-keep/transferred/<name> in the task's worktree, tells the worker and wakes it if parked; a no or a withdrawal removes the held copy. A request for a name that already waits answers that entry again.",
            Map::from_iter([
                ("task".into(), text.clone()),
                ("file".into(), text.clone()),
                ("reason".into(), text.clone()),
            ]),
            &["task", "file", "reason"],
        ),
        Verb::Admit => (
            "The secretary: ask the person to let the push send the files it refused for one task because no file tool of the run wrote them (an image, a build output the project keeps), instead of the worker rebuilding its commits. Call it when the push's notice names refused files and the worker says they are meant to be kept; reason says what they are and how they were made, for the person. makibad puts the files of the task's newest such refusal (path, size, blob id, first commit) to the person as one pending entry (a belt stop for a task of a range); only the person answers it, never typed. On the person's yes the push lets exactly those bytes through for the task, at any path, and makibad tells the worker to report done again; a changed byte is refused again. A no or a withdrawal records nothing. Refused when no push of the task was refused for such content, or for more than 200 files; an entry of the task that still waits is answered again.",
            Map::from_iter([
                ("task".into(), text.clone()),
                ("reason".into(), text.clone()),
            ]),
            &["task", "reason"],
        ),
        Verb::Merge => (
            "Ask makibad to merge a pull request: action request with repo (owner/name), pr, head (the full 40-character head of the CI notice) and method (squash, merge or rebase; default squash). makibad runs the acceptance gate at that head; refused: the verdict, nothing runs. Allowed under merge_approval_mode acceptance with no warning: accepted with the attempt's number, and makibad itself lands the pull request bound to that head (or adds it to the merge queue where the branch requires one); a notice says merged, enqueued, refused by GitHub or not known. Under merge_approval_mode human, or when the gate warns, the answer is pending with a pending_id: tell the person the pull request, the warnings and that they approve it in their shell with makiba merge approve <id>; only their key lets it land, a word in the conversation does not, and answer cannot. A new head, a replacement pull request or a landing withdraws the entry. The person's approval of a landing carries to a later head when every commit since is a merge of the base and the branch's own diff to the base is the same patch, by the same method, with no warning they were not shown and no hold for their answer: the answer is then accepted with approval_carried naming the approved head and entry, and no entry is made. A head whose only failed check is acceptance, failed by construction, gives a pending entry too, whose approval the person signs; makibad then posts the signed comment and reruns the failed jobs itself, and the next request at that head and method, once CI passed there, lands on that approval. makibad itself asks for such a head, at once, when its CI failed in acceptance alone and every acceptance-check line of that job's log is approvable (not when one says not approvable, another check failed or a hold stands): do not call merge for it, and its notice gives the answer. action withdraw with id (and an optional reason) withdraws a pending merge. Refused (conflict) for a pull request makibad does not follow, or one with an act awaiting its landing. Refused (conflict), nothing judged, at a head whose newest queue readiness is not ready (no can-be-queued notice), but for: a head makibad cannot judge (readiness unknown), with your finding by the readiness rule as found_ready; the request for a head with no checks (its CI watch ended no_checks:); and a head makibad itself asked for by construction. Such a refusal does not count as the head's request, so makibad asks once the head is told ready; the person's own request is not refused for this. action order records a merge order the person decided: repo, pr (the pull request that waits), exactly one of after_pr or after_issue (what must land first, in the same repository) and reason (the person's decision); the gate then refuses that pull request under either mode until the other has landed. The same order again is the first one; no action lifts it. A head makibad told you can be queued and that no merge request named is asked for by makibad itself, at once (after the set time MAKIBA_AUTO_MERGE_AFTER_MS when one is set), through the same gate, and you get a notice afterwards: do not call merge on that notice, and when a pull request must wait, hold it before the head you push can be ready. makibad asks for a head once; once a merge request that names the head is recorded, yours or its own, it asks again only after a request that could not be run. When its notice says the gate allowed its request, do not call merge for that head. When a merge request at a head (yours or makibad's) ends unavailable with no pending entry, or its merge act ends not known with the pull request open, makibad asks again for that head itself, by the same method, at most 3 times, while the head is the one it told you can be queued and no hold stands, and a notice tells you when it asks no more: do not call merge for that head meanwhile. Every other outcome is yours to act on, as the same answer to your own request would be: pending, unavailable naming a pending entry (the person's, as pending is), refused, refused by GitHub, not known for a pull request that could not be read, any outcome of the person's merge approve, or a head never told ready: deal with the cause and call merge again; a head under a hold waits for the hold's end. action hold with reason and either task (the task id, also before any pull request is recorded) or repo and pr keeps that task's pull request from being merged (for example, to land another one first); the hold stays across new heads and ends only at action lift (task, or repo and pr; optional reason), a landing or the run's close. A hold until another change lands names it with at most one of after_pr or after_issue (of the same repository, as an order does; refused when it has landed already). A hold for the person's answer takes for_person true and its question: reason is the question, with background, if_yes, if_no, recommend and why (plain once a conversation language is set; stop_kind and recommend_answer for a range task; owner as pending takes it); makibad makes the task's escalated pending entry from them in the same call (pending_id in the answer), and refuses the hold without them. Only the person's yes to that entry, its withdrawal, a landing or the run's close ends such a hold; its no keeps it; lift ends only the ordinary hold beside it. A hold refuses every merge request while it stands (yours, the person's and makibad's own) and the person's merge approve, saying what ends it; a request refused for a hold does not count as the head's request, so makibad asks after the lift. A hold is refused while a merge act of makibad awaits its landing. A refusal only the person's own merge on GitHub passes (no declared test, an edited existing test outside a range, a protected path changed) at a head whose CI and review passed makes a hand-merge request for the person, which the merge closes; tell the person its link. action hand with repo, pr and reason (one line) makes one in any other case the person must merge by hand, at the newest recorded head, with a hold; action withdraw with its id withdraws it.",
            Map::from_iter([
                (
                    "action".into(),
                    json!({"type": "string", "enum": ["request", "order", "withdraw", "hold", "lift", "hand"]}),
                ),
                ("after_pr".into(), json!({"type": "integer"})),
                ("after_issue".into(), json!({"type": "integer"})),
                ("repo".into(), text.clone()),
                ("pr".into(), json!({"type": "integer"})),
                ("head".into(), text.clone()),
                (
                    "method".into(),
                    json!({"type": "string", "enum": ["squash", "merge", "rebase"]}),
                ),
                ("id".into(), json!({"type": "integer"})),
                ("task".into(), text.clone()),
                ("reason".into(), text.clone()),
                ("for_person".into(), json!({"type": "boolean"})),
                ("found_ready".into(), text.clone()),
                (
                    "stop_kind".into(),
                    json!({"type": "string", "enum": ["design", "scope", "order", "naming", "other"]}),
                ),
                (
                    "recommend_answer".into(),
                    json!({"type": "string", "enum": ["yes", "no", "none"]}),
                ),
                ("owner".into(), json!({"type": "boolean"})),
                ("plain".into(), plain_schema()),
            ]
            .into_iter()
            .chain(CONTEXT_PARTS.map(|p| (p.into(), text.clone()))),
            ),
            // Each action checks its own (request: repo, pr, head; order: repo, pr, after_pr or
            // after_issue, reason; hold and lift: task, or repo and pr; withdraw: id).
            &[],
        ),
        _ => ("Not built yet.", Map::new(), &[]),
    };
    props.insert(
        "idem".into(),
        json!({"type": "string", "description": "A token of your own: the same idem twice returns the first answer again."}),
    );
    json!({
        "name": v.as_str(),
        "description": description,
        "inputSchema": {"type": "object", "properties": props, "required": required},
    })
}

#[cfg(test)]
mod tests {
    use super::{
        CONTEXT_PARTS, Verb, curator_at_work, dispatch_issue, follow_ups, json, save_note, tool,
    };

    /// Issue 2007, diff review round 1: an item under a follow-ups heading is one also when the
    /// list is indented or uses `+`; one indented further than the list's items is a detail.
    #[test]
    fn a_follow_up_list_is_read_however_it_is_indented() {
        for text in [
            "Follow-ups:\n  - widen the check",
            "- Follow-ups:\n    - widen the check",
            "Follow-ups:\n+ widen the check",
            "Follow-ups:\n    - now: one thing\n  - widen the check",
        ] {
            let found = follow_ups(text);
            assert!(found.any && found.unmarked.is_some(), "{text}");
        }
        for text in [
            "Follow-ups:\n  - now: one thing\n    - seen in this run\n  - backlog: another",
            "Follow-ups:\n+ now: one thing\n  continued here",
        ] {
            let found = follow_ups(text);
            assert!(found.any && found.unmarked.is_none(), "{text}");
        }
    }

    /// Issue 2007, diff review round 2: a follow-up quoted in a code block is none, whatever the
    /// block's fence; a fence that never closes hides nothing.
    #[test]
    fn a_follow_up_in_a_code_block_is_not_read() {
        for text in [
            "```\nFollow-up: quoted\n```",
            "~~~\nFollow-up: quoted\n~~~",
            "````md\n```\nFollow-up: quoted\n```\n````",
            "~~~\n```\nFollow-up: quoted\n~~~",
        ] {
            assert!(!follow_ups(text).any, "{text}");
        }
        for text in [
            "```\nFollow-up: never closed",
            "````\n```\nFollow-up: the fence is longer than the line after it",
            "~~~\nquoted\n~~~\nFollow-up: after the block",
            "```a``` is the fence\nFollow-up: not in a block\n```\n```",
        ] {
            assert!(follow_ups(text).unmarked.is_some(), "{text}");
        }
    }

    /// Issue 2007, diff review round 3: a follow-ups heading with no list under it is not passed
    /// over when it says more than its label, or has prose under it.
    #[test]
    fn a_follow_up_heading_without_a_list_is_not_passed_over() {
        for text in [
            "Follow-up: investigate the failing cases:",
            "Follow-up: investigate the failing cases:\n\nThe two that time out.",
            "Follow-up: check it:\n## Known limits",
            "Follow-up: check it:\nFollow-ups: none",
            "Follow-ups:\nwiden the check",
            "Follow-ups:\n  widen the check",
            "## Follow-ups\n\nThe door should also check it.",
        ] {
            assert!(follow_ups(text).unmarked.is_some(), "{text}");
        }
        for text in [
            "Follow-ups:",
            "## Follow-ups\n\n## Known limits\n\nThe check is of the text alone.",
            "## Follow-ups\n\nNone.",
            "Follow-ups:\n(none)",
            "Follow-ups for later:\nnone",
        ] {
            assert!(!follow_ups(text).any, "{text}");
        }
    }

    /// Issue 2007, diff review round 4: a line that repeats the label does not end the list it
    /// stands in, and an item of a list is an item whatever it starts and ends with.
    #[test]
    fn a_labelled_item_does_not_end_the_list_it_stands_in() {
        for text in [
            "Follow-ups:\n- Follow-up (now): fix A\n- fix B",
            "Follow-ups:\n- Follow-ups: none\n- fix B",
            "Follow-ups:\nFollow-up (now): fix A\n- fix B",
            "Follow-ups:\n- Follow-up: investigate the cases:\n- now: fix B",
        ] {
            assert!(follow_ups(text).unmarked.is_some(), "{text}");
        }
        let marked = follow_ups("Follow-ups:\n- Follow-up (now): fix A\n- backlog: fix B");
        assert!(marked.any && marked.unmarked.is_none());
    }

    /// Issue 2007, diff review round 6: only the word `none` alone says there is none; a sentence
    /// that starts with it proposes what it says.
    #[test]
    fn a_sentence_that_starts_with_none_is_a_follow_up() {
        for text in [
            "Follow-up: none of the timeout paths are covered; add regression tests.",
            "Follow-ups: none, except the timeout path",
            "Follow-ups:\nnone of the paths are covered",
            "Follow-ups:\n- none of the paths are covered",
        ] {
            assert!(follow_ups(text).unmarked.is_some(), "{text}");
        }
        for text in [
            "Follow-ups: none",
            "**Follow-ups:** None.",
            "Follow-ups:\n- none",
        ] {
            assert!(!follow_ups(text).any, "{text}");
        }
    }

    /// Issue 1977: a longer fence is read as a fence, a tilde fence hides its lines, and the column
    /// of an indented line counts its indentation.
    #[test]
    fn json_blocks_follow_markdown_fences() {
        use super::json_block_refusal as refusal;
        let role = crate::spec::Role::Secretary;
        let bad = refusal(role, "w-t", "````json\n{\"a\": 1,}\n````").unwrap();
        assert!(bad.message.contains("at line 2 column"), "{}", bad.message);
        assert!(refusal(role, "w-t", "~~~sh\n{ echo \"a\"; }\n~~~").is_none());
        assert!(refusal(role, "w-t", "````sh\n```json\n{\n````").is_none());
        let e = refusal(role, "w-t", "x\n  {\"a\": 1,}").unwrap();
        assert!(e.message.contains("at line 2 column 11"), "{}", e.message);
    }

    /// Issue 527: a path wrapped in underscore emphasis or strike marks is still found; a
    /// committed file with underscores in its name, and a file still to be made, are not named.
    #[test]
    fn a_design_note_path_is_found_through_markdown_marks() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path();
        std::fs::create_dir_all(top.join("docs/design")).unwrap();
        std::fs::write(top.join("docs/design/plan.md"), "x").unwrap();
        std::fs::write(top.join("_kept_.md"), "x").unwrap();
        let recorded: std::collections::BTreeSet<String> = ["_kept_.md".to_string()].into();
        for note in [
            "see _docs/design/plan.md_ for the rest",
            "see __docs/design/plan.md__.",
            "see ~~docs/design/plan.md~~ now",
        ] {
            assert_eq!(
                super::unseen_path(note, top, &recorded).as_deref(),
                Some("docs/design/plan.md"),
                "{note}"
            );
        }
        assert_eq!(
            super::unseen_path("change _kept_.md and add docs/new_file.md", top, &recorded),
            None
        );
        // A code span with a space, and an extensionless file at the top, are named; an
        // untracked folder's bare name is prose.
        std::fs::write(top.join("docs/design plan.md"), "x").unwrap();
        std::fs::write(top.join("DESIGN"), "x").unwrap();
        std::fs::create_dir_all(top.join("target/debug")).unwrap();
        assert_eq!(
            super::unseen_path("read `docs/design plan.md` first", top, &recorded).as_deref(),
            Some("docs/design plan.md")
        );
        assert_eq!(
            super::unseen_path("Read DESIGN for the complete design", top, &recorded).as_deref(),
            Some("DESIGN")
        );
        assert_eq!(
            super::unseen_path("the build target and the docs folder", top, &recorded),
            None
        );
    }

    /// Issue 317: the project becomes a path in the read, so a dispatch that `dispatch` would
    /// refuse for its project or kind reads nothing, neither git nor GitHub.
    #[test]
    fn only_a_dispatch_with_a_valid_project_and_kind_reads_its_issue() {
        let a = |kind: &str, project: Option<&str>| {
            let mut v = json!({"kind": kind, "issue": 7});
            if let Some(p) = project {
                v["project"] = json!(p);
            }
            dispatch_issue(&v)
        };
        assert_eq!(a("code", Some("p")), Some(7));
        assert_eq!(a("document", None), Some(7));
        for p in ["../x", "/abs", ".hidden", "-x", "a/b"] {
            assert_eq!(a("code", Some(p)), None, "{p}");
        }
        assert_eq!(a("other", Some("p")), None);
        assert_eq!(
            dispatch_issue(&json!({"kind": "code", "project": "p", "issue": 0})),
            None
        );
    }

    #[test]
    fn a_curator_key_not_revoked_means_the_curator_is_at_work() {
        let dir = tempfile::tempdir().unwrap();
        let w = crate::db::writer::StateWriter::open(&dir.path().join("state.db")).unwrap();
        assert!(!curator_at_work(&w).unwrap());
        w.conn()
            .execute(
                "INSERT INTO agents (agent_id, role, key_sha256) VALUES ('curator', 'curator', 'k')",
                [],
            )
            .unwrap();
        assert!(curator_at_work(&w).unwrap());
        w.conn()
            .execute("UPDATE agents SET revoked_at = 'now'", [])
            .unwrap();
        assert!(!curator_at_work(&w).unwrap());
    }

    #[test]
    fn a_note_takes_the_first_name_free_in_raw_and_in_the_archive() {
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("raw");
        std::fs::create_dir_all(raw.join("archive")).unwrap();
        std::fs::write(raw.join("archive/d-t.md"), "old").unwrap();
        std::fs::write(raw.join("d-t-2.md"), "kept").unwrap();
        assert_eq!(save_note(&raw, "d-t", "new\n").unwrap(), "d-t-3.md");
        assert_eq!(
            std::fs::read_to_string(raw.join("d-t-2.md")).unwrap(),
            "kept"
        );
        assert_eq!(
            std::fs::read_to_string(raw.join("d-t-3.md")).unwrap(),
            "new\n"
        );
        // The staging file is gone.
        let names: Vec<_> = std::fs::read_dir(&raw)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(names.iter().all(|n| !n.starts_with('.')), "{names:?}");
    }

    /// A design-only run's `report done` is refused while it waits, whoever reports it (Issue
    /// 284): a curator's or the person's done would let `close` end it before its dependency
    /// lands.
    #[test]
    fn a_design_only_runs_done_is_refused_for_every_role_while_it_waits() {
        use crate::db::writer::{NewEvent, RunUpsert};
        use crate::spec::{ErrorKind, Role};
        let dir = tempfile::tempdir().unwrap();
        let w = crate::db::writer::StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "r1-2",
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.append_event(&NewEvent {
            kind: "belt_dispatched",
            actor: Some("makibad"),
            payload: Some(&json!({"range_id": 1, "issue": 2, "task_id": "r1-2",
                                  "design_only": true, "waits_for": [1],
                                  "waits_tasks": ["r1-1"]})),
            run_task_id: Some("r1-2"),
            ..Default::default()
        })
        .unwrap();
        let done = json!({"state": "done", "task": "r1-2", "text": "Done."});
        for (actor, role) in [
            ("curator", Role::Curator),
            ("person", Role::Person),
            ("w-r1-2", Role::Worker),
        ] {
            let e = super::report(&w, actor, role, &done)
                .expect_err("a done report of a design-only run waiting for #1");
            assert_eq!(e.kind, ErrorKind::Conflict, "{actor}: {e:?}");
        }
        let reports: i64 = w
            .conn()
            .query_row(
                "SELECT count(*) FROM messages WHERE kind = 'report_done'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(reports, 0);
    }

    /// The `pending` tool offers the five context parts as optional text (Issue 255).
    #[test]
    fn the_pending_tool_takes_the_context_parts() {
        let t = tool(Verb::Pending);
        for part in CONTEXT_PARTS {
            assert_eq!(
                t["inputSchema"]["properties"][part],
                json!({"type": "string"}),
                "{t}"
            );
            assert!(
                !t["inputSchema"]["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(part)),
                "{t}"
            );
        }
    }
}

#[cfg(test)]
mod private_brief_tests {
    use super::{json, private_brief};
    use crate::db::writer::StateWriter;
    use crate::hooks::private_strings::{self, Kind, Known};

    /// Issue 2049: a dispatch may name its own project's repository, and no other listed one. A
    /// refused caller's record (no run) leaves out either.
    #[test]
    fn a_brief_may_name_the_dispatched_projects_own_repository_only() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.ensure_project("p", None, Some("https://github.com/stand-in/repo-one"))
            .unwrap();
        let list = ["stand-in/repo-one", "stand-in/repo-two"].map(|name| Known {
            kind: Kind::PrivateRepo,
            value: name.into(),
        });
        private_strings::write(&dir.path().join("git-hooks"), &list).unwrap();
        for (name, run, refused) in [
            ("stand-in/repo-one", true, false),
            ("stand-in/repo-two", true, true),
            ("stand-in/repo-one", false, true),
        ] {
            let args = json!({"project": "p", "brief": format!("See {name}.")});
            let refusal = private_brief(&w, dir.path(), &args, run);
            assert_eq!(refusal.is_some(), refused, "{name}: {refusal:?}");
        }
    }

    /// Diff review round 1: without the file the other projects' repositories are still known.
    #[test]
    fn without_the_file_another_projects_repository_is_still_refused() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.ensure_project("q", None, Some("https://github.com/stand-in/repo-two"))
            .unwrap();
        let args = json!({"project": "p", "brief": "See stand-in/repo-two."});
        for run in [true, false] {
            let refusal = private_brief(&w, dir.path(), &args, run).expect("accepted");
            assert!(
                refusal.message.contains(Kind::PrivateRepo.words()),
                "{refusal:?}"
            );
        }
    }

    /// Diff review round 2: a brief that is not a string is recorded too, so it is read too.
    #[test]
    fn a_brief_that_is_not_a_string_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        let list = [Known {
            kind: Kind::PrivateRepo,
            value: "stand-in/repo-two".into(),
        }];
        private_strings::write(&dir.path().join("git-hooks"), &list).unwrap();
        for brief in [
            json!(["See", "stand-in/repo-two."]),
            json!({"text": ["stand-in/repo-two"]}),
            json!({"stand-in/repo-two": 1}),
        ] {
            let args = json!({"brief": brief});
            assert!(
                private_brief(&w, dir.path(), &args, true).is_some(),
                "{args}"
            );
        }
    }
}

#[cfg(test)]
mod merge_order_tests {
    use super::{ErrorKind, json, merge_order_set};

    /// Issue 338, diff review round 1: when two active projects record the order's repository, the
    /// Issue's project is not chosen silently; the order is refused and nothing is written.
    #[test]
    fn an_issue_order_whose_repository_two_projects_record_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let w = crate::db::writer::StateWriter::open(&dir.path().join("state.db")).unwrap();
        for slug in ["a", "b"] {
            w.ensure_project(slug, None, Some("https://github.com/o/r"))
                .unwrap();
        }
        let args = json!({"action": "order", "repo": "o/r", "pr": 2, "after_issue": 1,
                          "reason": "the person's condition"});
        let e = merge_order_set(&w, "secretary", crate::spec::Role::Secretary, &args, None)
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
        let n: i64 = w
            .conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'merge_order_set'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0);
        // An order after a pull request needs no project.
        let args = json!({"action": "order", "repo": "o/r", "pr": 2, "after_pr": 1,
                          "reason": "the person's condition"});
        let v =
            merge_order_set(&w, "secretary", crate::spec::Role::Secretary, &args, None).unwrap();
        assert_eq!(v["status"], json!("recorded"), "{v}");
    }

    /// Issue 338, diff review round 3: a repository the gate would refuse as malformed is refused
    /// for an order too, so no order is recorded that never matches the pull request it names.
    #[test]
    fn an_order_with_a_malformed_repository_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let w = crate::db::writer::StateWriter::open(&dir.path().join("state.db")).unwrap();
        for repo in ["o/r ", " o/r", "o/r/x", "o r/r", "o/", "/r", "o/r\n"] {
            let args = json!({"action": "order", "repo": repo, "pr": 2, "after_pr": 1,
                              "reason": "the person's condition"});
            let e = merge_order_set(&w, "secretary", crate::spec::Role::Secretary, &args, None)
                .unwrap_err();
            assert_eq!(e.kind, ErrorKind::Usage, "{repo:?}: {e:?}");
        }
        let n: i64 = w
            .conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'merge_order_set'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0);
    }
}

#[cfg(test)]
mod gate_ask_again_tests {
    use super::{GateRows, OpenPr, ReviewRows, ask_again, changed_while_gate_ran, json};
    use crate::daemon::gate::{Pin, Verdict};

    /// One change of the rows the gate read again, named.
    type Change = (&'static str, Box<dyn Fn(&mut GateRows)>);

    /// Issue 663: every change the gate's second read finds rejects the verdict and drops a
    /// carried `tests` approval, whichever rows changed.
    #[test]
    fn every_change_while_the_gate_ran_drops_a_carried_tests_approval() {
        let carried = || Verdict {
            result: "passed".into(),
            manifest_digest: Some("d1".into()),
            tests_carried: Some((5, "a".repeat(40))),
            ..Default::default()
        };
        let changes: Vec<Change> = vec![
            (
                "CI result",
                Box::new(|r| r.latest_ci = Some(("passed".into(), "b".repeat(40)))),
            ),
            (
                "pinned",
                Box::new(|r| {
                    r.pin = Some(Pin {
                        id: 1,
                        commit: "c".repeat(40),
                        paths: json!([]),
                        digest: "d2".into(),
                    })
                }),
            ),
            ("task", Box::new(|r| r.task = Some("t2".into()))),
            (
                "reviews",
                Box::new(|r| {
                    r.review = ReviewRows {
                        kind: Some("code".into()),
                        ..Default::default()
                    }
                }),
            ),
            (
                "open pull requests",
                Box::new(|r| {
                    r.others = vec![OpenPr {
                        task: "t3".into(),
                        pr: 8,
                        gen_reg: 1,
                        gen_close: 0,
                    }]
                }),
            ),
            (
                "tests stops",
                Box::new(|r| r.tests_answer = Some((5, "no".into(), "person".into(), json!({})))),
            ),
            (
                "acceptance approvals",
                Box::new(|r| r.approvals = vec![(1, json!({}))]),
            ),
            (
                "merge attempts",
                Box::new(|r| r.attempts = vec![(1, "a".repeat(40))]),
            ),
        ];
        let rows = GateRows::default();
        assert_eq!(
            changed_while_gate_ran(&rows, &GateRows::default(), &carried()),
            None
        );
        for (what, change) in changes {
            let mut now = GateRows::default();
            change(&mut now);
            let mut v = carried();
            let why = changed_while_gate_ran(&rows, &now, &v)
                .unwrap_or_else(|| panic!("a change of the {what} is not seen"));
            ask_again(&mut v, why);
            assert_eq!(v.result, "rejected", "{what}");
            assert_eq!(v.reason, why, "{what}");
            assert_eq!(v.tests_carried, None, "{what}: the carried approval stays");
        }
    }
}

#[cfg(test)]
mod ask_again_owner_lift_tests {
    use super::{GateRows, ask_again, changed_while_gate_ran};
    use crate::daemon::gate::Verdict;

    /// Issue 778 (Issue 730): an owner's-lift refusal whose rows changed while the gate ran is
    /// asked again, and the new refusal is not the owner's lift: `ask_again` clears `owner_lift`,
    /// so the door does not record it on the `acceptance_gate` row the belt reads.
    #[test]
    fn asking_again_clears_the_owners_lift() {
        let mut v = Verdict {
            result: "rejected".into(),
            reason: "a path under .github/ differs between the base and head: the owner's lift"
                .into(),
            owner_lift: true,
            ..Default::default()
        };
        let rows = GateRows::default();
        let now = GateRows {
            latest_ci: Some(("passed".into(), "b".repeat(40))),
            ..Default::default()
        };
        let why = changed_while_gate_ran(&rows, &now, &v).expect("a change of the CI result");
        ask_again(&mut v, why);
        assert_eq!(v.result, "rejected");
        assert_eq!(v.reason, why);
        assert!(!v.owner_lift, "the owner's lift stays after ask_again");
    }
}

#[cfg(test)]
mod setup_registration {
    use super::{json, setup_blocked};

    /// Issue 1580: one repository may be held by two slugs, registered in either order.
    #[test]
    fn a_kept_read_of_either_slug_of_one_repository_is_not_blocked() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE events (id INTEGER PRIMARY KEY, kind TEXT, payload_json TEXT);
             CREATE TABLE commands (verb TEXT, status TEXT, args_json TEXT);
             CREATE TABLE projects (slug TEXT, origin_url TEXT, status TEXT);
             INSERT INTO events (kind, payload_json) VALUES
               ('config_set', '{\"project\":\"\",\"key\":\"allowed_repo_owners\",\"value\":\"acme\"}');
             INSERT INTO projects VALUES
               ('zed', 'https://github.com/acme/shop.git', 'active'),
               ('abc', 'https://github.com/acme/shop.git', 'active');",
        )
        .unwrap();
        let blocked = |repo: &str, slug: &str, register: bool| {
            let record = json!({"repo": repo, "slug": slug, "register": register,
                                "add_owner": false, "hosts": []});
            setup_blocked(&conn, &record).unwrap()
        };
        assert_eq!(blocked("acme/shop", "abc", false), None);
        assert_eq!(blocked("acme/shop", "zed", false), None);
        assert_eq!(blocked("acme/shop", "other", false), Some("changed"));
        assert_eq!(blocked("acme/shop", "new", true), Some("changed"));
        assert_eq!(blocked("acme/tool", "abc", true), Some("changed"));
        assert_eq!(blocked("acme/tool", "tool", true), None);
        // A project being fetched takes no approval, registered already or not.
        conn.execute_batch(
            "INSERT INTO commands VALUES ('project', 'accepted', '{\"slug\":\"abc\"}'),
                                         ('project', 'accepted', '{\"slug\":\"tool\"}');",
        )
        .unwrap();
        assert_eq!(blocked("acme/shop", "abc", false), Some("fetching"));
        assert_eq!(blocked("acme/tool", "tool", true), Some("fetching"));
        assert_eq!(blocked("acme/shop", "zed", false), None);
    }
}

#[cfg(test)]
mod setup_apply {
    use super::{json, setup_verb};
    use crate::db::writer::StateWriter;

    /// Issue 1537 with 1580: what `setup` told about CI is kept with the read, and the `project`
    /// command its apply records carries it.
    #[test]
    fn the_project_command_of_an_applied_read_carries_ci_reported() {
        for told in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
            let proposal = json!({"action": "propose", "repo": "acme/shop", "slug": "shop",
                "register": true, "ci_reported": told, "add_owner": true, "owners_read": "",
                "hosts_read": "", "hosts": [], "notes": []});
            let read = setup_verb(&w, "person", &proposal).unwrap()["read"].clone();
            let apply = json!({"action": "apply", "repo": "acme/shop", "read": read});
            setup_verb(&w, "person", &apply).unwrap();
            let kept: String = w
                .conn()
                .query_row(
                    "SELECT args_json FROM commands WHERE verb = 'project'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let kept: serde_json::Value = serde_json::from_str(&kept).unwrap();
            assert_eq!(kept["ci_reported"], json!(told), "{kept}");
        }
    }
}
