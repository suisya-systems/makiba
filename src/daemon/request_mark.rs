//! Which Issues came from a request for new work (Issue 2884), and what a range needs to take one.
//!
//! What came of a request waits for the person: a range takes such an Issue, and every follow-up of
//! one, only when it lists the Issue by its number and the person approved it on a read that showed
//! where the Issue came from. The mark is worked out from what is recorded, never stored:
//!
//! - the name an Issue was filed under and what `request_end` named (`door::requests_known`);
//! - `issue_origin_recorded`, what makibad saw in an Issue's text: its lines `Request:` and
//!   `Follow-up of`. Append-only, so no edit takes an origin away. `whole` says that a read of
//!   GitHub gave the text and who wrote it; an Issue named as an origin and never read so leaves
//!   the origin of its follow-ups unknown, which holds them like a mark. `reread` takes `whole`
//!   back until the next read: the text is not trusted any more. `edit` says that an edit is about
//!   to write the origins: `withdraws` names the record of one that GitHub then refused, the only
//!   record ever taken back.
//!
//! A request only ever holds work back here: nothing of it is read as an approval.

use crate::daemon::belt::local_refs_on_lines;
use crate::daemon::issue_authors;
use crate::db::Result;
use crate::db::writer::{StateWriter, write_event};
use crate::work_discovery::refs::cross_tokens;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// How the name of a filing for a request starts: `makiba-request-<id>-<n>`.
pub(crate) const FILING: &str = "makiba-request-";

/// An Issue: its repository (`owner/name`) in lower case, and its number.
pub(crate) type Issue = (String, i64);

pub(crate) fn issue(repo: &str, n: i64) -> Issue {
    (repo.to_ascii_lowercase(), n)
}

/// The Issue `owner/name#n`, as `shown` writes it.
pub(crate) fn issue_in(text: &str) -> Option<Issue> {
    let (repo, n) = text.rsplit_once('#')?;
    Some(issue(repo, n.parse().ok()?))
}

pub(crate) fn shown((repo, n): &Issue) -> String {
    format!("{repo}#{n}")
}

/// The request a filing's name is of: `makiba-request-<id>-<n>`.
pub(crate) fn filing_of(idem: &str) -> Option<i64> {
    let (id, n) = idem.strip_prefix(FILING)?.split_once('-')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    (digits(id) && digits(n)).then(|| id.parse().ok())?
}

// ---- the text ----------------------------------------------------------------------------------

/// The origins an Issue's text names.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct Named {
    pub(crate) requests: BTreeSet<i64>,
    pub(crate) follows: BTreeSet<Issue>,
}

impl Named {
    pub(crate) fn is_empty(&self) -> bool {
        self.requests.is_empty() && self.follows.is_empty()
    }

    /// What of these `other` does not name.
    pub(crate) fn without(&self, other: &Named) -> Named {
        Named {
            requests: &self.requests - &other.requests,
            follows: &self.follows - &other.follows,
        }
    }
}

/// The origins the body of an Issue of `repo` names: `(makiba-request-<id>)` on a line `Request:`,
/// and the Issues on its lines `Follow-up of`, as a range reads them, also of other repositories.
pub(crate) fn named(body: &str, repo: &str) -> Named {
    let mut out = Named::default();
    out.follows.extend(
        local_refs_on_lines(body, "follow-up of", repo)
            .into_iter()
            .map(|n| issue(repo, n)),
    );
    for line in body.lines().map(str::trim) {
        let low = line.to_lowercase();
        if low.starts_with("request:") {
            for part in low.split("(makiba-request-").skip(1) {
                if let Some((id, _)) = part.split_once(')')
                    && id.bytes().all(|b| b.is_ascii_digit())
                    && let Ok(id) = id.parse()
                {
                    out.requests.insert(id);
                }
            }
        } else if low.starts_with("follow-up of") {
            out.follows
                .extend(cross_tokens(line).into_iter().map(|(r, n)| issue(&r, n)));
        }
    }
    out
}

// ---- what is recorded --------------------------------------------------------------------------

/// From what an Issue's origins are recorded: a read of GitHub that gave its text whole, a text
/// that an edit takes them out of or that a read not used had seen, or an edit about to write them.
#[derive(Clone, Copy, PartialEq)]
enum By {
    Whole,
    Text,
    Edit,
}

