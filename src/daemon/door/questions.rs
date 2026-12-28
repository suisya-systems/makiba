//! Questions to the person: asking, answering, explaining and setting aside.

use super::*;

pub(super) fn id_arg(args: &Value) -> Result<i64, DoorError> {
    args.get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| usage("the argument id (a pending id) is missing"))
}

/// `pending` (spec section 12): the table of questions kept by hand, the logic of claude-org-ja's
/// `pending_decisions.py` on the `pending` table.
/// Issue 1422: the design entry `id` answered `yes` by makibad (`design_approval::decide`), with
/// the review it rests on and `design_approved`, in the escalation's transaction; `None` when the
/// entry goes to the person.
pub(super) fn design_approved(w: &StateWriter, id: i64) -> Result<Option<Value>, DoorError> {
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
    write_event(w, "design_approved", by, Some(&task), &payload).map_err(internal)?;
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
pub(super) fn answered_decides(
    c: &Connection,
    task: &str,
    question: &str,
) -> Result<(), DoorError> {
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
            <(i64, String, String, String, String, bool)>::try_from(r)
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
pub(super) fn asked_already(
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
pub(super) fn same_stop_entry(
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
            |r| r.try_into(),
        )
        .optional()
        .map_err(internal)?;
    Ok(open)
}

/// Whether the turn `key` has an `unasked_question` raised and not cleared (Issue 1774).
pub(super) fn unasked_open(c: &Connection, key: &str) -> Result<bool, DoorError> {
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
pub(super) fn mark_owner(c: &Connection, id: i64, context: &Value) -> Result<(), DoorError> {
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
pub(super) fn link(c: &Connection, id: i64, status: &str, key: &str, context: &Value) -> Response {
    mark_owner(c, id, context)?;
    Ok(json!({"id": id, "status": status, "covers": key}))
}

/// The turn key in the secretary's `covers` when its unasked question is raised (Issue 2029).
pub(super) fn covering<'a>(
    c: &Connection,
    role: Role,
    args: &'a Value,
) -> Result<Option<&'a str>, DoorError> {
    Ok(match args.get("covers").and_then(Value::as_str) {
        Some(key) if role == Role::Secretary && unasked_open(c, key)? => Some(key),
        _ => None,
    })
}

/// The longest reason the secretary gives when it sets an entry aside.
const SET_ASIDE_REASON_MAX: usize = 200;

/// The entries set aside (Issue 1637), oldest first: each with its id, question and reason.
pub(crate) fn set_aside_entries(c: &Connection) -> rusqlite::Result<Vec<(i64, String, String)>> {
    c.prepare(
        "SELECT id, question, coalesce(json_extract(context_json, '$.set_aside'), '')
         FROM pending WHERE status = 'set_aside' AND json_valid(context_json) ORDER BY id",
    )?
    .query_map([], |r| r.try_into())?
    .collect()
}

/// `pending set_aside` (Issue 1637): the secretary sets aside its own refused-step entry, with a
/// one-line reason. Only the secretary's entry of a step auto mode refused for the secretary
/// itself (no run, `subject` secretary) that still waits (escalated); a worker's entry, one the
/// person answered or withdrew, and any other entry are refused. The entry leaves the person's
/// list, is neither answered nor withdrawn, and the person can still answer or withdraw it.
pub(super) fn set_aside(w: &StateWriter, role: Role, args: &Value) -> Response {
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
pub(super) fn answer_counts(c: &Connection, args: &Value) -> Response {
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
pub(super) const DECIDERS: [&str; 3] = [
    crate::spec::AGENT_PERSON,
    crate::spec::AGENT_OPERATOR,
    crate::spec::AGENT_SECRETARY,
];

/// `answer`'s `decided_by` (Issue 1519): the enterer's claim of who decided. Only `pending count`
/// reads what it records; every approval reads `answered_by`.
pub(super) fn decided_by_arg(args: &Value) -> Result<Option<String>, DoorError> {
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
pub(super) fn decided<'a>(actor: &str, claim: Option<&'a str>) -> Option<&'a str> {
    claim.or((actor == crate::spec::AGENT_PERSON).then_some(crate::spec::AGENT_PERSON))
}

/// The parts of a pending entry's context (Issue 255), each required to escalate an entry made
/// by `add`.
pub const CONTEXT_PARTS: [&str; 5] = ["background", "if_yes", "if_no", "recommend", "why"];

/// `pending add`'s `review_rounds` (Issue 1394): the review rounds in all a yes allows, a whole
/// number or "unlimited"; `None` when it is not given. `rounds_shown` holds the number above the
/// cap of its kind.
pub(super) fn review_rounds_arg(args: &Value) -> Result<Option<Value>, DoorError> {
    match args.get("review_rounds") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s == "unlimited" => Ok(Some(json!(s))),
        Some(v) => v
            .as_i64()
            .map(|n| Some(json!(n)))
            .ok_or_else(|| usage("review_rounds is a whole number, or \"unlimited\"")),
    }
}

/// Issue 2491: `pending add`'s `limit` and `head`, given together or not at all: the review
/// finding a yes accepts as a known limit of `task`, and the full head it accepts it for. The
/// context field `accepts_limit` (`task`, `finding`, `head` lower-cased) that the close reads;
/// `None` when neither is given.
pub(super) fn accepts_limit_arg(args: &Value, task: &str) -> Result<Option<Value>, DoorError> {
    let text = |name: &str| -> Result<Option<&str>, DoorError> {
        match args.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(t)) => Ok(Some(t)),
            Some(_) => Err(usage(format!("the argument {name} is text"))),
        }
    };
    let (limit, head) = match (text("limit")?, text("head")?) {
        (None, None) => return Ok(None),
        (Some(l), Some(h)) => (l, h),
        _ => return Err(usage("limit and head are given together, or neither")),
    };
    if limit.trim().is_empty() || limit.contains(['\n', '\r']) {
        return Err(usage(
            "limit is the review finding, one line of text, not blank",
        ));
    }
    if head.len() != 40 || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(usage(
            "head is the full 40-character head the yes accepts the limit for",
        ));
    }
    Ok(Some(json!({
        "task": task, "finding": limit, "head": head.to_ascii_lowercase(),
    })))
}

