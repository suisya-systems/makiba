//! `review` (Issue 135): the rounds of a task's second reader, their caps and allowances.

use super::*;

// ---- review (Issue 135) -------------------------------------------------------------------------

/// The starts of the rounds that are not counted: those an Issue 2214 `codex_round_unavailable`
/// names, and those an Issue 2342 `codex_round_ended` names as not counted (a cut round, or one
/// makibad's stop left with no answer). `rounds_used` and `head_read` both leave them out.
const UNCOUNTED: &str = "SELECT json_extract(payload_json, '$.started') FROM events
    WHERE (kind = 'codex_round_unavailable'
           OR (kind = 'codex_round_ended' AND COALESCE(json_extract(payload_json, '$.counted'), 1) = 0))
      AND json_extract(payload_json, '$.started') IS NOT NULL";

/// Issue 2342: how many cut or stopped rounds of `mode` a task may have left uncounted; past
/// that, a cut round counts (line L_K10: a bounded number of times, since a reader can end its own
/// program from inside its sandbox).
pub(super) const CUT_FREE: i64 = 3;

/// Issue 2348: how long one notice of the other program's login trouble holds back the next.
const LOGIN_NOTICE_WINDOW: &str = "-1 hour";

/// The start of a login-trouble notice; the window's check reads the notices by it.
const LOGIN_NOTICE_HEAD: &str = "The review tool fell back to a fresh session";

/// Issue 2348: whether a fallback reason names an authentication or token-refresh failure.
fn is_login_trouble(why: &str) -> bool {
    let why = why.to_lowercase();
    [
        "401",
        "403",
        "unauthorized",
        "token refresh",
        "refresh token",
        "access token",
        "invalid token",
        "expired token",
        "token expired",
        "login",
        "log in",
        "authenticat",
        "credential",
    ]
    .iter()
    .any(|s| why.contains(s))
}

/// Issue 2348: tells the secretary, at most once per window, that the other model's program
/// failed on its login and a fresh session read instead. The window is read from the notices in
/// the ledger, so a restart of makibad does not tell again. A failure to write the notice is
/// left: the round's answer does not depend on it.
fn tell_login_trouble(w: &StateWriter, task: &str, why: &str) {
    if !is_login_trouble(why) {
        return;
    }
    let told: bool = w
        .conn()
        .query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM messages m JOIN events e ON e.id = m.event_id
                  WHERE m.sender = 'makibad' AND m.recipient = ?1 AND m.kind = 'notice'
                    AND substr(m.body, 1, length(?2)) = ?2
                    AND e.occurred_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '{LOGIN_NOTICE_WINDOW}'))"
            ),
            rusqlite::params![crate::spec::AGENT_SECRETARY, LOGIN_NOTICE_HEAD],
            |r| r.get(0),
        )
        .unwrap_or(true);
    if told {
        return;
    }
    let body = format!(
        "{LOGIN_NOTICE_HEAD} of task {task}: the other model's program could not log in ({why}). \
         Its login needs renewing; until then no round has the second model's reading. \
         This notice is not sent again within an hour."
    );
    // Issue 2829: in a transaction of its own, after the round's answer was committed.
    let _ = w.transaction(|w| super::super::verify::notify_secretary(w, Some(task), &body));
}

/// The rounds of `mode` (`diff` or `design`) a task has started; a row without a mode is `diff`.
fn rounds_used(w: &StateWriter, task: &str, mode: &str) -> rusqlite::Result<i64> {
    // Issue 2214: a round whose reader was unavailable is not counted; Issue 2342: nor one cut
    // short with no answer.
    w.conn().query_row(
        &format!(
            "SELECT COUNT(*) FROM events WHERE kind = 'codex_round_started'
               AND json_extract(payload_json, '$.task') = ?1
               AND COALESCE(json_extract(payload_json, '$.mode'), 'diff') = ?2
               AND id NOT IN ({UNCOUNTED})"
        ),
        params![task, mode],
        |r| r.get(0),
    )
}

/// Issue 2342: the cut or stopped rounds of `mode` the task has had left uncounted.
fn free_cuts(w: &StateWriter, task: &str, mode: &str) -> rusqlite::Result<i64> {
    w.conn().query_row(
        "SELECT COUNT(*) FROM events WHERE kind = 'codex_round_ended'
           AND json_extract(payload_json, '$.task') = ?1
           AND json_extract(payload_json, '$.mode') = ?2
           AND COALESCE(json_extract(payload_json, '$.counted'), 1) = 0
           AND json_extract(payload_json, '$.cause') IN ('cut', 'stopped', 'unrecorded')",
        params![task, mode],
        |r| r.get(0),
    )
}

/// Issue 2829: the tasks whose review runs now, each with the start its round committed: `None`
/// while the round is prepared.
pub(super) type RunningRounds = std::collections::HashMap<String, Option<i64>>;

/// Issue 2829: the running rounds of one makibad. Its doors share it, each with its own connection
/// to the ledger: a start is put here before its commit and taken out after its round's records, so
/// a start any of them reads in the ledger while its round runs is here.
#[derive(Clone, Default)]
pub struct Rounds(std::sync::Arc<Mutex<RunningRounds>>);

impl Rounds {
    pub(super) fn lock(&self) -> std::sync::MutexGuard<'_, RunningRounds> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Issue 2829: what a reader of the ledger knows of the round that runs now.
#[derive(Clone, Copy)]
pub(super) enum Now {
    /// Its start, or that none runs.
    Runs(Option<i64>),
    /// Nothing: the newest round, while it has no recorded end, may be running.
    Unknown,
}

/// Issue 2829: a diff round that was started and whose answer was never recorded.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Lost {
    pub(crate) start: i64,
    pub(crate) round: i64,
    pub(crate) head: String,
}

impl Lost {
    /// What the merge gate and the done report say of it. The start's id is unique, so what the
    /// person lets through for one such round holds for no other.
    pub(super) fn words(&self) -> String {
        format!(
            "diff round {} of {} (start {}) was not recorded; a later diff round must pass",
            self.round,
            &self.head[..self.head.len().min(12)],
            self.start
        )
    }
}

/// Issue 2829: the newest diff round of `task` that was started and has no recorded answer, unless
/// a later one was answered as passed; the round that runs now, as `now` knows it, is passed over.
/// It stands against every earlier round of the task. All is read under one open statement, so
/// from one state of the ledger.
///
/// Its life: the start is committed before the reader runs, so nothing need be written when the
/// answer is lost, and a round a stop of makibad cut off reads the same. A recorded answer is a
/// `review` row and never an end alone: the row names its start, or, of a makibad older than that,
/// has the round and head of a start whose own end holds the row's verdict. Uncounted rounds share
/// all three, so such a row is only that of the newest start before it: a task's rounds run one
/// after the other, and the row is written at the round's end.
pub(super) fn lost_round(
    c: &rusqlite::Connection,
    task: &str,
    now: Now,
) -> rusqlite::Result<Option<Lost>> {
    let mut starts = c.prepare(
        "SELECT id, coalesce(json_extract(payload_json, '$.round'), 0),
                coalesce(json_extract(payload_json, '$.head'), ''),
                coalesce(json_extract(payload_json, '$.ended_recorded'), 0) = 1, occurred_at
           FROM events WHERE kind = 'codex_round_started'
            AND json_extract(payload_json, '$.task') = ?1
            AND coalesce(json_extract(payload_json, '$.mode'), 'diff') = 'diff'
          ORDER BY id DESC",
    )?;
    let mut answer = c.prepare(
        "SELECT json_extract(a.result_json, '$.result.verdict') FROM commands a
          WHERE a.verb = 'review' AND a.actor = ?1 AND a.status = 'done'
            AND json_extract(a.result_json, '$.result.kind') = 'diff'
            AND (json_extract(a.result_json, '$.result.started') = ?2
                 OR (json_extract(a.result_json, '$.result.started') IS NULL
                     AND json_extract(a.result_json, '$.result.round') = ?3
                     AND json_extract(a.result_json, '$.result.head') = ?4
                     AND a.received_at >= ?5 AND (?6 IS NULL OR a.received_at < ?6)
                     AND EXISTS (SELECT 1 FROM events e WHERE e.kind = 'codex_round_ended'
                           AND json_extract(e.payload_json, '$.started') = ?2
                           AND coalesce(json_extract(e.payload_json, '$.cause'), '')
                               NOT IN ('stopped', 'unrecorded')
                           AND coalesce(json_extract(e.payload_json, '$.verdict'),
                                        json_extract(a.result_json, '$.result.verdict'))
                               = json_extract(a.result_json, '$.result.verdict'))))
          ORDER BY a.id DESC LIMIT 1",
    )?;
    let mut ended = c.prepare(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'codex_round_ended'
                          AND json_extract(payload_json, '$.started') = ?1)",
    )?;
    let worker = crate::spec::worker_agent_id(task);
    let mut rows = starts.query([task])?;
    // When the round after this one started.
    let mut next: Option<String> = None;
    while let Some(s) = rows.next()? {
        let (start, round, head): (i64, i64, String) = (s.get(0)?, s.get(1)?, s.get(2)?);
        let at: String = s.get(4)?;
        let until = next.replace(at.clone());
        let may_run = match now {
            Now::Runs(running) => running == Some(start),
            Now::Unknown => until.is_none(),
        };
        // A round's end is committed before the round is taken out of the running ones.
        if may_run && !ended.query_row([start], |r| r.get::<_, bool>(0))? {
            continue;
        }
        let verdict: Option<Option<String>> = answer
            .query_row(params![worker, start, round, head, at, until], |r| r.get(0))
            .optional()?;
        match verdict {
            Some(Some(v)) if v == "passed" => return Ok(None),
            Some(_) => {}
            // A start older than `ended_recorded` says nothing of its answer.
            None if s.get(3)? => return Ok(Some(Lost { start, round, head })),
            None => {}
        }
    }
    Ok(None)
}

/// Issue 2829: `lost_round` for a reader that cannot know which round runs now: the newest diff
/// round of `task`, while it has no end, may be that one and is passed over. Never for the merge
/// gate, which knows.
pub(crate) fn lost_ended_round(
    c: &rusqlite::Connection,
    task: &str,
) -> rusqlite::Result<Option<Lost>> {
    lost_round(c, task, Now::Unknown)
}

