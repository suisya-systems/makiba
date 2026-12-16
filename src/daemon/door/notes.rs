//! `note`, `candidate`, `goal` and the curator's decisions: the lessons and the skill candidates.

use super::*;

/// The four headings of a raw note (skills/curate, roles/curator).
pub(super) const NOTE_HEADINGS: [&str; 4] = [
    "## Facts",
    "## Judgment",
    "## Grounds",
    "## Where it applies",
];

/// Refuse a raw note that lacks one of the four headings.
pub(super) fn note_headings(text: &str) -> Result<(), DoorError> {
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
pub(in crate::daemon) fn note(w: &StateWriter, actor: &str, args: &Value) -> Response {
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
    if let Err(e) = write_event(w, "raw_note_saved", actor, Some(task), &payload) {
        let _ = std::fs::remove_file(raw.join(&name));
        return Err(internal(e));
    }
    Ok(json!({"file": file}))
}

/// English kebab-case: a-z, 0-9, single dashes, at most 64.
pub(super) fn kebab(what: &str, s: &str) -> Result<(), DoorError> {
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
pub(super) fn candidate(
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
    write_event(w, "skill_candidate_decided", actor, None, &payload).map_err(internal)?;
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
pub(super) fn goal(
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
            write_event(w, "goal_ledger_placed", actor, None, &payload).map_err(internal)?;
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
pub(super) fn curator_at_work(w: &StateWriter) -> Result<bool, DoorError> {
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
pub(super) fn replace_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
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
pub(super) fn save_note(raw: &Path, stem: &str, body: &str) -> std::io::Result<String> {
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