/// What the ledger knows of where Issues came from.
#[derive(Debug, Default, Clone)]
pub(crate) struct Origins {
    /// Each request ever held, and the program that handed it over.
    sources: BTreeMap<i64, String>,
    requests: BTreeMap<Issue, BTreeSet<i64>>,
    follows: BTreeMap<Issue, BTreeSet<Issue>>,
    /// Of both, what does not rest on the record of an edit alone, which may be withdrawn.
    settled: BTreeMap<Issue, Named>,
    whole: BTreeSet<Issue>,
    /// The account recorded as makibad's own, by which its filings are opened.
    pub(crate) own: Option<i64>,
}

/// Where one Issue came from: the requests, and the origins no read has given yet.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct Mark {
    requests: BTreeSet<i64>,
    unread: BTreeSet<String>,
}

impl Mark {
    pub(crate) fn is_empty(&self) -> bool {
        self.requests.is_empty() && self.unread.is_empty()
    }

    pub(crate) fn has_request(&self) -> bool {
        !self.requests.is_empty()
    }

    fn within(&self, seen: &Mark) -> bool {
        self.requests.is_subset(&seen.requests) && self.unread.is_subset(&seen.unread)
    }

    /// The mark `Origins::evidence` wrote as `e`.
    fn of(e: &Value) -> Mark {
        let of = |k: &str| e[k].as_array().cloned().unwrap_or_default();
        Mark {
            requests: of("requests")
                .iter()
                .filter_map(|r| r["request"].as_i64())
                .collect(),
            unread: of("unread")
                .iter()
                .filter_map(|u| u.as_str().map(String::from))
                .collect(),
        }
    }
}

/// Whether `shown`, as `Origins::evidence` wrote it, holds every origin of `m` (Issue 2908).
pub(crate) fn covers(shown: &Value, m: &Mark) -> bool {
    m.within(&Mark::of(shown))
}

/// What the trusted texts of Issues named, by the Issue (Issue 2908): beside the ledger, for a
/// reader that records nothing.
pub(crate) type Texts = BTreeMap<Issue, Named>;

impl Origins {
    /// All of it, whether or not a request was ever held.
    fn all(c: &Connection) -> rusqlite::Result<Origins> {
        Origins::all_but(c, &BTreeSet::new())
    }

