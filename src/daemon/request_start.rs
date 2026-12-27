//! A direct start (`dispatch`) of work that came from a request for new work waits for the
//! person's yes (Issue 2908), as a range's does (`request_mark`, Issue 2884).
//!
//! While a request is held, a `dispatch` that names an Issue also reads the Issues above it. A
//! request above it, or an origin that could not be read now, holds the start: makibad writes one
//! question about this Issue for the person, and refuses. What a dispatch found stays in its entry
//! (`found`), where every later direct start in the repository takes it in; nothing is written
//! into the records of `request_mark`, so no dispatch changes what a range may start.
//!
//! The entry's life: written here alone, by a `dispatch`, at most one waiting for an Issue;
//! answered by the person's own key; withdrawn by a later `dispatch` that asks something else or
//! nothing, or by the secretary. The start reads the answer again each time.

use crate::daemon::issue_authors::Text;
use crate::daemon::request_mark::{
    Issue, Mark, Named, Origins, Texts, covers, issue, issue_in, named, shown as written,
};
use crate::pending::PendingContext;
use crate::spec::AGENT_PERSON;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// The line of the entry (`context_json` `stop_line`).
pub(crate) const LINE: &str = "request_start";

/// Whether pending entry `id` asks about a direct start.
pub(crate) fn is_entry(c: &Connection, id: i64) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending WHERE id = ?1 AND json_valid(context_json)
                          AND json_extract(context_json, '$.stop_line') = ?2)",
        params![id, LINE],
        |r| r.get(0),
    )
}

/// The lines below the question: the Issue, each request with the program that handed it over,
/// and each origin not read.
pub(crate) fn shown(start: &Value) -> Vec<String> {
    let list = |k: &str| start[k].as_array().cloned().unwrap_or_default();
    let title = start["title"].as_str().unwrap_or_default();
    let mut out = vec![format!("#{} \"{title}\"", start["issue"])];
    out.extend(list("requests").iter().map(of_request));
    let unread = list("unread");
    let unread = unread.iter().filter_map(Value::as_str);
    out.extend(unread.map(|i| format!("not read: {i}")));
    out
}

fn of_request(r: &Value) -> String {
    let source = r["source"].as_str().unwrap_or("-");
    format!("request {} ({source})", r["request"])
}

// ---- the entries -------------------------------------------------------------------------------

struct Entry {
    id: i64,
    status: String,
    answer: Option<String>,
    by: Option<String>,
    start: Value,
}

impl Entry {
    fn waits(&self) -> bool {
        ["open", "escalated", "set_aside"].contains(&self.status.as_str())
    }

    fn is_in(&self, repo: &str) -> bool {
        let of = self.start["repo"].as_str();
        of.is_some_and(|r| r.eq_ignore_ascii_case(repo))
    }

    fn is_of(&self, repo: &str, n: i64) -> bool {
        self.is_in(repo) && self.start["issue"].as_i64() == Some(n)
    }

    /// The person's own yes or no.
    fn word(&self) -> Option<&str> {
        let own = self.status == "answered" && self.by.as_deref() == Some(AGENT_PERSON);
        self.answer
            .as_deref()
            .filter(|a| own && ["yes", "no"].contains(a))
    }

    fn found(&self) -> Vec<(Issue, Named)> {
        let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
        list(&self.start["found"])
            .iter()
            .filter_map(|f| {
                let named = Named {
                    requests: list(&f["requests"])
                        .iter()
                        .filter_map(Value::as_i64)
                        .collect(),
                    follows: list(&f["follows"])
                        .iter()
                        .filter_map(|i| issue_in(i.as_str()?))
                        .collect(),
                };
                Some((issue_in(f["issue"].as_str()?)?, named))
            })
            .collect()
    }
}

