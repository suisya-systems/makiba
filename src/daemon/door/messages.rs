//! `send` and makibad's notices: who may send to whom, and the message rows.

use super::*;

/// May `role` send to `to`, and is there such a recipient?
/// Issue 1977: the first JSON block of a secretary's message to a worker that does not parse, as
/// a refusal naming its position in the message. A block is a line that starts with `{`, ends
/// with `}` and holds a double quote (outside a fence), or the body of a fenced block marked
/// `json`. A prose line that starts with a bracket and the other fenced blocks are not read; a
/// json fence never closed is not read.
pub(super) fn json_block_refusal(role: Role, to: &str, text: &str) -> Option<DoorError> {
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
pub(super) fn fence_at<'a>(lines: &[&'a str], at: usize) -> Option<(&'a str, Option<usize>)> {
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

pub(super) fn recipient(w: &StateWriter, role: Role, to: &str) -> Result<(), DoorError> {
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

/// Issue 2405: a secretary's message to a worker that names a path inside another run's worktree
/// (its kept folder included) is refused at send time: the worker's read hook would refuse the
/// read, and `transfer` is the way to hand it that file. The worker's own worktree is no such
/// path, and a longer name (`<worktree>0`) is another folder.
pub(super) fn other_worktree_refusal(
    w: &StateWriter,
    role: Role,
    to: &str,
    text: &str,
) -> Result<(), DoorError> {
    let Some(own_task) = to.strip_prefix(crate::spec::WORKER_AGENT_PREFIX) else {
        return Ok(());
    };
    if role != Role::Secretary {
        return Ok(());
    }
    // Every run's newest launch with a worktree: (task, worktree).
    let mut stmt = w
        .conn()
        .prepare(
            "SELECT r.task_id, l.worktree FROM runs r JOIN run_launch l ON l.id =
               (SELECT MAX(x.id) FROM run_launch x WHERE x.run_id = r.id)
             WHERE l.worktree <> ''",
        )
        .map_err(internal)?;
    let rows: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(internal)?
        .collect::<Result<_, _>>()
        .map_err(internal)?;
    let own: Vec<&str> = rows
        .iter()
        .filter(|(t, _)| t == own_task)
        .map(|(_, p)| p.trim_end_matches('/'))
        .collect();
    for (task, path) in &rows {
        let path = path.trim_end_matches('/');
        if task == own_task || path.len() < 2 || own.contains(&path) {
            continue;
        }
        // A character a file name goes on with; whitespace, quotes, brackets and the like end a
        // path in prose.
        let name_char = |c: char| c.is_alphanumeric() || "-_+~@%=#$&".contains(c);
        let named = text.match_indices(path).any(|(at, _)| {
            // The path starts a path of its own: not the tail of a longer one.
            let before = text[..at].chars().next_back();
            let after = &text[at + path.len()..];
            let mut next = after.chars();
            let ends = match next.next() {
                Some(c) if name_char(c) => false,
                // A dot ends the sentence, unless a name goes on after it (`<worktree>.backup`).
                Some('.') => !next.next().is_some_and(name_char),
                _ => true,
            };
            // Only a name or a path character before it makes it the tail of a longer path; `_`,
            // `*`, `=` and the like wrap or introduce it.
            ends && !before.is_some_and(|c| c.is_alphanumeric() || c == '/' || c == '.')
        });
        if named {
            return Err(refuse(
                ErrorKind::Usage,
                format!(
                    "not sent: your message names a path inside task {task}'s worktree ({path}), \
                     which the worker of {own_task} may not read"
                ),
                "hand the file over with transfer, which copies it into the worker's kept folder \
                 on the person's yes, or check it yourself and send what you found",
            ));
        }
    }
    Ok(())
}

/// Whether `agent` is the worker of a parked run (Issue 283).
pub(super) fn parked(w: &StateWriter, agent: &str) -> Result<bool, DoorError> {
    super::park::parked_worker(w, agent)
        .map(|t| t.is_some())
        .map_err(internal)
}

pub(super) fn run_exists(w: &StateWriter, task: &str) -> Result<bool, DoorError> {
    w.conn()
        .query_row("SELECT 1 FROM runs WHERE task_id = ?1", [task], |_| Ok(()))
        .optional()
        .map(|r| r.is_some())
        .map_err(internal)
}

/// A message, its `message_sent` event and its delivery row, as `delivery::pass` takes them.
pub(super) fn store_message(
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
pub(in crate::daemon) fn notice(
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
pub(in crate::daemon) fn notice_asking(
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
pub(in crate::daemon) fn notice_untasked(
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