    /// The same without the filings `(request, owner/name, number)` of `not_filed`, in lower case.
    fn all_but(
        c: &Connection,
        not_filed: &BTreeSet<(i64, String, i64)>,
    ) -> rusqlite::Result<Origins> {
        let (sources, filed) = crate::daemon::door::requests_known(c)?;
        let mut out = Origins {
            sources,
            own: issue_authors::recorded(c)?,
            ..Origins::default()
        };
        for (id, repo, n) in filed {
            if not_filed.contains(&(id, repo.to_ascii_lowercase(), n)) {
                continue;
            }
            let requests = BTreeSet::from([id]);
            let follows = BTreeSet::new();
            out.add(issue(&repo, n), Named { requests, follows }, true);
        }
        let mut q = c.prepare(
            "SELECT id, payload_json FROM events WHERE kind = 'issue_origin_recorded' ORDER BY id",
        )?;
        let records: Vec<(i64, Value)> = q
            .query_map([], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))?
            .map(|p| p.map(|(id, p)| (id, serde_json::from_str(&p).unwrap_or_default())))
            .collect::<rusqlite::Result<_>>()?;
        let withdrawn: BTreeSet<i64> = records
            .iter()
            .filter_map(|(_, p)| p["withdraws"].as_i64())
            .collect();
        for (id, p) in &records {
            let (Some(repo), Some(n)) = (p["repo"].as_str(), p["number"].as_i64()) else {
                continue;
            };
            let edit = p["edit"] == json!(true);
            if edit && withdrawn.contains(id) {
                continue;
            }
            let own = issue(repo, n);
            let texts = |k: &str| p[k].as_array().cloned().unwrap_or_default();
            let named = Named {
                requests: texts("requests").iter().filter_map(Value::as_i64).collect(),
                follows: texts("follows")
                    .iter()
                    .filter_map(|f| issue_in(f.as_str()?))
                    .collect(),
            };
            out.add(own.clone(), named, !edit);
            if p["whole"] == json!(true) {
                out.whole.insert(own);
            } else if p["reread"] == json!(true) {
                out.whole.remove(&own);
            }
        }
        Ok(out)
    }

    /// Take in that `named` is recorded of the Issue `own`; `settled`: not by an edit's record.
    fn add(&mut self, own: Issue, named: Named, settled: bool) {
        if settled {
            let all = self.settled.entry(own.clone()).or_default();
            all.requests.extend(&named.requests);
            all.follows.extend(named.follows.iter().cloned());
        }
        self.requests
            .entry(own.clone())
            .or_default()
            .extend(named.requests);
        self.follows.entry(own).or_default().extend(named.follows);
    }

    /// What holds work back: nothing while no request was ever held.
    pub(crate) fn load(c: &Connection) -> rusqlite::Result<Origins> {
        if crate::daemon::door::any_request(c)? {
            Origins::all(c)
        } else {
            Ok(Origins::default())
        }
    }

    /// Whether a request was ever held.
    pub(crate) fn asks(&self) -> bool {
        !self.sources.is_empty()
    }

    /// Where Issue `n` of `repo` came from, through every follow-up line above it.
    pub(crate) fn mark(&self, repo: &str, n: i64) -> Mark {
        let mut out = Mark::default();
        if !self.asks() {
            return out;
        }
        let own = issue(repo, n);
        let (mut up, mut seen) = (vec![own.clone()], BTreeSet::new());
        while let Some(i) = up.pop() {
            if !seen.insert(i.clone()) {
                continue;
            }
            out.requests
                .extend(self.requests.get(&i).into_iter().flatten());
            up.extend(self.follows.get(&i).into_iter().flatten().cloned());
            if i != own && !self.whole.contains(&i) {
                out.unread.insert(shown(&i));
            }
        }
        out
    }

    /// `own` and every Issue above it, by the ledger and by `texts` together (Issue 2908).
    pub(crate) fn above(&self, own: &Issue, texts: &[&Texts]) -> BTreeSet<Issue> {
        let (mut up, mut seen) = (vec![own.clone()], BTreeSet::new());
        while let Some(i) = up.pop() {
            if !seen.insert(i.clone()) {
                continue;
            }
            up.extend(self.follows.get(&i).into_iter().flatten().cloned());
            let named = texts.iter().filter_map(|t| t.get(&i));
            up.extend(named.flat_map(|n| n.follows.iter().cloned()));
        }
        seen
    }

    /// Where `own` came from, by the ledger and by `texts` together, for a reader that settled
    /// just now what the texts of `settled` name (Issue 2908): any other Issue above is unread,
    /// also when a read had given it before. A number of no request held counts for nothing.
    pub(crate) fn mark_now(
        &self,
        own: &Issue,
        texts: &[&Texts],
        settled: &BTreeSet<Issue>,
    ) -> Mark {
        let mut out = Mark::default();
        for i in self.above(own, texts) {
            let named = texts.iter().filter_map(|t| t.get(&i));
            let requests = named.flat_map(|n| &n.requests);
            out.requests.extend(
                requests
                    .chain(self.requests.get(&i).into_iter().flatten())
                    .filter(|id| self.sources.contains_key(id)),
            );
            if i != *own && !settled.contains(&i) {
                out.unread.insert(shown(&i));
            }
        }
        out
    }

    /// The Issues of `repo` named as an origin that no read has given yet.
    pub(crate) fn unread_in(&self, repo: &str) -> BTreeSet<i64> {
        self.unread_of(repo, self.follows.values().flatten())
    }

    /// Of `named`, the Issues of `repo` that no read has given yet.
    pub(crate) fn unread_of<'a>(
        &self,
        repo: &str,
        named: impl IntoIterator<Item = &'a Issue>,
    ) -> BTreeSet<i64> {
        named
            .into_iter()
            .filter(|i| i.0.eq_ignore_ascii_case(repo) && !self.whole.contains(*i))
            .map(|i| i.1)
            .collect()
    }

    fn sources_of(&self, m: &Mark) -> Vec<Value> {
        m.requests
            .iter()
            .map(|id| json!({"request": id, "source": self.sources.get(id)}))
            .collect()
    }

    /// Why a range of `repo` leaves out Issue `n`, marked `m`.
    pub(crate) fn why(&self, m: &Mark, repo: &str, n: i64) -> String {
        let only =
            format!("only a range that lists #{n}, approved by the person after that, takes it");
        if m.requests.is_empty() {
            let repo = repo.to_ascii_lowercase();
            let unread: Vec<&str> = m
                .unread
                .iter()
                .map(|u| {
                    u.strip_prefix(&repo)
                        .filter(|n| n.starts_with('#'))
                        .unwrap_or(u)
                })
                .collect();
            return format!(
                "origin not known ({} could not be read): {only}",
                unread.join(", ")
            );
        }
        let from: Vec<String> = m
            .requests
            .iter()
            .map(|id| {
                let source = self.sources.get(id).map_or("-", String::as_str);
                format!("{id} ({source})")
            })
            .collect();
        format!("from request {}: {only}", from.join(", "))
    }

    /// What a read records of its candidate `n`, marked `m`.
    pub(crate) fn evidence(&self, m: &Mark, n: i64) -> Value {
        json!({"issue": n, "requests": self.sources_of(m), "unread": m.unread})
    }

    /// Record `named` of Issue `n` of `repo` when it adds something to what is settled. Answers the
    /// record's id.
    fn note(
        &mut self,
        w: &StateWriter,
        repo: &str,
        n: i64,
        named: &Named,
        by: By,
    ) -> Result<Option<i64>> {
        let own = issue(repo, n);
        let whole = by == By::Whole;
        let named = Named {
            requests: named
                .requests
                .iter()
                .copied()
                .filter(|id| self.sources.contains_key(id))
                .collect(),
            follows: named.follows.clone(),
        };
        let new = match self.settled.get(&own) {
            Some(settled) => named.without(settled),
            None => named.clone(),
        };
        if new.is_empty() && (!whole || self.whole.contains(&own)) {
            return Ok(None);
        }
        let follows: Vec<String> = named.follows.iter().map(shown).collect();
        let mut payload = json!({"repo": repo, "number": n, "requests": named.requests,
                                 "follows": follows, "whole": whole});
        if by == By::Edit {
            payload["edit"] = json!(true);
        }
        let id = write_event(w, "issue_origin_recorded", "makibad", None, &payload)?;
        self.add(own.clone(), named, by != By::Edit);
        if whole {
            self.whole.insert(own);
        }
        Ok(Some(id))
    }

    /// Record that Issue `n` of `repo` must be read again, when a read had given it.
    fn read_again(&mut self, w: &StateWriter, repo: &str, n: i64) -> Result<()> {
        if self.whole.remove(&issue(repo, n)) {
            write_event(
                w,
                "issue_origin_recorded",
                "makibad",
                None,
                &json!({"repo": repo, "number": n, "requests": [], "follows": [],
                        "whole": false, "reread": true}),
            )?;
        }
        Ok(())
    }

    /// Whether everything `named` holds is recorded of Issue `n` of `repo`. A request that does not
    /// exist is not: it may be handed over before the edit that names it is sent.
    pub(crate) fn knows(&self, repo: &str, n: i64, named: &Named) -> bool {
        let own = issue(repo, n);
        let requests = self.requests.get(&own);
        let follows = self.follows.get(&own);
        named
            .requests
            .iter()
            .all(|id| requests.is_some_and(|a| a.contains(id)))
            && named
                .follows
                .iter()
                .all(|f| follows.is_some_and(|a| a.contains(f)))
    }
}