/// Every entry of this kind, of any status, oldest first.
fn entries(c: &Connection) -> rusqlite::Result<Vec<Entry>> {
    let mut q = c.prepare(
        "SELECT id, status, answer, answered_by, context_json FROM pending
         WHERE run_id IS NULL AND kind = 'question' AND json_valid(context_json)
           AND json_extract(context_json, '$.stop_line') = ?1
         ORDER BY id",
    )?;
    let rows = q.query_map([LINE], |r| {
        let context = r.get::<_, PendingContext>(4)?;
        Ok(Entry {
            id: r.get(0)?,
            status: r.get(1)?,
            answer: r.get(2)?,
            by: r.get(3)?,
            start: context.request_start().cloned().unwrap_or_default(),
        })
    })?;
    rows.collect()
}

fn found_in(entries: &[Entry], repo: &str) -> Texts {
    let mut out = Texts::new();
    for (i, named) in entries
        .iter()
        .filter(|e| e.is_in(repo))
        .flat_map(Entry::found)
    {
        let all = out.entry(i).or_default();
        all.requests.extend(named.requests);
        all.follows.extend(named.follows);
    }
    out
}

/// Withdraw what waits about Issue `n` of `repo`, but for the entry `keep`.
fn withdraw(c: &Connection, repo: &str, n: i64, keep: Option<i64>) -> rusqlite::Result<()> {
    for e in entries(c)? {
        if e.waits() && e.is_of(repo, n) && Some(e.id) != keep {
            c.execute(
                "UPDATE pending SET status = 'withdrawn',
                   context_json = json_set(context_json, '$.withdrawn_by', 'makibad')
                 WHERE id = ?1",
                [e.id],
            )?;
        }
    }
    Ok(())
}

/// The person's own start of Issue `n` of `repo` is their word: no question about it waits on.
pub(crate) fn person_starts(c: &Connection, repo: &str, n: i64) -> rusqlite::Result<()> {
    withdraw(c, repo, n, None)
}

// ---- the read ----------------------------------------------------------------------------------

/// The ledger when a dispatch begins to ask GitHub, with the door's lock held.
pub(crate) struct Before {
    origins: Origins,
    entries: Vec<Entry>,
    /// The newest event and entry then.
    event: i64,
    entry: i64,
}

impl Before {
    /// `None` while no request was ever held: then a dispatch looks for no origin.
    pub(crate) fn of(c: &Connection) -> rusqlite::Result<Option<Before>> {
        let origins = Origins::load(c)?;
        if !origins.asks() {
            return Ok(None);
        }
        let newest = |sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0));
        Ok(Some(Before {
            origins,
            entries: entries(c)?,
            event: newest("SELECT coalesce(max(id), 0) FROM events")?,
            entry: newest("SELECT coalesce(max(id), 0) FROM pending")?,
        }))
    }
}

/// What one dispatch reads of its Issue and those above it. It takes each text as a range's read
/// does (`belt::read`): a trusted one names origins, a stranger's names none, any other is not
/// read.
pub(crate) struct Walk {
    before: Before,
    own: Issue,
    /// Found by earlier direct starts in this repository.
    found: Texts,
    /// What the texts read now name.
    named: Texts,
    /// Read now, and whose text it is is clear.
    settled: BTreeSet<Issue>,
    /// Asked for now, whatever came.
    tried: BTreeSet<i64>,
}

impl Walk {
    pub(crate) fn new(before: Before, repo: &str, n: i64) -> Walk {
        Walk {
            own: issue(repo, n),
            found: found_in(&before.entries, repo),
            named: Texts::new(),
            settled: BTreeSet::new(),
            tried: BTreeSet::new(),
            before,
        }
    }

    /// The account recorded as makibad's own.
    pub(crate) fn account(&self) -> Option<i64> {
        self.before.origins.own
    }

    /// Issue `n` is asked for: until `saw` says more, it counts as not read.
    pub(crate) fn tries(&mut self, n: i64) {
        self.tried.insert(n);
    }

    /// Issue `n` came, its text `of` whom, with the body `body`.
    pub(crate) fn saw(&mut self, n: i64, of: Text, body: &str) {
        let i = issue(&self.own.0, n);
        match of {
            Text::Trusted => {
                let named = named(body, &self.own.0);
                if !named.is_empty() {
                    self.named.insert(i.clone(), named);
                }
            }
            Text::Stranger => {}
            Text::Touched | Text::Unknown => return,
        }
        self.settled.insert(i);
    }