/// Issue 1835: `pending add`'s `findings`, put into `limit`, the add's own `accepts_limit`, with
/// `review`, the `review` command they are of. They are every line the task's last diff review left
/// open, word for word, when that review read the entry's head and found a Blocker (which stops
/// the done report): then they must be given, or `[]` when the limit is none of them. An empty
/// list leaves `limit` as it is.
pub(super) fn limit_findings(
    c: &Connection,
    args: &Value,
    task: &str,
    limit: Option<&mut Value>,
) -> Result<(), DoorError> {
    let texts = || usage("findings is a list of the review's open findings, each a text");
    let given: Option<Vec<&str>> = match args.get("findings") {
        None | Some(Value::Null) => None,
        Some(Value::Array(l)) => Some(
            l.iter()
                .map(|f| f.as_str().ok_or_else(texts))
                .collect::<Result<_, _>>()?,
        ),
        Some(_) => return Err(texts()),
    };
    let Some(limit) = limit else {
        return match given {
            None => Ok(()),
            Some(_) => Err(usage("findings are given with limit and head")),
        };
    };
    let last = newest_diff_review(c, task, false).map_err(internal)?;
    let open: Result<(i64, Vec<String>), String> = match last {
        None => Err("the task has no diff review".into()),
        Some((_, r)) if r["head"] != limit["head"] => {
            Err("the task's last diff review read another head".into())
        }
        Some((_, r)) if r["findings"]["blocker"].as_i64() == Some(0) => {
            Err("the task's last diff review found no Blocker, so it stops no done report".into())
        }
        Some((id, r)) => match open_lines(&r) {
            Ok(lines) => Ok((id, lines)),
            Err(why) => Err(format!("of the task's last diff review: {why}")),
        },
    };
    let (review, lines, given) = match (given, open) {
        (Some(g), _) if g.is_empty() => return Ok(()),
        (None, Err(_)) => return Ok(()),
        (Some(_), Err(why)) => {
            return Err(refuse(
                ErrorKind::Usage,
                format!("these findings cannot be accepted: {why}"),
                "leave findings out",
            ));
        }
        (given, Ok((review, lines))) => (review, lines, given.unwrap_or_default()),
    };
    if !same_lines(&given, &lines) {
        return Err(refuse(
            ErrorKind::Usage,
            format!(
                "findings holds every finding the last diff review of that head left open, word \
                 for word:\n{}",
                lines.join("\n")
            ),
            "one yes accepts them all or none; give [] when the limit is none of them",
        ));
    }
    limit["findings"] = json!(lines);
    limit["review"] = json!(review);
    Ok(())
}

/// Issues 1835, 2868: refuses an add of `question` for `task` that would leave an entry that
/// accepts a known limit with what `only_the_limit` refuses. Judged on what the open entry of that
/// question holds and `context`, the parts this add gives, together.
pub(super) fn limit_alone(
    c: &Connection,
    task: &str,
    question: &str,
    context: &Value,
) -> Result<(), DoorError> {
    let held: Option<PendingContext> = c
        .query_row(
            "SELECT p.context_json FROM pending p JOIN runs r ON r.id = p.run_id
              WHERE r.task_id = ?1 AND p.kind = 'question' AND p.question = ?2
                AND p.status = 'open' AND p.prompt_text IS NULL ORDER BY p.id LIMIT 1",
            params![task, question],
            |r| r.get::<_, PendingContext>(0),
        )
        .optional()
        .map_err(internal)?;
    let mut fields = match held.as_ref().map(PendingContext::value) {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    };
    if let Value::Object(given) = context {
        fields.extend(given.clone());
    }
    only_the_limit(&PendingContext::of(Value::Object(fields)))
}