/// The Issues made from each request: filed for it, named at its end, or with its line `Request:`.
/// A follow-up of one of them is not one, and neither is what a filing of `not_filed` alone says.
pub(crate) fn made_from(
    c: &Connection,
    not_filed: &BTreeSet<(i64, String, i64)>,
) -> rusqlite::Result<BTreeMap<i64, BTreeSet<Issue>>> {
    let mut out: BTreeMap<i64, BTreeSet<Issue>> = BTreeMap::new();
    for (issue, requests) in Origins::all_but(c, not_filed)?.requests {
        for id in requests {
            out.entry(id).or_default().insert(issue.clone());
        }
    }
    Ok(out)
}

/// What is recorded, also while no request was ever held: for a writer of origins.
pub(crate) fn recorded(c: &Connection) -> rusqlite::Result<Origins> {
    Origins::all(c)
}

/// Before an edit of Issue `n` of `repo` is sent: record the origins it takes out and those it
/// adds. So nothing recorded after it can be missing, whatever becomes of the edit. Answers the
/// record of those it adds, for `withdraw`.
pub(crate) fn before_edit(
    w: &StateWriter,
    repo: &str,
    n: i64,
    taken: &Named,
    added: &Named,
) -> Result<Option<i64>> {
    if taken.is_empty() && added.is_empty() {
        return Ok(None);
    }
    w.transaction(|w| {
        let mut known = Origins::all(w.conn())?;
        known.note(w, repo, n, taken, By::Text)?;
        known.note(w, repo, n, added, By::Edit)
    })
}