/// Issue 2342: the end of the round whose start is `started`, written in the caller's transaction
/// unless one is there already: the first end wins. `cause` is `cut` or `stopped` for a round that
/// ended with no answer, or `unrecorded` for one whose answer was lost (Issue 2829), which is not counted while the task has had fewer than `CUT_FREE` such
/// rounds of its mode; else the round is counted as `counted` says. Returns the end the ledger
/// holds: whether it counted the round, and its cause.
#[allow(clippy::too_many_arguments)]
fn end_round(
    w: &StateWriter,
    actor: &str,
    task: &str,
    mode: &str,
    started: i64,
    mut payload: Value,
    cause: Option<&str>,
    counted: bool,
) -> crate::db::Result<(bool, Option<String>)> {
    let first: Option<String> = w
        .conn()
        .query_row(
            "SELECT payload_json FROM events WHERE kind = 'codex_round_ended'
               AND json_extract(payload_json, '$.started') = ?1 ORDER BY id LIMIT 1",
            [started],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(p) = first {
        let p: Value = serde_json::from_str(&p).unwrap_or(Value::Null);
        return Ok((
            p["counted"] != json!(false),
            p["cause"].as_str().map(String::from),
        ));
    }
    let counted = match cause {
        Some(_) => free_cuts(w, task, mode)? >= CUT_FREE,
        None => counted,
    };
    payload["task"] = json!(task);
    payload["mode"] = json!(mode);
    payload["started"] = json!(started);
    payload["counted"] = json!(counted);
    if let Some(c) = cause {
        payload["cause"] = json!(c);
    }
    write_event(w, "codex_round_ended", actor, Some(task), &payload)?;
    Ok((counted, cause.map(String::from)))
}

/// Issue 2342: ends each round of `task` that a start of this code opened and nothing ended: the
/// makibad that ran it stopped before its answer. Run in the admission's transaction, while the
/// door holds the task in `reviewing`, so no round of the task is running.
fn end_stopped(w: &StateWriter, actor: &str, task: &str) -> crate::db::Result<()> {
    let open: Vec<(i64, String)> = {
        let mut q = w.conn().prepare(
            "SELECT id, payload_json FROM events WHERE kind = 'codex_round_started'
               AND json_extract(payload_json, '$.task') = ?1
               AND COALESCE(json_extract(payload_json, '$.ended_recorded'), 0) = 1
               AND id NOT IN (SELECT json_extract(payload_json, '$.started') FROM events
                              WHERE kind = 'codex_round_ended'
                                AND json_extract(payload_json, '$.started') IS NOT NULL)
             ORDER BY id",
        )?;
        q.query_map([task], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    for (started, p) in open {
        let p: Value = serde_json::from_str(&p).unwrap_or(Value::Null);
        let mode = p["mode"].as_str().unwrap_or("diff");
        end_round(
            w,
            actor,
            task,
            mode,
            started,
            json!({"round": p["round"], "head": p["head"],
                   "reason": "the round ended with no answer: makibad stopped while it ran"}),
            Some("stopped"),
            true,
        )?;
    }
    Ok(())
}

/// Issue 1936: when a head no diff round has read gets its round past the allowance, as the
/// review admission below decides it (Issue 1029, capped by Issue 1394 at the task's diff
/// maximum `max`, Issue 2419). The merge gate's `review_missing` refusal and makibad's notice to
/// the worker both say it.
pub(super) fn unread_round_rule(max: i64) -> String {
    format!(
        "a head no diff round has read gets one round even past the allowance, while the task has \
         had fewer than {max} diff rounds; past that only an allowance the person said yes to lets \
         it run"
    )
}

/// Issue 1029: whether a diff round of `task` already started on `head`. Past the allowance, a
/// head no round has read still gets one round.
fn head_read(w: &StateWriter, task: &str, head: &str) -> rusqlite::Result<bool> {
    w.conn().query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'codex_round_started'
               AND json_extract(payload_json, '$.task') = ?1
               AND COALESCE(json_extract(payload_json, '$.mode'), 'diff') = 'diff'
               AND json_extract(payload_json, '$.head') = ?2
               AND id NOT IN ({UNCOUNTED}))"
        ),
        params![task, head],
        |r| r.get(0),
    )
}

/// Issue 2857: each diff round of task `?1` started on head `?2`: its start's id, whether it is
/// `over`, and whether an end of it is `recorded`. One of a makibad that did not record ends is
/// over. One makibad's stop cut off is not: it has no end until the task's next round of either
/// kind, whose admission ends it as `stopped` (`end_stopped`), which says nothing of the head.
const ROUNDS_AT: &str = "SELECT s.id AS id,
         coalesce(json_extract(s.payload_json, '$.ended_recorded'), 0) = 0
           OR EXISTS (SELECT 1 FROM events e WHERE e.id > s.id
                AND e.kind IN ('codex_round_ended', 'codex_round_unavailable')
                AND json_extract(e.payload_json, '$.started') = s.id
                AND coalesce(json_extract(e.payload_json, '$.cause'), '') != 'stopped') AS over,
         EXISTS (SELECT 1 FROM events e WHERE e.id > s.id
           AND e.kind IN ('codex_round_ended', 'codex_round_unavailable')
           AND json_extract(e.payload_json, '$.started') = s.id) AS recorded
    FROM events s WHERE s.kind = 'codex_round_started'
     AND json_extract(s.payload_json, '$.task') = ?1
     AND coalesce(json_extract(s.payload_json, '$.mode'), 'diff') = 'diff'
     AND lower(json_extract(s.payload_json, '$.head')) = lower(?2)";

/// Issue 2511: the diff rounds of `task` started on `head`: whether one is over, counted or not,
/// and whether one runs now. Issue 2857: which one runs is the door's to know (`running`, its
/// start): a start with no end is also what a round leaves whose makibad stopped, or whose end
/// could not be written.
pub(super) fn rounds_at(
    w: &StateWriter,
    task: &str,
    head: &str,
    running: Option<i64>,
) -> rusqlite::Result<(bool, bool)> {
    w.conn().query_row(
        &format!(
            "SELECT coalesce(max(over), 0), coalesce(max(NOT recorded AND id IS ?3), 0)
               FROM ({ROUNDS_AT})"
        ),
        params![task, head, running],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
}

/// Issue 2857: whether the newest diff round of `task` started on `head` started before the event
/// `before` and is not over: with `before` the start of this makibad, no answer of it will come.
pub(crate) fn newest_round_lost(
    c: &rusqlite::Connection,
    task: &str,
    head: &str,
    before: i64,
) -> rusqlite::Result<bool> {
    let lost: Option<bool> = c
        .query_row(
            &format!("SELECT id < ?3 AND NOT over FROM ({ROUNDS_AT}) ORDER BY id DESC LIMIT 1"),
            params![task, head, before],
            |r| r.get(0),
        )
        .optional()?;
    Ok(lost.unwrap_or(false))
}

/// Issues 2414, 2814: the most findings a diff round asks its reader about, and the most bytes of
/// them as they stand in the prompt. The others stay open and wait for a later round.
const CARRIED_MAX: usize = 20;
const CARRIED_BYTES: usize = 16 * 1024;

/// Issue 2414: an extension round's form: `carried-findings` when it asks about earlier rounds'
/// Blockers or Majors, else `unread-head`.
const CARRIED_FORM: &str = "carried-findings";
const UNREAD_FORM: &str = "unread-head";

/// The `[Blocker]` and `[Major]` lines of a round's answer `text`, each whole, as written after
/// leading whitespace, `-`, `*` and backticks (and without trailing backticks).
fn finding_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(|l| {
            l.trim_start_matches(|c: char| c.is_whitespace() || "-*`".contains(c))
                .trim_end_matches(|c: char| c.is_whitespace() || c == '`')
        })
        .filter(|l| l.starts_with("[Blocker]") || l.starts_with("[Major]"))
}

/// `finding_lines` of `text`, each text once.
fn own_findings(text: &str) -> Vec<String> {
    let mut own: Vec<String> = Vec::new();
    for l in finding_lines(text) {
        if !own.iter().any(|x| x == l) {
            own.push(l.to_string());
        }
    }
    own
}

/// Issue 2814: a finding of the task no reader has answered, as a passed answer's `open` holds it:
/// the whole line, the round whose answer last listed it, and the last round whose reader was
/// asked about it (`None` for never).
///
/// The list's life: the record of each passed round writes the whole list as it stands after that
/// round (`open_after`), in the answer, and nothing changes it afterwards; the newest passed diff
/// answer's is the task's (`open_now`). A finding leaves it only by a reader's `answered`.
struct Open {
    finding: String,
    round: i64,
    asked: Option<i64>,
}

fn open_json(open: &[Open]) -> Value {
    open.iter()
        .map(|o| json!({"finding": o.finding, "round": o.round, "asked": o.asked}))
        .collect()
}

/// Issue 2814: the open findings the passed answer `answer` records. An answer of an older makiba
/// has no `open`: then its own finding lines, and each finding its extension carried whose verdict
/// is not `answered` and that no line of it repeats.
fn open_of(answer: &Value) -> Vec<Open> {
    if let Some(open) = answer["open"].as_array() {
        return open
            .iter()
            .filter_map(|o| {
                Some(Open {
                    finding: o["finding"].as_str()?.to_string(),
                    round: o["round"].as_i64()?,
                    asked: o["asked"].as_i64(),
                })
            })
            .collect();
    }
    let round = answer["round"].as_i64().unwrap_or_default();
    let own = own_findings(answer["text"].as_str().unwrap_or_default());
    let carried = unanswered(answer, &own);
    let of = |asked: Option<i64>| {
        move |finding: String| Open {
            finding,
            round,
            asked,
        }
    };
    own.into_iter()
        .map(of(None))
        .chain(carried.into_iter().map(of(Some(round))))
        .collect()
}

/// The findings the extension `answer` carried whose verdict is not `answered` and that no line of
/// `own`, its own findings, repeats.
fn unanswered(answer: &Value, own: &[String]) -> Vec<String> {
    answer["extension"]["carried"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["verdict"] != "answered")
        .filter_map(|c| c["finding"].as_str())
        .filter(|f| !own.iter().any(|l| l.starts_with(f)))
        .map(String::from)
        .collect()
}

/// Issue 2814: the findings of `task` no reader has answered, with the head of the round that holds
/// them: those of its newest passed diff answer, which the merge gate judges too. A round that did
/// not pass changes nothing. `None` when no diff round of the task passed.
fn open_now(c: &rusqlite::Connection, task: &str) -> rusqlite::Result<Option<(String, Vec<Open>)>> {
    Ok(newest_diff_review(c, task, true)?.map(|(_, answer)| {
        let head = answer["head"].as_str().unwrap_or_default().to_string();
        (head, open_of(&answer))
    }))
}

