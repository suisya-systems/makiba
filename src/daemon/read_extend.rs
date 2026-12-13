//! A read a worker's sandbox or the hook worker-boundary refused (Issue 2043, slice 1 of #1996's
//! items 2 and 3): the worker names the path in its blocked report (`refused_read`), makibad
//! records what became of it (`read_refused`), and only the person's own yes opens it.
//!
//! `decide`, in the report's transaction, takes the path as spelled (`~/...` or absolute):
//!
//! - refused: it holds a comma (a read list is a comma list) or a character the sandbox reads as a
//!   pattern (`WILD`, in the spelling or the resolved path); `read_scope::crossing` refuses it;
//!   nothing is there (a launch keeps only what `read_scope::present` finds); the run's settings
//!   cannot be read; or a rebuild of those settings would not reopen it (`read_scope::places`
//!   splits it into parts or leaves it out, Issue 2044; `read_scope::allowed` drops it; or the
//!   hook's lists still refuse it with it added);
//! - listed: the settings the run's newest launch runs with already let it be read, so the list
//!   was not the cause and nothing changes;
//! - added (Issue 2080): its resolved path lies inside a place `read_scope::places` keeps for a
//!   `read_scope::TOOLS` entry (`tool_place`), and that place passes the same checks as exactly
//!   itself: makibad adds the place's spelling to the project's `read_paths` (`read_path_added`,
//!   actor makibad, no pending entry) and the run is relaunched (`RELAUNCH`); a run already
//!   relaunched for the place is refused instead. A place that fails a check is not added: the
//!   path goes on as below;
//! - stale: the project's `read_paths` holds it, or its tool place, already (another run's yes or
//!   add after this launch was prepared), so the run is relaunched once (`RELAUNCH`); a run
//!   already relaunched for it is refused instead;
//! - asked: anything else is one pending entry for the person (`ask`): a belt stop for a run of a
//!   range, else an escalated question of the run; one waiting entry per run and path.
//!
//! The person's yes (`granted`, called by the door's `answer`) runs the same checks again and adds
//! the path to the project's `read_paths` (`read_path_added`); the run then parks when idle and is
//! relaunched on its conversation, and its rebuilt settings hold the path (`RELAUNCH`, read by
//! `park`). Only the person answers such an entry, and never typed (`door`).
//!
//! Known limit: a credential-named file inside a tool place kept whole (a tree, a manager's lib
//! part) stays readable once the place is added, as it does for a project whose tool group
//! reopens the place (#2044's residual); a split bin folder's credential-named entry stays closed.

use crate::agents::read_scope::{self, Lists};
use crate::db::Result;
use crate::db::writer::{NewEvent, StateWriter};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The report's argument naming the refused path.
pub const ARG: &str = "refused_read";

/// The stop's line (`pending.context_json` `stop_line`) and the context key of the path.
pub const LINE: &str = "read_path";

/// The characters Claude Code's sandbox reads as a pattern in a path entry (as `prepare` keeps
/// them out of the secretary's grants, Issue 2032).
const WILD: [char; 4] = ['*', '?', '[', ']'];

/// A run `r` is to be relaunched for a grown read list: it has a `read_path_added` of its own, or
/// a `read_refused` of outcome `stale`, newer than its newest `run_unparked` and
/// `worker_spawned`. Read by `park` as one more reason to park a run when idle.
pub const RELAUNCH: &str = "EXISTS (SELECT 1 FROM events x WHERE x.run_id = r.id
       AND (x.kind = 'read_path_added'
            OR (x.kind = 'read_refused' AND json_extract(x.payload_json, '$.outcome') = 'stale'))
       AND x.id > coalesce((SELECT max(u.id) FROM events u WHERE u.run_id = r.id
                            AND u.kind IN ('run_unparked', 'worker_spawned')), 0))";