/// GitHub refused the edit of Issue `n` of `repo` whose origins record `id` holds: that record
/// alone counts no more. What a read saw meanwhile has a record of its own.
pub(crate) fn withdraw(w: &StateWriter, repo: &str, n: i64, id: i64) -> Result<()> {
    write_event(
        w,
        "issue_origin_recorded",
        "makibad",
        None,
        &json!({"repo": repo, "number": n, "requests": [], "follows": [], "whole": false,
                "withdraws": id}),
    )?;
    Ok(())
}

/// Record the origins the trusted texts name that a read of `repo` had seen before it failed, or
/// before its range ended (Issue 2919). Nothing counts as read by it, and nothing must be read
/// again. In the caller's transaction.
pub(crate) fn names_seen<'a>(
    w: &StateWriter,
    repo: &str,
    read: impl Iterator<Item = (i64, &'a Value)>,
) -> Result<()> {
    let mut known = Origins::all(w.conn())?;
    for (n, i) in read {
        if let Some(body) = issue_authors::body(i) {
            known.note(w, repo, n, &named(&body, repo), By::Text)?;
        }
    }
    Ok(())
}

/// Record the origins a complete read of `repo` brought: of each Issue whose text is trusted, and
/// that a stranger's names none (`issue_authors::NO_FILING_KEY`). Any other text gives no origin:
/// it is in doubt and does not count as read, and an Issue read before must then be read again. In
/// the caller's transaction. Answers what holds work back from then on.
pub(crate) fn see<'a>(
    w: &StateWriter,
    repo: &str,
    read: impl Iterator<Item = (i64, &'a Value)>,
) -> Result<Origins> {
    let mut known = Origins::all(w.conn())?;
    let texts: Vec<(i64, Named, bool)> = read
        .map(|(n, i)| {
            let trusted = issue_authors::is_trusted(i);
            let clear = trusted || i[issue_authors::NO_FILING_KEY] == json!(true);
            let of = if trusted {
                named(i["body"].as_str().unwrap_or(""), repo)
            } else {
                Named::default()
            };
            (n, of, clear)
        })
        .collect();
    let origins: BTreeSet<Issue> = texts
        .iter()
        .flat_map(|(_, of, _)| of.follows.iter().cloned())
        .chain(known.follows.values().flatten().cloned())
        .collect();
    for (n, of, clear) in &texts {
        if !clear {
            known.read_again(w, repo, *n)?;
        } else if !of.is_empty() || origins.contains(&issue(repo, *n)) {
            known.note(w, repo, *n, of, By::Whole)?;
        }
    }
    Ok(if known.asks() {
        known
    } else {
        Origins::default()
    })
}

// ---- what a range needs ------------------------------------------------------------------------