/// Issue 2814: the open findings after the passed round `round` whose uncut answer is `whole`: its
/// own findings, then each of `before` that its reader did not answer and that is not word for word
/// one of its own. `asked` is what the reader was asked about: the finding, and whether it answered
/// it. A finding of its own keeps the `asked` of the earlier entry of the same words.
fn open_after(round: i64, whole: &str, asked: &[(&str, bool)], before: Vec<Open>) -> Vec<Open> {
    let asked_now = |f: &str| asked.iter().any(|(a, _)| *a == f).then_some(round);
    let own = own_findings(whole);
    let mut open: Vec<Open> = own
        .iter()
        .map(|f| Open {
            finding: f.clone(),
            round,
            asked: asked_now(f).or_else(|| {
                before
                    .iter()
                    .find(|b| b.finding == *f)
                    .and_then(|b| b.asked)
            }),
        })
        .collect();
    open.extend(
        before
            .into_iter()
            .filter(|b| !own.contains(&b.finding) && !asked.contains(&(b.finding.as_str(), true)))
            .map(|b| Open {
                asked: asked_now(&b.finding).or(b.asked),
                ..b
            }),
    );
    open
}

/// Issue 2814: what a diff round asks its reader of `open`, named `F1`.. in order: the findings
/// never asked about first, then those asked longest ago, at most `CARRIED_MAX` in
/// `CARRIED_BYTES`; one that does not fit is passed over. With it, how many are left out.
fn to_ask(mut open: Vec<Open>) -> (Carried, usize) {
    open.sort_by_key(|o| o.asked);
    let all = open.len();
    let mut carried: Carried = Vec::new();
    let mut bytes = 0;
    for o in open {
        if carried.len() == CARRIED_MAX {
            break;
        }
        let name = format!("F{}", carried.len() + 1);
        let len = super::review::asked_line(&name, &o.finding).len();
        if bytes + len <= CARRIED_BYTES {
            bytes += len;
            carried.push((name, o.finding));
        }
    }
    let waiting = all - carried.len();
    (carried, waiting)
}

/// Issue 2810: what the passed diff round `answer` left to fix, and how many: its `[Blocker]` and
/// `[Major]` lines, whole, each text once, or the Blockers and Majors it counts when those are
/// more, and each earlier round's finding still open after it (`open_of`; its reader is not told to
/// count those). `None` when nothing is left but the Blockers it counts, which the state `blockers`
/// holds.
pub(super) fn left_findings(answer: &Value) -> Option<(i64, Vec<String>)> {
    let blockers = answer["findings"]["blocker"].as_i64().unwrap_or(0);
    Some(all_left(answer)).filter(|(n, _)| *n > blockers)
}

/// Issue 2829: as `left_findings`, with the Blockers it counts also when nothing else is left, for
/// a state that does not hold them; 0 for nothing left.
pub(super) fn all_left(answer: &Value) -> (i64, Vec<String>) {
    let (mut left, carried): (Vec<String>, Vec<String>) = if answer["open"].is_array() {
        let round = answer["round"].as_i64();
        let (own, earlier): (Vec<Open>, Vec<Open>) = open_of(answer)
            .into_iter()
            .partition(|o| Some(o.round) == round);
        let lines = |of: Vec<Open>| of.into_iter().map(|o| o.finding).collect();
        (lines(own), lines(earlier))
    } else {
        let own = own_findings(answer["text"].as_str().unwrap_or_default());
        let carried = unanswered(answer, &own);
        (own, carried)
    };
    // Each kind apart: a Major that is listed and not counted does not hide behind a Blocker that
    // is counted and not listed.
    let count = |k: &str| answer["findings"][k].as_i64().unwrap_or(0);
    let of = |k: &str, mark: &str| {
        let listed = left.iter().filter(|l| l.starts_with(mark)).count();
        count(k).max(listed as i64)
    };
    let counted = of("blocker", "[Blocker]").saturating_add(of("major", "[Major]"));
    let n = counted.saturating_add(carried.len() as i64);
    left.extend(carried);
    (n, left)
}

/// Issue 1835: every finding the diff review `answer` left open, each line whole, in its order; or
/// why they cannot all be read, for a reader that lets something through on them. Unlike `open_of`
/// it passes over nothing: an answer that did not pass, that names no full head, that records no
/// list or an item that is not whole, or that counts more than it lists gives the reason.
pub(super) fn open_lines(answer: &Value) -> Result<Vec<String>, String> {
    let unread = |what: &str| Err(format!("its findings cannot be read whole: {what}"));
    if answer["verdict"] != "passed" {
        return Err("it did not pass".into());
    }
    if !answer["head"].as_str().is_some_and(full_id) {
        return unread("it names no full head");
    }
    if ["blocker", "major"]
        .iter()
        .any(|k| answer["findings"][k].as_u64().is_none())
    {
        return unread("its counts are not numbers");
    }
    let Some(open) = answer["open"].as_array() else {
        return unread("it records no list of open findings");
    };
    let mut lines = Vec::new();
    for o in open {
        let asked = &o["asked"];
        match o["finding"].as_str() {
            Some(f)
                if (f.starts_with("[Blocker]") || f.starts_with("[Major]"))
                    && !f.chars().any(char::is_control)
                    && o["round"].is_i64()
                    && (asked.is_null() || asked.is_i64()) =>
            {
                lines.push(f.to_string());
            }
            _ => return unread("an open finding is not one whole line"),
        }
    }
    if all_left(answer).0 != lines.len() as i64 {
        return unread("it counts more findings than it lists");
    }
    Ok(lines)
}

/// Issue 1835: the person's standing yes to every finding a task's last diff review left open.
pub(super) struct Accepted {
    /// The entry they answered.
    pub(super) pending: i64,
    /// The `review` command it is about.
    pub(super) review: i64,
    pub(super) head: String,
    pub(super) findings: Vec<String>,
}

