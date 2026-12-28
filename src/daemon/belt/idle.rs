//! Issue 2933: an active range in which nothing starts and nothing runs is told to the secretary
//! once, and later put to the person once.
//!
//! The record is `range_idle`, written by this pass alone; the newest one of a range holds the
//! whole state: `since` (when this pass first saw the standstill), `counting` (false while the
//! time does not count), `counted_ms` (the time counted up to the event), `told` and `asked` (the
//! kinds of reasons the secretary was told and the person was asked about), `told_ms` (what was
//! counted when the secretary was last told), `message` (that notice) and `asked_message` (the
//! notice of the person's entry). A standstill is over once the range is approved, resumed or
//! starts a task after the event: nothing is written for its end, so a restart reads the same.

use crate::db::Result;
use crate::db::writer::StateWriter;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crate::daemon::belt::fill::{fresh_read, open_runs, pick};
use crate::daemon::belt::lane::{LANE_DESIGNS_MAX, designs_open, is_lane};
use crate::daemon::belt::surface::{kept_out, one_range};
use crate::daemon::belt::{Stop, event, stop};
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
                             AND json_extract(i.payload_json, '$.range_id') = ?1
                           ORDER BY i.id DESC LIMIT 1)
               AND NOT EXISTS (SELECT 1 FROM events b
                         WHERE b.kind IN ('range_approved', 'range_resumed', 'belt_dispatched')
                           AND b.id > s.id AND json_extract(b.payload_json, '$.range_id') = ?1)",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.map(|(p, ms)| (serde_json::from_str(&p).unwrap_or_default(), ms as i64)))
}

