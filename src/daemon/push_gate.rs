//! The person's gate at the push under `repository_mode` `limits` (Issue 2402).
//!
//! In a repository whose settings the person cannot change, nothing goes to origin under the
//! person's name before the person said yes to that exact head. The push's thread
//! (`push::send`) ends a job whose head has no yes with `AwaitsPerson`. That is the last check,
//! after every other check of the push, so the person is never asked about a head a later check
//! would refuse. A head the push destination already holds exactly goes, since sending it
//! changes nothing.
//!
//! - `wait` (in the transaction of the job's end): records `push_gate_waits` once per task and
//!   head, and puts one entry (line `LINE`) to the person: an escalated question, or a belt stop
//!   for a run of a range. Its context (`push_gate`) holds the head in full, the branch, the base,
//!   the repository, the commit subjects from the base to the head, what the local acceptance
//!   judgement found for this head (`evidence`), and the refused command's verb and args. An
//!   entry's head is never rewritten: another head of the task withdraws the waiting entry and
//!   puts a new one, and the same head while its entry waits writes nothing.
//! - Only the person answers it, never typed (the door's `transfer_refusal`).
//! - `granted` (the person's yes, from the door's `answer`): `push_gate_passed` is recorded with
//!   the entry's own task, branch and head, and the refused command is queued again as makibad's
//!   own, so every check runs again. A no, or a withdrawal, records nothing.
//! - `passed`: the heads of a task and branch with a `push_gate_passed` event, which the push's
//!   job reads when it starts. A pass is never withdrawn, and only an exact head matches it.

use crate::db::Result;
use crate::db::writer::{StateWriter, write_event};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// The line of a gate's pending entry (`context_json` `stop_line`), and its context key.
pub const LINE: &str = "push_gate";

/// The most commit subjects an entry shows.
pub const MAX_COMMITS: usize = 20;

/// Issue 2479: the line of the entry that asks the person whether a task goes on without the
/// test-first proof, and its context key.
pub const PROOF: &str = "local_proof";

/// Whether the project of `task` is under `repository_mode` `limits`, read now.
pub fn limits(c: &Connection, task: &str) -> Result<bool> {
    Ok(match super::gate::project_of(c, task)? {
        Some(p) => {
            super::language::get(c, &p, super::settings::REPOSITORY_MODE_KEY)?.as_deref()
                == Some("limits")
        }
        None => false,
    })
}

/// The heads of `task` on `branch` the person said yes to.
pub fn passed(c: &Connection, task: &str, branch: &str) -> Result<BTreeSet<String>> {
    let mut q = c.prepare(
        "SELECT json_extract(payload_json, '$.head') FROM events
         WHERE kind = 'push_gate_passed' AND json_valid(payload_json)
           AND json_extract(payload_json, '$.task_id') = ?1
           AND json_extract(payload_json, '$.branch') = ?2",
    )?;
    let heads = q
        .query_map(params![task, branch], |r| r.get::<_, Option<String>>(0))?
        .filter_map(|h| h.transpose())
        .collect::<rusqlite::Result<BTreeSet<String>>>()?;
    Ok(heads)
}

/// Whether pending entry `id` is a gate's.
pub fn is_entry(c: &Connection, id: i64) -> rusqlite::Result<bool> {
    of_line(c, id, LINE)
}

/// Issue 2479: whether pending entry `id` asks whether a task goes on without the test-first
/// proof (`PROOF`).
pub fn is_proof_entry(c: &Connection, id: i64) -> rusqlite::Result<bool> {
    of_line(c, id, PROOF)
}

fn of_line(c: &Connection, id: i64, line: &str) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending WHERE id = ?1 AND json_valid(context_json)
                          AND json_extract(context_json, '$.stop_line') = ?2)",
        params![id, line],
        |r| r.get(0),
    )
}

