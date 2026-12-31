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
use crate::db::writer::{NewEvent, RunUpsert, StateWriter, write_event};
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

// The families of verbs, one file each under door/. Their code names the daemon's other modules
// as `super::<module>`, as it did in this file: the `use super::{..}` below gives them those names.
mod config_verb;
mod dispatch_verb;
mod entrances;
mod gate_ledger;
mod issue_verb;
mod job_log_verb;
mod messages;
mod notes;
mod prompt_answer;
mod pull_request;
mod pull_verb;
mod questions;
mod reports;
mod request_verb;
mod review_rounds;
mod run_verbs;
mod setup_proposal;
mod suite_grant;
mod tools;

use super::{
    admit, ahead, approved_steps, auto_merge, auto_refused, belt, call, curator, delivery,
    design_approval, dispatch, exe, gate, gh, issue_authors, language, main_checks, park,
    person_key, prepare, project, prompts, prwatch, push, push_gate, read_extend, request_start,
    required_checks, review, run_repo, secretary, settings, setup, suite, transfer, triage,
};
use config_verb::*;
pub(crate) use dispatch_verb::*;
pub use entrances::*;
pub(crate) use gate_ledger::*;
pub(crate) use messages::*;
pub(super) use notes::*;
pub use prompt_answer::*;
pub(super) use pull_request::*;
pub use questions::*;
use reports::*;
pub(crate) use request_verb::requests_listed;
pub(super) use request_verb::{any_request, requests_known};
pub use review_rounds::Rounds;
use review_rounds::*;
pub(crate) use review_rounds::{lost_ended_round, newest_round_lost};
use run_verbs::*;
pub use setup_proposal::*;
pub(super) use suite_grant::*;
use tools::*;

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

/// Make a key for an agent and store only its hash. The key goes into the launch's door file
/// (`agents::door_config_path`), never into an argument or the environment.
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
/// files leave the run, alike. Issue 2402: a push gate's entry (`push_gate`), whose yes lets a head
/// leave under the person's name, alike. Issue 2479: a local proof's entry (`local_proof`), alike.
/// Issue 2908: a direct start's entry (`request_start`), whose yes lets the work start, alike.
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
    } else if super::push_gate::is_entry(w.conn(), id)? {
        "whether makibad pushes a head under the person's name"
    } else if super::push_gate::is_proof_entry(w.conn(), id)? {
        // Issue 2479: whose yes lets the rest of a branch go after an unproven test commit.
        "whether a task goes on without the test-first proof"
    } else if super::request_start::is_entry(w.conn(), id)? {
        "whether work that came from a request, or may have, starts"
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
            |r| r.try_into(),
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
        .and_then(|mut q| q.query_map([step::BY], |r| r.try_into())?.collect())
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

/// `rebuild` (Issue 2312), the secretary's: `rebuild::ask`, in the door's transaction.
fn rebuild(w: &StateWriter, args: &Value) -> Response {
    let task = str_arg(args, "task")?;
    let reason = str_arg(args, "reason")?;
    if reason.trim().is_empty() {
        return Err(usage(
            "the reason is not empty: the worker and the person read it",
        ));
    }
    let keep: Vec<String> = match args.get("keep") {
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| {
                v.as_str()
                    .map(String::from)
                    .ok_or_else(|| usage("keep lists paths, each a string"))
            })
            .collect::<std::result::Result<_, _>>()?,
        _ => return Err(usage("keep is a list of paths (it may be empty)")),
    };
    match super::rebuild::ask(w, task, &keep, reason).map_err(internal)? {
        Ok(v) => Ok(v),
        Err(why) => Err(refuse(
            ErrorKind::Conflict,
            format!("the rebuild is refused: {why}; nothing was asked"),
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
            |r| r.try_into(),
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
          ORDER BY {NEWEST_ANSWER_FIRST} LIMIT 1)"
    )
}

/// The order of the answered entries `p` that `newest_answered_sql` describes, as SQL.
const NEWEST_ANSWER_FIRST: &str = "(SELECT max(c.id) FROM commands c
                     WHERE c.status IN ('accepted', 'done') AND c.verb = 'answer'
                       AND json_extract(c.args_json, '$.id') = p.id) DESC NULLS FIRST,
                   p.id DESC";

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

/// Issue 2496: why `actor` may not answer the entry `args` names, makibad's question to start an
/// Issue outside a range's spent budget (key `budget_waits:`), or `None`. Only the person's own
/// answer counts, and none is taken once the range has ended: a yes could start nothing.
fn budget_waits_answer_refusal(
    w: &StateWriter,
    v: Verb,
    actor: &str,
    args: &Value,
) -> rusqlite::Result<Option<String>> {
    if v != Verb::Answer {
        return Ok(None);
    }
    let Some(id) = args["id"].as_i64() else {
        return Ok(None);
    };
    let range: Option<(i64, bool)> = w
        .conn()
        .query_row(
            "SELECT g.id, g.status = 'ended' FROM pending p
             JOIN ranges g ON g.id = json_extract(p.context_json, '$.range_id')
             WHERE p.id = ?1 AND json_valid(p.context_json)
               AND json_extract(p.context_json, '$.by') = 'makibad'
               AND json_extract(p.context_json, '$.stop_line') = 'budget'
               AND json_extract(p.context_json, '$.key') LIKE 'budget_waits:%'",
            [id],
            |r| r.try_into(),
        )
        .optional()?;
    Ok(match range {
        None => None,
        Some((range, true)) => Some(format!(
            "pending entry {id} asks to start an Issue in range {range}, which has ended: a yes could start nothing"
        )),
        Some((range, false)) if actor != crate::spec::AGENT_PERSON => Some(format!(
            "pending entry {id} asks to start an Issue outside the budget of range {range}: only the person answers it"
        )),
        Some(_) => None,
    })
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
            |r| r.try_into(),
        )
        .optional()?;
    let Some((hold, task)) = row else {
        return Ok(());
    };
    write_event(
        w,
        "merge_hold_lifted",
        actor,
        Some(&task),
        &json!({"task_id": task, "hold": hold, "pending_id": id,
                "reason": reason, "by": actor}),
    )?;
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
        q.query_map([], |r| r.try_into())?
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
        write_event(
            w,
            "merge_hold_lifted",
            "makibad",
            Some(&task),
            &json!({"task_id": task, "hold": hold, "by": "makibad",
                    "reason": format!("{what} {repo}#{number} landed"),
                    "until": until}),
        )?;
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
            |r| r.try_into(),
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