/// Issue 1835: the person's yes that stands over the last diff review of `task`, or why there is
/// none. It is read from the newest answered entry of the task that names findings of that very
/// review (`accepts_limit`), by the door's record of the answers: a later no, or another's yes,
/// decides over an earlier yes. A review recorded later, and a round started later whose answer
/// is not recorded (it runs, or its answer was lost), leave none standing. Read by `report done`
/// and by the close.
pub(super) fn accepted_findings(
    c: &rusqlite::Connection,
    task: &str,
) -> Result<Result<Accepted, String>, DoorError> {
    let Some((review, answer)) = newest_diff_review(c, task, false).map_err(internal)? else {
        return Ok(Err("the last diff review cannot be read".into()));
    };
    let findings = match open_lines(&answer) {
        Ok(lines) => lines,
        Err(why) => return Ok(Err(why)),
    };
    let head = answer["head"].as_str().unwrap_or_default().to_string();
    if let Some(lost) = lost_round(c, task, Now::Runs(None)).map_err(internal)? {
        return Ok(Err(lost.words()));
    }
    let entry: Option<(i64, bool, PendingContext)> = c
        .query_row(
            &format!(
                "SELECT p.id, coalesce(p.answer = 'yes' AND p.answered_by = ?4, 0), p.context_json
                   FROM pending p JOIN runs r ON r.id = p.run_id
                  WHERE r.task_id = ?1 AND p.kind = 'question' AND p.status = 'answered'
                    AND json_array_length(p.context_json, '$.accepts_limit.findings') > 0
                    AND json_extract(p.context_json, '$.accepts_limit.task') = ?1
                    AND json_extract(p.context_json, '$.accepts_limit.head') = ?2
                    AND json_extract(p.context_json, '$.accepts_limit.review') = ?3
                  ORDER BY {} LIMIT 1",
                super::NEWEST_ANSWER_FIRST
            ),
            params![task, head, review, crate::spec::AGENT_PERSON],
            |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, PendingContext>(2)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((pending, yes, context)) = entry else {
        return Ok(Err("the person has accepted no finding of it".into()));
    };
    if !yes {
        return Ok(Err(format!(
            "the newest answer about it (pending entry {pending}) is not the person's own yes"
        )));
    }
    let named: Vec<&str> = context
        .accepts_limit()
        .and_then(|l| l["findings"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !same_lines(&named, &findings) {
        return Ok(Err(format!(
            "pending entry {pending} does not name every finding it left open"
        )));
    }
    if !context.part("why").is_some_and(one_line) {
        return Ok(Err(format!(
            "pending entry {pending} gives no reason of one line, which the close needs"
        )));
    }
    Ok(Ok(Accepted {
        pending,
        review,
        head,
        findings,
    }))
}

/// Whether `given` and `lines` hold the same texts, each as often, in any order.
pub(super) fn same_lines(given: &[&str], lines: &[String]) -> bool {
    let mut given = given.to_vec();
    let mut lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    given.sort_unstable();
    lines.sort_unstable();
    given == lines
}

/// Whether `text` is one line and not blank, as the close takes its reason.
pub(super) fn one_line(text: &str) -> bool {
    !text.trim().is_empty() && !text.contains(['\n', '\r'])
}

/// A full commit id: 40 lowercase hexadecimal digits.
fn full_id(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Issue 2414: the reader's verdict on the carried finding `name` in its answer `text`:
/// `answered` or `open` from its one line `FIX <name>: ...`; `none` when it wrote no such line,
/// more than one, or another word.
fn fix_verdict(text: &str, name: &str) -> &'static str {
    let head = format!("FIX {name}:");
    let said: Vec<&str> = text
        .lines()
        .filter_map(|l| l.trim().strip_prefix(head.as_str()))
        .collect();
    // The whole word: `answered` alone, `open` alone or followed by its reason (` - <why>`).
    match said[..] {
        [one] if one.trim() == "answered" => "answered",
        [one] if one.trim() == "open" || one.trim_start().starts_with("open -") => "open",
        _ => "none",
    }
}

/// Issue 2414: findings carried by name: `F1` and its line, ...
type Carried = Vec<(String, String)>;

/// Issue 2431: a short round's form, on a change makibad found holds only words or comments.
const WORDS_FORM: &str = "words-only";
/// Issue 2431: the most short rounds a task has, so that no worker loops on them without end.
pub(super) const SHORT_MAX: i64 = 3;

/// Issue 2431: the short rounds `task` has had (`review_round_extended` of form `words-only`).
fn short_rounds(w: &StateWriter, task: &str) -> rusqlite::Result<i64> {
    w.conn().query_row(
        "SELECT COUNT(*) FROM events WHERE kind = 'review_round_extended'
           AND json_extract(payload_json, '$.task') = ?1
           AND json_extract(payload_json, '$.form') = ?2",
        params![task, WORDS_FORM],
        |r| r.get(0),
    )
}

/// Issue 2431: the task's last counted diff round, its number and head, when the worker `actor`'s
/// answer of that round and head passed, counted, with no Blocker and no Major; `None` otherwise
/// (no such round, or one not established, cut, stopped, or with a Blocker or a Major). Issue 2810:
/// nor with a finding it listed and did not count, or was asked about and did not answer
/// (`left_findings`): the short round reads the new words alone, and its answer would hide it.
fn last_clear_round(
    w: &StateWriter,
    actor: &str,
    task: &str,
) -> rusqlite::Result<Option<(i64, String)>> {
    let last: Option<(i64, String)> = w
        .conn()
        .query_row(
            &format!(
                "SELECT json_extract(payload_json, '$.round'), json_extract(payload_json, '$.head')
                 FROM events WHERE kind = 'codex_round_started'
                   AND json_extract(payload_json, '$.task') = ?1
                   AND COALESCE(json_extract(payload_json, '$.mode'), 'diff') = 'diff'
                   AND json_extract(payload_json, '$.round') IS NOT NULL
                   AND json_extract(payload_json, '$.head') IS NOT NULL
                   AND id NOT IN ({UNCOUNTED})
                 ORDER BY id DESC LIMIT 1"
            ),
            [task],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((round, head)) = last else {
        return Ok(None);
    };
    let answer: Option<String> = w
        .conn()
        .query_row(
            "SELECT json_extract(result_json, '$.result') FROM commands
             WHERE verb = 'review' AND actor = ?1 AND status = 'done'
               AND json_extract(result_json, '$.result.kind') = 'diff'
               AND json_extract(result_json, '$.result.round') = ?2
               AND json_extract(result_json, '$.result.head') = ?3
               AND json_extract(result_json, '$.result.verdict') = 'passed'
               AND COALESCE(json_extract(result_json, '$.result.counted'), 1) != 0
             ORDER BY id DESC LIMIT 1",
            params![actor, round, head],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let answer = answer
        .and_then(|a| serde_json::from_str::<Value>(&a).ok())
        .unwrap_or(Value::Null);
    let findings = &answer["findings"];
    let clear = findings["blocker"] == json!(0)
        && findings["major"] == json!(0)
        && left_findings(&answer).is_none();
    Ok(clear.then_some((round, head)))
}

/// Issue 2431: a words-or-comments short round's paths in the ledger's and the answer's form.
fn paths_json(paths: &[(String, super::super::words_only::Kind)]) -> Value {
    json!(
        paths
            .iter()
            .map(|(p, k)| json!({"path": p, "kind": k.as_str()}))
            .collect::<Vec<_>>()
    )
}

/// Issue 2431: a diff round of `task` that would be refused runs as one short round when the task
/// has had fewer than `SHORT_MAX` of them, its last counted diff round is clear
/// (`last_clear_round`), and the change from that round's head to `snap`'s head holds only words or
/// comments (`words_only::classify`, at the snapshot's base): that round's number and head and the
/// paths, else `None`.
#[allow(clippy::type_complexity)]
fn short_round(
    w: &StateWriter,
    actor: &str,
    task: &str,
    places: &super::prepare::Places,
    run: &ReviewRun,
    snap: &super::review::Snapshot,
) -> rusqlite::Result<Option<(i64, String, Vec<(String, super::super::words_only::Kind)>)>> {
    if short_rounds(w, task)? >= SHORT_MAX {
        return Ok(None);
    }
    // Issue 2829: a lost round may have found what no answer holds, and a short round, which reads
    // the new words alone, would hide it.
    if lost_round(w.conn(), task, Now::Runs(None))?.is_some() {
        return Ok(None);
    }
    let Some((round, from)) = last_clear_round(w, actor, task)? else {
        return Ok(None);
    };
    let gitdir = super::run_repo::dir(&places.settings, task);
    let clone = places.repos.join(&run.project);
    let git = || super::run_repo::git(&gitdir, &run.workplace);
    // Issue 2394: the trust list the person set at the door is a third place of the list.
    let door = super::design_approval::Door::load(w.conn(), &run.project)?;
    Ok(
        super::super::words_only::classify_with(&clone, &git, &snap.base, &from, &snap.head, &door)
            .map(|paths| (round, from, paths)),
    )
}

/// Issue 2814: what a diff round asks its reader about the task's earlier findings.
struct Asks {
    /// The findings asked about, by name.
    carried: Carried,
    /// How many more are open and wait for a later round.
    waiting: usize,
    /// The head the worker's proposed fix starts at: that of the newest passed round, the last one
    /// that read the change, else of the last counted round. `None` when there is neither.
    from: Option<String>,
}

/// Issues 2414, 2814: what the next diff round of `task` asks, read before its start is written.
fn asks(w: &StateWriter, actor: &str, task: &str) -> rusqlite::Result<Asks> {
    let (from, open) = match open_now(w.conn(), task)? {
        Some((head, open)) => (Some(head), open),
        None => (
            last_answer(w, actor, task, "diff")?.map(|(_, head, _)| head),
            Vec::new(),
        ),
    };
    let (carried, waiting) = to_ask(open);
    Ok(Asks {
        carried,
        waiting,
        from,
    })
}

/// Issues 2414, 2418: the task's last counted round of `mode`: its number, its head, and the
/// passed, counted answer of the worker `actor` that names that round and head, as `Door::review`
/// records it. The round is the newest counted `codex_round_started` of the mode. A round with no
/// such answer (stopped, cut, not established) has none. `None` when the task has had no counted round of the mode.
fn last_answer(
    w: &StateWriter,
    actor: &str,
    task: &str,
    mode: &str,
) -> rusqlite::Result<Option<(i64, String, Option<Value>)>> {
    let last: Option<(i64, String)> = w
        .conn()
        .query_row(
            &format!(
                "SELECT json_extract(payload_json, '$.round'), json_extract(payload_json, '$.head')
                 FROM events WHERE kind = 'codex_round_started'
                   AND json_extract(payload_json, '$.task') = ?1
                   AND COALESCE(json_extract(payload_json, '$.mode'), 'diff') = ?2
                   AND json_extract(payload_json, '$.round') IS NOT NULL
                   AND json_extract(payload_json, '$.head') IS NOT NULL
                   AND id NOT IN ({UNCOUNTED})
                 ORDER BY id DESC LIMIT 1"
            ),
            params![task, mode],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((round, head)) = last else {
        return Ok(None);
    };
    let answer: Option<String> = w
        .conn()
        .query_row(
            "SELECT json_extract(result_json, '$.result') FROM commands
             WHERE verb = 'review' AND actor = ?1 AND status = 'done'
               AND json_extract(result_json, '$.result.kind') = ?4
               AND json_extract(result_json, '$.result.round') = ?2
               AND json_extract(result_json, '$.result.head') = ?3
               AND json_extract(result_json, '$.result.verdict') = 'passed'
               AND COALESCE(json_extract(result_json, '$.result.counted'), 1) != 0
             ORDER BY id DESC LIMIT 1",
            params![actor, round, head, mode],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let answer = answer.and_then(|a| serde_json::from_str::<Value>(&a).ok());
    Ok(Some((round, head, answer)))
}

/// Issue 2418: a denial's words for the findings open after round `open` (its number and lines):
/// nothing when none is open.
fn open_words(open: Option<&(i64, Vec<String>)>) -> String {
    match open {
        Some((n, lines)) if !lines.is_empty() => {
            let mut s = format!(
                "\nopen findings after round {n} (the person's entry for more rounds holds each line):"
            );
            for l in lines {
                s.push_str("\n- ");
                s.push_str(l);
            }
            s
        }
        _ => String::new(),
    }
}

/// Issue 2418: the open findings of `mode`, which a denial carries to the person's entry, each
/// whole, with the number of the task's last counted round of the mode: for `diff` every finding of
/// the task no reader has answered (`open_now`, Issue 2814), for `design` that round's own (a
/// design round asks about none). `None` when the task has had no counted round of the mode.
fn open_findings(
    w: &StateWriter,
    actor: &str,
    task: &str,
    mode: &str,
) -> rusqlite::Result<Option<(i64, Vec<String>)>> {
    let Some((round, _, answer)) = last_answer(w, actor, task, mode)? else {
        return Ok(None);
    };
    let open = if mode == "diff" {
        open_now(w.conn(), task)?.map(|(_, open)| open)
    } else {
        answer.as_ref().map(open_of)
    };
    let lines = open.into_iter().flatten().map(|o| o.finding).collect();
    Ok(Some((round, lines)))
}

/// Issue 2417: the answer to a design call past the last round that `design_approval::fix_unread`
/// lets go on (`f`, its value): no round ran; the round it stands for, its findings and the fixes.
fn fix_unread_answer(f: &Value, allowed: Option<i64>, base: &str, head: &str) -> Value {
    let n = f["fixes"].as_array().map_or(0, Vec::len);
    json!({
        "verdict": "fix-unread",
        "kind": "design",
        "reader": f["reader"],
        "round": f["round"],
        "allowed": allowed_json(allowed),
        "base": base,
        "head": head,
        "findings": f["findings"],
        "fixes": f["fixes"],
        "text": format!(
            "No round ran. Round {} left no Blocker and {} Major(s), and the design states {n} \
             fix(es) under Fixes: makibad records design_fix_unread. Each full diff round asks its \
             reader a FIX D<n> verdict on each fix until one answers it (a short round on words \
             or comments alone does not).",
            f["round"], f["majors"]
        ),
        "next": FIX_UNREAD_NEXT,
    })
}

// Issue 2873: what the worker does after an answer that asks for another step than the usual one,
// told in the answer (`next`) and not in its rules. Words alone: no code reads them.

const NOT_ESTABLISHED_NEXT: &str =
    "Do not call review again at once: report the reason and wait for the secretary.";

const UNAVAILABLE_NEXT: &str = "This round was not counted. If this call was itself the one more \
    call after an unavailable answer, report blocked with the reason. Else call review once more, \
    later in the turn, after any other work you have left.";

const FIX_UNREAD_NEXT: &str = "Go on as after a round with neither Blocker nor Major: report the \
    design with this answer. A design that touches a trust boundary still waits for the person's \
    approval.";

/// Issue 2873: what the worker does after a counted, passed design round `round` that left
/// `blocker` and `major` findings, when it was the last of its allowance: how a call past it may
/// still go on, as `design_approval::fix_unread` and `extra_round` judge that call, or that none
/// can. `None` before the last round and after one that left neither.
fn last_design_next(
    w: &StateWriter,
    task: &str,
    round: i64,
    allowed: Option<i64>,
    blocker: i64,
    major: i64,
) -> rusqlite::Result<Option<String>> {
    use super::design_approval::{FIX_BYTES, FIXES_MAX};
    if allowed.is_none_or(|a| round < a) || (blocker == 0 && major == 0) {
        return Ok(None);
    }
    let max = super::review::rounds_max(w.conn(), task, "design")?;
    let fix_unread = major <= FIXES_MAX as i64 && design_fix_record(w.conn(), task)?.is_none();
    let extra = round == max && allowed == Some(max);
    if blocker > 0 || !(fix_unread || extra) {
        let why = if round >= max {
            "no further design round runs without the person's yes"
        } else {
            "only the secretary raises the allowance"
        };
        return Ok(Some(format!(
            "Report blocked with the design and the findings: {why}."
        )));
    }
    let spent = format!("The design rounds are spent, with no Blocker and {major} Major(s) left. ");
    let stop = " But if the same finding stayed through three rounds, or a fix would undo the \
                last round's fix, report blocked instead, as your rules say.";
    Ok(Some(if fix_unread {
        format!(
            "{spent}In the whole design, in place of any earlier `Fixes:` part, write a line \
             `Fixes:` alone, then one line `- <fix>` per Major (no tab or other control \
             character, at most {FIXES_MAX} lines of at most {FIX_BYTES} bytes), then a blank \
             line, and call review once more: makibad runs one extra round or answers \
             fix-unread.{stop}"
        )
    } else {
        format!(
            "{spent}If the design's `Files:` touch no trust boundary and no existing test, write \
             in the whole design, in place of any earlier `Fixes:` part, a line `Fixes:` alone, \
             then one line `- <fix>` per Major, then a blank line, and call review once more: \
             makibad runs one extra round, or denies the call when it cannot. Else report blocked \
             with the design and the findings.{stop}"
        )
    }))
}

/// Issue 2417: the design fixes of `task` a diff round asks a verdict on, with the design's files:
/// each fix of its `design_fix_unread` that no done diff `review` of the worker `actor` answered
/// `passed`, counted, with that fix's verdict `answered`. `None` when there is no such record or
/// every fix is answered.
fn design_fixes_due(
    w: &StateWriter,
    actor: &str,
    task: &str,
) -> rusqlite::Result<Option<(Carried, Vec<String>)>> {
    let Some((fixes, files)) = design_fix_record(w.conn(), task)? else {
        return Ok(None);
    };
    let verdicts = fix_verdicts(w.conn(), actor)?;
    let due: Carried = fixes
        .into_iter()
        .filter(|(name, _)| verdicts.get(name).map(String::as_str) != Some("answered"))
        .collect();
    Ok((!due.is_empty()).then_some((due, files)))
}

/// Issue 2417: the fixes (name, text) and files of `task`'s `design_fix_unread`, if any.
fn design_fix_record(
    c: &rusqlite::Connection,
    task: &str,
) -> rusqlite::Result<Option<(Carried, Vec<String>)>> {
    let p: Option<String> = c
        .query_row(
            "SELECT payload_json FROM events WHERE kind = 'design_fix_unread'
               AND json_extract(payload_json, '$.task') = ?1 ORDER BY id LIMIT 1",
            [task],
            |r| r.get(0),
        )
        .optional()?;
    let Some(p) = p else { return Ok(None) };
    let p: Value = serde_json::from_str(&p).unwrap_or(Value::Null);
    let fixes: Carried = p["fixes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            Some((
                f["name"].as_str()?.to_string(),
                f["fix"].as_str()?.to_string(),
            ))
        })
        .collect();
    let files: Vec<String> = p["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f.as_str().map(String::from))
        .collect();
    Ok(Some((fixes, files)))
}

/// Issue 2417: each design fix's newest verdict from the passed, counted diff `review` answers of
/// the worker `actor` that asked about it.
fn fix_verdicts(
    c: &rusqlite::Connection,
    actor: &str,
) -> rusqlite::Result<std::collections::HashMap<String, String>> {
    let mut q = c.prepare(
        "SELECT json_extract(result_json, '$.result.design_fixes') FROM commands
         WHERE verb = 'review' AND actor = ?1 AND status = 'done'
           AND json_extract(result_json, '$.result.kind') = 'diff'
           AND json_extract(result_json, '$.result.verdict') = 'passed'
           AND COALESCE(json_extract(result_json, '$.result.counted'), 1) != 0
           AND json_type(result_json, '$.result.design_fixes') = 'array'
         ORDER BY id",
    )?;
    let rows = q
        .query_map([actor], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = std::collections::HashMap::new();
    for row in rows {
        let fixes: Value = serde_json::from_str(&row).unwrap_or(Value::Null);
        for f in fixes.as_array().into_iter().flatten() {
            if let (Some(n), Some(v)) = (f["name"].as_str(), f["verdict"].as_str()) {
                out.insert(n.to_string(), v.to_string());
            }
        }
    }
    Ok(out)
}

/// A task's allowance of `mode` (`diff` or `design`): the last `codex_round_cap_changed` of that
/// mode (a row without a mode is `diff`), else the mode's default (design: the task's maximum;
/// diff: `DIFF_ALLOWED`, held to the maximum); `None` is unlimited. An allowance above the task's
/// maximum of the mode (`review::rounds_max`) counts only when the person set it or it names their
/// yes (`pending`); any other reads as the maximum (Issues 1651, 2419), so a lowered maximum binds
/// an allowance granted before.
pub(super) fn rounds_allowed(
    w: &StateWriter,
    task: &str,
    mode: &str,
) -> rusqlite::Result<Option<i64>> {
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
    let set = super::review::rounds_max_set(w.conn(), task, mode)?;
    let max = set.unwrap_or(super::review::max_setting(mode).1);
    let design = mode == "design";
    // A diff allowance stored before the cap (Issue 1394) stays while the person sets no maximum.
    let held = design || set.is_some();
    Ok(match last {
        None if design => Some(max),
        None => Some(super::review::DIFF_ALLOWED.min(max)),
        Some((v, persons)) => match v.as_i64() {
            a if held && !persons && a.is_none_or(|a| a > max) => Some(max),
            a => a,
        },
    })
}

pub(super) fn allowed_json(a: Option<i64>) -> Value {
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
            super::review::rounds_max(w.conn(), task, mode).map_err(internal)?
        ),
        "add a pending entry of the task with review_rounds (the rounds in all, or unlimited) and, for design rounds, review_kind design; escalate it; the person's own yes to it raises the allowance to its number by itself",
    ))
}

/// `review` by the secretary or the person: set a task's diff or design allowance (`kind`, `diff`
/// when absent), with a reason. An allowance above its kind's cap set by another than the person
/// names the person's yes (`cap_passed`).
pub(super) fn review_allowance(w: &StateWriter, actor: &str, args: &Value) -> Response {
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
    let max = super::review::rounds_max(w.conn(), task, mode).map_err(internal)?;
    let capped = actor != crate::spec::AGENT_PERSON && allowed.is_none_or(|a| a > max);
    if capped {
        cap_passed(w, task, mode, allowed, pending)?;
    }
    let previous = rounds_allowed(w, task, mode).map_err(internal)?;
    let mut payload = json!({"task": task, "mode": mode, "allowed": allowed_json(allowed),
                             "previous": allowed_json(previous), "reason": reason});
    if capped {
        payload["pending"] = json!(pending);
    }
    write_event(w, "codex_round_cap_changed", actor, Some(task), &payload).map_err(internal)?;
    Ok(json!({
        "task": task,
        "kind": mode,
        "allowed": allowed_json(allowed),
        "used": rounds_used(w, task, "diff").map_err(internal)?,
        "design_used": rounds_used(w, task, "design").map_err(internal)?,
    }))
}

/// `report done` is refused while the worker's last diff review found a blocker (Issue 135),
/// unless that review read a head no longer on the branch (Issue 2171), or the person accepted
/// every finding it left open (Issue 1835): then with what they accepted, and only when `named`,
/// the head the report names, and `tip`, the commit the worktree is at, are both the head that
/// review read.
pub(super) fn last_review_clear(
    w: &StateWriter,
    actor: &str,
    task: &str,
    named: Option<&str>,
    tip: Option<&str>,
) -> Result<Option<Accepted>, DoorError> {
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
        && reviewed_off_branch(w, task, named, tip, &reviewed)
    {
        return Ok(None);
    }
    let Some(n) = blockers.filter(|n| *n > 0) else {
        return Ok(None);
    };
    let why = match accepted_findings(w.conn(), task)? {
        Ok(a) if named != Some(a.head.as_str()) => format!(
            "the person accepted its findings for head {}, and this report names {}",
            a.head,
            named.unwrap_or("no head")
        ),
        Ok(a) if tip != Some(a.head.as_str()) => format!(
            "the person accepted its findings for head {}, and the worktree is at {}",
            a.head,
            tip.unwrap_or("a commit that cannot be read")
        ),
        Ok(a) => return Ok(Some(a)),
        Err(why) => why,
    };
    Err(refuse(
        ErrorKind::Conflict,
        format!("your last diff review found {n} blocker(s): {why}"),
        "fix them, commit, and call review again; or report blocked with the findings: the \
         secretary can ask the person to accept every one of them for this head (pending add with \
         limit, head and findings), and after the person's own yes, report done naming that head",
    ))
}

/// Issue 2171: whether the commit `reviewed` is off the task's branch: an ancestor of neither the
/// commit the worktree is at (`tip`) nor the head the report names (`named`). Only git's own "not
/// an ancestor" (exit 1) counts as off; a run with no repository of its own, an unreadable HEAD or
/// any other failure of git answers false, so the findings still refuse the report.
fn reviewed_off_branch(
    w: &StateWriter,
    task: &str,
    named: Option<&str>,
    tip: Option<&str>,
    reviewed: &str,
) -> bool {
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
    let Some(tip) = tip else {
        return false;
    };
    let mut tips = vec![tip];
    tips.extend(named.filter(|n| *n != tip));
    tips.iter().all(|tip| {
        let mut c = super::run_repo::git(&gitdir, &run.workplace);
        c.args(["merge-base", "--is-ancestor", reviewed, tip])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        matches!(c.status(), Ok(s) if s.code() == Some(1))
    })
}

/// The review state of a code task at `head`, the commit its worktree is at: `passed`,
/// `not-established`, `none` (no diff review) or `stale` (the last one read an older head), with
/// the reader and the heads. `None` for a task that is not a code run with a repository of its own.
pub(super) fn review_state(
    w: &StateWriter,
    actor: &str,
    task: &str,
    head: Option<&str>,
) -> Result<Option<Value>, DoorError> {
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
        Some(l) if l["head"].is_string() && l["head"].as_str() != head => "stale",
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
    // Issue 2829: a round whose answer was lost stands against every earlier one. One with no end
    // may still run, and is named by the merge gate alone.
    if let Some(l) = lost_ended_round(w.conn(), task).map_err(internal)? {
        r["state"] = json!("not-established");
        r["reason"] = json!(l.words());
    }
    // Issue 2814: the task's findings no reader has answered, whatever the newest round's state.
    if let Some((_, open)) = open_now(w.conn(), task).map_err(internal)?
        && !open.is_empty()
    {
        r["open"] = open_json(&open);
    }
    // Issue 2417: each design fix of the task with its newest verdict (`none` when no passed,
    // counted diff round gave one).
    if let Some((fixes, _)) = design_fix_record(w.conn(), task).map_err(internal)? {
        let verdicts = fix_verdicts(w.conn(), actor).map_err(internal)?;
        r["design_fixes"] = json!(
            fixes
                .iter()
                .map(|(name, fix)| json!({"name": name, "fix": fix,
                    "verdict": verdicts.get(name).map_or("none", String::as_str)}))
                .collect::<Vec<_>>()
        );
    }
    Ok(Some(r))
}

/// The line the secretary reads under a done report.
pub(super) fn review_line(r: &Value) -> String {
    let short = |v: &Value| {
        v.as_str()
            .map(|s| s[..s.len().min(12)].to_string())
            .unwrap_or_default()
    };
    let head = short(&r["head"]);
    // Issue 2417: the verdicts on the design's fixes, after the line.
    let fixes: Vec<String> = r["design_fixes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| {
            format!(
                "{} {}",
                f["name"].as_str().unwrap_or("?"),
                f["verdict"].as_str().unwrap_or("none")
            )
        })
        .collect();
    let fixes = if fixes.is_empty() {
        String::new()
    } else {
        format!("; design fixes: {}", fixes.join(", "))
    };
    let line = match r["state"].as_str().unwrap_or_default() {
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
    };
    // Issue 2814: each finding no reader has answered, on a line of its own.
    let open: Vec<&str> = r["open"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| o["finding"].as_str())
        .collect();
    let open = if open.is_empty() {
        String::new()
    } else {
        format!(
            "; {} finding(s) no reader has answered:\n- {}",
            open.len(),
            open.join("\n- ").replace('\0', "\\0")
        )
    };
    format!("{line}{fixes}{open}")
}

/// What a worker's review needs of its run.
pub(super) struct ReviewRun {
    project: String,
    pub(super) branch: String,
    pub(super) kind: String,
    pub(super) workplace: PathBuf,
}

pub(super) fn review_run(w: &StateWriter, task: &str) -> Result<ReviewRun, DoorError> {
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

/// Removes the task from the door's running reviews when the round ends, however.
struct Reviewing<'a>(&'a Rounds, String);

impl Reviewing<'_> {
    /// Issue 2829: the round's start is written and not yet committed, so that no door reads it in
    /// the ledger before it is known to run. Not committed after all, it names no round.
    fn starts(&self, start: i64) {
        self.0.lock().insert(self.1.clone(), Some(start));
    }
}

/// Issue 2829: that the open transaction holds the end of the round `started` and its answer by
/// `actor`: a write a trigger passed over, or a transaction SQLite ended, gives no error.
fn answer_written(w: &StateWriter, actor: &str, started: i64) -> Result<(), String> {
    if w.conn().is_autocommit() {
        return Err("the transaction ended before its commit".into());
    }
    let (end, row): (bool, bool) = w
        .conn()
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'codex_round_ended'
                              AND json_extract(payload_json, '$.started') = ?1),
                    EXISTS (SELECT 1 FROM commands WHERE verb = 'review' AND actor = ?2
                              AND status = 'done'
                              AND json_extract(result_json, '$.result.started') = ?1)",
            params![started, actor],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|e| e.to_string())?;
    match (end, row) {
        (true, true) => Ok(()),
        (false, _) => Err("the round's end was not written".into()),
        (_, false) => Err("the round's answer was not written".into()),
    }
}