/// Issue 2479: the test commits of `task` on `branch` that the rest of the branch may go after
/// under `repository_mode` `limits`: those the local judgement proved (`test_commit_judged_locally`
/// with outcome `proved`), and those it could not prove whose entry the person themself answered
/// yes. A record is never withdrawn; an entry answered no, withdrawn or still open proves nothing.
pub fn local_proofs(
    c: &Connection,
    task: &str,
    branch: &str,
) -> rusqlite::Result<BTreeSet<String>> {
    let mut q = c.prepare(
        "SELECT json_extract(e.payload_json, '$.test_commit') FROM events e
         WHERE e.kind = 'test_commit_judged_locally' AND json_valid(e.payload_json)
           AND json_extract(e.payload_json, '$.task_id') = ?1
           AND json_extract(e.payload_json, '$.branch') = ?2
           AND json_type(e.payload_json, '$.test_commit') = 'text'
           AND (json_extract(e.payload_json, '$.outcome') = 'proved'
                OR (json_extract(e.payload_json, '$.outcome') = 'unproven'
                    AND EXISTS (SELECT 1 FROM pending p
                                WHERE p.id = json_extract(e.payload_json, '$.pending')
                                  AND p.status = 'answered' AND p.answer = 'yes'
                                  AND p.answered_by = ?3)))",
    )?;
    q.query_map(params![task, branch, crate::spec::AGENT_PERSON], |r| {
        r.get::<_, String>(0)
    })?
    .collect()
}

/// Issue 2479: `local_proofs` of `task` on its run's branch when its project is under
/// `repository_mode` `limits` now, else none.
pub fn task_proofs(c: &Connection, task: &str) -> Result<BTreeSet<String>> {
    if !limits(c, task)? {
        return Ok(BTreeSet::new());
    }
    let branch: Option<String> = c
        .query_row(
            "SELECT COALESCE(branch, 'makiba/' || task_id) FROM runs WHERE task_id = ?1",
            [task],
            |r| r.get(0),
        )
        .optional()?;
    Ok(match branch {
        Some(b) => local_proofs(c, task, &b)?,
        None => BTreeSet::new(),
    })
}

/// Issue 2479: what the local judgement of a test commit alone found under `limits`, as `finish`
/// records it.
pub(super) struct Judged<'a> {
    pub(super) task: &'a str,
    pub(super) branch: &'a str,
    pub(super) test_commit: &'a str,
    pub(super) base: &'a str,
    pub(super) evidence: Value,
    pub(super) proved: bool,
}

/// Issue 2479, in the transaction of the job's end: records `test_commit_judged_locally` once per
/// task, branch and test commit and, for a test commit it could not prove, puts the person the
/// question whether the task goes on without the proof (`PROOF`). `None` when the record was
/// there already (a replayed job, a second report of the same commit), else the entry's id (none
/// for a proved one).
pub(super) fn record_judged(w: &StateWriter, j: &Judged) -> Result<Option<Option<i64>>> {
    let c = w.conn();
    let known: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'test_commit_judged_locally'
           AND json_valid(payload_json)
           AND json_extract(payload_json, '$.task_id') = ?1
           AND json_extract(payload_json, '$.branch') = ?2
           AND json_extract(payload_json, '$.test_commit') = ?3)",
        params![j.task, j.branch, j.test_commit],
        |r| r.get(0),
    )?;
    if known {
        return Ok(None);
    }
    let pending = if j.proved {
        None
    } else {
        Some(ask_proof(w, j)?)
    };
    write_event(
        w,
        "test_commit_judged_locally",
        "makibad",
        Some(j.task),
        &json!({"task_id": j.task, "branch": j.branch, "test_commit": j.test_commit,
                "base": j.base, "evidence": j.evidence,
                "outcome": if j.proved { "proved" } else { "unproven" },
                "pending": pending}),
    )?;
    Ok(Some(pending))
}

/// Issue 2479: the person is asked whether task `j.task` goes on without the test-first proof.
fn ask_proof(w: &StateWriter, j: &Judged) -> Result<i64> {
    let c = w.conn();
    let range: Option<i64> = c
        .query_row(
            "SELECT range_id FROM runs WHERE task_id = ?1",
            [j.task],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let short = &j.test_commit[..j.test_commit.len().min(12)];
    let task = j.task;
    let question = format!(
        "Under repository_mode limits the local acceptance check could not show that the \
         declared tests of task {task} fail at its test commit {short}: go on without the \
         test-first proof, or stop?"
    );
    let background = format!(
        "The project's repository_mode is limits, so the test commit {} is not pushed alone: \
         the test-first proof comes from the local acceptance judgement, which found: {}. \
         Nothing was pushed.",
        j.test_commit,
        evidence_words(&j.evidence)
    );
    let if_yes = "The worker goes on to the fix. Its head is put to you before it is pushed, and \
                  at the merge the gate gives ci_not_failed, which only your key lands."
        .to_string();
    let if_no = "Nothing is recorded and nothing is pushed; the task waits (the worker can make \
                 the test commit again)."
        .to_string();
    let key = format!("{PROOF}:{task}:{}", j.test_commit);
    super::admit::put_to_person(
        w,
        super::admit::OwnerAsk {
            task,
            range,
            line: PROOF,
            question,
            background,
            if_yes,
            if_no,
            recommend: "None: only you decide whether a task goes on without the test-first proof.",
            why: "Under repository_mode limits only you let a task go on without the test-first proof.",
            object: vec![(
                PROOF,
                json!({"task": task, "branch": j.branch, "test_commit": j.test_commit,
                       "base": j.base, "evidence": j.evidence}),
            )],
        },
        || Ok(key),
    )
}

/// What a job that waits for the person found: the refused command, the head and base it judged,
/// the repository, the commit subjects, and what the local judgement found for this head.
pub(super) struct Waiting<'a> {
    pub(super) task: &'a str,
    pub(super) branch: &'a str,
    pub(super) command: i64,
    pub(super) head: &'a str,
    pub(super) base: &'a str,
    pub(super) repo: Option<&'a str>,
    pub(super) commits: &'a [String],
    pub(super) evidence: Value,
}

