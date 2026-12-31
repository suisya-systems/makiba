//! Issue 2933: an active range in which nothing starts and nothing runs is told to the secretary
//! once, and later put to the person once.
//!
//! The record is `range_idle`, written by this pass alone; the newest one of a range holds the
//! whole state: `since` (when this pass first saw the standstill), `counting` (false while the
//! time does not count), `counted_ms` (the time counted up to the event), `told` (the kinds of
//! reasons the secretary was told), `told_ms` (what was counted when the secretary was last told),
//! `taken` and `taken_ms` (both as they were before the newest notice, for when that one is taken
//! back), `message` (that notice) and `asked_message` (the notice of the person's newest entry). What the
//! person was asked stands on their entries alone (`asked`). A standstill is over once the range
//! is approved, resumed or starts a task after the event: nothing is written for its end, so a
//! restart reads the same.

use crate::db::Result;
use crate::db::writer::StateWriter;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crate::daemon::belt::fill::{Deps, fresh_read, open_runs, pick_only};
use crate::daemon::belt::surface::{kept_out, one_range};
use crate::daemon::belt::{Stop, event, stop, stop_notice};
use crate::daemon::settings::{IDLE_PERSON_KEY, IDLE_SECRETARY_KEY};

/// The minutes of the two times while the person has set none.
const IDLE_SECRETARY_DEFAULT: i64 = 60;
const IDLE_PERSON_DEFAULT: i64 = 180;

/// How long the person's question waits for a triage scan that is current, which may find the whole
/// project starved and ask about that instead (Issue 2399). Then it is asked without one.
const SCAN_WAIT_MS: i64 = 60 * 60 * 1000;

/// The line of the person's entry (`context_json` `stop_line`), as its `Stop` below writes it.
const LINE: &str = "idle";
/// At most this many Issues are named for one reason; the rest are counted.
const NAMED_MAX: usize = 10;

/// The kinds of reasons, each by how `range` begins it, with the words of the person's card
/// (`idle.reason.<class>`). Two reasons of one kind are the same reason of other Issues, whatever
/// text follows; a reason of no row is of the kind `other`.
const KINDS: [(&str, &str); 20] = [
    ("waits_for", "waits"),
    ("waits_landing", "waits"),
    ("open_pr", "waits"),
    ("run ", "waits"),
    ("lane (ask", "yours"),
    ("follow_up (ask", "yours"),
    ("needs the person", "yours"),
    ("from request", "yours"),
    ("origin not known", "asker"),
    ("lane (backlog", "later"),
    ("follow_up (backlog", "later"),
    ("lane (no goal clause", "goal"),
    ("lane (goal ledger", "ledger"),
    ("lane (G", "goal"),
    ("unreadable", "unread"),
    ("dependency_unreadable", "unread"),
    ("goal_clause_unreadable", "unread"),
    ("built_by_merged_pr", "done"),
    ("read failed", "read"),
    (NOTHING_OPEN, "none"),
];
const NOTHING_OPEN: &str = "no open Issue";

/// The kind of the reason `why` and its words' class.
fn kind_of(why: &str) -> (&'static str, &'static str) {
    KINDS
        .iter()
        .find(|(begins, _)| why.starts_with(begins))
        .copied()
        .unwrap_or(("other", "other"))
}

/// The time the setting `key` gives, in milliseconds; `default` is in minutes.
fn limit(c: &Connection, key: &str, default: i64) -> rusqlite::Result<i64> {
    let set = crate::daemon::language::get(c, "", key)?.and_then(|v| v.parse::<i64>().ok());
    Ok(set.unwrap_or(default).saturating_mul(60_000))
}

/// The newest `range_idle` of range `id` that still stands, with the time since it was written.
fn standing(c: &Connection, id: i64) -> Result<Option<(Value, i64)>> {
    let row: Option<(String, f64)> = c
        .query_row(
            "SELECT s.payload_json, (julianday('now') - julianday(s.occurred_at)) * 86400000.0
             FROM events s
             WHERE s.id = (SELECT i.id FROM events i WHERE i.kind = 'range_idle'
                             AND json_valid(i.payload_json)
                             AND json_extract(i.payload_json, '$.range_id') = ?1
                           ORDER BY i.id DESC LIMIT 1)
               AND NOT EXISTS (SELECT 1 FROM events b
                         WHERE b.kind IN ('range_approved', 'range_resumed', 'belt_dispatched')
                           AND b.id > s.id AND json_valid(b.payload_json)
                           AND json_extract(b.payload_json, '$.range_id') = ?1)",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.map(|(p, ms)| (serde_json::from_str(&p).unwrap_or_default(), ms as i64)))
}

/// The newest start of a task of range `id`, and the event its standstill began after: that start
/// or a newer approval or resume. The starts are read from the newest back, not all of them.
fn began(c: &Connection, id: i64) -> rusqlite::Result<(i64, i64)> {
    let started: i64 = c
        .query_row(
            "SELECT id FROM events WHERE kind = 'belt_dispatched'
               AND json_valid(payload_json) AND json_extract(payload_json, '$.range_id') = ?1 ORDER BY id DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let active: i64 = c.query_row(
        "SELECT coalesce(max(id), 0) FROM events WHERE kind IN ('range_approved', 'range_resumed')
           AND json_valid(payload_json) AND json_extract(payload_json, '$.range_id') = ?1",
        [id],
        |r| r.get(0),
    )?;
    Ok((started, started.max(active)))
}

/// The kinds of reasons the person was asked about for range `id`, as its cards say them now:
/// those since it last `started` a task, so that a hold and a resume between do not ask again, but
/// of the withdrawn ones only those of the standstill that `began` after that event.
fn asked(c: &Connection, id: i64, (started, began): (i64, i64)) -> Result<BTreeSet<String>> {
    let cards: Vec<String> = c
        .prepare(
            "SELECT json_extract(p.context_json, '$.idle') FROM events s
             JOIN pending p
             WHERE s.kind = 'belt_stopped' AND json_valid(s.payload_json)
               AND json_extract(s.payload_json, '$.range_id') = ?2
               AND p.id = json_extract(s.payload_json, '$.pending_id')
               AND s.id > ?3 AND json_valid(p.context_json)
               AND json_extract(p.context_json, '$.stop_line') = ?1
               AND (p.status != 'withdrawn' OR s.id > ?4)",
        )?
        .query_map(params![LINE, id, started, began], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(cards
        .iter()
        .filter_map(|c| serde_json::from_str::<Value>(c).ok())
        .flat_map(|c| texts(&c["kinds"]))
        .collect())
}

fn texts(v: &Value) -> BTreeSet<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|k| k.as_str().map(String::from))
        .collect()
}

/// Whether range `id` waits only for what is not a standstill: a free place for a candidate the
/// fill would take now, or, in a lane, the person's yes to the designs that are on their screen
/// already (Issue 2932), for a candidate that starts with its own. Without a fresh read the fill
/// takes nothing, whatever candidates an older read left.
fn waits(w: &StateWriter, id: i64, slug: &str) -> Result<bool> {
    // `pick_only` gives nothing and holds nothing without an admitted candidate; asked first, since
    // it counts the lane's designs too.
    let some: bool = w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM range_candidates WHERE range_id = ?1 AND admitted = 1)",
        [id],
        |r| r.get(0),
    )?;
    if !some || fresh_read(w, id)?.is_none() {
        return Ok(false);
    }
    let (next, held) = pick_only(w, id, slug, None, &Deps::of(w))?;
    Ok(next.is_some() || held.by_designs)
}