/// What the end of a round is written from (`Door::review_answer`).
struct Ended<'a> {
    task: &'a str,
    mode: &'a str,
    round: i64,
    started: i64,
    allowed: Option<i64>,
    /// makibad's own extra design round (Issue 1760).
    extra: Option<&'a Value>,
    /// The earlier findings the reader was asked about, by name.
    asked: &'a [(String, String)],
    extension: Option<&'static str>,
    /// A short round's paths, as the answer lists them.
    short: Option<Value>,
    /// The design fixes the reader was asked about, by name.
    fixes: Option<&'a [(String, String)]>,
    snap: &'a super::review::Snapshot,
    a: &'a super::review::Answer,
}

/// Issue 2829: the answer to a round whose record failed for `why`, rolled back: an error, never a
/// verdict. The round's end alone is written in a transaction of its own; should that fail too, the
/// round's start still says that a reading was begun (`lost_round`). It is not counted while the
/// task has had fewer than `CUT_FREE` uncounted rounds of its mode. The reader's text is in the
/// error, since no later reader is told it.
#[allow(clippy::too_many_arguments)]
fn not_recorded(
    w: &StateWriter,
    actor: &str,
    task: &str,
    mode: &str,
    round: i64,
    started: i64,
    head: &str,
    a: &super::review::Answer,
    why: &str,
) -> DoorError {
    eprintln!("makibad: the answer of {mode} round {round} of {task} was not recorded: {why}");
    let counted = w.transaction(|w| {
        let end = end_round(
            w,
            actor,
            task,
            mode,
            started,
            json!({"round": round, "head": head, "verdict": "not-established",
                   "reason": "the round's answer could not be recorded"}),
            Some("unrecorded"),
            true,
        )?;
        let there: bool = w.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'codex_round_ended'
                              AND json_extract(payload_json, '$.started') = ?1)",
            [started],
            |r| r.get(0),
        )?;
        Ok((there && !w.conn().is_autocommit()).then_some(end.0))
    });
    let free = matches!(counted, Ok(Some(false)));
    let stands = if mode == "diff" {
        " No earlier round lets a head of this task land until a later diff round passes."
    } else {
        ""
    };
    let text = a.text.trim();
    let said = if text.is_empty() {
        format!(
            "Its reader gave no answer: {}",
            a.reason.as_deref().unwrap_or("no reason is known")
        )
    } else {
        format!("What its reader said, which no later reader is told:\n{text}")
    };
    refuse(
        ErrorKind::Internal,
        format!(
            "REVIEW_ROUND_NOT_RECORDED (kind={mode} round={round}): makibad could not record this \
             round's answer, so the round is not passed{}.{stands} {said}",
            if free { " and is not counted" } else { "" }
        ),
        "fix what the reader found, if anything, commit, and call review once more; if that is \
         refused or not recorded either, report blocked with this text",
    )
}

