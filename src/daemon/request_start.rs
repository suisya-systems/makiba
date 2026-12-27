//! A direct start (`dispatch`) of work that came from a request for new work waits for the
//! person's yes (Issue 2908), as a range's does (`request_mark`, Issue 2884).
//!
//! While a request is held, a `dispatch` that names an Issue also reads the Issues above it. A
//! request above it, or an origin that could not be read now, holds the start: makibad writes one
//! question about this Issue for the person, and refuses. What a dispatch found stays in its entry
//! (`found`), where every later direct start in the repository takes it in. When an entry already
//! there decides a start, that entry takes in what the start newly found (`found_later`), beside
//! the question the person was shown. Nothing is written into the records of `request_mark`, so no
//! dispatch changes what a range may start.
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
use std::collections::BTreeMap;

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
    /// What later starts found that this entry decided.
    later: Vec<Value>,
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
            .chain(&self.later)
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

    /// This entry with `new`, what a start that it decides found, beside what it keeps.
    fn learns(&self, new: Vec<Value>) -> Learned {
        let later = (!new.is_empty()).then(|| [self.later.clone(), new].concat());
        Learned { id: self.id, later }
    }
}

/// What entry `id` keeps beside its question from now on; `None` when nothing is new.
struct Learned {
    id: i64,
    later: Option<Vec<Value>>,
}

impl Learned {
    fn write(&self, c: &Connection) -> rusqlite::Result<()> {
        if let Some(later) = &self.later {
            c.execute(
                "UPDATE pending SET context_json = json_set(context_json, '$.found_later', json(?2))
                 WHERE id = ?1",
                params![self.id, json!(later).to_string()],
            )?;
        }
        Ok(())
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
            later: context
                .found_later()
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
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

    /// The account recorded as makibad's own.
    pub(crate) fn account(&self) -> Option<i64> {
        self.origins.own
    }
}

/// What one dispatch knows of one Issue of its repository.
enum Read {
    /// Not asked for: the time was over first.
    Late,
    /// Asked for, but its text or who wrote it did not come, or whose it is is in doubt.
    Asked,
    /// Its text came, and whose it is is clear: the origins it names, none of a stranger's.
    Settled(Named),
}

/// What one dispatch reads of its Issue and those above it: one state for each, from which every
/// rule is read. What is not `Settled` is an origin not known, what is not in it is still to be
/// asked for, and what was not `Late` rests on the ledger as it was.
pub(crate) struct Walk {
    before: Before,
    own: Issue,
    /// Found by earlier direct starts in this repository.
    found: Texts,
    read: BTreeMap<i64, Read>,
}

impl Walk {
    pub(crate) fn new(before: Before, repo: &str, n: i64) -> Walk {
        Walk {
            own: issue(repo, n),
            found: found_in(&before.entries, repo),
            read: BTreeMap::new(),
            before,
        }
    }

    /// The time was over before Issue `n` was asked for.
    pub(crate) fn late(&mut self, n: i64) {
        self.read.insert(n, Read::Late);
    }

    /// Issue `n` was asked for. `came`: its body, and whose it is as far as GitHub said, taken as a
    /// range's read takes it (`belt::read`).
    pub(crate) fn asked(&mut self, n: i64, came: Option<(Text, &str)>) {
        let read = match came {
            Some((Text::Trusted, body)) => Read::Settled(named(body, &self.own.0)),
            Some((Text::Stranger, _)) => Read::Settled(Named::default()),
            Some((Text::Touched | Text::Unknown, _)) | None => Read::Asked,
        };
        self.read.insert(n, read);
    }

    pub(crate) fn is_settled(&self, n: i64) -> bool {
        matches!(self.read.get(&n), Some(Read::Settled(_)))
    }

    /// What each settled Issue names.
    fn settled(&self) -> Texts {
        self.read
            .iter()
            .filter_map(|(n, read)| match read {
                Read::Settled(named) => Some((issue(&self.own.0, *n), named.clone())),
                Read::Late | Read::Asked => None,
            })
            .collect()
    }