/// Issue 2868: `only_the_limit` for the entry `id` as it is stored: one an older makibad let hold
/// both is neither escalated nor answered yes (`yes`). An escalate judges only an open entry; the
/// refusal of any other status is its own.
pub(super) fn limit_alone_held(c: &Connection, id: i64, yes: bool) -> Result<(), DoorError> {
    let row: Option<(String, PendingContext)> = c
        .query_row(
            "SELECT status, context_json FROM pending WHERE id = ?1 AND kind = 'question'",
            [id],
            |r| Ok((r.get(0)?, r.get::<_, PendingContext>(1)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((status, context)) = row else {
        return Ok(());
    };
    let next = match (yes, status.as_str()) {
        (false, "open") => "withdraw it and ask again with the limit alone",
        (false, _) => return Ok(()),
        // The person's yes in place of their own no: an answered entry cannot be withdrawn.
        (true, "answered") => {
            "nothing was recorded and the answer no stands: tell the secretary what you meant"
        }
        (true, _) => {
            "nothing was recorded: tell the secretary to withdraw the entry and ask again with \
             the limit alone"
        }
    };
    only_the_limit(&context).map_err(|e| {
        refuse(
            ErrorKind::Conflict,
            format!("pending entry {id} takes no yes as it is: {}", e.message),
            next,
        )
    })
}

/// Issue 2935 (line L-K13): a question of stop kind `design` of a task dispatched design-first, as
/// it is stored.
struct DesignEntry {
    task: String,
    status: String,
    /// Whether the answer is kept for the person (`owner`).
    owner: bool,
    /// What else a yes to it would do, in the words of the refusals.
    also: Option<&'static str>,
}

impl DesignEntry {
    /// The entry `id`, or `None` for any other entry.
    fn of(c: &Connection, id: i64) -> Result<Option<DesignEntry>, DoorError> {
        let row: Option<(String, String, String, String)> = c
            .query_row(
                "SELECT r.task_id, p.status, p.question, p.context_json
                 FROM pending p JOIN runs r ON r.id = p.run_id
                 WHERE p.id = ?1 AND p.kind = 'question'
                   AND CASE WHEN json_valid(p.context_json)
                            THEN json_extract(p.context_json, '$.kind') = 'design' END",
                [id],
                |r| r.try_into(),
            )
            .optional()
            .map_err(internal)?;
        let Some((task, status, question, context)) = row else {
            return Ok(None);
        };
        if !super::design_approval::design_first(c, &task).map_err(internal)? {
            return Ok(None);
        }
        let context = PendingContext::lossy(&context);
        let v = context.value();
        // `limit_question` and `landed_limit_question` begin alike.
        let limit = limit_question(&task, "");
        let also = if !v["hold"].is_null() {
            Some("lifts a hold")
        } else if question == abandon_question(&task) {
            Some("ends the task")
        } else if language_subject(&question).is_some() {
            Some("passes the language check")
        } else if !v["review_rounds"].is_null() {
            Some("allows more review rounds")
        } else if !v["accepts_limit"].is_null()
            || question.starts_with(limit.trim_end_matches(": "))
        {
            Some("accepts a known limit")
        } else if !v["asks_line"].is_null() && v["asks_line"] != "own" {
            Some("is about another stop")
        } else {
            None
        };
        Ok(Some(DesignEntry {
            task,
            status,
            owner: v["owner"] == true,
            also,
        }))
    }
}

/// Issue 2935: a draft whose yes would do more than approve the design is not put to the person.
pub(super) fn design_escalate_refusal(c: &Connection, id: i64) -> Result<(), DoorError> {
    match DesignEntry::of(c, id)? {
        Some(DesignEntry {
            status,
            also: Some(what),
            ..
        }) if status == "open" => Err(refuse(
            ErrorKind::Conflict,
            format!(
                "pending entry {id} asks for the design and also {what}, so it is not put forward \
                 as the design's question and stays a draft. Withdraw it and ask for the design \
                 alone."
            ),
            "",
        )),
        _ => Ok(()),
    }
}

/// Issue 2935: why the design question `id` takes no `answer` by `actor`. It was never put to the
/// person; or, while the design waits, a yes of `actor` would not count; or a yes would do more
/// than approve the design. The caller has judged that the entry takes an answer at all: an
/// answered one is here only for the person's change of their own answer.
fn design_answer_refusal(
    c: &Connection,
    actor: &str,
    id: i64,
    answer: &str,
) -> Result<(), DoorError> {
    let Some(e) = DesignEntry::of(c, id)? else {
        return Ok(());
    };
    let conflict = |message: String| Err(refuse(ErrorKind::Conflict, message, ""));
    match e.status.as_str() {
        "open" => {
            return conflict(format!(
                "the design question of pending entry {id} was not put to you, so it takes no \
                 answer; nothing was recorded. The secretary must put it to you first."
            ));
        }
        // A yes may always be taken back. A no becomes a yes only where the person was asked.
        "answered" => {
            if answer == "yes" && (e.also.is_some() || !was_escalated(c, id)?) {
                return conflict(format!(
                    "pending entry {id} takes no yes, so your earlier no stands; nothing was \
                     recorded. Tell the secretary what you meant: the design is then asked in a \
                     new question."
                ));
            }
            return Ok(());
        }
        _ => {}
    }
    // Issue 2932: of a task a lane started from a `decision` Issue only the person's yes counts.
    let persons_alone = super::design_approval::decided(c, &e.task)
        .map_err(internal)?
        .is_some();
    let counts = if persons_alone {
        actor == crate::spec::AGENT_PERSON
    } else {
        crate::spec::approved_for_the_person(actor)
    };
    if !counts
        && super::push::design_wait_with(c, &e.task, &|| Ok(None))
            .map_err(internal)?
            .is_some()
    {
        let message = if actor == crate::spec::AGENT_OPERATOR {
            format!(
                "the operator's answer to the design question of this task does not count; \
                 nothing was recorded. The person answers pending entry {id}."
            )
        } else {
            let who = if e.owner || persons_alone {
                "The person"
            } else {
                "The person or the operator"
            };
            format!(
                "the {actor}'s answer to the design question of a design-first task does not \
                 count; nothing was recorded and pending entry {id} stays open. {who} answers it \
                 with makiba answer {id} yes or no"
            )
        };
        return Err(refuse(ErrorKind::Denied, message, ""));
    }
    match e.also {
        Some(what) if answer == "yes" => {
            let held = if what == "lifts a hold" {
                " If the task must stay held, the secretary first records an ordinary hold, since \
                 the withdrawal lifts this one."
            } else {
                ""
            };
            conflict(format!(
                "pending entry {id} asks for the design and also {what}, so it takes no yes; \
                 nothing was recorded. Tell the secretary to withdraw it and ask for the design \
                 alone.{held}"
            ))
        }
        _ => Ok(()),
    }
}

/// Whether the entry `id` was put to the person by `pending escalate`. The recorded result says
/// so, not the accepted call: one that only links an answered entry (`covers`) answers `answered`.
fn was_escalated(c: &Connection, id: i64) -> Result<bool, DoorError> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM commands
           WHERE verb = 'pending' AND status IN ('accepted', 'done')
             AND json_extract(args_json, '$.action') = 'escalate'
             AND json_extract(args_json, '$.id') = ?1
             AND json_extract(result_json, '$.result.status') = 'escalated')",
        [id],
        |r| r.get(0),
    )
    .map_err(internal)
}

/// Issues 1835, 2868: refuses an entry holding `all` that accepts a known limit when another
/// permission stands beside it, which makibad's words for it do not name. One that accepts a
/// review's findings is also about no stop of makibad's, and has a reason the close can take.
fn only_the_limit(all: &PendingContext) -> Result<(), DoorError> {
    let Some(limit) = all.accepts_limit() else {
        return Ok(());
    };
    let findings = limit["findings"].is_array();
    let what = if findings {
        "a review's findings"
    } else {
        "a known limit"
    };
    let v = all.value();
    let mut beside: Vec<&str> = ["review_rounds", "review_kind", "edits_tests"]
        .into_iter()
        .filter(|f| !v[*f].is_null())
        .collect();
    if v["kind"] == "design" {
        beside.push("stop_kind design");
    }
    if findings && !v["asks_line"].is_null() && v["asks_line"] != "own" {
        beside.push("stop_line other than own");
    }
    if !beside.is_empty() {
        return Err(refuse(
            ErrorKind::Usage,
            format!(
                "an entry that accepts {what} takes no {}",
                beside.join(", no ")
            ),
            "makibad words such an entry, and its words name no other permission: ask that in a \
             question of its own",
        ));
    }
    if findings && !all.part("why").is_some_and(one_line) {
        return Err(refuse(
            ErrorKind::Usage,
            "an entry that accepts a review's findings takes a why of one line, not blank",
            "the close gives it as its reason, which is one line",
        ));
    }
    Ok(())
}