/// Whether a task dispatched by hand after the standstill began has one of the range's Issues. The
/// runs since then are read first (`CROSS JOIN` keeps that order, and the `+` keeps SQLite from the
/// index of the runs with no range), not every run of the ledger.
fn taken_by_hand(c: &Connection, id: i64, slug: &str, since: &str) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM runs r
           CROSS JOIN json_each(CASE WHEN json_valid(r.issue_refs) THEN r.issue_refs ELSE '[]' END) j
           CROSS JOIN range_candidates k ON k.range_id = ?1 AND j.value = ?2 || '#' || k.issue
           WHERE +r.range_id IS NULL AND r.status NOT IN ('completed', 'abandoned', 'failed')
             AND r.dispatched_at >= ?3)",
        params![id, slug, since],
        |r| r.get(0),
    )
}

/// Why each Issue range `id` could take does not start, in the words `range` shows, each reason
/// with its Issues; one with no Issue is the whole range's.
fn reasons(w: &StateWriter, id: i64) -> Result<Vec<(String, Vec<i64>)>> {
    let c = w.conn();
    let range = one_range(c, id)?;
    if fresh_read(w, id)?.is_none() {
        let why = kept_out(c, id, &range, 0, "", None, &Deps::surface(c, None))?;
        return Ok(vec![(why, Vec::new())]);
    }
    let mut out: Vec<(String, Vec<i64>)> = Vec::new();
    for item in range["items"].as_array().into_iter().flatten() {
        let (Some(issue), Some(why)) = (item["issue"].as_i64(), item["why"].as_str()) else {
            continue;
        };
        // One already closed or taken is not one the range could take.
        if item["place"] != "not_in" || why == "closed" || why.starts_with("dispatched ") {
            continue;
        }
        match out.iter_mut().find(|(w, _)| w == why) {
            Some((_, issues)) => issues.push(issue),
            None => out.push((why.to_string(), vec![issue])),
        }
    }
    if out.is_empty() {
        out.push((NOTHING_OPEN.into(), Vec::new()));
    }
    Ok(out)
}

/// `#1, #2`, at most `NAMED_MAX`, then how many more.
fn numbers(issues: &[i64]) -> String {
    let mut out: Vec<String> = issues
        .iter()
        .take(NAMED_MAX)
        .map(|n| format!("#{n}"))
        .collect();
    if issues.len() > NAMED_MAX {
        out.push(format!("+{}", issues.len() - NAMED_MAX));
    }
    out.join(", ")
}

/// A length of time as a notice says it.
fn length(ms: i64) -> String {
    let minutes = ms / 60_000;
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

/// What a look at the ranges saw, so that the next one reads no more than it must. It is no record:
/// without it everything is read again.
#[derive(Clone, Default)]
pub(super) struct Looked {
    /// The newest event then, and when that was.
    at: Option<(i64, Instant)>,
    /// Per idle range, the newest read or skip its reasons were last built at, and their kinds then:
    /// they are built again only after another.
    built: BTreeMap<i64, (i64, BTreeSet<String>)>,
}

/// With no new event the ranges are looked at again only after this: then only the time may have
/// moved, and the times are counted in minutes.
const QUIET: Duration = Duration::from_secs(60);

/// The pass, after the fill of the same transaction. `before` is what the last one saw; what this
/// one saw is returned and not written there, since the transaction may be run again.
pub(super) fn pass(w: &StateWriter, before: &Looked) -> Result<Looked> {
    let newest: i64 = w
        .conn()
        .query_row("SELECT coalesce(max(id), 0) FROM events", [], |r| r.get(0))?;
    if before
        .at
        .is_some_and(|(event, at)| event == newest && at.elapsed() < QUIET)
    {
        return Ok(before.clone());
    }
    let mut seen = Looked {
        at: Some((newest, Instant::now())),
        built: before.built.clone(),
    };
    let built = &mut seen.built;
    let ranges: Vec<(i64, String)> = w
        .conn()
        .prepare(
            "SELECT g.id, p.slug FROM ranges g JOIN projects p ON p.id = g.project_id
             WHERE g.status = 'active' ORDER BY g.id",
        )?
        .query_map([], |r| r.try_into())?
        .collect::<rusqlite::Result<_>>()?;
    built.retain(|id, _| ranges.iter().any(|(r, _)| r == id));
    for (id, slug) in ranges {
        if open_runs(w, id)? > 0 {
            built.remove(&id);
            continue;
        }
        match standing(w.conn(), id)? {
            Some((now, age)) => one(w, id, &slug, now, age, built)?,
            None if !waits(w, id, &slug)? => {
                let since: String =
                    w.conn()
                        .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| {
                            r.get(0)
                        })?;
                event(
                    w,
                    "range_idle",
                    "makibad",
                    None,
                    json!({"range_id": id, "since": since, "counting": true, "counted_ms": 0,
                           "told": [], "told_ms": null, "taken": [], "taken_ms": null,
                           "message": null, "asked_message": null}),
                )?;
            }
            None => {}
        }
    }
    Ok(seen)
}