    /// The Issues of this repository, the own one and those above, that have no state yet.
    pub(crate) fn next(&self) -> Vec<i64> {
        let above = self
            .before
            .origins
            .above(&self.own, &[&self.found, &self.settled()]);
        above
            .into_iter()
            .filter(|(repo, n)| *repo == self.own.0 && !self.read.contains_key(n))
            .map(|(_, n)| n)
            .collect()
    }

    /// Where the Issue came from, by the ledger `now` and this read together.
    fn mark(&self, now: &Origins) -> Mark {
        let settled = self.settled();
        let known = settled.keys().cloned().collect();
        now.mark_now(&self.own, &[&self.found, &settled], &known)
    }

    /// Whether what is recorded above the Issue changed since the read began: a record about an
    /// Issue it asked for, or an entry another dispatch wrote or added to in this repository.
    fn is_old(&self, c: &Connection, now: &[Entry]) -> rusqlite::Result<bool> {
        let repo = &self.own.0;
        if now
            .iter()
            .any(|e| e.id > self.before.entry && e.is_in(repo))
            || found_in(now, repo) != self.found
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
            of.is_some_and(|(repo, n)| {
                repo.eq_ignore_ascii_case(&self.own.0)
                    && matches!(self.read.get(&n), Some(Read::Asked | Read::Settled(_)))
            })
        }))
    }

    /// What this read found, as a new entry keeps it.
    fn kept(&self) -> Vec<Value> {
        Walk::written(&self.settled())
    }

    /// What of it no entry of this repository keeps yet, as one already there takes it in.
    fn new_found(&self) -> Vec<Value> {
        let mut new = self.settled();
        for (i, named) in &mut new {
            if let Some(known) = self.found.get(i) {
                *named = named.without(known);
            }
        }
        Walk::written(&new)
    }

    fn written(texts: &Texts) -> Vec<Value> {
        texts
            .iter()
            .filter(|(_, named)| !named.is_empty())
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

/// A start that waits, or that the person said no to. Its entry is written or added to, and what
/// else waits withdrawn, by `settle`, after the start's own writes were rolled back.
pub(crate) struct Held {
    repo: String,
    n: i64,
    why: Why,
}

enum Why {
    No(Learned),
    Waits(Learned, String),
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
    let mark = walk.mark(&origins);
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
        return held(Why::No(e.learns(walk.new_found())));
    }
    let yes = word.filter(|(e, answer)| *answer == "yes" && covering(e));
    if mark.is_empty() || yes.is_some() {
        if let Some((e, _)) = yes {
            e.learns(walk.new_found()).write(c)?;
        }
        withdraw(c, repo, n, None)?;
        return Ok(Start::Goes);
    }
    let mut start = origins.evidence(&mark, n);
    let from = from(&start);
    if let Some(e) = of.iter().rev().find(|e| e.waits() && covering(e)) {
        return held(Why::Waits(e.learns(walk.new_found()), from));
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
    /// Write the entry when there is none, else what the one there learned; withdraw what else
    /// waits about the Issue, and answer why the start is refused and what to do.
    pub(crate) fn settle(self, w: &crate::db::writer::StateWriter) -> crate::db::Result<Refusal> {
        let (c, n) = (w.conn(), self.n);
        let (keep, message, hint) = match self.why {
            Why::No(e) => {
                e.write(c)?;
                let id = e.id;
                (
                    None,
                    format!(
                        "the person said no to a direct start of Issue #{n} (pending entry {id})"
                    ),
                    "it starts in a range that lists it by its number, approved by the person, or \
                     by the person's own makiba dispatch",
                )
            }
            Why::Waits(e, from) => {
                e.write(c)?;
                (Some(e.id), waits(n, &from, e.id), NEXT)
            }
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