/// What became of a refused read.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Refused(String),
    Listed,
    /// Relaunched for a spelling the project lists already: the tool place holding the path,
    /// when it is one.
    Stale(Option<String>),
    Asked,
    /// The tool place holding the path, added by makibad itself (Issue 2080).
    Added(String),
}

impl Outcome {
    pub fn word(&self) -> &'static str {
        match self {
            Outcome::Refused(_) => "refused",
            Outcome::Listed => "listed",
            Outcome::Stale(_) => "stale",
            Outcome::Asked => "asked",
            Outcome::Added(_) => "added",
        }
    }

    /// The tool place the outcome is for, if any.
    fn place(&self) -> Option<&str> {
        match self {
            Outcome::Stale(p) => p.as_deref(),
            Outcome::Added(p) => Some(p),
            _ => None,
        }
    }

    /// The line the report carries for the secretary.
    pub fn line(&self, path: &str) -> String {
        match self {
            Outcome::Refused(why) => format!(
                "[makiba] The refused read of {path} is not opened: {why}. Nothing is asked of the person; the worker goes on without it or you decide."
            ),
            Outcome::Listed => format!(
                "[makiba] The worker's settings already let {path} be read, so its read list was not the cause; nothing is changed."
            ),
            Outcome::Stale(None) => format!(
                "[makiba] {path} is in the project's read_paths already: makibad relaunches the worker with it once it is idle. Send it nothing meanwhile."
            ),
            Outcome::Stale(Some(place)) => format!(
                "[makiba] {path} lies inside the tool place {place}, which is in the project's read_paths already: makibad relaunches the worker with it once it is idle. Send it nothing meanwhile."
            ),
            Outcome::Asked => format!(
                "[makiba] {path} is put to the person as a pending entry; only the person's yes adds it to the project's read_paths, and makibad then relaunches the worker with it."
            ),
            Outcome::Added(place) => format!(
                "[makiba] {path} lies inside the tool place {place}: makibad added {place} to the project's read_paths by itself and relaunches the worker with it once it is idle. Nothing is asked of the person; send the worker nothing meanwhile."
            ),
        }
    }
}

/// The state folder: the folder of the database `c` is open on.
fn state_dir(c: &Connection) -> Option<PathBuf> {
    let db = c.path().filter(|p| !p.is_empty())?;
    Path::new(db).parent().map(Path::to_path_buf)
}

/// The settings file the newest launch of `task` runs with, as `prepare` writes it.
fn settings_of(c: &Connection, task: &str) -> Option<Value> {
    let file = state_dir(c)?.join("settings").join(format!("{task}.json"));
    serde_json::from_slice(&std::fs::read(file).ok()?).ok()
}

/// The project slug of the run of `task`.
fn project_of(c: &Connection, task: &str) -> Result<Option<String>> {
    Ok(c.query_row(
        "SELECT p.slug FROM runs r JOIN projects p ON p.id = r.project_id WHERE r.task_id = ?1",
        [task],
        |r| r.get(0),
    )
    .optional()?)
}