/// What read `id` recorded of where its candidates came from; `None` for a read made before
/// makibad recorded it.
fn seen_by(c: &Connection, id: i64) -> rusqlite::Result<Option<BTreeMap<i64, Mark>>> {
    let all: Option<String> = c
        .query_row(
            "SELECT json_extract(payload_json, '$.from_requests') FROM events
             WHERE id = ?1 AND kind = 'range_read'",
            [id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let Some(Value::Array(all)) = all.and_then(|a| serde_json::from_str(&a).ok()) else {
        return Ok(None);
    };
    Ok(Some(
        all.iter()
            .filter_map(|e| Some((e["issue"].as_i64()?, Mark::of(e))))
            .collect(),
    ))
}

/// For each candidate of range `range` that came from a request, or whose origin is not known: what
/// its read recorded of it, `{issue, requests, unread}`.
pub(crate) fn shown_of(c: &Connection, range: i64) -> rusqlite::Result<BTreeMap<i64, Value>> {
    let all: Option<String> = c
        .query_row(
            "SELECT json_extract(payload_json, '$.from_requests') FROM events
             WHERE id = (SELECT max(read_id) FROM range_candidates WHERE range_id = ?1)
               AND kind = 'range_read'",
            [range],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let all: Vec<Value> = all
        .and_then(|a| serde_json::from_str(&a).ok())
        .unwrap_or_default();
    Ok(all
        .into_iter()
        .filter_map(|e| Some((e["issue"].as_i64()?, e)))
        .collect())
}

/// What a range may take of marked Issues.
pub(crate) struct Terms {
    listed: BTreeSet<i64>,
    /// Not approved yet: what it lists is shown for the approval.
    proposed: bool,
    /// What the read the person approved showed.
    approved: BTreeMap<i64, Mark>,
}

impl Terms {
    pub(crate) fn of(c: &Connection, range: i64) -> rusqlite::Result<Terms> {
        // The person's own approval, not the operator's; a lane the setting starts names no read.
        let (issues, status, read): (String, String, Option<i64>) = c
            .query_row(
                "SELECT issues_json, status, CASE WHEN approved_by = ?2 THEN approved_read_id END
                 FROM ranges WHERE id = ?1",
                params![range, crate::spec::AGENT_PERSON],
                |r| r.try_into(),
            )
            .optional()?
            .unwrap_or_default();
        let approved = match read {
            Some(read) => seen_by(c, read)?.unwrap_or_default(),
            None => BTreeMap::new(),
        };
        Ok(Terms {
            listed: serde_json::from_str(&issues).unwrap_or_default(),
            proposed: status == "proposed",
            approved,
        })
    }

    /// Whether the range may take Issue `n`, marked `m`.
    pub(crate) fn take(&self, n: i64, m: &Mark) -> bool {
        m.is_empty()
            || (self.listed.contains(&n)
                && (self.proposed || self.approved.get(&n).is_some_and(|seen| m.within(seen))))
    }
}

/// The candidates of range `range` that wait for another read or approval, by the ledger as it is:
/// `None` while no request was ever held.
pub(crate) struct Hold {
    origins: Origins,
    terms: Terms,
    repo: String,
    /// The read the candidates are of did not look where they came from.
    unseen: bool,
}

impl Hold {
    pub(crate) fn of(
        c: &Connection,
        range: i64,
        read: Option<i64>,
        repo: Option<&str>,
    ) -> rusqlite::Result<Option<Hold>> {
        let origins = Origins::load(c)?;
        if !origins.asks() {
            return Ok(None);
        }
        let seen = match read {
            Some(read) => seen_by(c, read)?.is_some(),
            None => false,
        };
        Ok(Some(Hold {
            origins,
            terms: Terms::of(c, range)?,
            repo: repo.unwrap_or_default().to_string(),
            unseen: !seen || repo.is_none(),
        }))
    }

    pub(crate) fn holds(&self, n: i64) -> bool {
        self.unseen || !self.terms.take(n, &self.origins.mark(&self.repo, n))
    }
}

/// The first candidate of draft `range` whose text its read `read` had and whose origin, as
/// `origins` know it now, that read does not show.
pub(crate) fn outdated(
    c: &Connection,
    origins: &Origins,
    range: i64,
    read: i64,
    repo: &str,
) -> rusqlite::Result<Option<i64>> {
    if !origins.asks() {
        return Ok(None);
    }
    let had: BTreeSet<i64> = c
        .prepare(
            "SELECT issue FROM range_candidates WHERE range_id = ?1 AND read_id = ?2
               AND title <> '' AND coalesce(left_out_why, '') NOT IN
                 ('closed', 'unreadable', 'unreadable (open, but not in the list of open Issues)')",
        )?
        .query_map(params![range, read], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let seen = seen_by(c, read)?;
    Ok(had.into_iter().find(|n| {
        let mark = origins.mark(repo, *n);
        match &seen {
            None => true,
            Some(seen) => !mark.is_empty() && !seen.get(n).is_some_and(|shown| mark.within(shown)),
        }
    }))
}