/// Whether `text` holds a key of `random_key` that is not revoked (Issue 2604). Only hashes are
/// stored, so every stretch of a key's length in a run of hex digits is hashed and looked for.
/// `db` is opened only when there is such a run.
pub(super) fn holds_live_token(db: &Path, text: &str) -> rusqlite::Result<bool> {
    const LEN: usize = 64;
    let runs: Vec<&[u8]> = text
        .as_bytes()
        .split(|b| !matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        .filter(|run| run.len() >= LEN)
        .collect();
    if runs.is_empty() {
        return Ok(false);
    }
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(IO_LIMIT)?;
    let live = conn
        .prepare("SELECT key_sha256 FROM agents WHERE revoked_at IS NULL")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<std::collections::HashSet<String>>>()?;
    Ok(runs
        .iter()
        .flat_map(|run| run.windows(LEN))
        .any(|w| live.contains(&hex_sha256(w))))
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
        // Issue 2398: the path and control the person's answer came by. Issue 2390: the version of
        // the entry they were shown.
        Verb::Answer => &["via", "control", "shown"],
        Verb::Merge => &["shown", "signature"],
        Verb::Config => &["action", "key", "value", "project", "expect"],
        Verb::Gate => &["repo", "pr", "head"],
        Verb::Events => &["after", "limit"],
        Verb::Pass => &["id", "shown"],
        Verb::Upgrade => &["version"],
        Verb::Request => request_verb::ARGS,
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
            "requirements",
            "ci_words",
            "branch",
            "pull_unread",
            "checks",
            "ruleset",
            "pull",
            "commit",
            "read",
            "asking",
            "repository_mode",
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
    /// Issue 2875: whether a design note that lacks a part of its form is refused. On in every
    /// door makibad makes; off only in one a test gives stand-in readers.
    note_form: bool,
    /// Issue 2214: the waits before each retry of a round whose reader was unavailable.
    review_waits: Vec<std::time::Duration>,
    /// The tasks whose review runs now, one at a time per task, each with its round's start. Issue
    /// 2829: taken while `w` is held, never the other way round.
    /// Shared with makibad's other door (`with_rounds`).
    reviewing: Rounds,
    /// The turn of an edit of an Issue or a pull request: one at a time (Issues 2723, 2733). Never
    /// taken while `w` is held.
    issue_edits: Mutex<()>,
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
            note_form: true,
            review_waits: super::review::RETRY_WAITS.to_vec(),
            reviewing: Rounds::default(),
            issue_edits: Mutex::new(()),
            reopens,
        }
    }

    /// Issue 2829: the rounds this door runs, for another door of the same makibad.
    pub fn rounds(&self) -> Rounds {
        self.reviewing.clone()
    }

    /// Issue 2829: the rounds another door of the same makibad runs: without them this door would
    /// take each for one whose answer was lost.
    pub fn with_rounds(mut self, rounds: Rounds) -> Door {
        self.reviewing = rounds;
        self
    }

    /// The gate's rows with the rounds that run now. Issue 2829: a round of the other door can
    /// start or end meanwhile, so they are read again until those rounds are the same before and
    /// after.
    fn gate_rows(&self, w: &StateWriter, repo: &str, pr: i64) -> rusqlite::Result<GateRows> {
        let mut running = self.reviewing.lock().clone();
        loop {
            let rows = gate_rows(w, repo, pr, &running)?;
            let after = self.reviewing.lock().clone();
            if after == running {
                return Ok(rows);
            }
            running = after;
        }
    }

    /// The entries this door's answers could not reopen (Issue 629): the tick's to reopen.
    pub fn reopens(&self) -> Reopens {
        self.reopens.clone()
    }

    /// Stand-in readers of `review` (Issue 135): the other model's program and the same model's.
    /// For tests only: makibad's doors read theirs from its environment (`Door::new`). Such a door
    /// does not check a design note's form (Issue 2875), so that a test of the rounds sends any
    /// note; a test of the form names its readers as makibad does.
    pub fn with_review_programs(mut self, other: PathBuf, same: PathBuf) -> Door {
        self.review.other = other;
        self.review.same = same;
        self.note_form = false;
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
        // Issue 2882: a request is known by its own key, whose bytes are compared; a replay by
        // the token alone would answer for another text, or with another verb's answer.
        if verb == Verb::Request.as_str() && idem.is_some() {
            return Err(usage(
                "request takes no idem: its own key names it; nothing was done",
            ));
        }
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
            // Issues 2723, 2733, 2763: the record of an `issue`, `pull` or `job_log` call keeps no
            // private string in its token.
            let idem = idem.filter(|i| {
                !matches!(v, Verb::Issue | Verb::Pull | Verb::JobLog)
                    || private_token(&w, &self.state, Some(i)).is_none()
            });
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
        // Issues 2723, 2733: so is a text for GitHub. Issue 2763: and the words of a search.
        if matches!(v, Verb::Issue | Verb::Pull | Verb::JobLog)
            && let Some(refusal) = private_issue(&w, &self.state, &args)
                .or_else(|| private_token(&w, &self.state, idem))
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
            let kept = withheld(&w, &self.state, verb, &args);
            let _ = record(&w, &actor, verb, &kept, idem, &r);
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
        // Issue 2496: the question to start an Issue outside a spent budget is the person's
        // alone, and is not answered once its range has ended.
        if let Some(message) =
            budget_waits_answer_refusal(&w, v, &actor, &args).map_err(internal)?
        {
            let r = Err(refuse(
                ErrorKind::Denied,
                message,
                "the person answers it with makiba answer in their own shell, while its range has not ended",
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
        // Issue 2734: only `true` acts; absent or false records a rerun as before.
        if v == Verb::Pr
            && let Some(asked) = args.get("failed_jobs")
        {
            match (asked.as_bool(), args.get("state").and_then(Value::as_str)) {
                (Some(true), Some("rerun")) => {
                    return self.rerun_failed_jobs(w, &actor, &args, idem);
                }
                (Some(false), _) => {}
                _ => {
                    return Err(usage(
                        "failed_jobs is true or false, and true only with the state for a rerun; nothing was done",
                    ));
                }
            }
        }
        if v == Verb::Gate {
            return self.gate(w, &actor, &args, idem);
        }
        if v == Verb::Pass {
            return stop_pass(&w, &actor, &args, idem);
        }
        if v == Verb::Request {
            return request_verb::request(&w, &actor, &args);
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
        if v == Verb::Keep {
            return self.keep(w, &actor, &args, idem);
        }
        if v == Verb::Place {
            return self.place(w, &actor, &args, idem);
        }
        if v == Verb::TestFirst {
            return self.test_first(w, &actor, &args, idem);
        }
        if v == Verb::Issue {
            return self.issue(w, &actor, &args, idem);
        }
        if v == Verb::Pull {
            return self.pull(w, &actor, &args, idem);
        }
        if v == Verb::JobLog {
            return self.job_log(w, &actor, &args, idem);
        }
        // Issue 307: the check before CI reads GitHub and git with the lock released, as the gate.
        let mut base_merge = false;
        // Issue 2375: the pull request an opened one replaces, and the test commit of the proof.
        let mut replaces: Option<(i64, String)> = None;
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
                let mut failed = failed_heads(w.conn(), &repo, pr).map_err(internal)?;
                // Issue 2329: a test commit whose CI did not fail and that may go on without the
                // test-first proof lets a later head be recorded, as a failed run there does.
                failed.extend(unproven_heads(w.conn(), &repo, pr).map_err(internal)?);
                // Issue 2479: under limits, the test commits the local judgement proved for the
                // task named (or the person let go on without the proof), as makibad's own
                // record of the pull request it opened names it.
                if let Some(t) = args.get("task").and_then(Value::as_str) {
                    failed.extend(super::push_gate::task_proofs(w.conn(), t).map_err(internal)?);
                }
                let mine = task_branch(&w)?;
                let before = newest_watch(&w, &repo, pr).map_err(internal)?;
                // Issue 358: the head recorded last, which a pushed merge of the base is judged against.
                let state = args.get("state").and_then(Value::as_str);
                let prev = match state {
                    Some("pushed") => newest_head(&w, &repo, pr).map_err(internal)?,
                    _ => None,
                };
                // Issue 2375: an opened pull request may replace a closed one of its task.
                let task = args.get("task").and_then(Value::as_str);
                let candidates = |w: &StateWriter| match (state, task) {
                    (Some("opened"), Some(t)) => {
                        replaced_candidates(w.conn(), t, &repo, pr).map_err(internal)
                    }
                    _ => Ok(Vec::new()),
                };
                let replaced = candidates(&w)?;
                drop(w);
                let mut found = pr_before_ci(
                    &projects,
                    &failed,
                    &replaced,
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
                // Issue 2375: the pull request replaced is still one this record may replace.
                if let Ok(Passed {
                    replaces: Some((n1, m)),
                    ..
                }) = &found
                    && !candidates(&w)?
                        .iter()
                        .any(|(n, heads)| n == n1 && heads.contains(m))
                {
                    found = Err(Before::Ci(format!(
                        "{repo}#{n1}, whose failed run at the test commit {} {repo}#{pr} takes, was reopened, merged or recorded again while this record was checked; nothing was recorded, record it again",
                        &m[..m.len().min(12)]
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
                    Ok(passed) => {
                        base_merge = passed.base_merge;
                        replaces = passed.replaces;
                    }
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
                let authors = dispatch_authors(&w, &args).map_err(internal)?;
                // Issue 2908: the person's own dispatch is their word, so it looks for no origin.
                let before = match actor.as_str() {
                    crate::spec::AGENT_PERSON => None,
                    _ => super::request_start::Before::of(w.conn()).map_err(internal)?,
                };
                drop(w);
                let (account, read) = read_issue(&args, origin.as_deref(), n, authors, before);
                let w = self.writer();
                // Issue 2884: recorded in a transaction of its own, so that it stands when the
                // dispatch is refused. When another was recorded meanwhile, that one stands and
                // `dispatch` refuses this verdict.
                if let Some(id) = account {
                    super::issue_authors::record_account(&w, id).map_err(internal)?;
                }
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
                        other_worktree_refusal(&w, role, to, text)?;
                        // A parked worker has no terminal: the message is stored, which wakes it.
                        if parked(&w, to)? {
                            return Ok(None);
                        }
                        Ok(Some((to.to_string(), text.to_string(), None)))
                    }),
                // An answer to a stop makibad wrote goes to the secretary, as a message: never typed.
                // Nor is one to a parked worker, which has no terminal (Issue 283).
                Verb::Answer => question(&w, &actor, &args).and_then(|q| match q {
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
        if v == Verb::Answer && matches!(question(&w, &actor, &args), Ok(None)) {
            return answer_prompt(&w, &*self.base, &self.reopens, &actor, role, &args, idem);
        }
        // The verb's writes and its record are one transaction (a verb's own transaction joins it).
        // IMMEDIATE takes the write lock first: a deferred one that reads, then writes after
        // makibad's loop has written, fails at once with `database is locked` (WAL snapshot).
        let label = format!("door {verb}");
        // Issue 2795: an ask for the full-suite grant looks for running suites first, with both
        // locks released, so its key and its idem are asked again in the transaction.
        let (w, look) = if v == Verb::Suite && args["state"] == json!("ask") {
            let (w, look) = self.begin_ask(w, &label)?;
            let known = key
                .map(|k| caller(w.conn(), k))
                .transpose()
                .map(Option::flatten);
            let first = match (&known, idem) {
                (Ok(Some(k)), Some(idem)) if *k == (actor.clone(), role) => {
                    replay(&w, &actor, idem)
                }
                _ => Ok(None),
            };
            match (known, first) {
                (Ok(Some(k)), Ok(None)) if k == (actor.clone(), role) => {}
                (Err(e), _) | (_, Err(e)) => {
                    let _ = w.rollback();
                    return Err(internal(e));
                }
                (_, Ok(Some(first))) => {
                    let _ = w.rollback();
                    return first;
                }
                _ => {
                    let _ = w.rollback();
                    let r = Err(refuse(
                        ErrorKind::Denied,
                        "no valid key: it was revoked while the request was carried out",
                        "",
                    ));
                    let _ = record(&w, &actor, verb, &args, idem, &r);
                    return r;
                }
            }
            (w, Some(look))
        } else {
            begin_as(&w, &label).map_err(internal)?;
            (w, None)
        };
        // A decided candidate's file, or a placed ledger, is written outside the transaction: its
        // old bytes (or its absence) come back when its record does not stand.
        let mut undo = Vec::new();
        let read_first = match v {
            // Any other role is refused the approval itself.
            Verb::Range if role == Role::Person => approves_older_list(&w, &args),
            _ => Ok(Value::Null),
        };
        let mut held = None;
        let mut r = match v {
            Verb::Range if read_first.is_err() => read_first,
            Verb::Candidate => candidate(&w, &actor, &args, &mut undo),
            Verb::Goal => goal(&w, &actor, &args, &mut undo),
            Verb::Dispatch => dispatch(&w, &self.agent, &actor, &args, issue.as_ref(), &mut held),
            Verb::Range if closed.is_some() => {
                super::belt::range_checked(&w, &actor, role, &args, closed.as_ref())
            }
            Verb::Peek => {
                peeked.unwrap_or_else(|| Err(internal("peek is read by the door's handle")))
            }
            Verb::Config => config(&w, &actor, &args, left_out),
            Verb::Suite => suite(&w, &actor, role, &args, look.as_ref()),
            _ => run(
                &w,
                &self.agent,
                &actor,
                role,
                v,
                &args,
                base_merge,
                replaces.as_ref(),
                &mut undo,
            ),
        };
        if r.is_err() && w.rollback().is_ok() {
            let _ = begin_as(&w, &label);
        }
        // Issue 2908: the entry a held start waits for stands with the record of its refusal, or
        // neither does. With no transaction open, the record below fails the call.
        if let Some(held) = held
            && !w.conn().is_autocommit()
        {
            match held.settle(&w) {
                Ok((message, hint)) => r = Err(refuse(ErrorKind::Conflict, message, hint)),
                Err(e) => {
                    let _ = w.rollback();
                    return Err(internal(e));
                }
            }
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
            // Issue 749: the grant this may have ended goes to the first queued run.
            let grant_over = match v {
                Verb::Suite => args["state"] == json!("release"),
                Verb::Report => role == Role::Worker && args["state"] != json!("start"),
                _ => false,
            };
            if grant_over {
                self.hand_suite_on(w, v == Verb::Report);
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
        finish_command(w, id, &r);
        Some(r)
    }
}

/// End a request recorded as `accepted` before its act with what the act came to.
fn finish_command(w: &StateWriter, id: i64, r: &Response) {
    let done = w.write(|| match status_of(r) {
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
                    line(r).to_string(),
                    r.as_ref().err().map(|e| e.kind.as_str()),
                    id
                ],
            )
            .map(|_| ()),
    });
    if let Err(e) = done {
        eprintln!("makibad: cannot finish command {id}: {e}");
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
        write_event(w, "command_received", actor, None, &payload)?;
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

impl Door {
    /// `test_first` (Issue 2876), a worker's on its own task: whether a change of `paths` needs a
    /// test commit (`test_first::answer`). It changes nothing but its own record; the run is read
    /// under the door's lock, and the git reads hold none.
    fn test_first(
        &self,
        w: MutexGuard<'_, StateWriter>,
        actor: &str,
        args: &Value,
        idem: Option<&str>,
    ) -> Response {
        let verb = Verb::TestFirst.as_str();
        let fail = |w: &StateWriter, kind: ErrorKind, why: String, hint: &str| {
            let r = Err(refuse(kind, why, hint));
            let _ = record(w, actor, verb, args, idem, &r);
            r
        };
        let task = str_arg(args, "task")?;
        if actor != worker_agent_id(task) {
            let why = format!("{actor} asks of the change of its own task only, not of {task}");
            return fail(&w, ErrorKind::Denied, why, "give your own task");
        }
        let form = || usage("paths is a list of the change's file paths");
        let listed = args["paths"].as_array().ok_or_else(form)?;
        let mut paths = std::collections::BTreeSet::new();
        for p in listed {
            let p = p.as_str().ok_or_else(form)?;
            if let Some(why) = super::keep::refused_path(p) {
                return Err(usage(format!("the path {p:?} {why}")));
            }
            paths.insert(p.to_string());
        }
        let most = super::test_first::MAX_PATHS;
        if paths.is_empty() {
            return Err(usage(format!(
                "paths names 1 to {most} files of the change"
            )));
        }
        if paths.len() > most {
            return Err(usage(format!(
                "paths names {} files, more than {most}: do not ask in parts, which would hide \
                 what stands beside what; report blocked with the number of paths",
                paths.len()
            )));
        }
        let worktree = match super::test_first::workplace(w.conn(), task).map_err(internal)? {
            Ok(p) => p,
            Err(why) => return fail(&w, ErrorKind::Conflict, why, ""),
        };
        let gitdir = run_repo::dir(&self.state.join("settings"), task);
        if !run_repo::is_run(&gitdir, &worktree) {
            let why = format!("task {task} has no run repository of its own");
            return fail(&w, ErrorKind::Conflict, why, "");
        }
        let (Some((slug, default_branch)), Some(branch)) = (
            design_approval::project_branch(w.conn(), task).map_err(internal)?,
            run_branch(w.conn(), task).map_err(internal)?,
        ) else {
            let why = format!("task {task} has no project");
            return fail(&w, ErrorKind::Conflict, why, "");
        };
        let acceptance =
            gate::project_mode(w.conn(), Some(&slug)).map_err(internal)? == "acceptance";
        let at = super::test_first::At {
            clone: super::prepare::repos_from_env().join(&slug),
            default_branch,
            branch,
            gitdir: gitdir.clone(),
            worktree,
            acceptance,
        };
        drop(w);
        let read = super::test_first::within(&gitdir, super::test_first::WAIT, move || {
            super::test_first::answer(&at, &paths)
        });
        let w = self.writer();
        // The same request may have been recorded while the lock was released.
        if let Some(idem) = idem
            && let Some(first) = replay(&w, actor, idem).map_err(internal)?
        {
            return first;
        }
        let r = match read {
            Ok(super::test_first::Found::Answer(v)) => Ok(v),
            Ok(super::test_first::Found::Folder(folder)) => {
                return Err(usage(format!(
                    "the path {folder:?} is a folder: name the files under it"
                )));
            }
            Err(why) => return fail(&w, ErrorKind::Unavailable, why, ""),
        };
        if !record(&w, actor, verb, args, idem, &r) {
            return Err(internal("the request could not be recorded"));
        }
        r
    }

    /// `keep` (Issue 2368), a worker's on its own task: makibad writes the patch of `paths` to the
    /// run's kept folder (`keep::read`, `keep::place`). The run is read under the door's lock; the
    /// git runs hold none; the patch is placed and `change_kept` recorded in one transaction, and
    /// the patch stands only with its record.
    fn keep(
        &self,
        w: MutexGuard<'_, StateWriter>,
        actor: &str,
        args: &Value,
        idem: Option<&str>,
    ) -> Response {
        let fail = |w: &StateWriter, r: Response| {
            let _ = record(w, actor, "keep", args, idem, &r);
            r
        };
        let task = str_arg(args, "task")?;
        if actor != worker_agent_id(task) {
            return fail(
                &w,
                Err(refuse(
                    ErrorKind::Denied,
                    format!("{actor} keeps the change of its own task only, not of {task}"),
                    "give your own task",
                )),
            );
        }
        let Some(listed) = args["paths"].as_array() else {
            return Err(usage("paths is a list of the change's paths"));
        };
        let mut paths: Vec<String> = Vec::new();
        for p in listed {
            let Some(p) = p.as_str() else {
                return Err(usage("paths is a list of the change's paths"));
            };
            if let Some(why) = super::keep::refused_path(p) {
                return Err(usage(format!("the path {p:?} {why}; nothing was written")));
            }
            if !paths.iter().any(|q| q == p) {
                paths.push(p.to_string());
            }
        }
        if paths.is_empty() || paths.len() > super::keep::MAX_PATHS {
            return Err(usage(format!(
                "paths names 1 to {} paths of the change",
                super::keep::MAX_PATHS
            )));
        }
        let workplace = match super::keep::open_run(w.conn(), task).map_err(internal)? {
            Ok(p) => p,
            Err(why) => return fail(&w, Err(refuse(ErrorKind::Conflict, why, ""))),
        };
        let gitdir = run_repo::dir(&self.state.join("settings"), task);
        if !run_repo::is_run(&gitdir, &workplace) {
            return fail(
                &w,
                Err(refuse(
                    ErrorKind::Conflict,
                    format!("task {task} has no run repository of its own"),
                    "",
                )),
            );
        }
        // Issue 2812: a task held for its project's hold list also has its whole worktree judged.
        let repos = super::prepare::repos_from_env();
        let hold = super::keep::hold_at(w.conn(), &repos, task).map_err(internal)?;
        drop(w);
        let read = super::keep::read(&gitdir, &workplace, &paths).and_then(|kept| {
            let held = hold
                .as_ref()
                .map(|at| super::keep::held(&gitdir, &workplace, at, &kept.changed))
                .transpose()?;
            Ok((kept, held))
        });
        let w = self.writer();
        // The same request may have been recorded while the lock was released.
        if let Some(idem) = idem
            && let Some(first) = replay(&w, actor, idem).map_err(internal)?
        {
            return first;
        }
        let (kept, held) = match read {
            Ok((k, h)) => (k, h),
            Err(why) => return fail(&w, Err(refuse(ErrorKind::Conflict, why, ""))),
        };
        let label = "door keep";
        if let Err(e) = begin_as(&w, label) {
            return Err(internal(e));
        }
        // Diff review round 2: the run is read again in the transaction that writes, which holds
        // the write lock: a close or a rebuild asked while the git runs ran, or a new launch
        // elsewhere, refuses the write.
        let again = match super::keep::open_run(w.conn(), task) {
            Ok(a) => a,
            Err(e) => {
                let _ = w.rollback();
                return Err(internal(e));
            }
        };
        if let Some(why) = match again {
            Ok(p) if p == workplace => None,
            Ok(_) => Some(format!(
                "task {task} has a new workplace since keep read it; call keep again"
            )),
            Err(why) => Some(why),
        } {
            let _ = w.rollback();
            return fail(&w, Err(refuse(ErrorKind::Conflict, why, "")));
        }
        // Issue 2812: a push judges what the ledger held when its job started, so no held change
        // is recorded while one is under way.
        if held.is_some() {
            let under_way = super::keep::push_under_way(w.conn(), task);
            if !matches!(under_way, Ok(false)) {
                let _ = w.rollback();
                under_way.map_err(internal)?;
                let why = "a push or update of the task is under way: call keep again once it has \
                           ended; keep wrote nothing";
                return fail(&w, Err(refuse(ErrorKind::Conflict, why, "")));
            }
        }
        let placed = match super::keep::place(&workplace, &kept.bytes) {
            Ok(p) => p,
            Err(why) => {
                let _ = w.rollback();
                return fail(&w, Err(refuse(ErrorKind::Conflict, why, "")));
            }
        };
        let path = format!("{}/{}", run_repo::KEEP, super::keep::PATCH);
        let mut payload = json!({
            "task_id": task,
            "paths": paths,
            "bytes": kept.bytes.len(),
            "sha256": kept.sha256,
            "files": kept.files,
        });
        let mut answer = json!({
            "path": path,
            "bytes": kept.bytes.len(),
            "sha256": kept.sha256,
            "files": kept.files,
        });
        let (held, unreadable) = held.unwrap_or_default();
        if !held.is_empty() {
            payload["held"] = json!(held);
            answer["held"] = json!(held);
        }
        let event = write_event(&w, "change_kept", actor, Some(task), &payload);
        // Issue 2812: what the worker does next, unless a design of the task is approved.
        if !held.is_empty()
            && let Some(why) = super::push::design_wait(w.conn(), task)
                .unwrap_or_else(|_| Some(super::design_approval::HOLD_NEXT.into()))
        {
            let list = unreadable.map_or(String::new(), |place| {
                format!(
                    " The project's hold list cannot be read ({place}), so every change is held."
                )
            });
            answer["next"] = json!(format!(
                "No commit of the task is made and nothing is pushed yet: {why}.{list}"
            ));
        }
        let r: Response = Ok(answer);
        // The patch stands only with its record: without it a retry would find a patch nobody
        // recorded.
        if event.is_err() || !record(&w, actor, "keep", args, idem, &r) || w.conn().is_autocommit()
        {
            let _ = w.rollback();
            placed.undo();
            return Err(internal(
                "the request could not be recorded; nothing was written",
            ));
        }
        if let Err(e) = w.commit() {
            let _ = w.rollback();
            placed.undo();
            return Err(internal(e));
        }
        placed.done();
        r
    }

    /// Issue 2461 (step S-27): the worker's `place` (`super::place`): makibad puts a file the
    /// person handed over with transfer at a tracked path of the worker's worktree, under the
    /// tracked-files check's lock, taken before the door's.
    fn place(
        &self,
        w: MutexGuard<'_, StateWriter>,
        actor: &str,
        args: &Value,
        idem: Option<&str>,
    ) -> Response {
        use super::place;
        use crate::hooks::tracked_files as hook;
        let fail = |w: &StateWriter, r: Response| {
            let _ = record(w, actor, "place", args, idem, &r);
            r
        };
        let conflict = |w: &StateWriter, why: String| {
            fail(
                w,
                Err(refuse(ErrorKind::Conflict, why, "nothing was written")),
            )
        };
        let task = str_arg(args, "task")?;
        let name = str_arg(args, "name")?;
        let to = str_arg(args, "to")?;
        if actor != worker_agent_id(task) {
            return fail(
                &w,
                Err(refuse(
                    ErrorKind::Denied,
                    format!("{actor} places files of its own task only, not of {task}"),
                    "give your own task",
                )),
            );
        }
        if let Some(why) = place::refused_name(name) {
            return Err(usage(format!(
                "the name {name:?} {why}; nothing was written"
            )));
        }
        if let Some(why) = super::keep::refused_path(to) {
            return Err(usage(format!("the path {to:?} {why}; nothing was written")));
        }
        // keep's reading of the run, in place's words.
        let open_run = |c: &Connection| {
            super::keep::open_run(c, task).map(|r| r.map_err(|why| why.replace("keep", "place")))
        };
        let workplace = match open_run(w.conn()).map_err(internal)? {
            Ok(p) => p,
            Err(why) => return conflict(&w, why),
        };
        let gitdir = run_repo::dir(&self.state.join("settings"), task);
        if !run_repo::is_run(&gitdir, &workplace) {
            return conflict(&w, format!("task {task} has no run repository of its own"));
        }
        let launch = place::launch(w.conn(), task).map_err(internal)?;
        let Some((event, payload)) = place::transferred(w.conn(), task, name).map_err(internal)?
        else {
            return conflict(
                &w,
                format!(
                    "makibad transferred no file named {name} to task {task}: place puts only a file the person handed over with transfer"
                ),
            );
        };
        let Some(blob) = place::blob(&payload).map(str::to_string) else {
            return conflict(
                &w,
                format!(
                    "the transfer of {name} was approved before makibad kept its blob id, so nothing says which bytes the person approved: the secretary transfers it again, and you place it after the person's yes"
                ),
            );
        };
        drop(w);
        let first = place::destination(&gitdir, &workplace, to);
        let dir = super::tracked_files::dir(&self.state.join("git-hooks"), task);
        let lock = hook::lock(&dir, hook::LOCK_WAIT);
        let w = self.writer();
        // The same request may have been recorded while the lock was released.
        if let Some(idem) = idem
            && let Some(first) = replay(&w, actor, idem).map_err(internal)?
        {
            return first;
        }
        if let Err(why) = first {
            return conflict(&w, why);
        }
        let _lock = match lock {
            Ok(l) => l,
            Err(why) => {
                return conflict(
                    &w,
                    format!(
                        "the check after each call is busy ({why}): call place again in a moment"
                    ),
                );
            }
        };
        if let Err(e) = begin_as(&w, "door place") {
            return Err(internal(e));
        }
        // The run, its launch, the record and the path are read again with both locks held: a
        // close, a rebuild or a new launch, a newer transfer of the name or a change of the index
        // while the locks were released refuses the write.
        let again = (|| -> rusqlite::Result<Result<(), String>> {
            match open_run(w.conn())? {
                Ok(p) if p == workplace => {}
                Ok(_) => {
                    return Ok(Err(format!(
                        "task {task} has a new workplace since place read it; call place again"
                    )));
                }
                Err(why) => return Ok(Err(why)),
            }
            if place::launch(w.conn(), task)? != launch {
                return Ok(Err(format!(
                    "task {task} was launched again since place read it; call place again"
                )));
            }
            if place::transferred(w.conn(), task, name)?.map(|(id, _)| id) != Some(event) {
                return Ok(Err(format!(
                    "a newer transfer of {name} was recorded since place read it; call place again"
                )));
            }
            Ok(Ok(()))
        })();
        let exec = match again
            .map_err(internal)
            .map(|r| r.and_then(|()| place::destination(&gitdir, &workplace, to)))
        {
            Ok(Ok(exec)) => exec,
            Ok(Err(why)) => {
                let _ = w.rollback();
                return conflict(&w, why);
            }
            Err(e) => {
                let _ = w.rollback();
                return Err(e);
            }
        };
        let written = place::kept_copy(&workplace, name, &blob).and_then(|bytes| {
            let target = place::Target::open(&workplace, to)?;
            let placing = hook::Placing {
                rel: to,
                bytes: &bytes,
                exec,
                from: json!({"event": event, "name": name, "pending_id": payload["pending_id"]}),
            };
            hook::placed(&dir, &placing, || target.put(&bytes, exec))?;
            Ok(bytes.len())
        });
        let size = match written {
            Ok(n) => n,
            Err(why) => {
                let _ = w.rollback();
                return conflict(&w, why);
            }
        };
        let event = write_event(
            &w,
            "file_placed",
            actor,
            Some(task),
            &json!({
                "task_id": task, "name": name, "to": to, "blob": blob, "size": size,
                "pending_id": payload["pending_id"], "transferred": event,
            }),
        );
        let r: Response = Ok(json!({"to": to, "blob": blob, "size": size}));
        // The bytes stay in place when the record does not stand: they are the person's approved
        // bytes, and the check's record of them stands; a call again writes them again and
        // records them.
        if event.is_err() || !record(&w, actor, "place", args, idem, &r) || w.conn().is_autocommit()
        {
            let _ = w.rollback();
            return Err(internal(
                "the request could not be recorded; the file is in place, call place again to record it",
            ));
        }
        if let Err(e) = w.commit() {
            let _ = w.rollback();
            return Err(internal(e));
        }
        r
    }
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

/// `base_merge`: what the door judged outside its lock for `pr pushed` (Issue 358), and
/// `replaces`: the pull request a `pr opened` replaces and the test commit of the proof it takes
/// (Issue 2375); never arguments of the request.
#[allow(clippy::too_many_arguments)]
fn run(
    w: &StateWriter,
    agent: &str,
    actor: &str,
    role: Role,
    v: Verb,
    args: &Value,
    base_merge: bool,
    replaces: Option<&(i64, String)>,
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
        Verb::Mark => mark(w, args),
        Verb::Send => {
            let to = str_arg(args, "to")?;
            let text = str_arg(args, "text")?;
            recipient(w, role, to)?;
            if let Some(e) = json_block_refusal(role, to, text) {
                return Err(e);
            }
            other_worktree_refusal(w, role, to, text)?;
            match super::project::base_stale(w, role, actor, to, text).map_err(internal)? {
                Some(answer) => Ok(answer),
                None => {
                    let id = store_message(w, actor, to, "message", None, text)?;
                    Ok(json!({"id": id}))
                }
            }
        }
        Verb::Report => report_saving(w, actor, role, args, undo),
        // An ask looks for running suites before the transaction (Issue 2795): `handle` calls it.
        Verb::Suite => Err(internal("suite is handled by the door's handle")),
        Verb::Transfer => transfer(w, args, undo),
        Verb::Admit => admit(w, args),
        Verb::Rebuild => rebuild(w, args),
        // Its git runs hold no lock (Issue 2368): `handle` calls `keep`.
        Verb::Keep => Err(internal("keep is handled by the door's handle")),
        // Issue 2461: it takes the tracked-files check's lock before the door's: `handle` calls
        // `place`.
        Verb::Place => Err(internal("place is handled by the door's handle")),
        // Its git reads hold no lock (Issue 2876): `handle` calls `test_first`.
        Verb::TestFirst => Err(internal("test_first is handled by the door's handle")),
        // Its calls of gh hold no lock (Issue 2723): `handle` calls `issue`.
        Verb::Issue => Err(internal("issue is handled by the door's handle")),
        // So do those of `pull` (Issue 2733).
        Verb::Pull => Err(internal("pull is handled by the door's handle")),
        // And those of `job_log` (Issue 2763).
        Verb::JobLog => Err(internal("job_log is handled by the door's handle")),
        // Its record holds no text (Issue 2882): `handle` calls `request`.
        Verb::Request => Err(internal("request is handled by the door's handle")),
        Verb::RequestEnd => request_verb::request_end(w, actor, args),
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
        Verb::Pr => pr_replacing(w, args, base_merge, replaces),
        Verb::Note => note(w, actor, args),
        Verb::Push => push(w, args),
        Verb::Project => match args.get("prepare") {
            None | Some(Value::Bool(false)) => {
                let slug = str_arg(args, "slug")?;
                plain_name("slug", slug)?;
                let hosts = args.get("hosts").and_then(Value::as_str);
                let groups: Vec<String> = match args.get("groups") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(Value::Array(a)) => a
                        .iter()
                        .map(|g| g.as_str().map(String::from))
                        .collect::<Option<_>>()
                        .ok_or_else(|| usage("groups are names of tool groups"))?,
                    Some(_) => return Err(usage("groups is a list of tool group names")),
                };
                super::project::accept(w, role, actor, slug, str_arg(args, "repo")?, hosts, &groups)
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
    // verbs fills nothing new. While a run waits for the full-suite grant, a report that may end
    // it leaves the fill to its hand-off (`Door::hand_suite_on`, Issue 2795), which may send a run
    // in review back to work; one that fails leaves it to the belt's next pass.
    let hands_on = v == Verb::Report
        && role == Role::Worker
        && args["state"] != json!("start")
        && !super::suite::queued(w.conn()).map_err(internal)?.is_empty();
    if matches!(v, Verb::Report | Verb::Close | Verb::Pending | Verb::Pr) && !hands_on {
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
/// program that asked, ends it. A thread waits for it while this `makibad` lives, and writes how
/// it ended to the log: a run that dies early leaves no other trace (Issue 2718).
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
    let mut ends = log.try_clone()?;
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
    std::thread::spawn(move || {
        if let Ok(status) = child.wait() {
            let _ = std::io::Write::write_all(
                &mut ends,
                format!("makibad: the upgrade run ended: {status}\n").as_bytes(),
            );
        }
    });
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

/// `mark` (Issue 2393), the secretary's: `label` marks a multi-step task as under way until it
/// ends, `end` true ends the mark. Written as `secretary_task_marked` (naming the newest secretary
/// launch) and `secretary_task_ended`; `secretary::standing_mark` reads them.
fn mark(w: &StateWriter, args: &Value) -> Response {
    let end = match args.get("end") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(usage("end is true or false")),
    };
    let label = match args.get("label") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.trim()),
        Some(_) => return Err(usage("label is text")),
    };
    if end {
        if label.is_some() {
            return Err(usage("give a label to mark a task, or end true to end it"));
        }
        write_event(w, "secretary_task_ended", "secretary", None, &json!({})).map_err(internal)?;
        return Ok(json!({"mark": "ended"}));
    }
    let Some(label) = label.filter(|l| !l.is_empty()) else {
        return Err(usage(
            "give a label (a short line naming the task), or end true",
        ));
    };
    if label.contains('\n') || label.len() > super::secretary::MARK_LABEL_MAX {
        return Err(usage(format!(
            "the label is one line of at most {} bytes",
            super::secretary::MARK_LABEL_MAX
        )));
    }
    let spawn: Option<String> = w
        .conn()
        .query_row(
            "SELECT spawn_id FROM run_launch WHERE role = 'secretary' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    let Some(spawn) = spawn else {
        return Err(refuse(
            ErrorKind::Conflict,
            "no secretary launch is recorded",
            "",
        ));
    };
    write_event(
        w,
        "secretary_task_marked",
        "secretary",
        None,
        &json!({"label": label, "spawn": spawn}),
    )
    .map_err(internal)?;
    Ok(json!({"mark": "set", "label": label}))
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
        // Issue 2882: a question about a request for new work, which belongs to no task.
        "add" if args.get("request").is_some_and(|r| !r.is_null()) => request_verb::ask(w, args),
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
            super::design_approval::mark_decision(c, task, &mut context).map_err(internal)?;
            // Issue 2491: the known limit a yes accepts, for the head it names; makibad words
            // such an entry itself.
            let mut limit = accepts_limit_arg(args, task)?;
            // Issue 1835: the findings of that head's last diff review that the yes accepts.
            limit_findings(c, args, task, limit.as_mut())?;
            limit_words_kept(c, task, q, limit.as_ref(), context.get("plain").is_some())?;
            if let Some(limit) = limit
                && let Value::Object(m) = &mut context
            {
                m.insert("accepts_limit".into(), limit);
            }
            limit_alone(c, task, q, &context)?;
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
                rounds_shown(c, task, Some(id), q, &json!({"plain": plain}))?;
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
            rounds_shown(c, task, open, q, &context)?;
            // Issue 2418: an entry for more rounds shows the open findings of the denial.
            findings_shown(c, task, open, q, &context)?;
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
                // Issue 2868: first, since the parts an add would fill in are refused for it.
                limit_alone_held(c, id, false)?;
                design_escalate_refusal(c, id)?;
                missing_context(c, id)?;
                // Issue 2418: an entry for more rounds is put to the person only with the open
                // findings of the denial in force now.
                findings_held(c, id)?;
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
                            |r| r.try_into(),
                        )
                        .optional()
                        .map_err(internal)?;
                    if let Some((task, context)) = draft {
                        let context = PendingContext::lossy(&context);
                        asked_already(c, &task, context.value(), Some(id))?;
                    }
                    // Issue 2429: a design that lists a place writing a pending entry names the
                    // entry-words test and both screen word files before it is put forward.
                    missing_entry_words(c, id)?;
                    // Issue 2504: nor is a design whose .github/ step the hooks would refuse.
                    missing_github_step(c, id)?;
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
    // Issue 2491: an entry that accepts a known limit is worded by makibad, whatever it holds.
    let accepts_limit: bool = c
        .query_row(
            "SELECT json_type(context_json, '$.accepts_limit') IS NOT NULL FROM pending
             WHERE id = ?1 AND json_valid(context_json)",
            [id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?
        .unwrap_or(false);
    let plain = match args.get("plain") {
        None | Some(Value::Null) => None,
        Some(_) if accepts_limit => {
            return Err(usage(format!(
                "pending entry {id} accepts a known limit, which makibad words itself, so plain is not taken; nothing was recorded"
            )));
        }
        Some(_) if !entry.written_plain => {
            return Err(usage(format!(
                "pending entry {id} holds no plain words written for it, so plain is not taken; nothing was recorded"
            )));
        }
        Some(_) => written_plain(c, args)?,
    };
    if let Some(plain) = &plain {
        // The new words show the review rounds a yes grants, as a renewal's must (Issue 1394).
        rounds_shown(
            c,
            entry.task.as_deref().unwrap_or(""),
            Some(id),
            &entry.question,
            &json!({"plain": plain}),
        )?;
        c.execute(
            "UPDATE pending SET context_json = json_set(context_json, '$.plain', json(?1))
             WHERE id = ?2",
            params![plain.to_string(), id],
        )
        .map_err(internal)?;
    }
    write_event(
        w,
        "pending_explained",
        crate::spec::AGENT_SECRETARY,
        entry.task.as_deref(),
        &json!({"pending_id": id, "text": text, "language": language,
                "plain_renewed": plain.is_some(), "asked": asked}),
    )
    .map_err(internal)?;
    Ok(json!({"id": id, "status": "explained", "plain_renewed": plain.is_some()}))
}

/// The forms of a skill candidate (skills/curate).
const FORMS: [&str; 4] = ["check", "rule", "role-item", "skill"];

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
        .query_row(UP_ENTRY, params![UP_BY, subject], |r| r.try_into())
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
    let row: Option<(i64, bool, bool, Option<String>, bool)> = w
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
                     ORDER BY c.id DESC LIMIT 1),
                    r.status IN ('queued', 'in_use', 'parked', 'suspended')
             FROM runs r WHERE r.task_id = ?1",
                close_command::VERB,
                close_command::task_id("c"),
                close_command::closed("c"),
            ),
            [task],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((run, closed, done, last, at_work)) = row else {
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
    // Issue 2296: a done report moves the run into review and a send-back moves it to `in_use`,
    // so a run with a done report that is at work (`in_use`, or parked or suspended from it, or
    // queued again) has not reported since it was sent back.
    if !closed && done && at_work && !abandon && limit.is_none() {
        return Err(refuse(
            ErrorKind::Conflict,
            format!("task {task:?} was sent back to work after its done report"),
            "wait for the worker's next report done, or close with --abandon (and a --reason); a \
             merged run with a limit the person accepted closes with --limit",
        ));
    }
    // Issue 1835: a done report that went through on findings the person accepted is no plain
    // completion, makibad's own close at the landing included.
    if !closed && !abandon && limit.is_none() && accepted_done(w.conn(), run)?.is_some() {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "task {task:?} was reported done with review findings the person accepted as \
                 known limits"
            ),
            "close it with --limit, --reason and --pending of the entry they answered yes, which \
             the done report names",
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
    // Issue 2472: the close records how the pull request stood, as observed.
    let landing = if retry {
        Value::Null
    } else {
        landing_at_close(w, run)?
    };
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
                let event = write_event(
                    w,
                    "stop_passed",
                    crate::spec::AGENT_PERSON,
                    Some(task),
                    &json!({
                        "pending_id": pending, "holder": crate::stop_pass::HOLDER_LIMIT,
                        "case": p["case"], "case_sum": p["case_sum"], "note": null,
                    }),
                )?;
                Some((event, p["case_sum"].clone()))
            }
            None => None,
        };
        let closed_event = write_event(
            w,
            KIND_RUN_CLOSED,
            actor,
            Some(task),
            &json!({
                "task_id": task, "status": outcome, "reason": abandon_reason, "limit": record,
                "landing": landing,
            }),
        )?;
        // Issue 1754: the run's close ends its holds, and the questions of its holds for the
        // person go with them.
        withdraw_hold_questions(w, task)?;
        if let Some((event, sum)) = &limit_pass {
            write_event(
                w,
                "stop_pass_used",
                "makibad",
                Some(task),
                &json!({
                    "pass_event": event, "holder": crate::stop_pass::HOLDER_LIMIT,
                    "case_sum": sum, "where": {"run_closed": closed_event},
                }),
            )?;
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

/// Issue 2472: how the current pull request of run `run` stood when its task was closed, as
/// makibad observed it: `merged` (a `pr_merged` of it, of any run), `merge_done` (makibad's own
/// merge act recorded the landing and the watch has not read it yet), `closed` (read closed
/// without a merge) or `open`. Null when the run has no pull request.
fn landing_at_close(w: &StateWriter, run: i64) -> Result<Value, DoorError> {
    let repo = super::belt::current_pr_sql("r", "repo");
    let pr = super::belt::current_pr_sql("r", "pr");
    let (r, p): (Option<String>, Option<i64>) = w
        .conn()
        .query_row(
            &format!("SELECT {repo}, {pr} FROM runs r WHERE r.id = ?1"),
            [run],
            |x| Ok((x.get(0)?, x.get(1)?)),
        )
        .map_err(internal)?;
    let (Some(r), Some(p)) = (r, p) else {
        return Ok(Value::Null);
    };
    let found = |sql: &str| -> Result<Option<(i64, String, String)>, DoorError> {
        w.conn()
            .query_row(sql, params![r, p], |x| {
                Ok((x.get(0)?, x.get(1)?, x.get(2)?))
            })
            .optional()
            .map_err(internal)
    };
    let merged = found(
        "SELECT id, occurred_at, payload_json FROM events WHERE kind = 'pr_merged'
           AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
           AND json_extract(payload_json, '$.pr') = ?2 ORDER BY id DESC LIMIT 1",
    )?;
    if let Some((event, at, payload)) = merged {
        let v: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
        return Ok(json!({
            "state": "merged", "repo": r, "pr": p, "event": event,
            "merge_commit": v["merge_commit"], "by": v["merged_by"],
            "at": v["merged_at"].as_str().map_or(at.clone(), str::to_string),
        }));
    }
    let done = found(
        "SELECT d.id, d.occurred_at, d.payload_json FROM events d JOIN events a
           ON a.id = json_extract(d.payload_json, '$.attempt') AND a.kind = 'merge_attempted'
         WHERE d.kind = 'merge_done'
           AND lower(json_extract(a.payload_json, '$.repo')) = lower(?1)
           AND json_extract(a.payload_json, '$.pr') = ?2 ORDER BY d.id DESC LIMIT 1",
    )?;
    if let Some((event, at, payload)) = done {
        let v: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
        return Ok(json!({
            "state": "merge_done", "repo": r, "pr": p, "event": event,
            "merge_commit": v["merge_commit"], "by": "makibad", "at": at,
        }));
    }
    let closed: bool = w
        .conn()
        .query_row(
            // Read from any run that registered or closed this pull request, as the close's own
            // refusal of a dropped pull request does: closed when its newest closure is newer
            // than every registration or reopening of it.
            "SELECT coalesce((SELECT max(c.id) FROM events c WHERE c.kind = 'pr_closed'
                       AND lower(json_extract(c.payload_json, '$.repo')) = lower(?1)
                       AND json_extract(c.payload_json, '$.pr') = ?2), 0)
                    > coalesce((SELECT max(y.id) FROM events y
                       WHERE y.kind IN ('pr_opened', 'fix_pushed', 'pr_reopened')
                       AND lower(json_extract(y.payload_json, '$.repo')) = lower(?1)
                       AND json_extract(y.payload_json, '$.pr') = ?2), 0)",
            params![r, p],
            |x| x.get(0),
        )
        .map_err(internal)?;
    Ok(json!({"state": if closed { "closed" } else { "open" }, "repo": r, "pr": p}))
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

/// Issue 2491: the question of an entry that accepts the limit `finding` of `task` for `head`
/// (its `accepts_limit`), word for word: the person's yes to it closes the run once that head
/// landed by the person's own merge.
fn landed_limit_question(task: &str, head: &str, finding: &str) -> String {
    let short = head.get(..7).unwrap_or(head);
    format!(
        "Accept as a known limit of {task} and close it as completed once head {short} lands by \
         your own merge: {finding}"
    )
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

/// Issue 1835: the `accepted_limit` of the newest done report of the run `run`: what the person
/// had accepted when it went through with findings its last diff review left open. `None` when it
/// is a plain done report, or none.
fn accepted_done(c: &Connection, run: i64) -> Result<Option<Value>, DoorError> {
    let mark: Option<Option<String>> = c
        .query_row(
            "SELECT json_extract(payload_json, '$.accepted_limit') FROM events
              WHERE run_id = ?1 AND kind = 'worker_reported'
                AND json_extract(payload_json, '$.state') = 'done'
              ORDER BY id DESC LIMIT 1",
            [run],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    mark.flatten()
        .map(|t| serde_json::from_str(&t).map_err(internal))
        .transpose()
}

/// Issue 1835: refuses the entry `id`, which the person answered yes, as the word for a close of
/// the run `run` of `task` when it no longer decides. One that names a review's findings
/// (`names`) counts only as their standing answer over the task's last diff review
/// (`accepted_findings`). After a done report that went through on such findings, any other entry
/// counts only when it asks `limit_question` (`second`), was added after that report, and is the
/// newest answer to that question.
fn still_decides(
    c: &Connection,
    task: &str,
    run: i64,
    id: i64,
    names: bool,
    second: bool,
) -> Result<(), DoorError> {
    let why = if names {
        match accepted_findings(c, task)? {
            Ok(a) if a.pending == id => return Ok(()),
            Ok(a) => format!("the person's newest answer over it is entry {}", a.pending),
            Err(why) => why,
        }
    } else {
        let Some(mark) = accepted_done(c, run)? else {
            return Ok(());
        };
        let after = mark["pending_max"].as_i64().is_some_and(|max| id > max);
        let newest: bool = c
            .query_row(
                &format!(
                    "SELECT coalesce((SELECT question FROM pending WHERE id = ?1) IS NOT NULL
                       AND {} = ?1, 0)",
                    newest_answered_sql("?2", "(SELECT question FROM pending WHERE id = ?1)")
                ),
                params![id, run],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if second && after && newest {
            return Ok(());
        }
        "the done report went through on the findings another entry names".to_string()
    };
    Err(refuse(
        ErrorKind::Conflict,
        format!("pending entry {id} does not decide the close of {task}: {why}"),
        "close with the entry the done report names, or ask the person the limit's question again \
         and close with that entry",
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
    // Issue 2491: the head an entry that accepts the limit for one head named, when the person's
    // yes was to such an entry rather than to `limit_question`.
    let mut for_head: Option<String> = None;
    let answered_at: Option<String> = match pending {
        None if role == Role::Person => None,
        None => return Err(no_word()),
        Some(id) => {
            let entry: Option<(String, String, Option<String>, bool)> = c
                .query_row(
                    "SELECT created_at, answered_at,
                            CASE WHEN question = ?4 THEN NULL
                                 ELSE json_extract(context_json, '$.accepts_limit.head') END,
                            coalesce(json_array_length(context_json,
                                                       '$.accepts_limit.findings'), 0) > 0
                     FROM pending
                     WHERE id = ?1 AND run_id = ?2 AND kind = 'question' AND status = 'answered'
                       AND answer = 'yes' AND answered_by = ?3
                       AND (question = ?4
                            OR (json_type(context_json, '$.accepts_limit') = 'object'
                                AND json_extract(context_json, '$.accepts_limit.finding') = ?6
                                AND json_type(context_json, '$.accepts_limit.head') = 'text'))
                       AND json_extract(context_json, '$.why') = ?5 AND answered_at IS NOT NULL",
                    params![
                        id,
                        run,
                        crate::spec::AGENT_PERSON,
                        question,
                        reason,
                        finding
                    ],
                    |r| r.try_into(),
                )
                .optional()
                .map_err(internal)?;
            let Some((created, answered, head, names)) = entry else {
                return Err(no_word());
            };
            still_decides(c, task, run, id, names, head.is_none())?;
            for_head = head;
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
    // Issue 2491: a yes for one head counts only for that head, landed by the person's own merge
    // (`merged_via` is read from makibad's merge acts only: `hand` is no act of makibad's).
    if let Some(head) = &for_head {
        let ask = format!(
            "pending add, for the task, the question {question:?} with the reason as why, \
             escalate it, and close with --pending once the person answers yes"
        );
        let landed = merged["head_oid"].as_str().unwrap_or_default();
        if !landed.eq_ignore_ascii_case(head) {
            return Err(refuse(
                ErrorKind::Conflict,
                format!(
                    "pending entry {} accepted the limit for head {head}, and head {landed} landed",
                    pending.unwrap_or_default()
                ),
                ask,
            ));
        }
        if merged["merged_via"] != "hand" {
            return Err(refuse(
                ErrorKind::Conflict,
                format!(
                    "head {head} of task {task:?} did not land by the person's own merge (merged_via {})",
                    merged["merged_via"]
                ),
                ask,
            ));
        }
    }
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
    write_event(
        w,
        "config_set",
        actor,
        None,
        &json!({"project": "", "key": key, "value": value}),
    )
    .map_err(internal)?;
    Ok(shown(Some(value)))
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
        let rows = match self.gate_rows(&w, &repo, pr) {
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
        let mut rows = match self.gate_rows(&w, repo, pr) {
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
                let now = self.gate_rows(&w, repo, pr)?;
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
        let now = match self.gate_rows(w, &repo, pr) {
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
        // Issue 2848: the head is refused only because the rows changed while the gate ran.
        let mut asked_again = false;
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
                    asked_again = true;
                }
                // Issue 2848: a review that ended meanwhile refuses the head (`ask_again`), and the
                // state judged from the older rows stands no longer: the review counts as not read.
                // The reason names the newest record.
                let reviews_changed = now.review != rows.review;
                if reviews_changed {
                    v.reason = format!("{}; {}", v.reason, newest_review_line(&now.review));
                }
                // Issue 2331: a change of makiba's lists alone is the person's entry under
                // acceptance; under human nothing changes, so the kind is dropped there.
                if mode != "acceptance" {
                    if v.without_test == Some(super::gate::LISTS_ONLY) {
                        v.without_test = None;
                    }
                    v.makiba_lists.clear();
                }
                // A CI read that failed (Issue 512) is held as allowed while the rules on the
                // content run; if none refuses, it becomes `unavailable` below.
                let allow = v.result == "passed"
                    || v.result == "unavailable"
                    // Issues 1530 and 1539: allowed under both modes, with the warning below.
                    || is_no_ci(&v.result)
                    // Issue 2329: likewise, with its own warning below.
                    || v.result == super::gate::CI_NOT_FAILED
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
                        super::gate::LISTS_ONLY => {
                            "a change of makiba's own lists alone, which only the person's key lands (Issue 2331)"
                                .to_string()
                        }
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
                review = (!reviews_changed).then_some(rv);
                (v.result.clone(), reason, allow, Some(v))
            }
        };
        // Issue 2401: the build manifests the test commit declares, judged by the acceptance
        // check's rule 2, are shown with the landing; they hold nothing.
        let reason = match &event {
            Some(v) if !v.build.is_empty() => format!("{reason}; {}", build_line(&v.build)),
            _ => reason,
        };
        // Issue 263: a code PR whose head has no passed, blocker-free diff review. Under
        // acceptance no person is asked, so it is refused; under human the person decides and the
        // hook asks them. An earlier refusal keeps its own verdict; the review line is appended.
        let mut reason = reason;
        // Issue 2331: a change of makiba's lists alone, whatever its result, is the person's to land
        // under acceptance (the lists are only left set under acceptance, above).
        let lists_only = event.as_ref().is_some_and(|v| !v.makiba_lists.is_empty());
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
                    unread_round_rule(diff_max_words(w, now.task.as_deref()))
                );
            } else if allow && bad && mode == "acceptance" && !lists_only {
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
                if let Some(Warned { line, part }) = lost_warning(rv, now.review.lost.as_ref()) {
                    parts.push(part);
                    reason = format!("{reason}; WARNING {line}: the person decides this landing");
                    warnings.push(line);
                }
            } else {
                reason = format!("{reason}; {line}");
            }
        }
        // Issue 2810: a finding left to fix holds the head for the person's approval of its merge
        // entry, which accepts what is left for that head; also on a head refused here that a gate
        // pass (Issue 948) lets through below. A refusal before the gate read the review is held to
        // what the task's newest passed one left. Beside a Blocker the head stays refused, and its
        // reason names what is left, so that a pass is bound to it; only a change of the lists alone
        // has the person's entry then. Under human every head has one.
        // Issue 2829: a review round whose answer was lost is named in every refusal, so that no
        // pass the person gave before it, or for another one, is bound to this reason. A docs-only
        // change needs no review and is judged as before.
        // Issue 2848: what the review state does not hold (`apart`: a round is lost or not
        // established, the head is stale, or the review was not read) is shown under human too,
        // Blockers included. A head refused by now names it in its reason, so that a pass is bound
        // to it, and warns only once a pass lets the head through, below.
        let lost = now
            .review
            .lost
            .as_ref()
            .filter(|_| {
                review
                    .as_ref()
                    .is_none_or(|rv| rv["state"] != json!("not-required"))
            })
            .map(Lost::words);
        if let Some(words) = &lost
            && verdict != "unavailable"
            && !reason.contains(words)
        {
            reason = format!("{reason}; {words}");
        }
        let unread =
            (review.is_none() && verdict != "unavailable").then(|| left_of_rows(&now.review));
        if let Some(rv) = review.as_ref().or(unread.as_ref())
            && let apart = rv["left"]["head"].is_string()
            && (mode == "acceptance" || apart)
            && let Some(Warned { line, part }) = left_warning(rv)
        {
            if rv["state"] == json!("blockers") && !lists_only {
                reason = format!("{reason}; {line}");
            } else if apart && !allow {
                parts.push(part);
                reason = format!("{reason}; {line}");
                warnings.push(line);
            } else {
                warn = true;
                parts.push(part);
                reason = format!("{reason}; WARNING {line}: the person decides this landing");
                warnings.push(line);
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
        // Issue 2410: what changed in each edited test (`<path>: <what>`).
        let edited_lines: Vec<(String, String)> = event
            .as_ref()
            .map(|v| v.edited_lines.clone())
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
            let changed = v.list_changed.map(safety_list_warning_of);
            let dropped = v.names_dropped.then(safety_names_warning);
            // Issue 2900: each design-hold list, whatever else the pull request changes.
            let held = v.hold_changed.iter().map(|f| makiba_list_warning(f));
            // Issue 2331: each other list a change of makiba's lists alone touches.
            let lists = v
                .makiba_lists
                .iter()
                .filter(|f| v.list_changed != Some(**f) && !v.hold_changed.contains(f))
                .map(|f| makiba_list_warning(f));
            let first = changed.into_iter().chain(dropped);
            first.chain(held).chain(lists).collect()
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
        // Issue 2329: a test commit whose CI did not fail is a warning under both modes, so only
        // the person's key lands it; never a passed condition (b).
        if event
            .as_ref()
            .is_some_and(|v| v.result == super::gate::CI_NOT_FAILED)
        {
            let Warned { line, part } = ci_not_failed_warning();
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
        // Issue 2848: nor is one that is only to be asked again: the next judgment has another
        // reason, which no pass of this one would match.
        // Issue 2906: nor is one made before the gate read the pull request (no `event`): nothing
        // it would warn of was looked for, so the person would pass what they were not told of.
        let change_unread = event.is_none() && verdict != "unavailable";
        let passable = !allow
            && !change_unread
            && !asked_again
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
        // Issue 2848: the reason the case of a passable refusal is of, for the stop below.
        let mut passed_later: Option<String> = None;
        // Issue 2865: what the review left and the reason only counts is named before the case is
        // made, so that a pass is bound to it.
        if !allow
            && verdict != "unavailable"
            && let Some(line) = review
                .as_ref()
                .and_then(|rv| unnamed_left(rv, &now.review, &reason))
        {
            reason = format!("{reason}; {line}");
        }
        // Issue 2865: the request after a pass waits for the person's approval, as the range's
        // warning below and `Door::merge` ask for it, unless one they gave before covers it.
        let approval_follows = passable
            && (warn
                || !warnings.is_empty()
                || mode != "acceptance"
                || range
                    .as_ref()
                    .is_none_or(|(_, m)| m.as_deref() != Some("acceptance")));
        if passable {
            // Issues 2848 and 2865: the refusal says what its pass leads to, so that no pass is
            // taken for a merge it did not speak of (the mode changed since, or it is an older one
            // that said nothing).
            let leads = if approval_follows {
                "the head waits for their approval of its merge entry, unless an approval they \
                 gave before covers it"
            } else {
                "the next merge request at this head goes through"
            };
            let refusal = format!("{reason}; if the person passes this refusal, {leads}");
            let case = crate::stop_pass::gate_case(&repo, pr, &head, &verdict, &refusal);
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
                    // Issue 2848: what is left, named beside the refusal, waits for the entry.
                    warn |= !warnings.is_empty();
                    pass = Some((event, pending, sum));
                } else {
                    pass_waits = Some(event);
                }
            }
            passed_later = Some(refusal);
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
        // it keeps the stop (the stale review is listed in it). Issue 2503: so does a run that
        // cannot be told, or that went through a turn since it was told, unless its worker is
        // still on the task (`on_task`) and that turn was only a blocked report: then the
        // refusal stands and nobody is asked (`held`). Issue 2511: a task with no diff review at
        // all is the same. In both, a round that ended at this head and left it unread is the
        // person's stop, and while one runs the worker is not told to run another. Issue 2857: the
        // door knows which one runs. A start is put there before its commit, and taken out after
        // the round's end is committed or could not be written; this transaction holds the write
        // lock, so a start with no end that is not there has lost its round.
        let state = review.as_ref().and_then(|rv| rv["state"].as_str());
        let never = state == Some("none");
        let (mut unread, mut running) = (false, false);
        if (never || state == Some("stale"))
            && let Some(t) = now.task.as_deref()
        {
            let now_runs = self.reviewing.lock().get(t).copied().flatten();
            match rounds_at(w, t, &head, now_runs) {
                Ok((over, runs)) => (unread, running) = (!over, runs),
                Err(e) => {
                    let _ = w.rollback();
                    return Err(internal(e));
                }
            }
        }
        let unread_only = !allow
            && range.is_some()
            && verdict == "review_missing"
            && unread
            && event
                .as_ref()
                .is_some_and(|v| v.result == "passed" || v.result == "no_manifest")
            && edited.is_empty()
            && lists.is_empty()
            && failures.is_empty()
            && language.is_empty()
            && !order.holds()
            && !order.person_holds()
            && !event.as_ref().is_some_and(|v| {
                v.list_changed.is_some() || v.names_dropped || !v.hold_changed.is_empty()
            });
        let mut asked_back = false;
        let mut held = false;
        if unread_only && let Some(t) = now.task.as_deref() {
            let on = match on_task(w, t) {
                Ok(on) => on,
                Err(e) => {
                    let _ = w.rollback();
                    return Err(internal(e));
                }
            };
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
                    // Since the ask: a diff round or a done report (`round`), a blocked report
                    // (`blocked`). Either is the worker's turn.
                    let turns: rusqlite::Result<(bool, bool)> = w.conn().query_row(
                        "SELECT EXISTS (SELECT 1 FROM commands WHERE verb = 'review'
                           AND actor = ?1 AND id > ?2 AND status != 'accepted'
                           AND coalesce(json_extract(args_json, '$.kind'),
                                        json_extract(result_json, '$.result.kind')) = 'diff')
                         OR EXISTS (SELECT 1 FROM messages WHERE sender = ?1 AND id > ?3
                           AND kind = 'report_done'),
                         EXISTS (SELECT 1 FROM messages WHERE sender = ?1 AND id > ?3
                           AND kind = 'report_blocked')",
                        params![crate::spec::worker_agent_id(t), asked_at, asked_msg],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    );
                    match (turns, super::push::worker_open(w, t)) {
                        (Ok((round, blocked)), Ok(open)) => {
                            let back = open && !round && !blocked;
                            held = !back && on && !round;
                            back
                        }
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
                Ok(None) if running && on => {
                    held = true;
                    false
                }
                Ok(None) => match super::push::tell_worker(
                    w,
                    t,
                    &format!(
                        "The merge gate refused {repo}#{pr} at {head} only because no diff round \
                         has read that head. Run one diff round at this head with the review \
                         tool ({}), then report done.",
                        unread_round_rule(diff_max_words(w, Some(t)))
                    ),
                ) {
                    Ok(true) => true,
                    // Not told (parked, or held after auto mode refused its step): nothing is
                    // recorded as asked, so a later call tells it once it can be told.
                    Ok(false) => {
                        held = on;
                        false
                    }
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
            // Issue 2511: the refusal's line for a task with no diff review names the person's
            // merge, which nobody is asked for here.
            if never
                && (asked_back || held)
                && let Some(rv) = &review
            {
                reason = format!(
                    "{}; the head waits for its worker's diff review round, and nobody is asked",
                    review_warning(rv).line
                );
            }
        }
        // Issue 2657: a refusal because a run or check at the head has not finished asks nobody:
        // makibad asks the gate again once they have (`auto_merge::ci_due`). A wait that is over
        // is the stop of before.
        let ci_unfinished = !allow
            && verdict == "rejected"
            && now.task.is_some()
            && event.as_ref().is_some_and(|v| v.ci_unfinished);
        let waits_for_ci = ci_unfinished
            && match super::auto_merge::ci_wait_over(w.conn(), &repo, pr, &head) {
                Ok(over) => over != Some(true),
                Err(e) => {
                    let _ = w.rollback();
                    return Err(internal(e));
                }
            };
        if waits_for_ci {
            reason = format!(
                "{reason}; nobody is asked: makibad asks again once CI has finished at that head"
            );
        }
        // Issue 2848: only a refusal that is put to the person speaks of their pass.
        if let Some(refusal) = passed_later
            && !(allow || waits || asked_back || held || waits_for_ci)
        {
            reason = refusal;
        }
        // Issue 2865: a refusal that is only to be asked again, and waits for nothing of its own,
        // is asked of nobody and does not count toward the pause: the secretary asks again, and
        // the next judgment gives the settled reason.
        let ask_again = asked_again && !(allow || waits || asked_back || held || waits_for_ci);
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
        // Issue 2511: makibad asks for the head again once its worker has reported done
        // (`auto_merge::round_due`).
        if asked_back || held {
            payload["waits_for_round"] = json!(true);
        }
        if ci_unfinished {
            payload["ci_unfinished"] = json!(true);
        }
        if waits_for_ci {
            payload["waits_for_ci"] = json!(true);
        }
        if ask_again {
            payload["ask_again"] = json!(true);
            // No entry keeps the whole reason, with what the newest review left.
            payload["reason"] = json!(reason);
        }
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
            // Issue 2401: read by the merge entry (`status_local::merge_gate`).
            if !v.build.is_empty() {
                payload["build_declared"] = json!(v.build);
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
            let lines: serde_json::Map<String, Value> = edited_lines
                .iter()
                .map(|(p, w)| (p.clone(), json!(w)))
                .collect();
            if !lines.is_empty() {
                payload["edited_lines"] = Value::Object(lines);
            }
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
        // Issue 2246: the open pull requests left out of the order because their own push's
        // refusal sent this change first. A key of its own: `merge_order` stays absent when nothing
        // holds, which other readers take for an order that is known.
        if !order.sent_first.is_empty() {
            payload["merge_order_sent_first"] = json!(order.sent_first);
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
        let written = write_event(w, "acceptance_gate", actor, now.task.as_deref(), &payload);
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
        // Issue 2410: a request for edited tests says what changed in them.
        let edited_detail: String = edited_lines
            .iter()
            .map(|(_, w)| w.as_str())
            .collect::<Vec<_>>()
            .join("; ");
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
                detail: Some(edited_detail.as_str())
                    .filter(|d| cause == "tests_edited" && !d.is_empty()),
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
        // Asked of nobody: the refusal waits for something, or is only to be asked again.
        let unasked = waits || asked_back || held || waits_for_ci || ask_again;
        if let Some(t) = now.task.as_deref().filter(|_| range.is_some() && !unasked)
            && (!allow || !stop_edited.is_empty() || !stop_lists.is_empty())
        {
            // Issue 2906: the person is told that the gate read nothing of the change; on one line,
            // since the question takes the first line of the reason.
            let told = if change_unread {
                let why = reason.lines().collect::<Vec<_>>().join(" ");
                format!("{why}; {}", crate::pending::GATE_UNREAD)
            } else {
                reason.clone()
            };
            let stop = super::belt::GateStop {
                task: t,
                repo: &repo,
                pr,
                head: &head,
                allow,
                refused: !allow && verdict != "tests_edited",
                unavailable: verdict == "unavailable",
                reason: &told,
                edited_tests: stop_edited,
                edited_lines: &edited_lines,
                helpers: stop_lists,
            };
            // A refusal for the language check asks the gate's own question (Issue 339), so the
            // person's answer to the stop is the approval.
            let case = passable.then_some(super::belt::Passable {
                verdict: &verdict,
                approval_follows,
            });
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
        // waits by itself withdraws the gate stop too, whose reason it no longer gives. Issue 2865:
        // so does one that is only to be asked again.
        if (allow || unasked)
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
        // Issue 2503: refused while the worker is still on the task, and asked of nobody.
        if held {
            answer["held"] = json!(true);
        }
        // Issue 2511: refused until a diff round reads the head, which nobody is asked about.
        if asked_back || held {
            answer["waits_for_round"] = json!(true);
        }
        if waits_for_ci {
            answer["waits_for_ci"] = json!(true);
        }
        if ask_again {
            answer["ask_again"] = json!(true);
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
            limits: event.as_ref().is_some_and(|v| v.limits),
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
        write_event(
            w,
            "config_set",
            actor,
            None,
            &json!({"project": project, "key": key, "value": value}),
        )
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
    write_event(
        w,
        "config_set",
        actor,
        None,
        &json!({"project": project, "key": key, "value": value}),
    )
    .map_err(internal)?;
    Ok(json!({"key": key, "project": project, "value": value}))
}

/// Issue 2419: the diff maximum of `task` that words about the unread-head round name
/// (`unread_round_rule`); the default when there is no task or it cannot be read, since only
/// words take it.
fn diff_max_words(w: &StateWriter, task: Option<&str>) -> i64 {
    task.and_then(|t| super::review::rounds_max(w.conn(), t, "diff").ok())
        .unwrap_or(super::review::DIFF_CAP)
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

/// `config get|set repository_mode --project <slug>` (Issue 2327): `adapt` or `limits`, null while
/// the person has not chosen; never inferred. Only the person's own key sets it (as `triage_lane`:
/// the operator, who has the person's role with a key of its own, is refused too). A set is a
/// `config_set` event, which every read takes the newest of.
fn repository_mode_setting(w: &StateWriter, actor: &str, action: &str, args: &Value) -> Response {
    let key = super::settings::REPOSITORY_MODE_KEY;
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
    if actor != crate::spec::AGENT_PERSON {
        return Err(refuse(
            ErrorKind::Denied,
            format!("only the person sets {key}, with the person key"),
            format!("the person runs makiba config set {key} in their own shell"),
        ));
    }
    let value = str_arg(args, "value")?;
    if !super::settings::REPOSITORY_MODES.contains(&value) {
        return Err(usage(format!(
            "{key} is one of {}, not {value:?}",
            super::settings::REPOSITORY_MODES.join(", ")
        )));
    }
    active_project(w, project)?;
    // Issue 2402: a push's job reads the mode once, when it starts, and judges the person's gate
    // by it; the mode does not change while a push or update of the project is under way.
    let under_way: Option<(i64, String)> = w
        .conn()
        .query_row(
            "SELECT c.id, r.task_id FROM commands c
               JOIN runs r ON r.task_id = json_extract(c.args_json, '$.task')
               JOIN projects p ON p.id = r.project_id
             WHERE c.verb IN ('push', 'update') AND c.status = 'accepted'
               AND json_valid(c.args_json) AND p.slug = ?1
             ORDER BY c.id LIMIT 1",
            [project],
            |r| r.try_into(),
        )
        .optional()
        .map_err(internal)?;
    if let Some((id, task)) = under_way {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "a push of task {task} is under way (command {id}); set {key} again once it has \
                 ended. Nothing was set"
            ),
            format!("makiba config set {key} --project {project} again once the push has ended"),
        ));
    }
    write_event(
        w,
        "config_set",
        actor,
        None,
        &json!({"project": project, "key": key, "value": value}),
    )
    .map_err(internal)?;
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
    write_event(w, "config_set", actor, None, &payload).map_err(internal)?;
    let held = if value == "on" {
        super::belt::keep_setting_lanes(w).map_err(internal)?;
        super::belt::setting_held(w, project).map_err(internal)?
    } else {
        super::belt::end_setting_lanes(w, project, actor).map_err(internal)?;
        None
    };
    Ok(json!({"key": key, "project": project, "value": value, "held": held}))
}

/// `config get|set triage_lanes --project <slug>` (Issue 2403): how many runs of the project's
/// triage lane count at once, a whole number from 1 to `max_concurrent_workers` (1 when never
/// set). As `triage_lane`, only the person's own key sets it. A lane the setting keeps takes the
/// number in this transaction.
fn triage_lanes_setting(w: &StateWriter, actor: &str, action: &str, args: &Value) -> Response {
    let key = super::settings::TRIAGE_LANES_KEY;
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| usage(format!("{key} is a project's: name it with --project")))?;
    plain_name("project", project)?;
    if action == "get" {
        let n = super::belt::lanes_set(w.conn(), project).map_err(internal)?;
        return Ok(json!({"key": key, "project": project, "value": n.to_string()}));
    }
    if actor != crate::spec::AGENT_PERSON {
        return Err(refuse(
            ErrorKind::Denied,
            format!("only the person sets {key}, with the person key"),
            format!("the person runs makiba config set {key} in their own shell"),
        ));
    }
    let value = str_arg(args, "value")?;
    let capacity = super::dispatch::capacity(w.conn()).map_err(internal)? as i64;
    let n = value
        .parse::<i64>()
        .ok()
        .filter(|n| (1..=capacity).contains(n) && n.to_string() == value)
        .ok_or_else(|| {
            usage(format!(
                "{key} is a whole number from 1 to max_concurrent_workers ({capacity}), not {value:?}"
            ))
        })?;
    active_project(w, project)?;
    write_event(
        w,
        "config_set",
        actor,
        None,
        &json!({"project": project, "key": key, "value": n.to_string()}),
    )
    .map_err(internal)?;
    super::belt::keep_setting_lanes(w).map_err(internal)?;
    Ok(json!({"key": key, "project": project, "value": n.to_string()}))
}

/// Refuse an approval of a range that names a read begun before its project's `issue_authors` was
/// last set (Issue 2884): a longer list may take in an Issue the person was shown as left out.
/// Asked in the approval's own transaction, so a set made while GitHub was asked counts too.
fn approves_older_list(w: &StateWriter, args: &Value) -> Response {
    let number = |name: &str| args.get(name).and_then(Value::as_i64);
    if args.get("action").and_then(Value::as_str) == Some("approve")
        && let (Some(id), Some(read)) = (number("id"), number("read"))
        && super::issue_authors::set_since(w.conn(), id, read).map_err(internal)?
    {
        return Err(refuse(
            ErrorKind::Stale,
            format!(
                "{} was set after the read shown ({read}) of range {id} began",
                super::settings::ISSUE_AUTHORS_KEY
            ),
            "makibad reads the range again by itself; look at it again then (makiba range approve shows it) and approve that",
        ));
    }
    Ok(Value::Null)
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
        write_event(
            w,
            "config_set",
            actor,
            None,
            &json!({"project": project, "key": key, "value": value}),
        )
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
    let of_pr = "json_valid(payload_json)
                 AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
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
    write_event(
        w,
        "merge_dequeued",
        "makibad",
        Some(task),
        &json!({"repo": repo, "pr": pr, "head": head, "attempt": attempt,
                "why": why, "reason": reason}),
    )?;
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
    let id = write_event(
        w,
        "merge_dequeued",
        "makibad",
        Some(task),
        &json!({"repo": repo, "pr": pr, "head": head, "attempt": attempt,
                "why": "unmergeable", "reason": null, "ahead": ahead}),
    )?;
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
    // Issue 2476 (step S-29): nor while a question of a task that follows it waits for the person.
    if let Some(a) = super::auto_merge::answer_waits(w.conn(), repo, pr).map_err(internal)? {
        return Err(answer_refusal(repo, pr, &a));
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
/// newest `queue_readiness` is `update` or `hold`, with that record and the refusal it makes; or it
/// is a `ready` that a merge hold put behind a pull request told ready since (Issue 2689,
/// `prwatch::overtaken`), until the head is judged again. Issue 2042: `refuse_request` reads it
/// again to record such a refusal as `refuse_unready` does.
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
    let short = &head[..head.len().min(7)];
    let refusal = match r.verdict.as_str() {
        "update" | "hold" => refuse(
            ErrorKind::Conflict,
            format!(
                "{repo}#{pr} at {short} is not ready for the queue (makibad's queue_readiness {}: {}); nothing was judged or sent",
                r.id,
                r.reason.as_deref().unwrap_or("update")
            ),
            "wait for its update and the new head's notices; a conflict the update could not resolve goes to the worker",
        ),
        "ready" => {
            let all = super::prwatch::followed(c, None)?;
            let Some(f) = all.iter().find(|f| f.task == task) else {
                return Ok(None);
            };
            if !super::prwatch::overtaken(c, &all, f, &head, r.id)? {
                return Ok(None);
            }
            refuse(
                ErrorKind::Conflict,
                format!(
                    "{repo}#{pr} at {short} is judged again for the queue: another pull request was told ready while it was under a merge hold (its queue_readiness {} is from before that); nothing was judged or sent",
                    r.id
                ),
                "wait for the head's next queue-readiness notice; makibad asks for a ready head itself",
            )
        }
        _ => return Ok(None),
    };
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

/// Issue 2476 (step S-29): the refusal of a merge of `repo#pr` while the question `a` waits.
fn answer_refusal(repo: &str, pr: i64, a: &super::auto_merge::AnswerWait) -> DoorError {
    let (entry, task, short) = (a.entry, &a.task, &a.head[..a.head.len().min(7)]);
    if a.answered {
        refuse(
            ErrorKind::Conflict,
            format!(
                "{repo}#{pr} at {short} waits for a new head: the person answered pending entry {entry} of {task} other than yes, and no head was pushed since; nothing was judged or sent"
            ),
            "the worker builds on the person's answer and pushes a new head; makibad asks for its merge itself once it is ready",
        )
    } else {
        refuse(
            ErrorKind::Conflict,
            format!(
                "{repo}#{pr} at {short} waits for the person's answer to pending entry {entry} of {task}; nothing was judged or sent"
            ),
            "makibad asks for its merge itself once the entry is answered yes, withdrawn or set aside; an answer other than yes waits for a new head",
        )
    }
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
    // The event that says why, its task, and its payload but the command.
    let (kind, task, payload) = match hold_stands(w.conn(), repo, pr) {
        Ok(Some(h)) if h.refusal == e => (
            "merge_request_held",
            h.task.clone(),
            json!({"task_id": h.task, "repo": repo, "pr": pr, "head": h.head,
                   "hold": h.hold, "by": actor}),
        ),
        _ => match super::auto_merge::answer_waits(w.conn(), repo, pr) {
            // Issue 2476: a request refused for a question that waits for the person.
            Ok(Some(a)) if answer_refusal(repo, pr, &a) == e => (
                "merge_request_unanswered",
                a.task.clone(),
                json!({"task_id": a.task, "repo": repo, "pr": pr, "head": a.head,
                       "pending_id": a.entry, "answered": a.answered, "by": actor}),
            ),
            _ => {
                if let Some((task, head, u)) = readiness_refused(w.conn(), repo, pr, &e) {
                    return refuse_unready(w, actor, args, idem, &task, (repo, pr, &head), u);
                }
                let _ = record(w, actor, "merge", args, idem, &r);
                return r;
            }
        },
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
        let mut payload = payload;
        payload["command_id"] = json!(command);
        write_event(w, kind, actor, Some(&task), &payload)?;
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
        write_event(
            w,
            "merge_request_unready",
            actor,
            Some(task),
            &json!({"command_id": command, "task_id": task, "repo": repo,
                    "pr": pr, "head": head, "readiness": u.readiness,
                    "verdict": u.verdict, "by": actor}),
        )?;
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

/// Issue 2401: the line of the gate's reason that names the build manifests the test commit
/// declares (`gate::Verdict::build`); it holds nothing.
pub fn build_line(paths: &[String]) -> String {
    format!(
        "the test commit changes build manifests it declares ({}): {}",
        super::gate::BUILD_TRAILER,
        paths.join(", ")
    )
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
        // Issue 2395: under `limits` makibad checks the signature itself; the entry's words say so.
        if j.limits {
            context["limits"] = json!(true);
        }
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
    let event = write_event(
        w,
        "stop_passed",
        crate::spec::AGENT_PERSON,
        task.as_deref(),
        &json!({
            "pending_id": id, "holder": holder, "case": pass["case"], "case_sum": sum,
            "note": null,
        }),
    )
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

/// Issue 2503: whether the worker of `task` is still on it: its run is open and has not reported
/// done (queued, in use, suspended or parked; `review` is a done report's), and its newest report
/// is not done (none counts as not done).
fn on_task(w: &StateWriter, task: &str) -> rusqlite::Result<bool> {
    w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM runs WHERE task_id = ?1
                         AND status IN ('queued', 'in_use', 'suspended', 'parked'))
            AND coalesce((SELECT kind != 'report_done' FROM messages WHERE sender = ?2
                           AND kind IN ('report_done', 'report_blocked')
                           ORDER BY id DESC LIMIT 1), 1)",
        params![task, crate::spec::worker_agent_id(task)],
        |r| r.get(0),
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
            let event = write_event(
                w,
                "stop_passed",
                "person",
                Some(task),
                &json!({
                    "pending_id": entry, "holder": crate::stop_pass::HOLDER_MERGE,
                    "case": p["case"], "case_sum": p["case_sum"], "note": null,
                }),
            )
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
    let attempt = write_event(w, "merge_attempted", actor, Some(task), &payload)
        .map_err(|e| e.to_string())?;
    if let Some((event, _, sum)) = &j.pass {
        write_event(
            w,
            "stop_pass_used",
            "makibad",
            Some(task),
            &json!({
                "pass_event": event, "holder": crate::stop_pass::HOLDER_GATE, "case_sum": sum,
                "where": {"merge_attempted": attempt},
            }),
        )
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
            write_event(
                w,
                "stop_pass_used",
                "makibad",
                Some(task),
                &json!({
                    "pass_event": event, "holder": crate::stop_pass::HOLDER_LANGUAGE,
                    "case_sum": sum, "where": {"merge_attempted": attempt},
                }),
            )
            .map_err(|e| e.to_string())?;
        }
    }
    if let Some((event, sum)) = &merge_pass {
        write_event(
            w,
            "stop_pass_used",
            "makibad",
            Some(task),
            &json!({
                "pass_event": event, "holder": crate::stop_pass::HOLDER_MERGE, "case_sum": sum,
                "where": {"merge_attempted": attempt},
            }),
        )
        .map_err(|e| e.to_string())?;
    }
    if let Some((event, sum)) = &authorized_pass {
        write_event(
            w,
            "stop_pass_used",
            "makibad",
            Some(task),
            &json!({
                "pass_event": event, "holder": crate::stop_pass::HOLDER_ACCEPTANCE,
                "case_sum": sum, "where": {"merge_attempted": attempt},
            }),
        )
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
/// checked by the acceptance job, from the base's `.github/acceptance-approvers`, or, under
/// `repository_mode` `limits`, by the merge gate against the person's approval key (Issue 2395).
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
    write_event(
        w,
        "stop_passed",
        "person",
        Some(task),
        &json!({
            "pending_id": id, "holder": crate::stop_pass::HOLDER_ACCEPTANCE,
            "case": p["case"], "case_sum": p["case_sum"], "note": null,
        }),
    )?;
    let event = write_event(
        w,
        "acceptance_approved",
        actor,
        Some(task),
        &json!({
            "repo": repo, "github_repo": j.github_repo, "pr": pr, "head": head,
            "method": method, "failures": super::gate::failures_digest(&j.failures),
            "set": j.failures, "warnings": warnings, "pending_id": id, "comment": comment,
            "gate_event": j.event, "task_id": task,
        }),
    )?;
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
    // Issue 2657: after a refusal for an unfinished run or check, read from that refusal's record.
    // A rerun's watch that began while the gate ran leaves the head to that watch's result.
    if let Some(gate) = args["auto"]["after_ci"].as_i64() {
        let due = super::auto_merge::ci_due(w.conn(), repo, pr, head, gate).map_err(internal)?;
        let finished = args["auto"]["ci_finished"] == json!(true);
        // A request made because the hour was over: a CI result since has started it again. No
        // wait is left (`None`) when this gate judged the head by its finished runs.
        let waits_on = !finished
            && super::auto_merge::ci_wait_over(w.conn(), repo, pr, head).map_err(internal)?
                == Some(false);
        return match due {
            Some(d)
                if d.readiness == args["auto"]["readiness"].as_i64()
                    && !(d.watching && finished)
                    && !waits_on =>
            {
                Ok(())
            }
            _ => Err(refuse(
                ErrorKind::Conflict,
                format!(
                    "{repo}#{pr} at {head} no longer waits to be asked again once its CI has finished; nothing was recorded"
                ),
                "",
            )),
        };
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
    // Issue 2252: after a `tests_edited` refusal a yes covers, read from that refusal's record.
    let after_tests = args["auto"]["after_tests"].as_i64();
    // Issue 2511: after a refusal that waited for a diff round, read from that refusal's record.
    let after_round = args["auto"]["after_round"].as_i64();
    let Some(wt) = super::auto_merge::waiting_after(
        w.conn(),
        repo,
        pr,
        head,
        after_gate,
        after_tests,
        after_round,
    )
    .map_err(internal)?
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
    // Issue 2252: asked again on the same yes that covers the same refusal.
    let tests = wt.after_tests.as_ref();
    if after_tests != tests.map(|t| t.gate)
        || args["auto"]["tests_yes"].as_i64() != tests.map(|t| t.entry)
    {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "{repo}#{pr} at {head} no longer waits to be asked again on that yes; nothing was recorded"
            ),
            "",
        ));
    }
    // Issue 2511: asked again on the same done report after the same refusal.
    let round = wt.after_round.as_ref();
    if after_round != round.map(|r| r.gate)
        || args["auto"]["round_report"].as_i64() != round.map(|r| r.report)
    {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "{repo}#{pr} at {head} no longer waits to be asked again on that done report; nothing was recorded"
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
        // Issue 2476: a question put to the person while the gate read GitHub refuses the request
        // before any exit below commits it, as `merge_check` would have before the gate.
        match super::auto_merge::answer_waits(w.conn(), &repo, pr) {
            Ok(None) => {}
            Ok(Some(a)) => {
                let _ = w.rollback();
                let e = answer_refusal(&repo, pr, &a);
                return if auto {
                    Err(e)
                } else {
                    refuse_request(&w, actor, args, idem, &repo, pr, e)
                };
            }
            Err(e) => {
                let _ = w.rollback();
                return Err(internal(e));
            }
        }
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
        // Issue 2857: the check below, made before the gate judges for a request that follows a
        // refusal that waited for a round: the gate may tell the worker to run one, which takes
        // the run out of review, and the report asked on would then not be found. The gate's own
        // record of this request is not there yet either, so another request's is seen.
        let after_round = auto && args["auto"]["after_round"].is_i64();
        if after_round && let Err(e) = auto_still_waits(&w, args, &repo, pr, &head) {
            let _ = w.rollback();
            return Err(e);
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
        if auto
            && !after_round
            && let Err(e) = auto_still_waits(&w, args, &repo, pr, &head)
        {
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
        // Issue 2657: so does one after a refusal for an unfinished run, until its wait is over.
        if auto && args["auto"]["after_ci"].is_i64() && j.verdict == "unavailable" {
            match super::auto_merge::ci_wait_over(w.conn(), &repo, pr, &head) {
                Ok(Some(false)) => {
                    let _ = w.rollback();
                    return Err(refuse(ErrorKind::Conflict, j.reason, ""));
                }
                Ok(_) => {}
                Err(e) => {
                    let _ = w.rollback();
                    return Err(internal(e));
                }
            }
        }
        if !j.allow {
            let (status, recorded) = merge_refusal(&j.verdict);
            let mut answer = json!({"status": status, "verdict": j.verdict, "allow": false, "reason": j.reason,
                                    "mode": j.mode, "repo": repo, "pr": pr, "head": head});
            if let Some(waits) = j.answer.get("waits") {
                answer["waits"] = waits.clone();
            }
            if let Some(round) = j.answer.get("waits_for_round") {
                answer["waits_for_round"] = round.clone();
            }
            if let Some(ci) = j.answer.get("waits_for_ci") {
                answer["waits_for_ci"] = ci.clone();
            }
            if let Some(again) = j.answer.get("ask_again") {
                answer["ask_again"] = again.clone();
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
                        // before and one now, or another set) takes the new reading in place, and
                        // so does one whose warnings are not the reading's (Issue 2810).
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
                        if fresh["approval"] != *c.approval_raw() || j.warnings != c.warnings() {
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
        let idem = match (
            args["auto"]["again_of"].as_i64(),
            args["auto"]["tests_yes"].as_i64(),
        ) {
            (Some(ended), _) => super::auto_merge::again_idem(repo, pr, head, ended),
            // Issue 2252.
            (None, Some(entry)) => super::auto_merge::tests_idem(repo, pr, head, entry),
            // Issue 2511.
            _ => match (
                args["auto"]["round_report"].as_i64(),
                args["auto"]["after_ci"].as_i64(),
            ) {
                (Some(report), _) => super::auto_merge::round_idem(repo, pr, head, report),
                // Issue 2657.
                (None, Some(gate)) => super::auto_merge::ci_idem(repo, pr, head, gate),
                (None, None) => {
                    super::auto_merge::idem(repo, pr, head, args["auto"]["after_gate"].as_i64())
                }
            },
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
            // Issue 2865: nothing to deal with when the state only changed meanwhile.
            let again = j.answer.get("ask_again");
            let next = if again.is_some() {
                "The state changed while the gate judged it, so nothing is settled. The entry stays open: call merge again for that head. The gate then refuses the head, or brings the entry up to date for the person to approve again, or, if nothing needs their approval any more or if an approval they gave before covers it, merges."
            } else {
                "The entry stays open; deal with the cause, then the person approves it again."
            };
            let told = notice(
                &w,
                crate::spec::AGENT_SECRETARY,
                &task,
                &format!(
                    "{what} the person's approval of pending merge entry {id} ({repo}#{pr} at {}): {}. {next}",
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
            if let Some(again) = again {
                answer["ask_again"] = again.clone();
            }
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
                let id = write_event(w, "merge_order_set", actor, task.as_deref(), &payload)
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

/// Issue 2266: `held`, a hold's answer, with `push_under_way` naming makibad's own push of a head
/// the worker of `task` reported, while one is accepted (the oldest): its job may have started
/// already, and a hold read at its start cannot stop it then.
fn with_push_under_way(c: &Connection, task: &str, mut held: Value) -> rusqlite::Result<Value> {
    let under_way: Option<i64> = c.query_row(
        "SELECT min(id) FROM commands WHERE verb = 'push' AND actor = 'makibad'
           AND status = 'accepted' AND json_valid(args_json)
           AND json_extract(args_json, '$.task') = ?1
           AND json_type(args_json, '$.reported') = 'text'",
        [task],
        |r| r.get(0),
    )?;
    if let Some(id) = under_way {
        held["push_under_way"] = json!(id);
    }
    Ok(held)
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
            // Issue 2935: a yes to the design does nothing else, and this one would lift the hold.
            if context["kind"] == "design" && design_approval::design_first(w.conn(), &task)? {
                return Ok(Err(refuse(
                    ErrorKind::Conflict,
                    format!(
                        "the design of {task}, a design-first task, is not asked through a hold, \
                         whose yes would also lift it; nothing was recorded"
                    ),
                    "ask for the design with pending add and escalate",
                )));
            }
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
                        return Ok(Ok(answer(with_push_under_way(
                            w.conn(),
                            &task,
                            json!({"status": "held", "hold": hold, "pending_id": id}),
                        )?)));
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
                    .and_then(|()| missing_entry_words(w.conn(), id))
                    .and_then(|()| missing_github_step(w.conn(), id))
            {
                return Ok(Err(e));
            }
            let hold = write_event(
                w,
                "merge_held",
                actor,
                Some(&task),
                &payload(json!({"keep": true, "pending_id": id})),
            )?;
            w.conn().execute(
                "UPDATE pending SET status = 'escalated',
                   context_json = json_set(context_json, '$.hold', ?1) WHERE id = ?2",
                params![hold, id],
            )?;
            super::belt::stopped(w, "makibad", id)?;
            return Ok(Ok(answer(with_push_under_way(
                w.conn(),
                &task,
                json!({"status": "held", "hold": hold, "pending_id": id}),
            )?)));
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
                    let id = write_event(w, "merge_held", actor, Some(&task), &payload(held))?;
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
                    detail: None,
                };
                let (id, _) = super::belt::hand_merge(w, &h, json!({}))?;
                return Ok(Ok(answer(
                    json!({"status": "asked", "pending_id": id, "hold": hold}),
                )));
            }
            let mut held =
                with_push_under_way(w.conn(), &task, json!({"status": "held", "hold": hold}))?;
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
        write_event(
            w,
            "merge_hold_lifted",
            actor,
            Some(&task),
            &payload(json!({"hold": hold})),
        )?;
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