/// Why `path` may not be opened for a run whose settings are `settings`, or its resolved path:
/// the checks of the report and of the yes alike.
fn opens(
    path: &str,
    home: &Path,
    settings: Option<&Value>,
) -> std::result::Result<PathBuf, String> {
    if path.contains(',') {
        return Err("a read list entry holds no comma".into());
    }
    if path.contains(WILD) {
        return Err("the sandbox reads * ? [ ] in a path as a pattern".into());
    }
    if let Some(why) = read_scope::crossing(path, home) {
        return Err(why);
    }
    // `present` finds a link itself; what it points at must be there too (a dangling link, or a
    // target removed since the report, opens nothing).
    let Some(resolved) = read_scope::present(home, path).filter(|p| p.exists()) else {
        return Err("nothing is there, so a launch would not reopen it".into());
    };
    if resolved.to_string_lossy().contains(WILD) {
        return Err(format!(
            "it resolves to {}, which the sandbox would read as a pattern",
            resolved.display()
        ));
    }
    // Issue 2044: a relaunch reopens a kept line as `read_scope::places` gives it; a path it would
    // split into parts or leave out would not be reopened as granted.
    if read_scope::places(home, path).0 != [resolved.clone()] {
        return Err(format!(
            "a relaunch would not reopen {path} as one place: it is reopened only as its parts, or left out"
        ));
    }
    let Some(settings) = settings else {
        return Err("the run's settings cannot be read".into());
    };
    let deny: Vec<String> = settings
        .pointer("/sandbox/filesystem/denyRead")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(String::from)
        .collect();
    let scope = read_scope::allowed(
        &[],
        std::slice::from_ref(&resolved),
        &deny,
        home,
        Path::new(read_scope::MOUNT_ROOT),
    );
    if let Some((_, met)) = scope.left.first() {
        return Err(format!(
            "a relaunch would not reopen it: it meets {}",
            met.display()
        ));
    }
    let mut grown = settings.clone();
    if let Some(allow) = grown
        .pointer_mut("/sandbox/filesystem/allowRead")
        .and_then(Value::as_array_mut)
    {
        allow.push(json!(resolved.to_string_lossy()));
    } else {
        grown["sandbox"]["filesystem"]["allowRead"] = json!([resolved.to_string_lossy()]);
    }
    if !Lists::of(&grown, home).may_read(&resolved) {
        return Err("a relaunch would not reopen it: the run's read lists still refuse it".into());
    }
    Ok(resolved)
}

/// Whether the run of `task` was relaunched for `path` already: a `read_refused` `stale` of it
/// (or of its tool place, `place`) or a `read_path_added` of it older than the run's newest
/// `worker_spawned`.
fn relaunched_for(c: &Connection, task: &str, path: &str) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events x JOIN runs r ON r.id = x.run_id
           WHERE r.task_id = ?1
             AND (json_extract(x.payload_json, '$.path') = ?2
                  OR json_extract(x.payload_json, '$.place') = ?2)
             AND (x.kind = 'read_path_added'
                  OR (x.kind = 'read_refused'
                      AND json_extract(x.payload_json, '$.outcome') = 'stale'))
             AND x.id < coalesce((SELECT max(s.id) FROM events s WHERE s.run_id = r.id
                                  AND s.kind = 'worker_spawned'), 0))",
        params![task, path],
        |r| r.get(0),
    )?)
}

/// The spelling of the tool place that holds `resolved` (Issue 2080): the first place
/// `read_scope::places` keeps for a `read_scope::TOOLS` entry that holds it and that `opens` lets
/// through as exactly itself, spelled as the entry when it is the entry itself, else under the
/// entry's spelling (a manager's part, a split bin folder's plain file), else under `~/` or
/// absolute. `None` when no such place holds it.
fn tool_place(home: &Path, resolved: &Path, settings: Option<&Value>) -> Option<String> {
    let real_home = crate::hooks::worker_boundary::resolve(home);
    for t in read_scope::TOOLS {
        let entry = read_scope::spelled(t);
        let (kept, _) = read_scope::places(home, &entry);
        let at = read_scope::present(home, &entry);
        for place in kept.iter().filter(|p| resolved.starts_with(p)) {
            let spelling = match &at {
                Some(a) if a == place => entry.clone(),
                Some(a) if place.starts_with(a) => match place.strip_prefix(a) {
                    Ok(rel) => format!("{entry}/{}", rel.to_string_lossy()),
                    Err(_) => continue,
                },
                _ => match place.strip_prefix(&real_home) {
                    Ok(rel) => format!("~/{}", rel.to_string_lossy()),
                    Err(_) => place.to_string_lossy().into_owned(),
                },
            };
            if opens(&spelling, home, settings).as_ref() == Ok(place) {
                return Some(spelling);
            }
        }
    }
    None
}