/// The standstill `now` of range `id`, whose event is `age` milliseconds old.
fn one(
    w: &StateWriter,
    id: i64,
    slug: &str,
    mut now: Value,
    age: i64,
    built: &mut BTreeMap<i64, (i64, BTreeSet<String>)>,
) -> Result<()> {
    let c = w.conn();
    let since = now["since"].as_str().unwrap_or_default().to_string();
    let ready = waits(w, id, slug)?;
    let mut changed = false;
    if ready {
        take_back(w, id)?;
        // A telling not taken yet goes too, and counts as told no more.
        if not_given(w, id, "$.message")? {
            now["told"] = now["taken"].clone();
            now["told_ms"] = now["taken_ms"].clone();
            now["message"] = Value::Null;
            changed = true;
        }
    }
    let counting = !ready && !taken_by_hand(c, id, slug, &since)?;
    let was = now["counting"] == true;
    let counted = now["counted_ms"].as_i64().unwrap_or(0) + if was { age.max(0) } else { 0 };
    now["counted_ms"] = json!(counted);
    now["counting"] = json!(counting);
    if counting != was || changed {
        event(w, "range_idle", "makibad", None, now)?;
        return Ok(());
    }
    let first = || limit(c, IDLE_SECRETARY_KEY, IDLE_SECRETARY_DEFAULT);
    if !counting || (now["told_ms"].is_null() && counted < first()?) {
        return Ok(());
    }
    // Only by a read of the makibad that runs now: what stood before a stop may start at once.
    let read: Option<(i64, bool)> = c
        .query_row(
            "SELECT id, coalesce(json_extract(payload_json, '$.complete'), 0) = 1 FROM events
             WHERE kind = 'range_read' AND json_valid(payload_json) AND json_extract(payload_json, '$.range_id') = ?1
               AND id > (SELECT coalesce(max(id), 0) FROM events WHERE kind = 'dispatcher_started')
             ORDER BY id DESC LIMIT 1",
            [id],
            |r| r.try_into(),
        )
        .optional()?;
    let Some((read, complete)) = read else {
        return Ok(());
    };
    // A skip takes an Issue out of the range with no read after it.
    let skip: i64 = c.query_row(
        "SELECT coalesce(max(id), 0) FROM events WHERE kind = 'belt_skipped'
           AND json_valid(payload_json) AND json_extract(payload_json, '$.range_id') = ?1",
        [id],
        |r| r.get(0),
    )?;
    let newest = read.max(skip);
    let told = texts(&now["told"]);
    let second = limit(c, IDLE_PERSON_KEY, IDLE_PERSON_DEFAULT)?;
    let told_ms = now["told_ms"].as_i64().unwrap_or(counted);
    let past = counted - told_ms.saturating_add(second);
    if let Some((at, kinds)) = built.get(&id)
        && *at == newest
        && !person_due(c, id, slug, kinds, past)?
    {
        return Ok(());
    }
    // A complete read of this standstill that the fill no longer takes was held back since
    // (`issue_authors::HOLDS`), and the next one is due at once: it says why, not this gap.
    if complete && read > began(c, id)?.1 && fresh_read(w, id)?.is_none() {
        return Ok(());
    }
    let why = reasons(w, id)?;
    let current: BTreeSet<String> = why.iter().map(|(w, _)| kind_of(w).0.into()).collect();
    built.insert(id, (newest, current.clone()));
    let at = since
        .get(..16)
        .map_or(since.clone(), |s| format!("{} UTC", s.replace('T', " ")));
    let list = why
        .iter()
        .map(|(w, issues)| match issues.is_empty() {
            true => w.clone(),
            false => format!("{w}: {}", numbers(issues)),
        })
        .collect::<Vec<_>>()
        .join("; ");
    let mut classes: Vec<(&str, Vec<i64>)> = Vec::new();
    for (w, issues) in &why {
        let class = kind_of(w).1;
        match classes.iter_mut().find(|(k, _)| *k == class) {
            Some((_, all)) => all.extend(issues),
            None => classes.push((class, issues.clone())),
        }
    }
    let classes: Vec<Value> = classes
        .iter()
        .map(|(class, issues)| json!({"class": class, "issues": numbers(issues)}))
        .collect();
    let question = format!(
        "Range {id} of project {slug} has started no task since {at} and has none open. Why its Issues do not start: {list}. Should the secretary find out what it needs to go on?"
    );
    let idle = json!({"since": at, "reasons": classes, "kinds": current});
    // An entry not answered yet says the reasons as they are now, a new one too: the person is
    // told nothing of that, and is not asked a second time beside it. Its notice is written anew
    // when the secretary did not take it yet.
    for entry in unanswered(c, id)? {
        let updated = c.execute(
            "UPDATE pending SET question = ?2, context_json = json_set(context_json, '$.idle', json(?3))
             WHERE id = ?1 AND question != ?2",
            params![entry, question, idle.to_string()],
        )?;
        if updated > 0 && not_given(w, id, "$.asked_message")? {
            let body = stop_notice(id, LINE, entry, &question);
            let to = crate::spec::AGENT_SECRETARY;
            now["asked_message"] = json!(crate::daemon::door::notice_untasked(w, to, &body)?);
            changed = true;
        }
    }
    if !current.is_subset(&told) {
        // This notice says all of the one before it, and more; one not taken told nothing.
        let told = match not_given(w, id, "$.message")? {
            true => texts(&now["taken"]),
            false => {
                now["taken"] = json!(told);
                now["taken_ms"] = now["told_ms"].clone();
                told
            }
        };
        let message = crate::daemon::door::notice_untasked(
            w,
            crate::spec::AGENT_SECRETARY,
            &format!(
                "Range {id} of project {slug} stands still: it is active, has started no task since {at} and has none open (idle for {}; time in which it only waited for a free place is not counted). Why each Issue it could take does not start: {list}. Clear what you can: close an Issue that is built, mend a line that cannot be read, file what is missing, or bring the person what only they can give. This is said once for these reasons. If the range has still started nothing after {} more, makibad asks the person.",
                length(counted),
                length(second),
            ),
        )?;
        now["told"] = json!(told.union(&current).collect::<Vec<_>>());
        now["told_ms"] = json!(counted);
        now["message"] = json!(message);
        event(w, "range_idle", "makibad", None, now)?;
        return Ok(());
    }
    if changed {
        event(w, "range_idle", "makibad", None, now.clone())?;
    }
    if !person_due(c, id, slug, &current, past)? {
        return Ok(());
    }
    // The question before this one is answered: its notice says nothing that is still to be done.
    not_given(w, id, "$.asked_message")?;
    // `person_due` alone judges whether this was asked: the key is one no entry has, since `stop`
    // writes an event with each.
    let newest: i64 = c.query_row("SELECT max(id) FROM events", [], |r| r.get(0))?;
    let (_, asked_now) = stop(
        w,
        &Stop {
            range: id,
            task: None,
            line: "idle",
            key: format!("idle:{id}:{newest}"),
            question,
            background: format!(
                "The range is active and has been idle for {}. The secretary was told {} before this was asked, and nothing had started since.",
                length(counted),
                length(counted - told_ms),
            ),
            if_yes: "The secretary clears what it can and brings you what only you can decide."
                .into(),
            if_no: "The range stays as it is, and makibad does not ask again for the same reasons. It goes on by itself once one of its Issues can start.".into(),
            recommend: "Yes.",
            why: "Nothing moves in the range until one of these reasons is gone.",
            recommend_answer: "yes",
            more: json!({"project": slug, "idle": idle}),
        },
    )?;
    if !asked_now {
        return Ok(());
    }
    // The notice `stop` wrote just now, in this transaction.
    now["asked_message"] = c
        .query_row("SELECT max(id) FROM messages", [], |r| r.get::<_, i64>(0))?
        .into();
    event(w, "range_idle", "makibad", None, now)?;
    Ok(())
}

