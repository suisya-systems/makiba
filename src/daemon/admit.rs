//! Files the push refused, let through on the person's own yes (Issue 2185, line S-27).
//!
//! The push's check of the content leaving a run (`tracked_files::push_check`) refuses a blob no
//! file tool wrote; a screenshot or a build output a project keeps (an STL, a PNG) is such a
//! blob. When it refuses, the push records what it refused, exactly as it judged it
//! (`push_content_refused`: the head and base it judged, and each file's path, blob id, size and
//! first commit).
//!
//! - `ask` (the secretary's `admit`, in the door's transaction): the run is open; the task's
//!   newest `push_content_refused` is put to the person as one entry (an escalated question, or a
//!   belt stop for a run of a range), whose context keeps that list (`admit`). No git runs here:
//!   the list is the push's own. An entry of the task that still waits is answered again.
//! - only the person answers it, never typed (the door's `transfer_refusal`);
//! - `granted` (the person's yes, from the door's `answer`): `files_admitted` is recorded from the
//!   entry's own list, the worker is told and woken. The push then lets those blob ids through for
//!   the task (`tracked_files::Ledger::approved`), at any path; a changed byte is a new blob and
//!   is refused again. A no or a withdrawal records nothing.

use crate::db::Result;
use crate::db::writer::{StateWriter, write_event};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

/// The line of an admit's pending entry (`context_json` `stop_line`), and its context key.
pub const LINE: &str = "admit";

/// The most files one entry puts to the person.
pub const MAX_FILES: usize = 200;

/// Issue 2846: whether a file of the list is a symbolic link (`tracked_files::push_judged`).
fn is_link(file: &Value) -> bool {
    file["link"] == true
}

/// One line of the card per file, and the secretary's reason last (`PendingContext::own`). Issue
/// 2867: a line begins with the kind, which the name after it cannot imitate: it is in quotes, a
/// quote, a line break and what does not print in it escaped.
pub fn shown(files: &[Value], reason: &str) -> Vec<String> {
    let short = |v: &Value| {
        let s = v.as_str().unwrap_or_default();
        s[..s.len().min(12)].to_string()
    };
    let mut lines: Vec<String> = files
        .iter()
        .map(|f| {
            format!(
                "{} {:?}: {} bytes, blob {}, commit {}",
                if is_link(f) { "symbolic link" } else { "file" },
                f["path"].as_str().unwrap_or_default(),
                f["size"].as_u64().unwrap_or_default(),
                short(&f["blob"]),
                short(&f["commit"]),
            )
        })
        .collect();
    lines.push(format!("The secretary says: {reason}"));
    lines
}

/// Whether pending entry `id` is an admit's.
pub fn is_entry(c: &Connection, id: i64) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending WHERE id = ?1 AND json_valid(context_json)
                          AND json_extract(context_json, '$.stop_line') = 'admit')",
        [id],
        |r| r.get(0),
    )
}