/// What becomes of the read of `path` the worker of `task` reports refused (reads only).
pub fn decide(c: &Connection, task: &str, path: &str) -> Result<Outcome> {
    let Some(home) = read_scope::home() else {
        return Ok(Outcome::Refused("no home folder is known".into()));
    };
    let settings = settings_of(c, task);
    let resolved = match opens(path, &home, settings.as_ref()) {
        Ok(p) => p,
        Err(why) => return Ok(Outcome::Refused(why)),
    };
    if let Some(s) = &settings
        && Lists::of(s, &home).may_read(&resolved)
    {
        return Ok(Outcome::Listed);
    }
    let Some(project) = project_of(c, task)? else {
        return Ok(Outcome::Refused("the run has no project".into()));
    };
    // Issue 2080: inside a tool place, the place is added by makibad, once per run and place.
    if let Some(place) = tool_place(&home, &resolved, settings.as_ref()) {
        if relaunched_for(c, task, &place)? {
            return Ok(Outcome::Refused(
                "the worker was relaunched for it once already, so the refusal has another cause"
                    .into(),
            ));
        }
        if super::project::reads_of(c, &project)?.contains(&place) {
            return Ok(Outcome::Stale(Some(place)));
        }
        return Ok(Outcome::Added(place));
    }
    if super::project::reads_of(c, &project)?
        .iter()
        .any(|p| p == path)
    {
        if relaunched_for(c, task, path)? {
            return Ok(Outcome::Refused(
                "the worker was relaunched for it once already, so the refusal has another cause"
                    .into(),
            ));
        }
        return Ok(Outcome::Stale(None));
    }
    Ok(Outcome::Asked)
}

/// Record the outcome of the report `message` of `task` naming `path`, in the caller's
/// transaction, after the report's `worker_reported`; an `Asked` outcome puts the path to the
/// person first, an `Added` one adds its place after the record (`add`). Returns the pending entry
/// asked, if any.
pub fn record(
    w: &StateWriter,
    task: &str,
    message: i64,
    path: &str,
    outcome: &Outcome,
) -> Result<Option<i64>> {
    let pending = match outcome {
        Outcome::Asked => Some(ask(w, task, message, path)?),
        _ => None,
    };
    let mut payload = json!({
        "task_id": task, "message_id": message, "path": path, "outcome": outcome.word(),
    });
    if let Outcome::Refused(why) = outcome {
        payload["reason"] = json!(why);
    }
    if let Some(id) = pending {
        payload["pending_id"] = json!(id);
    }
    if let Some(place) = outcome.place() {
        payload["place"] = json!(place);
    }
    w.append_event(&NewEvent {
        kind: "read_refused",
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: Some(task),
        ..Default::default()
    })?;
    if let Outcome::Added(place) = outcome {
        add(
            w,
            "makibad",
            task,
            place,
            json!({"refused_path": path, "message_id": message}),
        )?;
    }
    Ok(pending)
}

/// Add `path` to the project of `task`'s `read_paths` when it is not there, and record
/// `read_path_added` by `actor` with `more` in its payload, in the caller's transaction. `false`
/// when the run has no project (nothing is written).
fn add(w: &StateWriter, actor: &str, task: &str, path: &str, more: Value) -> Result<bool> {
    let Some(project) = project_of(w.conn(), task)? else {
        return Ok(false);
    };
    let mut list = super::project::reads_of(w.conn(), &project)?;
    if !list.iter().any(|p| p == path) {
        list.push(path.to_string());
        super::project::set_reads(w, actor, &project, &list.join(","))?;
    }
    let mut payload = json!({"task_id": task, "project": project, "path": path});
    if let (Some(p), Some(m)) = (payload.as_object_mut(), more.as_object()) {
        p.extend(m.clone());
    }
    w.append_event(&NewEvent {
        kind: "read_path_added",
        actor: Some(actor),
        payload: Some(&payload),
        run_task_id: Some(task),
        ..Default::default()
    })?;
    Ok(true)
}