/// The newest event's id; 0 for none.
fn newest_event(w: &StateWriter) -> rusqlite::Result<i64> {
    w.conn()
        .query_row("SELECT coalesce(max(id), 0) FROM events", [], |r| r.get(0))
}

/// Issue 2829: that the open transaction holds the start `started` of `task`, written after the
/// event `before`.
fn start_written(w: &StateWriter, task: &str, started: i64, before: i64) -> bool {
    !w.conn().is_autocommit()
        && started > before
        && w.conn()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM events WHERE id = ?1 AND kind = 'codex_round_started'
                                  AND json_extract(payload_json, '$.task') = ?2)",
                params![started, task],
                |r| r.get(0),
            )
            .unwrap_or(false)
}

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
pub(super) fn unseen_path(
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
        self.0.lock().remove(&self.1);
    }
}

impl Door {
    /// The readers that can run for a round of kind `mode`, or the answer `not-established` when
    /// none can.
    fn reader_plan(&self, mode: &str) -> Result<super::review::Plan, Value> {
        let plan = super::review::Plan::find(&self.review);
        match plan.none() {
            None => Ok(plan),
            Some(why) => Err(json!({
                "verdict": "not-established", "kind": mode, "reader": "none",
                "reason": super::review::scrub(why), "next": NOT_ESTABLISHED_NEXT,
            })),
        }
    }