/// The secretary's `admit` of `task` for `reason`, in the door's transaction: `Err` with why when
/// it is refused, else the pending entry put to the person.
pub fn ask(
    w: &StateWriter,
    task: &str,
    reason: &str,
) -> Result<std::result::Result<Value, String>> {
    let c = w.conn();
    let run: Option<(String, Option<i64>)> = c
        .query_row(
            "SELECT status, range_id FROM runs WHERE task_id = ?1",
            [task],
            |r| r.try_into(),
        )
        .optional()?;
    let range = match run {
        None => return Ok(Err(format!("no task {task:?}"))),
        Some((status, _)) if ["completed", "abandoned"].contains(&status.as_str()) => {
            return Ok(Err(format!("the run of {task} is closed")));
        }
        Some((_, range)) => range,
    };
    let waiting: Option<i64> = c
        .query_row(
            "SELECT p.id FROM pending p JOIN runs r ON r.id = p.run_id
             WHERE r.task_id = ?1 AND p.status IN ('open', 'escalated') AND json_valid(p.context_json)
               AND json_extract(p.context_json, '$.stop_line') = 'admit'
             ORDER BY p.id DESC LIMIT 1",
            [task],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = waiting {
        return Ok(Ok(json!({"pending_id": id, "waiting": true})));
    }
    let refusal: Option<(i64, String)> = c
        .query_row(
            "SELECT id, payload_json FROM events WHERE kind = 'push_content_refused'
               AND json_extract(payload_json, '$.task_id') = ?1 ORDER BY id DESC LIMIT 1",
            [task],
            |r| r.try_into(),
        )
        .optional()?;
    let Some((refusal, payload)) = refusal else {
        return Ok(Err(format!(
            "no push of {task} was refused for content no file tool wrote; there is nothing to put to the person"
        )));
    };
    let payload: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
    let files: Vec<Value> = payload["files"].as_array().cloned().unwrap_or_default();
    let head = payload["head"].as_str().unwrap_or_default().to_string();
    if files.is_empty() {
        return Ok(Err(format!(
            "the refusal {refusal} of {task} names no file"
        )));
    }
    if files.len() > MAX_FILES {
        return Ok(Err(format!(
            "the refusal {refusal} of {task} names {} files, more than the {MAX_FILES} one entry puts to the person; the worker rebuilds its commits so that fewer are left",
            files.len()
        )));
    }
    let n = files.len();
    let (some, what) = match files.iter().filter(|f| is_link(f)).count() {
        0 => (String::new(), ""),
        k => (
            format!(" ({k} of them symbolic links)"),
            " A line that begins with \"symbolic link\" is a link and not a file: its bytes are the path it points to.",
        ),
    };
    let question = format!(
        "Should the push send {n} files{some} of task {task} that no file tool wrote (refusal {refusal})? The secretary says: {reason}"
    );
    let background = format!(
        "makibad's push of task {task} refused these files, because no file tool of the run wrote them (an image, a build output). Each is named by its git blob id: your yes lets exactly these bytes leave with the task's pushes, at any path; a changed byte is refused again. Each line below begins with \"file\" or \"symbolic link\", then gives the name in quotes; in a name, a line break, a quote mark, a backslash and some other special characters are written as codes that begin with a backslash.{what}\n{}",
        shown(&files, reason).join("\n")
    );
    let if_yes = format!(
        "makibad records these {n} blob ids for task {task}; the push then sends them, and the worker is told to report done again."
    );
    let if_no = "Nothing is recorded; the push keeps refusing these files.".to_string();
    let recommend = "None: makiba cannot tell whether the project keeps these files.";
    let why = "Only the person decides which content leaves the run.";
    let object = json!({
        "task": task, "refusal": refusal, "head": head, "files": files, "reason": reason,
    });
    let id = put_to_person(
        w,
        OwnerAsk {
            task,
            range,
            line: LINE,
            question,
            background,
            if_yes,
            if_no,
            recommend,
            why,
            object: vec![("admit", object)],
        },
        || {
            let k: i64 = c.query_row(
                "SELECT count(*) FROM pending p JOIN runs r ON r.id = p.run_id
                  WHERE r.task_id = ?1 AND json_valid(p.context_json)
                    AND json_extract(p.context_json, '$.stop_line') = 'admit'",
                [task],
                |r| r.get(0),
            )?;
            Ok(format!("{LINE}:{task}:{}", k + 1))
        },
    )?;
    Ok(Ok(
        json!({"pending_id": id, "files": n, "refusal": refusal}),
    ))
}

/// One question only the person answers, for `put_to_person`: the texts, and the entry's own
/// object(s) kept under their context keys (`admit`, `transfer`, `read_path` with `project`).
pub(super) struct OwnerAsk<'a> {
    pub(super) task: &'a str,
    /// The run's range: a belt stop when there is one, else an escalated entry.
    pub(super) range: Option<i64>,
    pub(super) line: &'a str,
    pub(super) question: String,
    pub(super) background: String,
    pub(super) if_yes: String,
    pub(super) if_no: String,
    pub(super) recommend: &'a str,
    pub(super) why: &'a str,
    pub(super) object: Vec<(&'a str, Value)>,
}

/// Put the question to the person and return the entry's id: a belt stop (its key from `key`,
/// read only when there is a range) for a run of a range, else an `escalated` entry and a notice
/// to the secretary. In the caller's transaction.
pub(super) fn put_to_person(
    w: &StateWriter,
    ask: OwnerAsk,
    key: impl FnOnce() -> Result<String>,
) -> Result<i64> {
    let OwnerAsk {
        task,
        range,
        line,
        question,
        background,
        if_yes,
        if_no,
        recommend,
        why,
        object,
    } = ask;
    if let Some(range) = range {
        let mut more = serde_json::Map::new();
        more.insert("owner".into(), json!(true));
        for (k, v) in object {
            more.insert(k.into(), v);
        }
        let (id, _) = super::belt::stop(
            w,
            &super::belt::Stop {
                range,
                task: Some(task),
                line,
                key: key()?,
                question,
                background,
                if_yes,
                if_no,
                recommend,
                why,
                recommend_answer: "none",
                more: Value::Object(more),
            },
        )?;
        return Ok(id);
    }
    let mut context = serde_json::Map::new();
    for (k, v) in [
        ("stop_line", json!(line)),
        ("by", json!("makibad")),
        ("to", json!(crate::spec::AGENT_PERSON)),
        ("owner", json!(true)),
        ("background", json!(background)),
        ("if_yes", json!(if_yes)),
        ("if_no", json!(if_no)),
        ("recommend", json!(recommend)),
        ("why", json!(why)),
        ("recommend_answer", json!("none")),
    ] {
        context.insert(k.into(), v);
    }
    for (k, v) in object {
        context.insert(k.into(), v);
    }
    w.conn().execute(
        "INSERT INTO pending (run_id, kind, question, context_json, status)
         VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'question', ?2, ?3, 'escalated')",
        params![task, question, Value::Object(context).to_string()],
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

/// The task and the parsed context of pending entry `id`, or why it belongs to no run.
pub(super) fn entry_task_context(
    w: &StateWriter,
    id: i64,
) -> Result<std::result::Result<(String, crate::pending::PendingContext), String>> {
    let row: Option<(Option<String>, String)> = w
        .conn()
        .query_row(
            "SELECT r.task_id, p.context_json FROM pending p LEFT JOIN runs r ON r.id = p.run_id
             WHERE p.id = ?1",
            [id],
            |r| r.try_into(),
        )
        .optional()?;
    let Some((Some(task), context)) = row else {
        return Ok(Err(format!("pending entry {id} belongs to no run")));
    };
    Ok(Ok((task, crate::pending::PendingContext::lossy(&context))))
}

/// The person's yes to admit entry `id`, in the answer's transaction: `Err` with why when it is
/// refused (nothing is recorded), else `files_admitted` from the entry's own list, and the worker
/// is told and woken.
pub fn granted(w: &StateWriter, id: i64) -> Result<std::result::Result<(), String>> {
    let (task, context) = match entry_task_context(w, id)? {
        Ok(r) => r,
        Err(why) => return Ok(Err(why)),
    };
    let a = context.admit().cloned().unwrap_or(Value::Null);
    let (Some(refusal), Some(head), Some(files)) = (
        a["refusal"].as_i64(),
        a["head"].as_str(),
        a["files"].as_array(),
    ) else {
        return Ok(Err(format!(
            "pending entry {id} does not hold what an admit needs"
        )));
    };
    if a["task"].as_str() != Some(task.as_str()) {
        return Ok(Err(format!("pending entry {id} names another task")));
    }
    write_event(
        w,
        "files_admitted",
        "makibad",
        Some(&task),
        &json!({
            "task_id": task, "pending_id": id, "refusal": refusal, "head": head, "files": files,
        }),
    )?;
    super::park::unpark(w, &task, "admit", json!(id))?;
    let agent = crate::spec::worker_agent_id(&task);
    super::door::notice(
        w,
        &agent,
        &task,
        &format!(
            "On the person's yes to pending entry {id}, the push lets through the {} files it refused at {head} (by their bytes). Report done again for makibad to push.",
            files.len()
        ),
    )?;
    // The work goes back to the worker: a run in review is in use again, also when the answer
    // itself goes to the secretary (a belt stop of a range's task).
    super::door::sent_back(w, &agent)?;
    Ok(Ok(()))
}