/// The person's entry for `path` of `task`: the run's escalated one for the same path when one
/// stands, else a new one (a belt stop for a run of a range).
fn ask(w: &StateWriter, task: &str, message: i64, path: &str) -> Result<i64> {
    let standing: Option<i64> = w
        .conn()
        .query_row(
            "SELECT p.id FROM pending p JOIN runs r ON r.id = p.run_id
             WHERE r.task_id = ?1 AND p.status = 'escalated' AND json_valid(p.context_json)
               AND json_extract(p.context_json, '$.read_path') = ?2
             ORDER BY p.id DESC LIMIT 1",
            params![task, path],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = standing {
        return Ok(id);
    }
    let (range, project): (Option<i64>, Option<String>) = w.conn().query_row(
        "SELECT r.range_id, p.slug FROM runs r LEFT JOIN projects p ON p.id = r.project_id
         WHERE r.task_id = ?1",
        [task],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let project = project.unwrap_or_default();
    let question = format!(
        "Should the workers of project {project} read {path}? Task {task}'s worker stopped because its sandbox refused to read it."
    );
    let background = format!(
        "The path is outside every read list of the project. makibad refuses paths no read list reaches (/mnt, ~/.ssh, ~/.aws, ~/.docker, credential files); {path} is none of them."
    );
    let if_yes = format!(
        "makibad adds {path} to project {project}'s read_paths and relaunches the worker with it; every later worker of the project reads it too."
    );
    let if_no = "Nothing opens; the worker goes on without it.".to_string();
    let recommend = "None: makiba cannot tell whether the task needs it.";
    let why = "Only the worker knows what it needed the path for.";
    if let Some(range) = range {
        let (id, _) = super::belt::stop(
            w,
            &super::belt::Stop {
                range,
                task: Some(task),
                line: LINE,
                key: format!("{LINE}:{task}:{message}"),
                question,
                background,
                if_yes,
                if_no,
                recommend,
                why,
                recommend_answer: "none",
                more: json!({"owner": true, "read_path": path, "project": project}),
            },
        )?;
        return Ok(id);
    }
    let context = json!({
        "stop_line": LINE, "by": "makibad", "to": crate::spec::AGENT_PERSON, "owner": true,
        "read_path": path, "project": project, "background": background, "if_yes": if_yes,
        "if_no": if_no, "recommend": recommend, "why": why, "recommend_answer": "none",
    });
    w.conn().execute(
        "INSERT INTO pending (run_id, kind, question, context_json, status)
         VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'question', ?2, ?3, 'escalated')",
        params![task, question, context.to_string()],
    )?;
    let id = w.conn().last_insert_rowid();
    super::door::notice(
        w,
        crate::spec::AGENT_SECRETARY,
        task,
        &format!(
            "Pending entry {id} is escalated for the person: {question} Put it to the person; only the person answers it, never typed."
        ),
    )?;
    Ok(id)
}

/// The path pending entry `id` asks about, when it is such an entry.
pub fn entry_path(c: &Connection, id: i64) -> rusqlite::Result<Option<String>> {
    c.query_row(
        "SELECT json_extract(context_json, '$.read_path') FROM pending
         WHERE id = ?1 AND json_valid(context_json)",
        [id],
        |r| r.get::<_, Option<String>>(0),
    )
    .optional()
    .map(Option::flatten)
}

/// The person's yes to entry `id` of `task` asking about `path`, in the caller's transaction:
/// `Err` with why when a check of the report refuses it now (nothing is written); else the path
/// joins the project's `read_paths` with `read_path_added`.
pub fn granted(
    w: &StateWriter,
    actor: &str,
    task: &str,
    id: i64,
    path: &str,
) -> Result<std::result::Result<(), String>> {
    let Some(home) = read_scope::home() else {
        return Ok(Err("no home folder is known".into()));
    };
    if let Err(why) = opens(path, &home, settings_of(w.conn(), task).as_ref()) {
        return Ok(Err(why));
    }
    if !add(w, actor, task, path, json!({"pending_id": id}))? {
        return Ok(Err("the run has no project".into()));
    }
    Ok(Ok(()))
}

/// The path a relaunch of `task` is for (`RELAUNCH`), told to the woken worker: the tool place of a
/// `stale` on the tool route, else the path recorded.
pub fn relaunch_cause(c: &Connection, task: &str) -> rusqlite::Result<Option<String>> {
    c.query_row(
        "SELECT coalesce(json_extract(x.payload_json, '$.place'),
                         json_extract(x.payload_json, '$.path'))
         FROM events x JOIN runs r ON r.id = x.run_id
         WHERE r.task_id = ?1
           AND (x.kind = 'read_path_added'
                OR (x.kind = 'read_refused'
                    AND json_extract(x.payload_json, '$.outcome') = 'stale'))
           AND x.id > coalesce((SELECT max(u.id) FROM events u WHERE u.run_id = r.id
                                AND u.kind IN ('run_unparked', 'worker_spawned')), 0)
         ORDER BY x.id DESC LIMIT 1",
        [task],
        |r| r.get::<_, Option<String>>(0),
    )
    .optional()
    .map(Option::flatten)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(home: &Path, deny: &[&str], allow: &[&Path]) -> Value {
        let mut d: Vec<String> = vec![home.display().to_string(), "/mnt".into()];
        d.extend(deny.iter().map(|s| s.to_string()));
        json!({"sandbox": {"filesystem": {
            "denyRead": d,
            "allowRead": allow.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        }}})
    }

    #[test]
    fn a_link_to_nothing_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir_all(home.join("target")).unwrap();
        std::os::unix::fs::symlink(home.join("target"), home.join("link")).unwrap();
        std::os::unix::fs::symlink(home.join("never"), home.join("dangling")).unwrap();
        let s = settings(&home, &[], &[]);
        assert_eq!(opens("~/link", &home, Some(&s)), Ok(home.join("target")));
        let why = opens("~/dangling", &home, Some(&s)).unwrap_err();
        assert!(why.contains("nothing is there"), "{why}");
        // A target removed after the report: the yes runs the same check.
        std::fs::remove_dir(home.join("target")).unwrap();
        let why = opens("~/link", &home, Some(&s)).unwrap_err();
        assert!(why.contains("nothing is there"), "{why}");
    }

    #[test]
    fn a_path_a_rebuild_would_not_reopen_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir_all(home.join("data/inner")).unwrap();
        let denied = home.join("data/inner").display().to_string();
        let s = settings(&home, &[&denied], &[]);
        let why = opens("~/data", &home, Some(&s)).unwrap_err();
        assert!(why.contains("would not reopen"), "{why}");
        let ok = settings(&home, &[], &[]);
        assert_eq!(opens("~/data", &home, Some(&ok)), Ok(home.join("data")));
        assert!(opens("~/data", &home, None).is_err());
    }

    #[test]
    fn a_run_relaunched_for_a_path_is_not_relaunched_again() {
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        w.upsert_run(&crate::db::writer::RunUpsert {
            task_id: "t",
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let event = |kind: &str, payload: Value| {
            w.append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some("t"),
                ..Default::default()
            })
            .unwrap();
        };
        event(
            "read_refused",
            json!({"task_id": "t", "path": "~/d", "outcome": "stale"}),
        );
        assert!(!relaunched_for(w.conn(), "t", "~/d").unwrap());
        event("worker_spawned", json!({"task_id": "t", "spawn_id": "s2"}));
        assert!(relaunched_for(w.conn(), "t", "~/d").unwrap());
        assert!(!relaunched_for(w.conn(), "t", "~/e").unwrap());
    }
}