/// Withdraws each open or escalated gate entry of `task` whose head is not `head`: an entry's head
/// is never rewritten, and a job that tried another head made it stale. The id of the entry of
/// `head`, if one is open.
pub(super) fn withdraw_others(w: &StateWriter, task: &str, head: &str) -> Result<Option<i64>> {
    let mut kept = None;
    for (id, h) in open_entries(w.conn(), task)? {
        if h.as_deref() == Some(head) {
            kept = Some(id);
            continue;
        }
        withdraw(w, id)?;
    }
    Ok(kept)
}

/// Withdraws each open or escalated gate entry of `task` whose head is one of `heads`.
pub(super) fn withdraw_heads(w: &StateWriter, task: &str, heads: &[String]) -> Result<()> {
    if heads.is_empty() {
        return Ok(());
    }
    for (id, h) in open_entries(w.conn(), task)? {
        if h.is_some_and(|h| heads.contains(&h)) {
            withdraw(w, id)?;
        }
    }
    Ok(())
}

/// The heads of the open or escalated gate entries of `task`.
pub(super) fn waiting_heads(c: &Connection, task: &str) -> rusqlite::Result<Vec<String>> {
    Ok(open_entries(c, task)?
        .into_iter()
        .filter_map(|(_, h)| h)
        .collect())
}

/// The open or escalated gate entries of `task`: id and head, in order.
fn open_entries(c: &Connection, task: &str) -> rusqlite::Result<Vec<(i64, Option<String>)>> {
    let mut q = c.prepare(
        "SELECT p.id, json_extract(p.context_json, '$.push_gate.head')
         FROM pending p JOIN runs r ON r.id = p.run_id
         WHERE r.task_id = ?1 AND p.status IN ('open', 'escalated')
           AND json_valid(p.context_json)
           AND json_extract(p.context_json, '$.stop_line') = ?2
         ORDER BY p.id",
    )?;
    q.query_map(params![task, LINE], |r| r.try_into())?
        .collect()
}

fn withdraw(w: &StateWriter, id: i64) -> Result<()> {
    w.conn().execute(
        "UPDATE pending SET status = 'withdrawn',
           context_json = json_set(context_json, '$.withdrawn_by', 'makibad')
         WHERE id = ?1",
        [id],
    )?;
    Ok(())
}