/// Issue 2491: refuses an add of `question` for `task` that would leave an entry holding
/// `accepts_limit` with words that are not makibad's own, or change what one accepts. `limit` is
/// the add's own `accepts_limit`, `plain` whether it gives plain words. With `limit`, the question
/// is makibad's form word for word, no plain words are given, and an entry of the same question
/// still open or escalated is one that already holds exactly that `accepts_limit` (an entry is
/// never turned into one, and its full head never changes). Without it, no plain words are given
/// while any open or escalated entry of the same question holds one.
pub(super) fn limit_words_kept(
    c: &Connection,
    task: &str,
    question: &str,
    limit: Option<&Value>,
    plain: bool,
) -> Result<(), DoorError> {
    let held: Option<(i64, Option<String>)> = c
        .query_row(
            "SELECT p.id, json_extract(p.context_json, '$.accepts_limit') FROM pending p
               JOIN runs r ON r.id = p.run_id
              WHERE r.task_id = ?1 AND p.kind = 'question' AND p.question = ?2
                AND p.status IN ('open', 'escalated') AND p.prompt_text IS NULL
              ORDER BY p.id DESC LIMIT 1",
            params![task, question],
            |r| r.try_into(),
        )
        .optional()
        .map_err(internal)?;
    let stored = held.as_ref().and_then(|(id, s)| {
        s.as_deref()
            .map(|s| (*id, serde_json::from_str::<Value>(s).unwrap_or(Value::Null)))
    });
    let words = "makibad words an entry that accepts a known limit itself";
    let Some(limit) = limit else {
        // Any entry of the question, not only the newest: plain words may renew an older
        // escalated one (`renewed_escalated`).
        let holder: Option<i64> = if plain {
            c.query_row(
                "SELECT p.id FROM pending p JOIN runs r ON r.id = p.run_id
                  WHERE r.task_id = ?1 AND p.kind = 'question' AND p.question = ?2
                    AND p.status IN ('open', 'escalated') AND p.prompt_text IS NULL
                    AND json_type(p.context_json, '$.accepts_limit') IS NOT NULL
                  ORDER BY p.id LIMIT 1",
                params![task, question],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?
        } else {
            None
        };
        if let Some(id) = holder {
            return Err(refuse(
                ErrorKind::Usage,
                format!("pending entry {id} accepts a known limit: it takes no plain words"),
                words,
            ));
        }
        return Ok(());
    };
    let expected = landed_limit_question(
        task,
        limit["head"].as_str().unwrap_or_default(),
        limit["finding"].as_str().unwrap_or_default(),
    );
    if question != expected {
        return Err(refuse(
            ErrorKind::Usage,
            "with limit and head, the question is makibad's form word for word",
            format!("ask {expected:?}"),
        ));
    }
    if plain {
        return Err(refuse(
            ErrorKind::Usage,
            "an entry that accepts a known limit takes no plain words",
            words,
        ));
    }
    match (held, stored) {
        (None, _) => Ok(()),
        (Some(_), Some((_, s))) if s == *limit => Ok(()),
        (Some((id, _)), Some(_)) => Err(refuse(
            ErrorKind::Conflict,
            format!(
                "pending entry {id} accepts the known limit for another head, finding or review"
            ),
            "withdraw it and ask again",
        )),
        (Some((id, _)), None) => Err(refuse(
            ErrorKind::Conflict,
            format!("pending entry {id} asks the same question without accepting a known limit"),
            "withdraw it and ask again with limit and head: only a new entry accepts one",
        )),
    }
}

/// `pending add`'s `review_kind` (Issue 1651): which rounds `review_rounds` counts; `None` when it
/// is not given, which an entry reads as diff.
pub(super) fn review_kind_arg(args: &Value) -> Result<Option<&str>, DoorError> {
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
/// has one. The number is above `task`'s maximum of its kind (Issue 2419). For design rounds (Issue 1651) the first line
/// also says design, and the entry is no design stop: a yes to more rounds must never read as the
/// person's approval of the design. `open` is the entry the add fills in, whose stored parts count
/// where the add gives none.
pub(super) fn rounds_shown(
    c: &Connection,
    task: &str,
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
                    <(
                        Option<String>,
                        Option<String>,
                        Option<String>,
                        Option<String>,
                    )>::try_from(r)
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
    // Issue 2419: the task's maximum of the kind, the person's setting.
    let cap = super::review::rounds_max(c, task, if design { "design" } else { "diff" })
        .map_err(internal)?;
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

/// Issue 2418: refuses an add after which an entry of `task` asking for review rounds would not
/// show the person the open findings the task's denial of that kind carries: each line of the
/// newest `codex_round_denied` of the task and the entry's `review_kind` (none is diff) occurs
/// whole in the question or the background. A denial after which a round of that kind started is
/// stale and asks nothing. `open` is the entry the add fills in, whose stored parts count where the
/// add gives none, as in `rounds_shown`.
pub(super) fn findings_shown(
    c: &Connection,
    task: &str,
    open: Option<i64>,
    question: &str,
    context: &Value,
) -> Result<(), DoorError> {
    let (mut rounds, mut kind, mut background) = (None, None, None);
    if let Some(id) = open {
        (rounds, kind, background) = c
            .query_row(
                "SELECT CAST(json_extract(context_json, '$.review_rounds') AS TEXT),
                        json_extract(context_json, '$.review_kind'),
                        json_extract(context_json, '$.background')
                 FROM pending WHERE id = ?1",
                [id],
                |r| <(Option<String>, Option<String>, Option<String>)>::try_from(r),
            )
            .map_err(internal)?;
    }
    if context.get("review_rounds").is_some() {
        rounds = Some(String::new());
    }
    if let Some(given) = context["review_kind"].as_str() {
        kind = Some(given.to_string());
    }
    if let Some(given) = context["background"].as_str() {
        background = Some(given.to_string());
    }
    if rounds.is_none() {
        return Ok(());
    }
    let mode = kind.unwrap_or_else(|| "diff".into());
    let denial: Option<(i64, String)> = c
        .query_row(
            "SELECT id, payload_json FROM events WHERE kind = 'codex_round_denied'
               AND json_extract(payload_json, '$.task') = ?1
               AND COALESCE(json_extract(payload_json, '$.mode'), 'diff') = ?2
             ORDER BY id DESC LIMIT 1",
            params![task, mode],
            |r| r.try_into(),
        )
        .optional()
        .map_err(internal)?;
    let Some((denied, payload)) = denial else {
        return Ok(());
    };
    // Both are the door's own records, so their ids give the order they were written in.
    let stale: bool = c
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'codex_round_started' AND id > ?3
               AND json_extract(payload_json, '$.task') = ?1
               AND COALESCE(json_extract(payload_json, '$.mode'), 'diff') = ?2)",
            params![task, mode, denied],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if stale {
        return Ok(());
    }
    let payload: Value = serde_json::from_str(&payload).unwrap_or_default();
    let background = background.unwrap_or_default();
    let missing = payload["open"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find(|line| !question.contains(line) && !background.contains(line));
    let Some(line) = missing else {
        return Ok(());
    };
    let round = payload["open_round"]
        .as_i64()
        .map_or_else(String::new, |n| format!(" {n}"));
    Err(refuse(
        ErrorKind::Usage,
        format!(
            "the entry does not hold the open findings of the task's last {mode} round{round}, which the person reads before more rounds: {line}"
        ),
        "put each line of the REVIEW_ROUND_DENIED answer's open findings, as written, in the question or the background",
    ))
}

/// Issue 2418: `findings_shown` for the open entry `id` as it is stored, before `pending escalate`
/// puts it to the person: an entry added before the denial passed its add with nothing to hold.
pub(super) fn findings_held(c: &Connection, id: i64) -> Result<(), DoorError> {
    let entry: Option<(String, String)> = c
        .query_row(
            "SELECT r.task_id, p.question FROM pending p JOIN runs r ON r.id = p.run_id
             WHERE p.id = ?1 AND p.status = 'open' AND json_valid(p.context_json)
               AND json_extract(p.context_json, '$.review_rounds') IS NOT NULL",
            [id],
            |r| r.try_into(),
        )
        .optional()
        .map_err(internal)?;
    let Some((task, question)) = entry else {
        return Ok(());
    };
    findings_shown(c, &task, Some(id), &question, &json!({})).map_err(|e| {
        refuse(
            ErrorKind::Usage,
            format!("pending entry {id} cannot be escalated: {}", e.message),
            "add the lines with pending add of the same task and question (it fills in the open entry's background), then escalate it again",
        )
    })
}

/// Issue 843: `pending add`'s `edits_tests`, an array of non-blank paths, each of which the
/// question's first line holds as a whole path; `None` when it is not given.
pub(super) fn edits_tests_arg(
    args: &Value,
    question: &str,
) -> Result<Option<Vec<String>>, DoorError> {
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
pub(super) fn context_arg(args: &Value) -> Result<Value, DoorError> {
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
pub(super) fn written_plain(c: &Connection, args: &Value) -> Result<Option<Value>, DoorError> {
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
pub(super) fn plain_schema() -> Value {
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
pub(super) fn renewed_escalated(
    c: &Connection,
    task: &str,
    q: &str,
) -> Result<Option<i64>, DoorError> {
    let mut st = c
        .prepare(
            "SELECT p.id, p.status FROM pending p JOIN runs r ON r.id = p.run_id
             WHERE r.task_id = ?1 AND p.kind = 'question' AND p.question = ?2
               AND p.status IN ('open', 'escalated') AND p.prompt_text IS NULL
             ORDER BY p.id",
        )
        .map_err(internal)?;
    let asking: Vec<(i64, String)> = st
        .query_map(params![task, q], |r| r.try_into())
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
pub(super) fn missing_plain(c: &Connection, id: i64) -> Result<(), DoorError> {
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
    // Issue 2491: makibad words an entry that accepts a known limit itself.
    if context.plain().is_some() || context.accepts_limit().is_some() {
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

/// Issue 2429: refuses to put the design entry `id` to the person while its design lists a place
/// that writes a pending entry without the entry-words test and both screen word files
/// (`design_approval::design_entry_words`), naming the missing files last.
pub(super) fn missing_entry_words(c: &Connection, id: i64) -> Result<(), DoorError> {
    let state_dir = c
        .path()
        .and_then(|p| Path::new(p).parent().map(Path::to_path_buf))
        .unwrap_or_default();
    let places = super::prepare::Places::from_env(&state_dir);
    let Some((place, missing)) =
        super::design_approval::design_entry_words(c, &places.repos, id).map_err(internal)?
    else {
        return Ok(());
    };
    Err(refuse(
        ErrorKind::Usage,
        format!(
            "pending entry {id} is a design whose Files: name {place}, a place that writes a pending entry; nothing was escalated. Its Files: lack {}",
            missing.join(", ")
        ),
        format!(
            "the entry-words test requires every such place listed with samples of its entries and their screen words in both languages: send the design back to the worker, which names those files in Files: with the test's row and samples and the screen words in both languages, or, when it adds no place that writes a pending entry and no new case of one, says `{}` on a line of its own; then a new design round, and escalate again",
            super::design_approval::NO_PENDING_WRITER
        ),
    ))
}

/// Issue 2504: refuses to put the design entry `id` to the person while its design lists a path
/// under `.github/` beside a path that needs a test placed first
/// (`design_approval::design_github_step`): a task's branch may change `.github/` neither in its
/// test commit nor after it, so the step lands first on main as its own change.
pub(super) fn missing_github_step(c: &Connection, id: i64) -> Result<(), DoorError> {
    let Some((github, other)) =
        super::design_approval::design_github_step(c, id).map_err(internal)?
    else {
        return Ok(());
    };
    Err(refuse(
        ErrorKind::Usage,
        format!(
            "pending entry {id} is a design whose Files: name {github} beside {other}, which needs a test placed first; nothing was escalated. A task's branch may change .github/ neither in its test commit nor after it, so the hooks would refuse this design's step as approved"
        ),
        "such a step lands first on main as its own change: send the design back to the worker, which takes the .github/ step out of its Files: and proposes it as its own task (its files only under .github/, documents, tests or manifests, with no test commit); that change lands first, then a new design round of this one, and escalate again. A listed folder that may hold other files than tests or documents (such as test/) counts as code: list the files themselves if they are only tests",
    ))
}

/// Refuses to escalate an entry made by `add` whose context lacks a part, naming those parts.
/// An entry made from a screen (`prompt_text`) is not checked: its screen is its context.
pub(super) fn missing_context(c: &Connection, id: i64) -> Result<(), DoorError> {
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
pub(super) struct Question {
    id: i64,
    answer: String,
    pub(super) to: String,
    task: Option<String>,
    pub(super) body: String,
    /// The entry's kind and its question, word for word.
    kind: String,
    question: String,
    /// The claim of who decided the answer (Issue 1519).
    decided_by: Option<String>,
    /// The path and the control the answer came by (Issue 2398), as claimed.
    via: Option<String>,
    control: Option<String>,
    /// The person's earlier answer this one replaces (Issue 2398), when nothing acted on it.
    replaces: Option<Earlier>,
}

/// The person's earlier answer of an entry that a different answer of the person replaces
/// (Issue 2398): its answer, and its message, never pushed, which the replacement withdraws.
pub(super) struct Earlier {
    answer: String,
    message: i64,
}

impl Question {
    /// Mark the entry answered, after its message `message` was stored (or typed). The person's
    /// answer to a worker is told to the secretary (Issue 612); an answer to a stop makibad wrote
    /// is the secretary's message already.
    fn answered(&self, w: &StateWriter, actor: &str, role: Role, message: i64) -> Response {
        // Issue 2398: the earlier answer's message is withdrawn first, and only while it was
        // never pushed: a push the delivery pass made since refuses the change.
        if let Some(earlier) = &self.replaces {
            let withdrawn = w
                .conn()
                .execute(
                    "UPDATE event_deliveries SET status = 'failed',
                       last_error = 'replaced by the person''s changed answer'
                     WHERE status = 'pending' AND attempt = 0 AND first_attempt_at IS NULL
                       AND (source_event_id, recipient) =
                           (SELECT event_id, recipient FROM messages WHERE id = ?1)",
                    [earlier.message],
                )
                .map_err(internal)?;
            if withdrawn != 1 {
                return Err(refuse(
                    ErrorKind::Conflict,
                    format!(
                        "pending entry {} is answered already: its answer {} reached {} meanwhile",
                        self.id, earlier.answer, self.to
                    ),
                    "tell the secretary what you meant",
                ));
            }
        }
        let changed = w
            .conn()
            .execute(
                "UPDATE pending SET status = 'answered', answer = ?1, answered_by = ?2,
                   answered_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                   context_json = json_patch(context_json, json_object('decided_by', ?4))
                 WHERE id = ?3 AND (status IN ('open','escalated','set_aside')
                   OR (status = 'answered' AND answer = 'no' AND ?1 = 'yes'
                       AND json_extract(context_json, '$.stop_line') = 'auto_mode')
                   OR (status = 'answered' AND answer = ?5))",
                params![
                    self.answer,
                    actor,
                    self.id,
                    decided(actor, self.decided_by.as_deref()),
                    self.replaces.as_ref().map(|e| e.answer.as_str()),
                ],
            )
            .map_err(internal)?;
        if changed != 1 {
            return Err(internal(format!(
                "pending entry {} changed while it was answered",
                self.id
            )));
        }
        self.traced(w, actor, message).map_err(internal)?;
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
            let what = match &self.replaces {
                Some(e) => format!(
                    "{} changed the answer of pending entry {} of task {task} from {} to {}. The earlier answer was withdrawn before it reached the worker; the new one was sent to the worker.",
                    who(actor),
                    self.id,
                    e.answer,
                    self.answer
                ),
                None => format!(
                    "{} answered pending entry {} of task {task}: {}. The answer was sent to the worker.",
                    who(actor),
                    self.id,
                    self.answer
                ),
            };
            let told = person_act(w, self.task.as_deref(), &format!("{what}\n{}", self.body))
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
        // Issue 2496: the person's yes to start an Issue a spent budget keeps out.
        super::belt::budget_waits_answered(w, actor, self.id, &self.answer).map_err(internal)?;
        // A stop answered to the secretary may have been a parked run's last (Issue 283).
        super::park::settle(w).map_err(internal)?;
        Ok(json!({"id": self.id, "status": "answered", "message": message}))
    }

    /// `answered` in a transaction of its own, for a typed answer, whose text was typed with no
    /// transaction open: the entry and the person's notice stand together or not at all.
    pub(super) fn answered_alone(
        &self,
        w: &StateWriter,
        actor: &str,
        role: Role,
        message: i64,
    ) -> Response {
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

    /// Issue 2398: the trace of this answer on its entry, in the caller's transaction: its
    /// message (`answer_message`, which a change of the answer withdraws) and one more item of
    /// `answers`, the entry's answers in order, each with who gave it, the path and control it
    /// came by (null when not named) and when. A change is also the event
    /// `pending_answer_changed`.
    fn traced(&self, w: &StateWriter, actor: &str, message: i64) -> crate::db::Result<()> {
        let item = json!({
            "answer": self.answer, "by": actor, "via": self.via, "control": self.control,
            "message": message,
        });
        answer_kept(w, self.id, &item, Some(message))?;
        if let Some(e) = &self.replaces {
            write_event(
                w,
                "pending_answer_changed",
                actor,
                self.task.as_deref(),
                &json!({
                    "pending_id": self.id, "from": e.answer, "to": self.answer,
                    "via": self.via, "control": self.control,
                    "withdrawn_message": e.message, "message": message,
                }),
            )?;
        }
        Ok(())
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
                |r| r.try_into(),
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
        write_event(
            w,
            "codex_round_cap_changed",
            actor,
            Some(task),
            &json!({
                "task": task, "mode": mode, "allowed": allowed_json(rounds),
                "previous": allowed_json(previous),
                "reason": format!("the person answered pending entry {} yes", self.id),
                "pending": self.id,
            }),
        )?;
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
        write_event(
            w,
            "stop_passed",
            crate::spec::AGENT_PERSON,
            Some(task),
            &json!({
                "pending_id": self.id, "holder": crate::stop_pass::HOLDER_LANGUAGE,
                "case": pass["case"], "case_sum": pass["case_sum"], "note": null,
            }),
        )?;
        Ok(())
    }
}

/// `text` with `> ` before each of its lines, whatever ends them.
pub(super) fn quoted(text: &str) -> String {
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
/// `answer` itself); refused when there is none or it is closed, unless `actor` is the person
/// changing their own answer nothing acted on yet (Issue 2398, [`earlier_answer`]).
pub(super) fn question(
    w: &StateWriter,
    actor: &str,
    args: &Value,
) -> Result<Option<Question>, DoorError> {
    let id = id_arg(args)?;
    let answer = str_arg(args, "answer")?;
    if !["yes", "no"].contains(&answer) {
        return Err(usage(format!("answer is yes or no, not {answer:?}")));
    }
    let decided_by = decided_by_arg(args)?;
    let (via, control) = trace_arg(args)?;
    // Issue 2390: out of form, or with `typed`, it is refused here, before anything is typed.
    shown_arg(args)?;
    let note = args
        .get("note")
        .and_then(Value::as_str)
        .filter(|n| !n.is_empty());
    type Row = (
        String,
        String,
        Option<String>,
        String,
        bool,
        bool,
        Option<i64>,
    );
    let row: Option<Row> = w
        .conn()
        .query_row(
            "SELECT p.kind, p.status, r.task_id, p.question,
                    coalesce(json_extract(p.context_json, '$.by') = 'makibad'
                             AND json_extract(p.context_json, '$.range_id') IS NOT NULL, 0)
                    OR coalesce(json_extract(p.context_json, '$.hold') IS NOT NULL, 0)
                    OR (p.run_id IS NULL
                        AND coalesce(json_extract(p.context_json, '$.by') = ?2
                                     OR json_extract(p.context_json, '$.stop_line') IN
                                        ('auto_mode', 'starved_project', 'deps_fetch',
                                         'request_start'),
                                     0)),
                    p.prompt_text IS NOT NULL,
                    CASE WHEN p.run_id IS NULL AND json_valid(p.context_json)
                         THEN json_extract(p.context_json, '$.request') END
             FROM pending p LEFT JOIN runs r ON r.id = p.run_id WHERE p.id = ?1",
            params![id, UP_BY],
            |r| r.try_into(),
        )
        .optional()
        .map_err(internal)?;
    let Some((kind, status, task, question, belt_stop, screen, request)) = row else {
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
    // Issue 2398: the person's different answer replaces their own earlier one nothing acted on.
    let replaces = match live {
        true => None,
        false => earlier_answer(w.conn(), actor, id, answer, &question).map_err(internal)?,
    };
    if !live && replaces.is_none() {
        return Err(refuse(
            ErrorKind::Conflict,
            format!("pending entry {id} is {status} already"),
            "",
        ));
    }
    // Issue 2868: no yes to a known limit grants what the entry's words do not name.
    if answer == "yes" {
        limit_alone_held(w.conn(), id, true)?;
    }
    design_answer_refusal(w.conn(), actor, id, answer)?;
    // A typed answer reaches the terminal before its transaction: typed, a change could reach the
    // worker beside an earlier answer pushed meanwhile, so a change is stored, never typed.
    if replaces.is_some() && args.get("typed") == Some(&json!(true)) {
        return Err(refuse(
            ErrorKind::Conflict,
            format!("pending entry {id} is answered already, and a changed answer is not typed"),
            "answer again without typed: the change is stored and replaces the earlier answer",
        ));
    }
    // The question goes with the answer: two answers of one task are told apart.
    let mut body = format!("Answer to pending entry {id} ({question}): {answer}");
    if let Some(e) = &replaces {
        body.push_str(&format!(
            "\nThis replaces the earlier answer {}, which was withdrawn before it reached you.",
            e.answer
        ));
    }
    if let Some(note) = note {
        body.push_str(&format!("\nNote: {note}"));
    }
    // A stop makibad wrote itself (a gate refusal, a budget; belt.md section 5) is answered to
    // the secretary, who acts on it; it may be a stop of a whole range, with no task. So is an
    // entry `makiba up` wrote for the person (Issue 664, `up_needs_person`), which has no run.
    // Issue 2045: so is the abandon question of a task, so that its answer wakes no worker. Issue
    // 2882: so is a question about a request for new work, which the secretary asked.
    let to_worker = retry && !auto_mode_ends(w.conn(), id).map_err(internal)?;
    let abandon = task
        .as_deref()
        .is_some_and(|t| question == abandon_question(t));
    if (belt_stop || abandon || request.is_some()) && kind == "question" && !to_worker {
        // Issue 1743: the secretary takes the person's message as their word, so no line of the
        // question can pass for their answer or note.
        let mut body = format!("Answer to pending entry {id} (quoted below): {answer}");
        if let Some(note) = note {
            body.push_str(&format!("\nNote: {note}"));
        }
        if let Some(request) = request {
            body.push_str(&format!("\nIt is about request {request}."));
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
            via,
            control,
            replaces,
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
        via,
        control,
        replaces,
    }))
}

/// Issue 2398: `item`, one answer of the entry `id` (answer, by, via, control, and its message
/// when it has one), added to the entry's `answers` with `at`, the entry's `answered_at`, in the
/// caller's transaction, after the entry was marked answered. `message` is also kept as
/// `answer_message`, the message a change of the answer withdraws.
pub(super) fn answer_kept(
    w: &StateWriter,
    id: i64,
    item: &Value,
    message: Option<i64>,
) -> rusqlite::Result<()> {
    w.conn().execute(
        "UPDATE pending SET context_json = json_set(context_json,
           '$.answers', json_insert(COALESCE(json_extract(context_json, '$.answers'), '[]'),
                                    '$[#]', json_patch(?2, json_object('at', answered_at))))
         WHERE id = ?1",
        params![id, item.to_string()],
    )?;
    if let Some(message) = message {
        w.conn().execute(
            "UPDATE pending SET context_json = json_set(context_json, '$.answer_message', ?2)
             WHERE id = ?1",
            params![id, message],
        )?;
    }
    Ok(())
}

/// `answer`'s `via` and `control` (Issue 2398): the path, one of `spec::ANSWER_PATHS`, and the
/// control pressed, short text with no control character. Each is `None` when not given.
pub(super) fn trace_arg(args: &Value) -> Result<(Option<String>, Option<String>), DoorError> {
    let via = match args.get("via") {
        None | Some(Value::Null) => None,
        Some(Value::String(v)) if crate::spec::ANSWER_PATHS.contains(&v.as_str()) => {
            Some(v.clone())
        }
        Some(other) => {
            return Err(usage(format!(
                "via is one of {}, not {other}",
                crate::spec::ANSWER_PATHS.join(", ")
            )));
        }
    };
    let control = match args.get("control") {
        None | Some(Value::Null) => None,
        Some(Value::String(c))
            if !c.is_empty()
                && c.chars().count() <= crate::spec::ANSWER_CONTROL_MAX
                && !c.chars().any(char::is_control) =>
        {
            Some(c.clone())
        }
        Some(_) => {
            return Err(usage(format!(
                "control is text of 1 to {} characters with no control character",
                crate::spec::ANSWER_CONTROL_MAX
            )));
        }
    };
    Ok((via, control))
}

/// `answer`'s `shown` (Issue 2390): the version of the entry the answer is for, or `None` when the
/// argument is absent. Only absence means an answer to whatever stands: a null, an empty text or
/// another type is refused. Never with `typed`, whose text reaches the terminal before the answer
/// is recorded, so no version could be compared in the same step.
fn shown_arg(args: &Value) -> Result<Option<&str>, DoorError> {
    let shown = match args.get("shown") {
        None => return Ok(None),
        Some(Value::String(v)) if !v.is_empty() => v,
        Some(_) => {
            return Err(usage(
                "shown is the version of the entry that was shown, as makiba screen model gives it; nothing was done",
            ));
        }
    };
    if args.get("typed") == Some(&json!(true)) {
        return Err(usage(
            "an answer that names the version shown is never typed; nothing was done",
        ));
    }
    Ok(Some(shown))
}

/// Issue 2390, in the transaction that records the answer: refused as `stale`, with
/// `spec::ANSWER_VERSION_NOT_OPEN` first in its message, when the answer names a version (`shown`)
/// other than the one entry `id` has now.
pub(super) fn version_open(w: &StateWriter, id: i64, args: &Value) -> Result<(), DoorError> {
    let Some(shown) = shown_arg(args)? else {
        return Ok(());
    };
    let now = w
        .conn()
        .query_row(
            "SELECT question, context_json FROM pending WHERE id = ?1",
            [id],
            |r| {
                let context = PendingContext::lossy(&r.get::<_, String>(1)?);
                Ok(context.version(&r.get::<_, String>(0)?))
            },
        )
        .map_err(internal)?;
    if shown == now {
        return Ok(());
    }
    Err(refuse(
        ErrorKind::Stale,
        format!(
            "{}: pending entry {id} changed since the version that was shown; nothing was recorded",
            crate::spec::ANSWER_VERSION_NOT_OPEN
        ),
        "read the entry's version again (pending[] of makiba status --json, or makiba screen model) and answer what it asks now; an entry that is not listed any more was set aside or closed, or its pull request is with GitHub",
    ))
}

/// Issue 2398: the person's own earlier answer of the entry `id` that their different answer
/// `answer` replaces, when nothing has acted on it yet; else `None`, and the entry stays answered.
/// Nothing has acted on it when all of this holds:
/// - `actor` is the person, who gave the earlier answer, yes or no, other than `answer`, to a
///   question (not a prompt or a merge);
/// - that answer went to the task's worker as a message (`answer_message`) that was stored, not
///   typed, and never pushed: its delivery is still `pending`, never attempted;
/// - the entry is none whose answer acts in its own transaction: a step auto mode refused, a read,
///   a transfer, an admit, the language check's question, a raise of review rounds, a wait for
///   another Issue (`ahead`), a hold, a stop of makibad or of `makiba up`;
/// - no event since that message names the entry (`$.pending_id` or `$.pending`), but for an
///   earlier change of its answer.
fn earlier_answer(
    c: &Connection,
    actor: &str,
    id: i64,
    answer: &str,
    question: &str,
) -> rusqlite::Result<Option<Earlier>> {
    if actor != crate::spec::AGENT_PERSON || language_subject(question).is_some() {
        return Ok(None);
    }
    let row: Option<(String, i64, i64)> = c
        .query_row(
            // Read only from a context that is JSON, so no json_extract raises on another.
            "SELECT p.answer, m.id, m.event_id
             FROM (SELECT id, run_id, kind, status, answered_by, answer,
                          CASE WHEN json_valid(context_json)
                               THEN json_extract(context_json, '$.answer_message') END AS said,
                          CASE WHEN json_valid(context_json)
                               THEN json_extract(context_json, '$.stop_line') IS NULL
                                AND json_extract(context_json, '$.read_path') IS NULL
                                AND json_extract(context_json, '$.review_rounds') IS NULL
                                AND json_extract(context_json, '$.ahead_task') IS NULL
                                AND json_extract(context_json, '$.hold') IS NULL
                                AND json_extract(context_json, '$.range_id') IS NULL
                                AND json_extract(context_json, '$.by') IS NULL
                               ELSE 0 END AS plain
                   FROM pending WHERE id = ?1) p
               JOIN runs r ON r.id = p.run_id
               JOIN messages m ON m.id = p.said
               JOIN events e ON e.id = m.event_id
               JOIN event_deliveries d ON d.source_event_id = m.event_id
                                      AND d.recipient = m.recipient
             WHERE p.kind = 'question' AND p.status = 'answered' AND p.plain
               AND p.answered_by = ?2 AND p.answer IN ('yes', 'no') AND p.answer != ?3
               AND m.recipient = ?4 || r.task_id
               AND COALESCE(json_extract(e.payload_json, '$.typed'), 0) = 0
               AND d.status = 'pending' AND d.attempt = 0 AND d.first_attempt_at IS NULL",
            params![
                id,
                crate::spec::AGENT_PERSON,
                answer,
                crate::spec::WORKER_AGENT_PREFIX
            ],
            |r| r.try_into(),
        )
        .optional()?;
    let Some((earlier, message, event)) = row else {
        return Ok(None);
    };
    if auto_mode_entry(c, id)?
        || super::read_extend::entry_path(c, id)?.is_some()
        || super::transfer::is_entry(c, id)?
        || super::admit::is_entry(c, id)?
        || super::push_gate::is_entry(c, id)?
        || super::push_gate::is_proof_entry(c, id)?
    {
        return Ok(None);
    }
    let acted: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE id > ?1 AND kind != 'pending_answer_changed'
           AND (json_extract(payload_json, '$.pending_id') = ?2
                OR json_extract(payload_json, '$.pending') = ?2))",
        params![event, id],
        |r| r.get(0),
    )?;
    Ok((!acted).then_some(Earlier {
        answer: earlier,
        message,
    }))
}

/// `answer` (spec sections 7 and 12) of a question: its answer is queued to the worker and the
/// entry is answered, in the caller's transaction. The answer of a prompt is `answer_prompt`,
/// called by `handle` before any transaction (Issue 578).
pub(super) fn answer(w: &StateWriter, actor: &str, role: Role, args: &Value) -> Response {
    // Issue 2398: a path or control out of form is refused for every answer, explain included.
    trace_arg(args)?;
    // Issue 2173: an explain answers nothing; `handle`'s `explain_refusal` let it through.
    if args.get("answer").and_then(Value::as_str) == Some(EXPLAIN) {
        return explain(w, actor, args);
    }
    let Some(q) = question(w, actor, args)? else {
        return Err(internal(
            "the answer of a prompt is handled by the door's handle",
        ));
    };
    // Issue 2390: before anything a yes grants.
    version_open(w, q.id, args)?;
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
    // Issue 2402: the person's yes to a push gate lets that exact head go.
    if q.answer == "yes"
        && super::push_gate::is_entry(w.conn(), q.id).map_err(internal)?
        && let Err(why) = super::push_gate::granted(w, q.id).map_err(internal)?
    {
        return Err(refuse(
            ErrorKind::Conflict,
            format!("the head is not let go: {why}; nothing was recorded"),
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
pub(super) const EXPLAINED_MAX: usize = crate::spec::BODY_LIMIT;

/// An entry that takes the person's explain, as `explain` and `pending explained` read it.
pub(super) struct ExplainEntry {
    pub(super) task: Option<String>,
    pub(super) question: String,
    /// Who wrote it, when makibad or `makiba up` did (`$.by`).
    by: Option<String>,
    /// The language of its stored plain words.
    language: Option<String>,
    /// Whether it holds plain words `pending add` (or a hold for the person) wrote.
    pub(super) written_plain: bool,
}

/// The entry `id` when it takes the person's explain (`takes_explain_sql`), else a refusal.
pub(super) fn explain_entry(c: &Connection, id: i64) -> Result<ExplainEntry, DoorError> {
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
    version_open(w, id, args)?;
    let event = write_event(
        w,
        "pending_explain_asked",
        actor,
        entry.task.as_deref(),
        &json!({"pending_id": id, "note": note, "task_id": entry.task}),
    )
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