    /// The Issues above that this repository has and that were not asked for yet.
    pub(crate) fn next(&self) -> Vec<i64> {
        let above = self
            .before
            .origins
            .above(&self.own, &[&self.found, &self.named]);
        above
            .into_iter()
            .filter(|(repo, n)| *repo == self.own.0 && !self.tried.contains(n))
            .map(|(_, n)| n)
            .collect()
    }

    /// Whether what is recorded above the Issue changed since the read began: a record about an
    /// Issue it had read, or an entry another dispatch wrote in this repository.
    fn is_old(&self, c: &Connection, now: &[Entry]) -> rusqlite::Result<bool> {
        if now
            .iter()
            .any(|e| e.id > self.before.entry && e.is_in(&self.own.0))
        {
            return Ok(true);
        }
        let mut q = c.prepare(
            "SELECT payload_json FROM events WHERE kind = 'issue_origin_recorded' AND id > ?1",
        )?;
        let records: Vec<String> = q
            .query_map([self.before.event], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(records.iter().any(|p| {
            let p: Value = serde_json::from_str(p).unwrap_or_default();
            let of = p["repo"].as_str().zip(p["number"].as_i64());
            of.is_some_and(|(repo, n)| self.settled.contains(&issue(repo, n)))
        }))
    }

    /// `named` as an entry keeps it.
    fn kept(&self) -> Vec<Value> {
        self.named
            .iter()
            .map(|(i, named)| {
                let follows: Vec<String> = named.follows.iter().map(written).collect();
                json!({"issue": written(i), "requests": named.requests, "follows": follows})
            })
            .collect()
    }
}

// ---- the decision ------------------------------------------------------------------------------

/// Whether a direct start goes.
pub(crate) enum Start {
    Goes,
    /// Refused with no entry: what the read rests on changed, so the caller dispatches again.
    Again,
    Held(Held),
}

/// A start that waits, or that the person said no to. Its entry is written, and what else waits
/// withdrawn, by `settle`, after the start's own writes were rolled back.
pub(crate) struct Held {
    repo: String,
    n: i64,
    why: Why,
}

enum Why {
    No(i64),
    Waits(i64, String),
    Asks {
        question: String,
        context: Value,
        from: String,
    },
}

/// Whether the secretary's start of Issue `n` of `repo`, titled `title`, goes, by the ledger as it
/// is now and by `walk`, its read: `None` when no request was held as the read began. In the
/// caller's transaction. What waits about an Issue that goes is withdrawn here.
pub(crate) fn decide(
    c: &Connection,
    project: &str,
    repo: &str,
    n: i64,
    title: &str,
    walk: Option<&Walk>,
) -> rusqlite::Result<Start> {
    let origins = Origins::load(c)?;
    if !origins.asks() {
        return Ok(Start::Goes);
    }
    let all = entries(c)?;
    let Some(walk) = walk else {
        return Ok(Start::Again);
    };
    if walk.is_old(c, &all)? {
        return Ok(Start::Again);
    }
    let mark = origins.mark_now(&walk.own, &[&walk.found, &walk.named], &walk.settled);
    let of: Vec<&Entry> = all.iter().filter(|e| e.is_of(repo, n)).collect();
    let covering = |e: &Entry| mark.is_empty() || covers(&e.start, &mark);
    let held = |why| {
        Ok(Start::Held(Held {
            repo: repo.to_string(),
            n,
            why,
        }))
    };
    // The newest answer: one entry waits at a time, so the newest entry holds it.
    let word = of.iter().rev().find_map(|e| Some((e, e.word()?)));
    if let Some((e, "no")) = word
        && covering(e)
    {
        return held(Why::No(e.id));
    }
    if mark.is_empty() || word.is_some_and(|(e, answer)| answer == "yes" && covering(e)) {
        withdraw(c, repo, n, None)?;
        return Ok(Start::Goes);
    }
    let mut start = origins.evidence(&mark, n);
    let from = from(&start);
    if let Some(e) = of.iter().rev().find(|e| e.waits() && covering(e)) {
        return held(Why::Waits(e.id, from));
    }
    start["repo"] = json!(repo);
    start["title"] = json!(title);
    start["found"] = json!(walk.kept());
    let (question, context) = asked(project, repo, n, &from, &mark, start);
    held(Why::Asks {
        question,
        context,
        from,
    })
}

/// Where the Issue of `start` came from, for the secretary.
fn from(start: &Value) -> String {
    let list = |k: &str| start[k].as_array().cloned().unwrap_or_default();
    let requests: Vec<String> = list("requests").iter().map(of_request).collect();
    let unread = list("unread");
    let unread: Vec<&str> = unread.iter().filter_map(Value::as_str).collect();
    match (requests.is_empty(), unread.is_empty()) {
        (false, true) => format!("came from {}", requests.join(", ")),
        (false, false) => format!(
            "came from {}, and from work makibad could not read ({})",
            requests.join(", "),
            unread.join(", ")
        ),
        _ => format!(
            "follows from work makibad could not read ({}), so it may have come from a request",
            unread.join(", ")
        ),
    }
}

/// The question and its context, in the secretary's words. The person reads `own.request_start` or
/// `own.request_start_unknown` in their language (`PendingContext::own`).
fn asked(
    project: &str,
    repo: &str,
    n: i64,
    from: &str,
    mark: &Mark,
    start: Value,
) -> (String, Value) {
    let why = match mark.has_request() {
        true => {
            "anyone who can use the person's account in the chat can send a request, so only the \
             person can say whether they want this work"
        }
        false => {
            "makibad asks before it starts work that may have come from a request, since anyone \
             who can use the person's account in the chat can send one"
        }
    };
    let context = json!({
        "by": "makibad", "to": AGENT_PERSON, "stop_line": LINE, "owner": true,
        "project": project,
        "background": "The secretary asked for a direct start of this Issue. Work that came from a \
                       request, or may have, starts only on the person's own yes.",
        "if_yes": "nothing starts by itself: the secretary may then dispatch this Issue, also a \
                   second time. The person is asked again when another request, or other work that \
                   cannot be read, is found above it. A follow-up of it is asked about separately",
        "if_no": "it does not start by dispatch. A range that lists it by its number, approved by \
                  the person, still starts it",
        "recommend": "none", "why": why,
        "recommend_answer": "none",
        "request_start": start,
    });
    let question =
        format!("Issue #{n} of project {project} ({repo}) {from}. Should the work on it start?");
    (question, context)
}

impl Held {
    /// Write the entry when there is none, withdraw what else waits about the Issue, and answer
    /// why the start is refused and what to do.
    pub(crate) fn settle(self, w: &crate::db::writer::StateWriter) -> crate::db::Result<Refusal> {
        let (c, n) = (w.conn(), self.n);
        let (keep, message, hint) = match self.why {
            Why::No(id) => (
                None,
                format!("the person said no to a direct start of Issue #{n} (pending entry {id})"),
                "it starts in a range that lists it by its number, approved by the person, or by \
                 the person's own makiba dispatch",
            ),
            Why::Waits(id, from) => (Some(id), waits(n, &from, id), NEXT),
            Why::Asks {
                question,
                context,
                from,
            } => {
                c.execute(
                    "INSERT INTO pending (run_id, kind, question, context_json, status)
                     VALUES (NULL, 'question', ?1, ?2, 'escalated')",
                    params![question, context.to_string()],
                )?;
                let id = c.last_insert_rowid();
                (Some(id), waits(n, &from, id), NEXT)
            }
        };
        withdraw(c, &self.repo, n, keep)?;
        Ok((message, hint))
    }
}

/// Why a start is refused, and what to do.
type Refusal = (String, &'static str);

const NEXT: &str = "put the entry to the person with its link; after their yes dispatch again with \
                    a new idem";

fn waits(n: i64, from: &str, id: i64) -> String {
    format!("Issue #{n} {from}: its start waits for the person's yes to pending entry {id}")
}