    /// `review` by a worker (Issue 135): one round of `kind` (`diff` or `design`) on its own task.
    /// Checked and counted under the door's lock; the reader runs with the lock released.
    pub(super) fn review(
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
                "a design note of fewer than {DESIGN_NOTE_MIN} bytes is not a design: {SEES_ONLY}. For the form, {}",
                crate::daemon::design_form::whole()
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
        let taken = {
            let mut running = self.reviewing.lock();
            let taken = running.contains_key(&task);
            if !taken {
                running.insert(task.clone(), None);
            }
            taken
        };
        if taken {
            // Issue 2829: recorded without its idem, which may be that of the call that runs: that
            // call's own answer could then not be recorded.
            let r = Err(refuse(
                ErrorKind::Conflict,
                "a review of this task is running",
                "wait for its answer",
            ));
            let _ = record(&w, actor, "review", args, None, &r);
            return r;
        }
        let running = Reviewing(&self.reviewing, task.clone());
        drop(w);
        // Before a round is spent: which reader can run, and the snapshot it will read.
        let places = super::prepare::Places::from_env(&self.state);
        // Issue 2875: a design's reader is looked for once its note has its form, below.
        let found = if design {
            None
        } else {
            match self.reader_plan(mode) {
                Ok(p) => Some(p),
                Err(answer) => return fail(&self.writer(), Ok(answer)),
            }
        };
        // Issue 2269: the changes the person accepted at design, read from the ledger, which the
        // snapshot gives a refactor-only diff round's reader.
        let accepted = if design {
            Vec::new()
        } else {
            let w = self.writer();
            match super::design_approval::accepted_at_design(w.conn(), &task) {
                Ok(a) => a,
                Err(e) => {
                    return fail(
                        &w,
                        Err(refuse(
                            ErrorKind::Conflict,
                            format!("the review could not be prepared: {e}"),
                            "no round was spent",
                        )),
                    );
                }
            }
        };
        let snap = match super::review::snapshot(
            &places,
            &task,
            &run.project,
            &run.branch,
            &run.workplace,
            note.filter(|_| design),
            &accepted,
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
            // Issue 2875: nor does one that lacks a part of its form.
            let repo = places.repos.join(&run.project);
            if self.note_form
                && let Some(why) = crate::daemon::design_form::missing(n, &repo, &snap.base)
            {
                return Err(usage(why));
            }
        }
        let plan = match found {
            Some(p) => p,
            None => match self.reader_plan(mode) {
                Ok(p) => p,
                Err(answer) => return fail(&self.writer(), Ok(answer)),
            },
        };
        // Admission: count and record the round, or refuse it, in one short transaction.
        let (round, allowed, extra, started, asks, extension, short, carry) = {
            let w = self.writer();
            if let Err(e) = begin_as(&w, "door review") {
                return Err(internal(e));
            }
            // Issue 2342: a round makibad's stop left with no answer is ended first.
            if let Err(e) = end_stopped(&w, actor, &task) {
                let _ = w.rollback();
                return Err(internal(e));
            }
            let counted = (|| -> rusqlite::Result<(i64, Option<i64>, bool, i64)> {
                let used = rounds_used(&w, &task, mode)?;
                let allowed = rounds_allowed(&w, &task, mode)?;
                // Issue 1029: a diff round on a head no round has read is run past the
                // allowance, once; Issue 1394: not past the task's diff maximum in all (Issue
                // 2419: the person's setting, `review::rounds_max`).
                let unread = !design && !head_read(&w, &task, &snap.head)?;
                let max = super::review::rounds_max(w.conn(), &task, mode)?;
                Ok((used, allowed, unread, max))
            })();
            let (used, allowed, unread, max) = match counted {
                Ok(c) => c,
                Err(e) => {
                    let _ = w.rollback();
                    return Err(internal(e));
                }
            };
            // Issue 1394: an allowance above the cap is where the rounds stop.
            let mut over = allowed.is_some_and(|a| used >= a && (!unread || used >= max));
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
            // Issue 2417: past the last design round, with no Blocker left and a fix stated for
            // each Major, the call is answered `fix-unread`: no round runs, and the task goes on.
            if over && design {
                let fixed = match super::design_approval::fix_unread(
                    w.conn(),
                    &task,
                    note.unwrap_or_default(),
                    used,
                    allowed,
                ) {
                    Ok(f) => f,
                    Err(e) => {
                        let _ = w.rollback();
                        return Err(internal(e));
                    }
                };
                if let Some(f) = fixed {
                    let answer = fix_unread_answer(&f, allowed, &snap.base, &snap.head);
                    let written = write_event(
                        &w,
                        "design_fix_unread",
                        actor,
                        Some(&task),
                        &json!({
                            "task": task, "round": f["round"], "fixes": f["fixes"],
                            "files": f["files"], "after": f["after"], "base": snap.base,
                            "head": snap.head,
                            "note_sha256": sha256_hex(note.unwrap_or_default()),
                        }),
                    );
                    let r: Response = Ok(answer);
                    if written.is_err()
                        || !record(&w, actor, "review", args, idem, &r)
                        || w.commit().is_err()
                    {
                        let _ = w.rollback();
                        return Err(internal(
                            "the answer could not be recorded; nothing was run",
                        ));
                    }
                    return r;
                }
            }
            // Issue 2431: a diff round refused past the allowance or the cap runs as one short
            // round when makibad finds by program that the change since the last round's clear
            // head holds only words or comments.
            let mut short = None;
            if over && !design {
                short = match short_round(&w, actor, &task, &places, &run, &snap) {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = w.rollback();
                        return Err(internal(e));
                    }
                };
                over = short.is_none();
            }
            // Issue 2417: a diff round asks a verdict on each design fix not yet answered; a short
            // round reads its words-or-comments diff alone, and the fixes wait for the next round.
            let carry = if !over && !design && short.is_none() {
                match design_fixes_due(&w, actor, &task) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = w.rollback();
                        return Err(internal(e));
                    }
                }
            } else {
                None
            };
            // Issue 2814: a diff round asks its reader about the task's findings no reader has
            // answered; a short round, which runs only when there is none, asks nothing.
            let asks = if !over && !design && short.is_none() {
                match asks(&w, actor, &task) {
                    Ok(a) => Some(a),
                    Err(e) => {
                        let _ = w.rollback();
                        return Err(internal(e));
                    }
                }
            } else {
                None
            };
            // Issue 2414: a diff round that runs past the allowance (on a head no round has read)
            // is an extension makibad grants by itself; what it asks gives its form.
            let extension = asks
                .as_ref()
                .filter(|_| allowed.is_some_and(|a| used >= a))
                .map(|a| {
                    if a.carried.is_empty() {
                        UNREAD_FORM
                    } else {
                        CARRIED_FORM
                    }
                });
            // Issue 2418: a denial carries the open findings of its kind, which the person's entry
            // for more rounds then holds.
            let open = if over {
                match open_findings(&w, actor, &task, mode) {
                    Ok(o) => o,
                    Err(e) => {
                        let _ = w.rollback();
                        return Err(internal(e));
                    }
                }
            } else {
                None
            };
            let mut payload = json!({"task": task, "mode": mode, "allowed": allowed_json(allowed),
                                     "base": snap.base, "head": snap.head});
            if over {
                payload["used"] = json!(used);
                payload["open"] = json!(open.as_ref().map(|(_, o)| o.clone()).unwrap_or_default());
                if let Some((n, _)) = &open {
                    payload["open_round"] = json!(n);
                }
            } else {
                payload["round"] = json!(used + 1);
                // Issue 2342: this round writes a `codex_round_ended`; one with none is a round
                // makibad's stop cut off.
                payload["ended_recorded"] = json!(true);
            }
            if let Some(e) = &extra {
                payload["extra"] = e["reason"].clone();
                payload["extra_after"] = e["after"].clone();
            }
            // A diff round's note (its question) is recorded as a design's is (Issue 743).
            if let Some(n) = note {
                payload["note_sha256"] = json!(sha256_hex(n));
            }
            let before = match newest_event(&w) {
                Ok(b) => b,
                Err(e) => {
                    let _ = w.rollback();
                    return Err(internal(e));
                }
            };
            let written = write_event(
                &w,
                if over {
                    "codex_round_denied"
                } else {
                    "codex_round_started"
                },
                actor,
                Some(&task),
                &payload,
            );
            let r: Response = if over {
                Err(refuse(
                    ErrorKind::Conflict,
                    format!(
                        "REVIEW_ROUND_DENIED (kind={mode} used={used} allowed={}): do not call review again; report blocked with {}the remaining findings and your judgment: a design problem, or separate issues surfacing one after another{}",
                        allowed_json(allowed),
                        if design { "your design, " } else { "" },
                        open_words(open.as_ref())
                    ),
                    if design && used >= max {
                        "no more design rounds without the person's yes: report to the secretary with your design and findings"
                    } else if design {
                        "only the secretary raises the allowance"
                    } else if used >= max {
                        "no more diff rounds without the person's yes: report to the secretary with your findings so far"
                    } else {
                        "only the secretary raises the allowance; a new commit no diff round has read gets one more round"
                    },
                ))
            } else {
                Ok(Value::Null)
            };
            // Issue 2414: the extension's record, with its round's start.
            let extended = match (&written, extension.zip(asks.as_ref())) {
                (Ok(_), Some((form, Asks { carried, from, .. }))) => write_event(
                    &w,
                    "review_round_extended",
                    actor,
                    Some(&task),
                    &json!({
                        "task": task, "round": used + 1, "form": form,
                        "carried": carried.iter()
                            .map(|(name, finding)| json!({"name": name, "finding": finding}))
                            .collect::<Vec<_>>(),
                        "fix": {"from": from, "to": snap.head},
                        "cap": max,
                        "allowed": allowed_json(allowed),
                    }),
                )
                .is_ok(),
                // Issue 2431: a short round's record, with its round's start.
                (Ok(_), None) => match &short {
                    Some((_, from, paths)) => write_event(
                        &w,
                        "review_round_extended",
                        actor,
                        Some(&task),
                        &json!({
                            "task": task, "round": used + 1, "form": WORDS_FORM,
                            "carried": [],
                            "fix": {"from": from, "to": snap.head},
                            "paths": paths_json(paths),
                            "cap": max,
                            "allowed": allowed_json(allowed),
                        }),
                    )
                    .is_ok(),
                    None => true,
                },
                _ => true,
            };
            let recorded = r.is_ok() || record(&w, actor, "review", args, idem, &r);
            let started = written.unwrap_or_default();
            // Issue 2829: the start is what says that a reading was begun, so no reader runs
            // before it is known to be there.
            let there = if over {
                started > 0
            } else {
                start_written(&w, &task, started, before)
            };
            if !over {
                running.starts(started);
            }
            if !there || !extended || !recorded || w.commit().is_err() {
                let _ = w.rollback();
                return Err(internal("the round could not be recorded; nothing was run"));
            }
            r?;
            (
                used + 1,
                allowed,
                extra,
                started,
                asks,
                extension,
                short,
                carry,
            )
        };
        // Issue 2431: a short round reads the words-or-comments diff alone, in its set form.
        if let Some((last, from, paths)) = &short {
            let named: Vec<(String, &str)> =
                paths.iter().map(|(p, k)| (p.clone(), k.as_str())).collect();
            super::review::short(&snap, &places, &task, &run.workplace, from, *last, &named);
        }
        // Issue 2417: the design fixes this round asks a verdict on, beside its tree.
        if let Some((fixes, files)) = &carry {
            super::review::design_fixes(&snap, fixes, files);
        }
        // Issues 2414, 2814: a round that asks about earlier findings tells its reader them, and
        // where the worker's proposed fix lives, in the snapshot already written at the head the
        // admission recorded.
        let asked: &[(String, String)] = asks.as_ref().map_or(&[], |a| &a.carried);
        let open = asks
            .as_ref()
            .filter(|a| !a.carried.is_empty() || a.waiting > 0);
        let words = open.map(|a| {
            super::review::extend(
                &snap,
                &places,
                &task,
                &run.workplace,
                &a.carried,
                a.from.as_deref().unwrap_or_default(),
                a.waiting,
                extension.is_some(),
            )
        });
        let a = super::review::run(
            &plan,
            &places,
            &snap,
            design,
            note.filter(|_| !design),
            words.as_deref(),
            &self.review_waits,
        );
        // Issue 2214: a round whose reader was still unavailable after its retries is answered
        // `unavailable` and is not counted: its `codex_round_unavailable` names its start, which
        // `rounds_used` and `head_read` then leave out.
        // Issue 2342: every round of this code then writes its `codex_round_ended`, in one
        // transaction with the call's record: a round cut short with no answer (`a.cut`) is not
        // counted while the task has had fewer than `CUT_FREE` such rounds of its kind; a round
        // makibad's stop already ended keeps that end.
        // Issue 2829: the answer is given only when all of it was recorded. The first failure ends
        // `written`, and nothing more is written there.
        let w = self.writer();
        let written = (|| -> Result<Value, String> {
            begin_as(&w, "door review answer")?;
            self.review_answer(
                &w,
                actor,
                args,
                idem,
                Ended {
                    task: &task,
                    mode,
                    round,
                    started,
                    allowed,
                    extra: extra.as_ref(),
                    asked,
                    extension,
                    short: short.as_ref().map(|(_, _, paths)| paths_json(paths)),
                    fixes: carry.as_ref().map(|(fixes, _)| fixes.as_slice()),
                    snap: &snap,
                    a: &a,
                },
            )
        })();
        let r: Response = match written {
            Ok(answer) => {
                // Issue 2348: a fresh session read because the other program failed to log in.
                if a.reader == super::super::review::FRESH
                    && let Some(why) = &a.fallback_reason
                {
                    tell_login_trouble(&w, &task, why);
                }
                Ok(answer)
            }
            Err(why) => {
                let _ = w.rollback();
                let r = Err(not_recorded(
                    &w, actor, &task, mode, round, started, &snap.head, &a, &why,
                ));
                // Before the writer is released: from then on this round is lost to every reader.
                drop(running);
                r
            }
        };
        // Issue 2481: the tokens of the round's readers, under its task, once its records are
        // final, in a transaction of their own: a failure loses only these calls.
        if !a.usage.is_empty() {
            let calls: Vec<_> = a
                .usage
                .iter()
                .cloned()
                .map(|mut c| {
                    c.id = crate::daemon::usage::round_call_id(started, &c.id);
                    c
                })
                .collect();
            if let Err(e) = w.transaction(|w| {
                crate::daemon::usage::record(w, None, Some(&task), "reviewer", &calls)
            }) {
                eprintln!(
                    "makibad: usage: the calls of review round {round} of {task} were not recorded: {e}"
                );
            }
        }
        r
    }

    /// The end of a round and its answer, written and committed in the transaction the caller
    /// began. On an error nothing of it stands once the caller has rolled back, and no answer is
    /// given (Issue 2829).
    fn review_answer(
        &self,
        w: &StateWriter,
        actor: &str,
        args: &Value,
        idem: Option<&str>,
        Ended {
            task,
            mode,
            round,
            started,
            allowed,
            extra,
            asked,
            extension,
            short,
            fixes,
            snap,
            a,
        }: Ended<'_>,
    ) -> Result<Value, String> {
        let design = mode == "design";
        let uncounted = a.unavailable && !a.established;
        if uncounted {
            write_event(
                w,
                "codex_round_unavailable",
                actor,
                Some(task),
                &json!({
                    "task": task, "mode": mode, "round": round, "head": snap.head,
                    "started": started, "reason": a.reason,
                }),
            )
            .map_err(|e| e.to_string())?;
        }
        let verdict = if a.established {
            "passed"
        } else if uncounted {
            "unavailable"
        } else {
            "not-established"
        };
        let (counted, _cause) = end_round(
            w,
            actor,
            task,
            mode,
            started,
            json!({"round": round, "head": snap.head, "verdict": verdict, "reason": a.reason}),
            a.cut.then_some("cut"),
            !uncounted,
        )
        .map_err(|e| e.to_string())?;
        let findings = a
            .findings
            .map(|[b, ma, mi]| json!({"blocker": b, "major": ma, "minor": mi}));
        let mut answer = json!({
            "verdict": verdict,
            "kind": mode,
            "reader": a.reader,
            "round": round,
            "started": started,
            "allowed": allowed_json(allowed),
            "base": snap.base,
            "head": snap.head,
            "findings": findings,
            "text": a.text,
            "attempts": a.attempts,
        });
        if uncounted || !counted {
            answer["counted"] = json!(false);
        }
        if a.cut {
            answer["cut"] = json!(true);
        }
        // Issues 2414, 2814: the reader's verdict on each earlier finding it was asked about, read
        // from its final message alone, with an extension's form.
        let verdicts: Vec<&str> = asked
            .iter()
            .map(|(name, _)| fix_verdict(&a.last, name))
            .collect();
        let carried: Vec<Value> = asked
            .iter()
            .zip(&verdicts)
            .map(|((name, finding), verdict)| {
                json!({"name": name, "finding": finding, "verdict": verdict})
            })
            .collect();
        if let Some(form) = extension {
            answer["extension"] = json!({"form": form, "carried": carried});
        } else if !carried.is_empty() {
            answer["asked"] = json!(carried);
        }
        // Issue 2814: what is open after a passed round, from what is open now, in the record's own
        // transaction. A design round asks about none, so it holds its own findings alone.
        if a.established {
            let before = if design {
                Ok(None)
            } else {
                open_now(w.conn(), task)
            };
            let before = before.map_err(|e| e.to_string())?;
            let before = before.map(|(_, open)| open).unwrap_or_default();
            let asked: Vec<(&str, bool)> = asked
                .iter()
                .zip(&verdicts)
                .map(|((_, finding), verdict)| (finding.as_str(), *verdict == "answered"))
                .collect();
            answer["open"] = open_json(&open_after(round, &a.whole, &asked, before));
        }
        // Issue 2431: a short round's form and the paths makibad found hold only words or comments.
        if let Some(paths) = &short {
            answer["extension"] = json!({"form": WORDS_FORM, "carried": [], "paths": paths});
        }
        // Issue 2417: the reader's verdict on each design fix the round asked about; a round with
        // no reading gives none, and its fixes are asked again.
        if let Some(fixes) = fixes.filter(|_| a.established) {
            answer["design_fixes"] = json!(
                fixes
                    .iter()
                    .map(|(name, fix)| json!({"name": name, "fix": fix,
                                              "verdict": fix_verdict(&a.text, name)}))
                    .collect::<Vec<_>>()
            );
        }
        if let Some(e) = extra {
            answer["extra"] = e["reason"].clone();
        }
        if let Some(f) = &a.fallback_reason {
            answer["fallback_reason"] = json!(f);
        }
        // Issue 1427: a passed diff round says whether its reader ran the tests. Issue 2431: a
        // short round's reader was asked about its diff alone, so it says nothing of the tests,
        // the tests' checks or a refactor-only claim.
        let whole = short.is_none();
        if let Some(t) = a.tests.as_ref().filter(|_| !design && whole) {
            answer["tests"] = json!(t);
        }
        // Issue 1694: the reader's verdict on the tests the change touches.
        if let Some(same) = a.same_checks.filter(|_| whole) {
            answer["same_checks"] = json!(same);
        }
        // Issue 1758: a design round's verdict on words the person reads.
        if let Some(adds) = a.adds_words {
            answer["adds_words"] = json!(adds);
        }
        // Issue 1103: the reader of this diff round was asked to check a refactor-only claim.
        if !design && whole && snap.refactor.is_some() {
            answer["refactor_claimed"] = json!(true);
        }
        if let Some(r) = &a.reason {
            answer["reason"] = json!(r);
        }
        // Issue 2873: the next step, where it is not the usual one.
        let next = if uncounted {
            Some(UNAVAILABLE_NEXT.to_string())
        } else if !a.established {
            Some(NOT_ESTABLISHED_NEXT.to_string())
        } else if let Some([blocker, major, _]) = a.findings.filter(|_| design && counted) {
            last_design_next(w, task, round, allowed, blocker, major).map_err(|e| e.to_string())?
        } else {
            None
        };
        if let Some(next) = next {
            answer["next"] = json!(next);
        }
        let r: Response = Ok(answer);
        if !record(w, actor, "review", args, idem, &r) {
            return Err("the round's answer could not be written".into());
        }
        answer_written(w, actor, started)?;
        w.commit().map_err(|e| e.to_string())?;
        r.map_err(|e| e.message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue 2829: an answer of an older makibad, which names no start, is that of one round alone,
    /// though uncounted rounds share their number, head and verdict: it hides neither the loss of
    /// a later one nor that of an earlier one.
    #[test]
    fn an_answer_that_names_no_start_answers_one_round() {
        let ledger = |answered: &[bool]| {
            let c = rusqlite::Connection::open_in_memory().unwrap();
            c.execute_batch(
                "CREATE TABLE events (id INTEGER PRIMARY KEY, kind TEXT, occurred_at TEXT,
                                      payload_json TEXT);
                 CREATE TABLE commands (id INTEGER PRIMARY KEY, received_at TEXT, actor TEXT,
                                        verb TEXT, status TEXT, result_json TEXT);",
            )
            .unwrap();
            let event = |kind: &str, at: &str, p: Value| {
                c.execute(
                    "INSERT INTO events (kind, occurred_at, payload_json) VALUES (?1, ?2, ?3)",
                    params![kind, at, p.to_string()],
                )
                .unwrap();
                c.last_insert_rowid()
            };
            let mut starts = Vec::new();
            for (n, answered) in answered.iter().enumerate() {
                let at = |s: u8| format!("2026-01-01T00:0{n}:0{s}.000Z");
                let start = event(
                    "codex_round_started",
                    &at(0),
                    json!({"task": "t", "mode": "diff", "round": 1, "head": "h",
                           "ended_recorded": true}),
                );
                event(
                    "codex_round_ended",
                    &at(5),
                    json!({"task": "t", "mode": "diff", "round": 1, "head": "h",
                           "started": start, "verdict": "unavailable", "counted": false}),
                );
                if *answered {
                    let r = json!({"result": {"kind": "diff", "round": 1, "head": "h",
                                              "verdict": "unavailable"}});
                    c.execute(
                        "INSERT INTO commands (received_at, actor, verb, status, result_json)
                         VALUES (?1, ?2, 'review', 'done', ?3)",
                        params![at(5), crate::spec::worker_agent_id("t"), r.to_string()],
                    )
                    .unwrap();
                }
                starts.push(start);
            }
            let lost = move |now| lost_round(&c, "t", now).unwrap().map(|l| l.start);
            (starts, lost)
        };
        let (_, lost) = ledger(&[true, true]);
        assert_eq!(lost(Now::Runs(None)), None);
        let (starts, lost) = ledger(&[true, false]);
        assert_eq!(lost(Now::Runs(None)), Some(starts[1]));
        // The other door reads the end before the round is taken out of the running ones.
        assert_eq!(lost(Now::Runs(Some(starts[1]))), Some(starts[1]));
        assert_eq!(lost(Now::Unknown), Some(starts[1]));
        let (starts, lost) = ledger(&[false, true]);
        assert_eq!(lost(Now::Runs(None)), Some(starts[0]));
    }

    /// Issue 2814: what one round asks is bounded by the bytes the prompt holds, the name, the line
    /// end and a written-out NUL included; a finding that does not fit is passed over.
    #[test]
    fn a_round_asks_about_what_fits_its_bytes_and_passes_over_what_does_not() {
        let asked = |findings: &[String]| {
            let open = findings.iter().map(|f| Open {
                finding: f.clone(),
                round: 1,
                asked: None,
            });
            to_ask(open.collect())
        };
        // `F1: ` before the finding, and the line end after it.
        let fits = "x".repeat(CARRIED_BYTES - 5);
        let all = asked(std::slice::from_ref(&fits));
        assert_eq!(all, (vec![("F1".into(), fits)], 0));
        let over = "x".repeat(CARRIED_BYTES - 4);
        assert_eq!(asked(std::slice::from_ref(&over)), (vec![], 1));
        let nul = format!("{}\0", "x".repeat(CARRIED_BYTES - 6));
        assert_eq!(asked(&[nul]), (vec![], 1));
        let small = "small".to_string();
        assert_eq!(
            asked(&[over, small.clone()]),
            (vec![("F1".into(), small)], 1)
        );
    }
}