/// Whether the person is to be asked about range `id` of project `slug`, which stands still for
/// the kinds `current`: `past` the time of the question (milliseconds, negative before it), for a
/// kind they were not asked about yet, and while the project's own question does not ask already.
/// It does while its entry has no answer, and as long as the triage scan finds the project starved:
/// a current one for `SCAN_WAIT_MS`; after that the newest that read the project itself, when it
/// was made in this standstill.
fn person_due(
    c: &Connection,
    id: i64,
    slug: &str,
    current: &BTreeSet<String>,
    past: i64,
) -> Result<bool> {
    if past < 0 {
        return Ok(false);
    }
    let began = began(c, id)?;
    if current.is_subset(&asked(c, id, began)?) {
        return Ok(false);
    }
    use crate::daemon::triage::{project_question, scan_is_current, starved_now, starved_since};
    if project_question(c, slug)? {
        return Ok(false);
    }
    Ok(match past < SCAN_WAIT_MS {
        true => scan_is_current(c)? && !starved_now(c)?.iter().any(|s| s == slug),
        false => !starved_since(c, slug, began.1)?,
    })
}

/// The entries of this line that range `id` asked and that are not answered.
fn unanswered(c: &Connection, id: i64) -> rusqlite::Result<Vec<i64>> {
    c.prepare(
        "SELECT id FROM pending WHERE status IN ('open', 'escalated', 'set_aside')
           AND json_valid(context_json) AND json_extract(context_json, '$.stop_line') = ?1
           AND json_extract(context_json, '$.range_id') = ?2",
    )?
    .query_map(params![LINE, id], |r| r.get(0))?
    .collect()
}

/// Withdraw what range `id` asked the person and has no answer yet, as makibad's own, with the
/// notice of it while the secretary did not take that.
fn withdraw(w: &StateWriter, id: i64) -> Result<()> {
    for entry in unanswered(w.conn(), id)? {
        w.conn().execute(
            "UPDATE pending SET status = 'withdrawn',
               context_json = json_set(context_json, '$.withdrawn_by', 'makibad') WHERE id = ?1",
            [entry],
        )?;
    }
    not_given(w, id, "$.asked_message")?;
    Ok(())
}

/// `withdraw` in a standstill that is not over: an Issue can start and waits only for a place, so
/// the reasons on the entry are gone. It no longer counts as asked (`asked`): when the range
/// stands still again before a start, the person is asked again. An answered entry stays, and only
/// its notice goes.
fn take_back(w: &StateWriter, id: i64) -> Result<()> {
    for entry in unanswered(w.conn(), id)? {
        w.conn().execute(
            "UPDATE pending SET context_json = json_set(context_json, '$.idle.kinds', json('[]'))
             WHERE id = ?1",
            [entry],
        )?;
    }
    withdraw(w, id)
}

/// The notice the newest `range_idle` of range `id` names at `path` is given to no secretary that
/// did not take it yet. Whether there was one to take back.
fn not_given(w: &StateWriter, id: i64, path: &str) -> Result<bool> {
    const UNTAKEN: &str = "status = 'pending' AND attempt = 0 AND first_attempt_at IS NULL
           AND (source_event_id, recipient) = (
             SELECT m.event_id, m.recipient FROM messages m
             WHERE m.id = (SELECT json_extract(payload_json, ?2) FROM events
                           WHERE kind = 'range_idle'
                             AND json_valid(payload_json) AND json_extract(payload_json, '$.range_id') = ?1
                           ORDER BY id DESC LIMIT 1))";
    // Read first (Issue 2970): a write statement takes the write lock even when it changes nothing.
    let any: bool = w.conn().query_row(
        &format!("SELECT EXISTS (SELECT 1 FROM event_deliveries WHERE {UNTAKEN})"),
        params![id, path],
        |r| r.get(0),
    )?;
    if !any {
        return Ok(false);
    }
    let n = w.conn().execute(
        &format!(
            "UPDATE event_deliveries SET status = 'failed',
               last_error = 'the range stands still no more'
             WHERE {UNTAKEN}"
        ),
        params![id, path],
    )?;
    Ok(n > 0)
}