/// The person is asked about `w.head`, in the transaction of the job's end. The id of the entry
/// that waits for that head.
pub(super) fn wait(w: &StateWriter, waiting: &Waiting) -> Result<i64> {
    let c = w.conn();
    let Waiting {
        task,
        branch,
        command,
        head,
        base,
        repo,
        commits,
        evidence,
    } = waiting;
    if let Some(id) = withdraw_others(w, task, head)? {
        return Ok(id);
    }
    let (verb, args): (String, String) = c
        .query_row(
            "SELECT verb, COALESCE(args_json, '{}') FROM commands WHERE id = ?1",
            [command],
            |r| r.try_into(),
        )
        .optional()?
        .unwrap_or_else(|| ("push".into(), json!({"task": task}).to_string()));
    let args: Value = serde_json::from_str(&args).unwrap_or_else(|_| json!({"task": task}));
    write_event(
        w,
        "push_gate_waits",
        "makibad",
        Some(task),
        &json!({"task_id": task, "branch": branch, "head": head, "base": base,
                "command": command, "evidence": evidence}),
    )?;
    let range: Option<i64> = c
        .query_row(
            "SELECT range_id FROM runs WHERE task_id = ?1",
            [task],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let shown: Vec<&String> = commits.iter().take(MAX_COMMITS).collect();
    let short = &head[..head.len().min(12)];
    let question = format!(
        "Under repository_mode limits, should makibad push {short} of task {task} to {branch}?"
    );
    let background = format!(
        "The project's repository_mode is limits, so nothing goes to origin under your name \
         before your yes to that exact head. makibad checked {head} as it checks every push; it \
         waits only for you.\nThe local acceptance judgement: {}\n{}",
        evidence_words(evidence),
        shown
            .iter()
            .map(|s| format!("- {s}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let if_yes = format!(
        "makibad pushes exactly {short} to {branch} and, for a branch that never had one, opens its \
         pull request. A later head is asked about again."
    );
    let if_no = "Nothing is recorded, and nothing goes to origin.".to_string();
    let recommend = "None: only you decide what leaves under your name.";
    let why = "Under repository_mode limits only you let a head leave under your name.";
    let object = json!({
        "task": task, "branch": branch, "head": head, "base": base, "repo": repo,
        "verb": verb, "args": args, "command": command, "commits": shown,
        "evidence": evidence,
    });
    super::admit::put_to_person(
        w,
        super::admit::OwnerAsk {
            task,
            range,
            line: LINE,
            question,
            background,
            if_yes,
            if_no,
            recommend,
            why,
            object: vec![(LINE, object)],
        },
        || {
            let k: i64 = c.query_row(
                "SELECT count(*) FROM pending p JOIN runs r ON r.id = p.run_id
                  WHERE r.task_id = ?1 AND json_valid(p.context_json)
                    AND json_extract(p.context_json, '$.stop_line') = ?2",
                params![task, LINE],
                |r| r.get(0),
            )?;
            Ok(format!("{LINE}:{task}:{}", k + 1))
        },
    )
}

/// The words of `evidence` (`push::Evidence::json`), in English, for the entry's background and
/// the screen's shown lines.
pub fn evidence_words(e: &Value) -> String {
    match e["kind"].as_str().unwrap_or_default() {
        "none" => "nothing judged: the local check did not run for this head".into(),
        "no_check" => "nothing judged: no acceptance check is named".into(),
        "no_test_commit" => "nothing judged: the branch has no test commit".into(),
        "held" => "nothing judged: the push destination holds this head already".into(),
        "manifest" => format!(
            "nothing judged: the branch changes {}, and the local check has no network",
            e["path"].as_str().unwrap_or("a build manifest")
        ),
        "unjudged" => format!(
            "not judged: {}",
            e["why"].as_str().unwrap_or("no reason was given")
        ),
        "judged" => format!(
            "judged on the {} side: {}",
            e["side"].as_str().unwrap_or("?"),
            e["last"].as_str().unwrap_or("?")
        ),
        _ => "not known".into(),
    }
}

/// The person's yes to gate entry `id`, in the answer's transaction: `Err` with why when it is
/// refused (nothing is recorded), else `push_gate_passed` from the entry's own task, branch and
/// head, and the refused command queued again as makibad's own.
pub fn granted(w: &StateWriter, id: i64) -> Result<std::result::Result<(), String>> {
    let (task, context) = match super::admit::entry_task_context(w, id)? {
        Ok(r) => r,
        Err(why) => return Ok(Err(why)),
    };
    let g = context.push_gate().cloned().unwrap_or(Value::Null);
    let (Some(branch), Some(head), Some(verb)) =
        (g["branch"].as_str(), g["head"].as_str(), g["verb"].as_str())
    else {
        return Ok(Err(format!(
            "pending entry {id} does not hold what a push gate needs"
        )));
    };
    if g["task"].as_str() != Some(task.as_str()) {
        return Ok(Err(format!("pending entry {id} names another task")));
    }
    if !["push", "update"].contains(&verb) {
        return Ok(Err(format!("pending entry {id} names no push or update")));
    }
    write_event(
        w,
        "push_gate_passed",
        "makibad",
        Some(&task),
        &json!({"task_id": task, "branch": branch, "head": head, "pending_id": id}),
    )?;
    let mut args = g["args"].clone();
    if !args.is_object() {
        args = json!({});
    }
    args["task"] = json!(task);
    let r: super::door::Response = Ok(json!({"task": task, "status": "accepted"}));
    if super::door::insert_command(w, "makibad", verb, &args, None, "accepted", &r).is_none() {
        return Ok(Err(format!(
            "the {verb} of {task} could not be queued again"
        )));
    }
    Ok(Ok(()))
}
