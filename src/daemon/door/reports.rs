//! `report` (spec section 12): what a report hands over, its shape and its saving.

use super::*;

pub(super) fn message_row(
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
pub(super) struct FollowUps<'a> {
    /// The text proposes at least one.
    pub(super) any: bool,
    /// The first that says neither `now` nor `backlog`.
    pub(super) unmarked: Option<&'a str>,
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
pub(super) fn follow_ups(text: &str) -> FollowUps<'_> {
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
/// head is not taken for it; else the last one. With it, the last one. `tip` is that commit
/// (`worktree_tip`), read once by the report: git's HEAD may move between two reads.
fn reported_head<'a>(
    w: &StateWriter,
    task: &str,
    text: &'a str,
    tip: Option<&str>,
) -> Option<(&'a str, &'a str)> {
    let ids: Vec<&str> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| t.len() == 40 && t.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .collect();
    let last = ids.last().copied()?;
    let head = tip
        .and_then(|tip| named_tip(w, task, &ids, tip))
        .unwrap_or(last);
    Some((head, last))
}

/// The git folder and the worktree of the code run of `task`; `None` for a run with no repository
/// of its own.
fn code_repo(w: &StateWriter, task: &str) -> Option<(PathBuf, PathBuf)> {
    let run = review_run(w, task).ok().filter(|r| r.kind == "code")?;
    let state = w.conn().path().and_then(|p| Path::new(p).parent())?;
    let gitdir = super::run_repo::dir(&super::prepare::Places::from_env(state).settings, task);
    super::run_repo::is_run(&gitdir, &run.workplace).then_some((gitdir, run.workplace))
}

/// The commit the run's worktree is at. `None` too for a run with no repository of its own and for
/// a read that fails.
fn worktree_tip(w: &StateWriter, task: &str) -> Option<String> {
    let (gitdir, workplace) = code_repo(w, task)?;
    super::run_repo::commit(&gitdir, &workplace, "HEAD")
}

/// `head`, the commit the run's worktree is at, when it is one of `ids` and none of the others
/// descends from it. `None` too for a read that fails.
fn named_tip<'a>(w: &StateWriter, task: &str, ids: &[&'a str], head: &str) -> Option<&'a str> {
    let tip = ids.iter().copied().find(|id| *id == head)?;
    let (gitdir, workplace) = code_repo(w, task)?;
    let later = ids.iter().any(|id| {
        *id != tip
            && super::run_repo::read(
                &gitdir,
                &workplace,
                &["merge-base", "--is-ancestor", tip, id],
            )
            .is_ok()
    });
    (!later).then_some(tip)
}

/// The failed CI at the head a done report names.
struct FailedCi {
    repo: String,
    pr: i64,
    /// Why the report is refused: the red checks that are required, or of which that is not
    /// known. `None`: every red check is known not to be required (Issue 2566).
    refuses: Option<String>,
    /// The red checks, each with its link.
    checks: Vec<String>,
}

/// Issue 2566: what the `failed_checks` of the failed result `p` mean for the report. A check is
/// known not to be required only when GitHub said so of the pull request and the required checks
/// of its base branch are known (`required_checks::known`) and do not hold its name. A pull request
/// whose base is another now than the result was read for has nothing known.
fn judged(c: &Connection, p: &Value) -> rusqlite::Result<FailedCi> {
    let repo = p["repo"].as_str().unwrap_or_default().to_string();
    let pr = p["pr"].as_i64().unwrap_or_default();
    let failed = &p["failed_checks"];
    let now = prwatch::base_read(c, &repo, pr)?;
    let known = match failed["base"].as_str() {
        Some(base) if now.is_none_or(|n| n == base) => required_checks::known(c, &repo, base)?,
        _ => None,
    };
    let (mut required, mut unsure, mut checks) = (Vec::new(), Vec::new(), Vec::new());
    for f in failed["checks"].as_array().into_iter().flatten() {
        let name = f["name"].as_str().unwrap_or("?");
        let shown = format!("`{}`", main_checks::clean(name));
        match f["url"].as_str().filter(|u| !u.is_empty()) {
            // Whole: a link that is cut leads nowhere.
            Some(url) => checks.push(format!("{shown} {}", url.replace(char::is_control, ""))),
            None => checks.push(format!("{shown} (no link)")),
        }
        if f["required"] == json!(true) || known.as_ref().is_some_and(|k| k.contains(name)) {
            required.push(shown);
        } else if f["required"] != json!(false) || known.is_none() {
            unsure.push(shown);
        }
    }
    let refuses = if !required.is_empty() {
        Some(format!("Required and red: {}.", required.join(", ")))
    } else if !unsure.is_empty() {
        Some(format!(
            "makibad cannot tell whether the base branch requires {}.",
            unsure.join(", ")
        ))
    } else if checks.is_empty() {
        Some("makibad cannot tell whether a required check is among the red ones.".to_string())
    } else {
        None
    };
    Ok(FailedCi {
        repo,
        pr,
        refuses,
        checks,
    })
}

