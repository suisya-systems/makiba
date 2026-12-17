//! `push`, `update` and `show`: the verbs on a run's branch and the read of a record.

use super::*;

/// `push` (Issue 190): accepted for a run that has a code worktree; `makibad` pushes it on a
/// thread of its own (push.rs) and ends the command `done` or `failed` with a notice.
pub(super) fn push(w: &StateWriter, args: &Value) -> Response {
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
        // Issue 2312: makibad is remaking the branch; what it would send is not there yet.
        Some(Some(_)) if crate::daemon::rebuild::open(w.conn(), task).map_err(internal)? => {
            Err(refuse(
                ErrorKind::Conflict,
                format!(
                    "a rebuild of task {task:?} is open: nothing is pushed until makibad has \
                     rebuilt its branch and the worker has committed again"
                ),
                "",
            ))
        }
        Some(Some(_)) => Ok(json!({"task": task, "status": "accepted"})),
    }
}

/// `update` (Issue 183): `base` a valid branch name, then accepted as `push` is; `makibad` merges
/// `origin/<base>` into the branch and pushes it on a thread of its own (push.rs).
pub(super) fn update(w: &StateWriter, args: &Value) -> Response {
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

pub(super) fn show(w: &StateWriter, actor: &str, args: &Value) -> Response {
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