/// The kinds of reasons on the cards the person answered for range `id` since it last started a
/// task: a hold and a resume between do not ask about them again.
fn answered(c: &Connection, id: i64) -> Result<BTreeSet<String>> {
    let cards: Vec<String> = c
        .prepare(
            "SELECT json_extract(p.context_json, '$.idle') FROM pending p
             WHERE p.status = 'answered' AND json_valid(p.context_json)
               AND json_extract(p.context_json, '$.stop_line') = ?1
               AND json_extract(p.context_json, '$.range_id') = ?2
               AND p.id > (SELECT coalesce(max(json_extract(s.payload_json, '$.pending_id')), 0)
                           FROM events s WHERE s.kind = 'belt_stopped' AND s.id <
                             (SELECT coalesce(max(b.id), 0) FROM events b
                              WHERE b.kind = 'belt_dispatched'
                                AND json_extract(b.payload_json, '$.range_id') = ?2))",
        )?
        .query_map(params![LINE, id], |r| r.get(0))?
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
/// already (Issue 2932). Without a fresh read the fill takes nothing, whatever candidates an older
/// read left.
fn waits(w: &StateWriter, id: i64, slug: &str) -> Result<bool> {
    // `pick` gives nothing and holds nothing without an admitted candidate; asked first, since it
    // counts the lane's designs too.
    let some: bool = w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM range_candidates WHERE range_id = ?1 AND admitted = 1)",
        [id],
        |r| r.get(0),
    )?;
    if !some || fresh_read(w, id)?.is_none() {
        return Ok(false);
    }
    Ok(match pick(w, id, slug)? {
        (Some(_), _) => true,
        (None, held) => {
            held && is_lane(w.conn(), id)? && designs_open(w.conn(), id)? >= LANE_DESIGNS_MAX
        }
    })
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
        return Ok(vec![(kept_out(c, id, &range, 0, "", None)?, Vec::new())]);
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
    /// Per idle range, the read its reasons were last compared at: they are built again only after
    /// another read.
    reads: BTreeMap<i64, i64>,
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
        reads: before.reads.clone(),
    };
    let looked = &mut seen.reads;
    let ranges: Vec<(i64, String)> = w
        .conn()
        .prepare(
            "SELECT g.id, p.slug FROM ranges g JOIN projects p ON p.id = g.project_id
             WHERE g.status = 'active' ORDER BY g.id",
        )?
        .query_map([], |r| r.try_into())?
        .collect::<rusqlite::Result<_>>()?;
    looked.retain(|id, _| ranges.iter().any(|(r, _)| r == id));
    for (id, slug) in ranges {
        if open_runs(w, id)? > 0 {
            looked.remove(&id);
            continue;
        }
        match standing(w.conn(), id)? {
            Some((now, age)) => one(w, id, &slug, now, age, looked)?,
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
                           "told": [], "asked": answered(w.conn(), id)?, "told_ms": null,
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
    looked: &mut BTreeMap<i64, i64>,
) -> Result<()> {
    let c = w.conn();
    let since = now["since"].as_str().unwrap_or_default().to_string();
    let counting = !waits(w, id, slug)? && !taken_by_hand(c, id, slug, &since)?;
    let was = now["counting"] == true;
    let counted = now["counted_ms"].as_i64().unwrap_or(0) + if was { age.max(0) } else { 0 };
    now["counted_ms"] = json!(counted);
    now["counting"] = json!(counting);
    if counting != was {
        event(w, "range_idle", "makibad", None, now)?;
        return Ok(());
    }
    if !counting || counted < limit(c, IDLE_SECRETARY_KEY, IDLE_SECRETARY_DEFAULT)? {
        return Ok(());
    }
    // Only by a read of the makibad that runs now: what stood before a stop may start at once.
    let read: Option<i64> = c
        .query_row(
            "SELECT id FROM events WHERE kind = 'range_read'
               AND json_extract(payload_json, '$.range_id') = ?1
               AND id > (SELECT coalesce(max(id), 0) FROM events WHERE kind = 'dispatcher_started')
             ORDER BY id DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(read) = read else {
        return Ok(());
    };
    let (told, mut asked) = (texts(&now["told"]), texts(&now["asked"]));
    let second = limit(c, IDLE_PERSON_KEY, IDLE_PERSON_DEFAULT)?;
    let told_ms = now["told_ms"].as_i64().unwrap_or(counted);
    let due = told_ms.saturating_add(second);
    let person_due = !told.is_subset(&asked)
        && counted >= due
        && (counted >= due.saturating_add(SCAN_WAIT_MS)
            || crate::daemon::triage::scan_is_current(c)?)
        && !crate::daemon::triage::starved_now(c)?
            .iter()
            .any(|s| s == slug);
    if !person_due && looked.get(&id) == Some(&read) {
        return Ok(());
    }
    let why = reasons(w, id)?;
    looked.insert(id, read);
    let current: BTreeSet<String> = why.iter().map(|(w, _)| kind_of(w).0.into()).collect();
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
    // told nothing of that, and is not asked a second time beside it.
    for entry in unanswered(c, id)? {
        asked.extend(current.iter().cloned());
        c.execute(
            "UPDATE pending SET question = ?2, context_json = json_set(context_json, '$.idle', json(?3))
             WHERE id = ?1 AND question != ?2",
            params![entry, question, idle.to_string()],
        )?;
    }
    if !current.is_subset(&told) {
        // This notice says all of the one before it, and more.
        not_given(w, id, "$.message")?;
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
        now["asked"] = json!(asked);
        now["told_ms"] = json!(counted);
        now["message"] = json!(message);
        event(w, "range_idle", "makibad", None, now)?;
        return Ok(());
    }
    if !person_due {
        return Ok(());
    }
    stop(
        w,
        &Stop {
            range: id,
            task: None,
            line: "idle",
            key: format!("idle:{id}:{}", now["message"]),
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
    now["asked"] = json!(told.union(&asked).collect::<Vec<_>>());
    // The notice `stop` wrote just now, in this transaction.
    now["asked_message"] = c
        .query_row("SELECT max(id) FROM messages", [], |r| r.get::<_, i64>(0))?
        .into();
    event(w, "range_idle", "makibad", None, now)?;
    Ok(())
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
    not_given(w, id, "$.asked_message")
}

/// The notice the newest `range_idle` of range `id` names at `path` is given to no secretary that
/// did not take it yet.
fn not_given(w: &StateWriter, id: i64, path: &str) -> Result<()> {
    w.conn().execute(
        "UPDATE event_deliveries SET status = 'failed',
           last_error = 'the range stands still no more'
         WHERE status = 'pending' AND attempt = 0 AND first_attempt_at IS NULL
           AND (source_event_id, recipient) = (
             SELECT m.event_id, m.recipient FROM messages m
             WHERE m.id = (SELECT json_extract(payload_json, ?2) FROM events
                           WHERE kind = 'range_idle'
                             AND json_extract(payload_json, '$.range_id') = ?1
                           ORDER BY id DESC LIMIT 1))",
        params![id, path],
    )?;
    Ok(())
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
    not_given(w, id, "$.message")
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