/// Issue 1908: the newest `ci_completed` at `head`, as `judged` reads it, when it is failed, its
/// pull request has not merged (Issue 2566) and nothing makes that failure expected. Read across
/// every run of the task's project: a task that continues another task's pull request reuses the
/// watch and results recorded under the earlier run (Issue 1125). `None` for a watch of `head`
/// still running (a rerun; a watch that ended or was superseded by a newer head does not count),
/// the failed result's own `acceptance_approvable` (written right after it in one transaction,
/// Issue 1816), or a head pushed as the declared test commit (`branch_pushed` `test_commit`,
/// Issue 1564).
fn failed_ci_at(w: &StateWriter, task: &str, head: &str) -> Result<Option<FailedCi>, DoorError> {
    let failed: Option<String> = w
        .conn()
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
             SELECT f.payload_json
             FROM f
             WHERE json_extract(f.payload_json, '$.status') = 'failed'
               AND NOT EXISTS (SELECT 1 FROM events m
                               WHERE m.kind = 'pr_merged' AND m.run_id IN (SELECT id FROM runs_of)
                                 AND lower(json_extract(m.payload_json, '$.repo'))
                                     = lower(json_extract(f.payload_json, '$.repo'))
                                 AND json_extract(m.payload_json, '$.pr')
                                     = json_extract(f.payload_json, '$.pr'))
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
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    let Some(failed) = failed else {
        return Ok(None);
    };
    let failed: Value = serde_json::from_str(&failed).map_err(internal)?;
    judged(w.conn(), &failed).map(Some).map_err(internal)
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
            |r| r.try_into(),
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
pub(super) fn report(w: &StateWriter, actor: &str, role: Role, args: &Value) -> Response {
    report_saving(w, actor, role, args, &mut Vec::new())
}

/// `report`: each note file it saves is put in `undo` (Issue 1557).
pub(super) fn report_saving(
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
    // Issue 1908: a done report at a head whose latest CI failed is refused before it is stored;
    // not when every red check is known not to be required (Issue 2566): the report names them.
    let mut red_unrequired = None;
    // The commit the worktree is at, and the head a worker's done report names (Issue 1768) with
    // the last id it holds. Issue 1835: read once, so that every check, the event and the push are
    // of one head.
    let tip = (state == "done" && role == Role::Worker)
        .then(|| worktree_tip(w, task))
        .flatten();
    let reported = (state == "done" && role == Role::Worker)
        .then(|| reported_head(w, task, text, tip.as_deref()))
        .flatten();
    let last = reported.map_or("", |r| r.1);
    let reported = reported.map(|r| r.0);
    if let Some(head) = reported
        && let Some(ci) = failed_ci_at(w, task, head)?
    {
        let (repo, pr) = (ci.repo, ci.pr);
        if let Some(why) = ci.refuses {
            return Err(refuse(
                ErrorKind::Conflict,
                format!(
                    "CI failed at {} ({repo}#{pr}), its latest result at that head, so this done \
                     report is not taken and no landing is asked for it. {why} If a path under \
                     .github/ differs from the base because the base moved, bring the base in (a \
                     merge of the base); if your own commits after the test commit changed \
                     .github/, a later commit cannot undo that: report blocked. Otherwise fix the \
                     cause and commit, then report done naming the new head.",
                    &head[..12]
                ),
                "if the failure is not of your change (a flaky job), report blocked naming it: a \
                 rerun is the secretary's choice",
            ));
        }
        red_unrequired = Some(format!(
            "CI is red at {} ({repo}#{pr}) only in checks its base branch does not require: {}. \
             The report is taken; the merge gate still counts these checks.",
            &head[..12],
            ci.checks.join(", ")
        ));
    }
    // A code task's done report carries the state of its review, recorded by the door (Issue 135).
    // Issue 1835: with it, the findings of that review the person accepted for this head.
    let (review, accepted) = if state == "done" && role == Role::Worker {
        let accepted = last_review_clear(w, actor, task, reported, tip.as_deref())?;
        (review_state(w, actor, task, tip.as_deref())?, accepted)
    } else {
        (None, None)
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
    if let Some(a) = &accepted {
        body.push_str(&format!(
            "\n\n[makiba] The person accepted every finding that review left open as known limits \
             of head {} (pending entry {}). Once that head landed by their own merge, close the \
             task with that entry's limit, its why as reason, and pending {}: a close without \
             the limit is refused.\n- {}",
            a.head,
            a.pending,
            a.pending,
            a.findings.join("\n- ")
        ));
    }
    if let Some(line) = &red_unrequired {
        body.push_str(&format!("\n\n[makiba] {line}"));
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
    // Issue 1980: a head that is the base, or held by a head already at origin, is not unpushed.
    // A push makibad makes of it (Issue 1873's lone test commit) is still made; only the refusal
    // of one it would not make is dropped, and the head is not owed.
    let covered = reported.is_some_and(|head| head_covered(w, task, head));
    let auto = match (state, role, reported) {
        // Issue 1835: a lone test commit is pushed with no look at its review, which the refusal
        // of the report stopped until the person accepted what that review found.
        _ if accepted.is_some() => Auto::Refused(
            "its last diff review left findings, which the person accepted as known limits".into(),
        ),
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
        // Issue 1835: read by the close, which then asks for the limit. `pending_id` keeps the
        // answer from being changed after this use of it (Issue 2398).
        if let Some(a) = &accepted {
            let max: i64 = w
                .conn()
                .query_row("SELECT coalesce(max(id), 0) FROM pending", [], |r| r.get(0))
                .map_err(internal)?;
            payload["accepted_limit"] = json!({"pending": a.pending, "review": a.review,
                "head": a.head, "findings": a.findings, "pending_max": max});
            payload["pending_id"] = json!(a.pending);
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
        write_event(w, "worker_reported", actor, Some(task), &payload).map_err(internal)?;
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
    // The full-suite grant it ended goes to the first queued run (Issue 749) once this is
    // committed (`Door::hand_suite_on`): the reporter may be that run, and is sent back to work.
    Ok(json!({"id": id}))
}