/// What range `id` told and asked goes when it stands still no more. Called in the transaction
/// that may have ended the standstill: a fill, an end and a change of the range's status.
pub(super) fn settle(w: &StateWriter, id: i64) -> Result<()> {
    let active: bool = w.conn().query_row(
        "SELECT status = 'active' FROM ranges WHERE id = ?1",
        [id],
        |r| r.get(0),
    )?;
    if active && open_runs(w, id)? == 0 && standing(w.conn(), id)?.is_some() {
        return Ok(());
    }
    withdraw(w, id)?;
    not_given(w, id, "$.message")?;
    Ok(())
}

/// The triage scan asks the person about the whole project `slug` (Issue 2399), in its own
/// transaction: a question about a range of it goes.
pub(in crate::daemon) fn project_asked(w: &StateWriter, slug: &str) -> Result<()> {
    let ranges: Vec<i64> = w
        .conn()
        .prepare(
            "SELECT g.id FROM ranges g JOIN projects p ON p.id = g.project_id
             WHERE p.slug = ?1 AND g.status = 'active'",
        )?
        .query_map([slug], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in ranges {
        withdraw(w, id)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::belt::lane::{LANE_DESIGNS_MAX, designs_open};
    use crate::daemon::belt::tests::{active_range, org, run_of};
    use crate::daemon::triage::tests::starved_scan;

    /// Issue 2975: a stop, a skip, a dispatch or a merge act that is no JSON is passed over, and
    /// what stands beside it is read, also where SQLite reads every event for it.
    #[test]
    fn an_event_that_is_no_json_is_passed_over_by_the_belt() {
        use crate::daemon::belt::{CHAIN, NOT_TAKEN};
        let (_dir, w) = org();
        let id = active_range(&w, None);
        run_of(&w, id, "t9");
        let c = w.conn();
        c.execute_batch(
            "DROP INDEX idx_events_range_id;
             DROP INDEX idx_events_pr;
             DROP INDEX idx_events_kind;
             PRAGMA ignore_check_constraints = ON;
             INSERT INTO events (kind, payload_json) VALUES
               ('belt_stopped', '{no'), ('belt_skipped', '{no'), ('belt_dispatched', '{no'),
               ('merge_attempted', '{no'), ('merge_dequeued', '{no');",
        )
        .unwrap();
        let context = json!({"stop_line": LINE, "idle": {"kinds": ["k"]}}).to_string();
        c.execute(
            "INSERT INTO pending (kind, question, context_json, status)
             VALUES ('question', 'q', ?1, 'escalated')",
            [context],
        )
        .unwrap();
        let card = json!({"range_id": id, "pending_id": c.last_insert_rowid()});
        event(&w, "belt_stopped", "makibad", None, card).unwrap();
        assert_eq!(asked(c, id, (0, 0)).unwrap(), BTreeSet::from(["k".into()]));

        for issue in [3, 4] {
            c.execute(
                "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                   admitted) VALUES (?1, 1, ?2, ?2, 'T', '', 1)",
                [id, issue],
            )
            .unwrap();
        }
        let skip = json!({"range_id": id, "issue": 3});
        event(&w, "belt_skipped", "makibad", None, skip).unwrap();
        let sql = format!(
            "{CHAIN} SELECT group_concat(c.issue) FROM range_candidates c
             WHERE c.range_id = ?1 AND {NOT_TAKEN}"
        );
        let free: String = c.query_row(&sql, [id], |r| r.get(0)).unwrap();
        assert_eq!(free, "4");

        let opened = json!({"repo": "o/p", "pr": 9, "head_oid": "h"});
        event(&w, "pr_opened", "makibad", Some("t9"), opened).unwrap();
        let follows = crate::daemon::prwatch::followed(c, Some("t9")).unwrap();
        assert_eq!(follows.len(), 1);
    }

    const LATER: &str = "lane (backlog)";
    const YOURS: &str = "lane (ask: stop line irreversible)";
    const BOTH: [&str; 2] = ["lane (ask", "lane (backlog"];

    /// An active triage lane of project `p` and the look of the makibad that runs.
    struct Lane {
        _dir: tempfile::TempDir,
        w: StateWriter,
        id: i64,
        looked: Looked,
        /// The event a read is through.
        through: i64,
    }

    impl Lane {
        fn new() -> Lane {
            let (_dir, w) = org();
            let id = active_range(&w, None);
            let lane = Lane {
                _dir,
                w,
                id,
                looked: Looked::default(),
                through: 1_000_000,
            };
            let (w, triage) = (&lane.w, json!({"range_id": id, "lane": "triage"}));
            event(w, "range_proposed", "person", None, triage).unwrap();
            event(w, "dispatcher_started", "makibad", None, json!({})).unwrap();
            event(w, "range_approved", "person", None, json!({"range_id": id})).unwrap();
            lane
        }

        fn number(&self, sql: &str) -> i64 {
            self.w.conn().query_row(sql, [], |r| r.get(0)).unwrap()
        }

        /// A read that leaves each Issue out for its reason, then a look.
        fn read(&mut self, left_out: &[(i64, &str)]) {
            let read = self.reads();
            for (issue, why) in left_out {
                self.candidate(read, *issue, "Do it.", Some(why));
            }
            self.look();
        }

        fn reads(&self) -> i64 {
            let activation = self.number(
                "SELECT max(id) FROM events WHERE kind IN ('range_approved', 'range_resumed')",
            );
            self.w
                .conn()
                .execute("DELETE FROM range_candidates", [])
                .unwrap();
            let read = json!({"range_id": self.id, "complete": true, "activation": activation,
                              "through": self.through, "authors": true, "repo": "o/p"});
            event(&self.w, "range_read", "makibad", None, read).unwrap()
        }

        fn candidate(&self, read: i64, issue: i64, body: &str, why: Option<&str>) {
            self.w
                .conn()
                .execute(
                    "INSERT INTO range_candidates (range_id, read_id, position, issue, title,
                       body, admitted, left_out_why) VALUES (?1, ?2, ?3, ?3, 'T', ?4, ?5, ?6)",
                    params![self.id, read, issue, body, why.is_none(), why],
                )
                .unwrap();
        }

        fn look(&mut self) {
            self.looked = self.w.transaction(|w| pass(w, &self.looked)).unwrap();
        }

        /// `minutes` pass, and something is recorded, so that the next look is no quiet one.
        fn later(&mut self, minutes: i64) {
            self.w
                .conn()
                .execute(
                    "UPDATE events SET occurred_at =
                       strftime('%Y-%m-%dT%H:%M:%fZ', occurred_at, ?1)",
                    [format!("-{minutes} minutes")],
                )
                .unwrap();
            event(&self.w, "terminal_status", "makibad", None, json!({})).unwrap();
            self.look();
        }

        fn scanned(&self, starved: &[&str]) {
            let scan = json!({"starved": starved, "through_close_id": 1_000_000});
            event(&self.w, "work_discovery_scanned", "makibad", None, scan).unwrap();
        }

        /// A task of the lane started, and it is over.
        fn started(&self) {
            let task = json!({"range_id": self.id, "issue": 9, "task_id": "r"});
            event(&self.w, "belt_dispatched", "makibad", None, task).unwrap();
        }

        fn answer_no(&self) {
            self.w
                .conn()
                .execute(
                    "UPDATE pending SET status = 'answered', answer = 'no' WHERE status = 'escalated'",
                    [],
                )
                .unwrap();
        }

        /// The secretary takes every notice there is.
        fn taken(&self) {
            self.w
                .conn()
                .execute(
                    "UPDATE event_deliveries SET status = 'delivered', attempt = 1
                     WHERE status = 'pending'",
                    [],
                )
                .unwrap();
        }

        /// The notices with `words` that wait for the secretary to take them.
        fn to_give(&self, words: &str) -> Vec<String> {
            self.w
                .conn()
                .prepare(
                    "SELECT m.body FROM event_deliveries d
                     JOIN messages m ON m.event_id = d.source_event_id
                     WHERE d.status = 'pending' AND instr(m.body, ?1) > 0 ORDER BY m.id",
                )
                .unwrap()
                .query_map([words], |r| r.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        }

        /// The kinds on each card, with its status.
        fn cards(&self) -> Vec<(String, Value)> {
            self.w
                .conn()
                .prepare(
                    "SELECT status, json_extract(context_json, '$.idle.kinds') FROM pending
                     WHERE json_extract(context_json, '$.stop_line') = 'idle' ORDER BY id",
                )
                .unwrap()
                .query_map([], |r| {
                    let kinds: String = r.get(1)?;
                    Ok((r.get(0)?, serde_json::from_str(&kinds).unwrap()))
                })
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        }
    }

    fn card(status: &str, kinds: &[&str]) -> (String, Value) {
        (status.into(), json!(kinds))
    }

    /// The project's own question speaks for the standstill it was asked in: once the scans stop
    /// coming, one of an earlier standstill holds the range's question back no more.
    #[test]
    fn a_starved_scan_of_an_earlier_standstill_holds_nothing_back() {
        // Then no scan at all, or only ones that could not read the project and keep its state.
        for (before, kept, asked) in [(true, false, 1), (true, true, 1), (false, true, 0)] {
            let mut l = Lane::new();
            l.scanned(&["p"]);
            if before {
                l.started();
            }
            l.read(&[(1, LATER)]);
            l.later(61);
            l.later(181);
            assert!(l.cards().is_empty(), "a scan may still come");
            event(&l.w, "dispatcher_started", "makibad", None, json!({})).unwrap();
            if kept {
                let scan = json!({"starved": ["p"], "starved_kept": ["p"],
                                  "through_close_id": 1_000_000});
                event(&l.w, "work_discovery_scanned", "makibad", None, scan).unwrap();
            }
            l.read(&[(1, LATER)]);
            assert!(l.cards().is_empty(), "no scan says that it is not");
            l.later(1000);
            assert_eq!(l.cards().len(), asked, "before {before}, kept {kept}");
        }
    }

    /// A card that shrank before its answer does not stand for the reasons it began with.
    #[test]
    fn the_reasons_a_card_began_with_are_asked_again_when_they_are_back() {
        let mut l = Lane::new();
        l.read(&[(1, LATER), (2, YOURS)]);
        l.later(61);
        l.scanned(&[]);
        l.later(181);
        assert_eq!(l.cards(), [card("escalated", &BOTH)]);
        l.read(&[(1, LATER)]);
        l.answer_no();
        l.read(&[(1, LATER), (2, YOURS)]);
        l.scanned(&[]);
        l.later(1);
        l.later(1000);
        assert_eq!(
            l.cards(),
            [
                card("answered", &["lane (backlog"]),
                card("escalated", &BOTH)
            ]
        );
    }

    /// The person changes whose Issues are taken: until the read this asks for, which is due at
    /// once, nobody is told that the range was not read.
    #[test]
    fn a_read_held_back_is_waited_for() {
        let mut l = Lane::new();
        l.through = 0;
        l.read(&[(1, LATER)]);
        l.later(61);
        l.scanned(&[]);
        let set = json!({"key": "issue_authors", "project": "p", "value": "x"});
        event(&l.w, "config_set", "person", None, set).unwrap();
        l.later(181);
        let notices = "SELECT count(*) FROM messages WHERE instr(body, 'stands still') > 0";
        assert_eq!((l.number(notices), l.cards().len()), (1, 0));
        l.through = l.number("SELECT max(id) FROM events");
        l.read(&[(1, LATER)]);
        assert_eq!((l.number(notices), l.cards().len()), (1, 1));

        // The same with the card there: it stays as it is, an answer in the gap is for what it
        // says, and what the next read finds beside that is asked about.
        let set = json!({"key": "issue_authors", "project": "p", "value": "y"});
        event(&l.w, "config_set", "person", None, set).unwrap();
        l.later(1);
        assert_eq!(l.cards(), [card("escalated", &["lane (backlog"])]);
        l.answer_no();
        l.through = l.number("SELECT max(id) FROM events");
        l.read(&[(1, LATER), (2, YOURS)]);
        assert_eq!(l.number(notices), 2);
        l.scanned(&[]);
        l.later(181);
        assert_eq!(
            l.cards(),
            [
                card("answered", &["lane (backlog"]),
                card("escalated", &BOTH)
            ]
        );
    }

    /// The project's own question is still open from an earlier standstill, and no scan reads the
    /// project since: the range's question does not come beside it, but after its answer.
    #[test]
    fn an_open_question_about_the_project_is_the_only_one() {
        let mut l = Lane::new();
        starved_scan(&l.w, false);
        let resumed = json!({"range_id": l.id});
        event(&l.w, "range_resumed", "person", None, resumed).unwrap();
        l.read(&[(1, LATER)]);
        l.later(61);
        starved_scan(&l.w, true);
        l.later(1000);
        assert!(l.cards().is_empty(), "{:?}", l.cards());
        l.answer_no();
        l.later(1);
        assert_eq!(l.cards().len(), 1);
    }

    /// The first time is for the first telling only: a longer one set after it keeps neither the
    /// question nor its card's reasons back.
    #[test]
    fn a_longer_first_time_set_later_holds_nothing_back() {
        let mut l = Lane::new();
        l.read(&[(1, LATER)]);
        l.later(61);
        let set = json!({"key": IDLE_SECRETARY_KEY, "project": "", "value": "9000"});
        event(&l.w, "config_set", "person", None, set).unwrap();
        l.scanned(&[]);
        l.later(181);
        assert_eq!(l.cards(), [card("escalated", &["lane (backlog"])]);
        l.read(&[(1, LATER), (2, YOURS)]);
        assert_eq!(l.cards(), [card("escalated", &BOTH)]);
    }

    /// An Issue can start and waits only for a place: the question goes, since its reasons are
    /// gone. When the range stands still again before any start, it is asked again.
    #[test]
    fn a_range_that_can_start_takes_its_question_back() {
        let mut l = Lane::new();
        l.read(&[(1, LATER)]);
        l.later(61);
        l.taken();
        l.scanned(&[]);
        l.later(181);
        assert_eq!(l.cards(), [card("escalated", &["lane (backlog"])]);
        let read = l.reads();
        l.candidate(read, 1, "Do it.", None);
        l.look();
        assert_eq!(l.cards(), [card("withdrawn", &[])]);
        l.later(1000);
        l.read(&[(1, LATER)]);
        l.scanned(&[]);
        l.later(1);
        assert_eq!(
            l.cards(),
            [
                card("withdrawn", &[]),
                card("escalated", &["lane (backlog"])
            ]
        );
        assert_eq!(l.to_give("stands still").len(), 0, "told once");
    }

    /// The same while the secretary took nothing yet: what waits for them goes too, before and
    /// after the question, and counts as told no more. A kind they did take stays told.
    #[test]
    fn a_range_that_can_start_takes_back_what_the_secretary_did_not_take() {
        for asked in [false, true] {
            let mut l = Lane::new();
            l.read(&[(1, LATER)]);
            l.later(61);
            l.taken();
            l.read(&[(1, LATER), (2, YOURS)]);
            assert_eq!(l.to_give("stands still").len(), 1);
            if asked {
                l.scanned(&[]);
                l.later(181);
                assert_eq!(l.to_give("line idle").len(), 1);
            }
            let read = l.reads();
            l.candidate(read, 1, "Do it.", None);
            l.look();
            assert_eq!(l.to_give("Range").len(), 0, "asked: {asked}");
            l.read(&[(1, LATER)]);
            l.later(1);
            assert_eq!(l.to_give("stands still").len(), 0, "told of it before");
            l.read(&[(1, LATER), (2, YOURS)]);
            assert_eq!(l.to_give("stands still").len(), 1, "never told of it");
        }
    }

    /// A telling that is taken back leaves the time of the one before it: the question about what
    /// that one told comes when it would have come.
    #[test]
    fn a_telling_taken_back_puts_the_question_off_no_longer() {
        let mut l = Lane::new();
        l.read(&[(1, LATER)]);
        l.later(61);
        l.taken();
        l.later(170);
        l.read(&[(1, LATER), (2, YOURS)]);
        assert_eq!(l.to_give("stands still").len(), 1);
        let read = l.reads();
        l.candidate(read, 1, "Do it.", None);
        l.look();
        l.read(&[(1, LATER)]);
        l.scanned(&[]);
        l.later(11);
        assert_eq!(l.cards(), [card("escalated", &["lane (backlog"])]);
    }

    /// The person answered before the secretary took the notice of the question: it goes too when
    /// the range can start.
    #[test]
    fn a_range_that_can_start_takes_back_the_notice_of_an_answered_question() {
        let mut l = Lane::new();
        l.read(&[(1, LATER)]);
        l.later(61);
        l.scanned(&[]);
        l.later(181);
        l.answer_no();
        assert_eq!(l.to_give("line idle").len(), 1);
        let read = l.reads();
        l.candidate(read, 1, "Do it.", None);
        l.look();
        assert_eq!(l.to_give("Range").len(), 0);
        assert_eq!(l.cards(), [card("answered", &["lane (backlog"])]);
    }

    /// The question changes before the secretary took its notice: the one that waits for them says
    /// what the card says.
    #[test]
    fn the_notice_of_a_question_not_taken_yet_says_the_card_s_question() {
        let mut l = Lane::new();
        l.read(&[(1, LATER), (2, YOURS)]);
        l.later(61);
        l.scanned(&[]);
        l.later(181);
        for left_out in [&[(1, LATER)][..], &[(1, LATER), (3, YOURS)], &[(3, YOURS)]] {
            l.read(left_out);
            let question: String =
                l.w.conn()
                    .query_row("SELECT question FROM pending", [], |r| r.get(0))
                    .unwrap();
            let notices = l.to_give("line idle");
            assert_eq!(notices.len(), 1, "{notices:?}");
            assert!(notices[0].contains(&question), "{question} in {notices:?}");
        }
        l.taken();
        l.read(&[(1, LATER)]);
        assert_eq!(l.to_give("line idle").len(), 0, "taken: not said again");
        l.started();
        settle(&l.w, l.id).unwrap();
        assert_eq!(l.cards(), [card("withdrawn", &["lane (backlog"])]);
    }

    /// The person is asked for what stands now: a reason told to the secretary that is gone when
    /// the question is due neither asks nor counts as asked.
    #[test]
    fn a_reason_gone_before_the_question_is_not_asked_and_can_be_later() {
        let mut l = Lane::new();
        l.read(&[(1, LATER)]);
        l.later(61);
        l.scanned(&[]);
        l.later(181);
        assert_eq!(l.cards(), [card("escalated", &["lane (backlog"])]);
        l.answer_no();
        let resumed = json!({"range_id": l.id});
        event(&l.w, "range_resumed", "person", None, resumed).unwrap();
        l.read(&[(1, LATER), (2, YOURS)]);
        l.later(61);
        l.read(&[(1, LATER)]);
        l.scanned(&[]);
        l.later(1000);
        assert_eq!(l.cards().len(), 1, "answered already: {:?}", l.cards());
        l.read(&[(1, LATER), (2, YOURS)]);
        l.scanned(&[]);
        l.later(1);
        assert_eq!(l.cards().len(), 2, "{:?}", l.cards());
    }

    /// A reason that came onto a card and left it before the answer was not answered.
    #[test]
    fn a_reason_that_left_the_card_before_the_answer_is_asked_when_it_is_back() {
        let mut l = Lane::new();
        l.read(&[(1, LATER)]);
        l.later(61);
        l.scanned(&[]);
        l.later(181);
        l.read(&[(1, LATER), (2, YOURS)]);
        assert_eq!(l.cards(), [card("escalated", &BOTH)]);
        l.read(&[(1, LATER)]);
        assert_eq!(l.cards(), [card("escalated", &["lane (backlog"])]);
        l.answer_no();
        l.scanned(&[]);
        l.later(1000);
        assert_eq!(l.cards().len(), 1);
        l.read(&[(1, LATER), (2, YOURS)]);
        l.scanned(&[]);
        l.later(1);
        assert_eq!(
            l.cards(),
            [
                card("answered", &["lane (backlog"]),
                card("escalated", &BOTH)
            ]
        );
        l.later(1000);
        assert_eq!(l.cards().len(), 2, "once");
    }

    /// Two questions of one standstill whose secretary took neither notice: only the newer one's
    /// is still to be given, and none after a start.
    #[test]
    fn an_older_question_s_notice_is_taken_back_by_the_newer_one() {
        let mut l = Lane::new();
        l.read(&[(1, LATER)]);
        l.later(61);
        l.scanned(&[]);
        l.later(181);
        l.answer_no();
        l.read(&[(1, LATER), (2, YOURS)]);
        l.scanned(&[]);
        l.later(181);
        assert_eq!(l.cards().len(), 2, "{:?}", l.cards());
        assert_eq!(l.to_give("line idle").len(), 1, "only the newer");
        l.started();
        settle(&l.w, l.id).unwrap();
        assert_eq!(l.to_give("Range").len(), 0);
    }

    /// A skip takes an Issue out of the range at once, with no read after it: its reason leaves
    /// the card before the person can answer it.
    #[test]
    fn a_skip_takes_its_reason_off_the_card() {
        let mut l = Lane::new();
        l.read(&[(1, LATER), (2, YOURS)]);
        l.later(61);
        l.scanned(&[]);
        l.later(181);
        assert_eq!(l.cards(), [card("escalated", &BOTH)]);
        let skip = json!({"range_id": l.id, "issue": 2, "reason": "not now"});
        event(&l.w, "belt_skipped", "secretary", None, skip).unwrap();
        l.look();
        assert_eq!(l.cards(), [card("escalated", &["lane (backlog"])]);
    }

    /// While three designs wait for the person, only a candidate that waits for its own place
    /// among them holds the time; one that waits for a merge to be in the clone does not, whether
    /// or not it would wait for a place too.
    #[test]
    fn a_wait_for_a_merge_is_a_standstill_whatever_designs_are_open() {
        for (body, told) in [
            ("Depends on #7", 1),
            ("Stop line: decision\n\nDepends on #7", 1),
            ("Stop line: decision", 0),
        ] {
            let mut l = Lane::new();
            let other: i64 = {
                l.w.conn()
                    .execute(
                        "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks,
                           brief_head, proposed_by, status, ended_reason)
                         SELECT project_id, '[]', 1, 9, 'h', 'person', 'ended', 'person'
                         FROM ranges WHERE id = ?1",
                        [l.id],
                    )
                    .unwrap();
                l.w.conn().last_insert_rowid()
            };
            for task in ["d1", "d2", "d3"] {
                run_of(&l.w, other, task);
                let mark = json!({"stop_line": "decision"});
                event(&l.w, "delegate_sent", "makibad", Some(task), mark).unwrap();
            }
            l.w.upsert_run(&crate::db::writer::RunUpsert {
                task_id: "dep",
                project_slug: "p",
                title: Some("T"),
                status: Some("completed"),
                issue_refs: Some(&["p#7"]),
                ..Default::default()
            })
            .unwrap();
            for kind in ["pr_opened", "pr_merged"] {
                let pr = json!({"repo": "o/p", "pr": 7, "task_id": "dep"});
                event(&l.w, kind, "makibad", Some("dep"), pr).unwrap();
            }
            let read = l.reads();
            l.candidate(read, 2, body, None);
            assert_eq!(designs_open(l.w.conn(), l.id).unwrap(), LANE_DESIGNS_MAX);
            l.look();
            l.later(61);
            let notices =
                l.number("SELECT count(*) FROM messages WHERE instr(body, 'stands still') > 0");
            assert_eq!(notices, told, "{body}");
        }
    }
}
