//! Whose text a worker's brief may carry (Issue 2884). The one place that asks GitHub who wrote an
//! Issue, its comments and their edits, and judges the answer.
//!
//! An account is known by its numeric id, for a GraphQL actor of type `User` only. A text is
//! trusted when its author and every account that edited it (or renamed the Issue) are in the
//! project's list: the setting `issue_authors`, or while it was never set the one account first
//! recorded as makibad's own (`github_account_recorded`). Of two requests that ask for it at once,
//! the first to record decides, and a verdict by the other's account is not used. What is missing,
//! deleted, of another form or not known to be whole is not trusted.
//!
//! The callers read a text first and its authors after, so that every edit in the text is in the
//! later answer: GitHub removes an edit from a history only past 100 of them, and a history that
//! long is not trusted.

use super::gh::{GH_TIMEOUT, GhError, run_gh_for};
use crate::db::Result;
use crate::db::writer::{StateWriter, write_event};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

pub(crate) use super::settings::ISSUE_AUTHORS_KEY as KEY;

/// The numeric ids of accounts.
pub(crate) type Ids = BTreeSet<i64>;

/// The key `judge` adds to an Issue: whether its text is trusted. It is makiba's, not GitHub's.
pub(crate) const TRUSTED_KEY: &str = "makibaAuthorTrusted";
/// The key `judge` moves the body of an Issue not trusted to: read only to tell which Issues a
/// range names, never shown, stored or followed.
const HELD_KEY: &str = "makibaHeldBody";
/// The key a read adds to an Issue that an account neither trusted nor makibad's own opened
/// (`Text::Stranger`): it is no filing of makibad's.
pub(crate) const NO_FILING_KEY: &str = "makibaNoFiling";
/// The key of the stub that stands for a comment left out.
pub(crate) const LEFT_OUT_KEY: &str = "left_out";

/// How the error of a read starts that could not ask who wrote its texts.
pub(crate) const UNREAD: &str = "the authors could not be read";
/// Why a read is not used whose accounts are no longer the project's.
pub(crate) const CHANGED: &str = "the accounts the project takes Issues from changed meanwhile";
/// Why a range leaves out an Issue whose text is not trusted.
pub(crate) const WHY: &str = "author (not one the project takes Issues from)";

/// The most Issues of one query, and the most entries GitHub answers of one list.
const ISSUES_A_QUERY: usize = 25;
const ENTRIES: usize = 100;

const WHO: &str = "{__typename ... on User{databaseId}}";

// ---- the list ----------------------------------------------------------------------------------

/// The value of the setting: whole positive ids joined by commas, at least one, each once.
pub(crate) fn value(text: &str) -> std::result::Result<Ids, String> {
    let ids: Option<Ids> = text
        .split(',')
        .map(|p| {
            let p = p.trim();
            p.parse::<i64>()
                .ok()
                .filter(|n| *n > 0 && p.chars().all(|c| c.is_ascii_digit()))
        })
        .collect();
    ids.ok_or_else(|| {
        format!("{KEY} is a comma list of numeric GitHub account ids, at least one, not {text:?}")
    })
}

pub(crate) fn shown(ids: &Ids) -> String {
    ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}

/// The account first recorded as makibad's own.
pub(crate) fn recorded(c: &Connection) -> rusqlite::Result<Option<i64>> {
    c.query_row(
        "SELECT json_extract(payload_json, '$.id') FROM events
         WHERE kind = 'github_account_recorded' ORDER BY id LIMIT 1",
        [],
        |r| r.get(0),
    )
    .optional()
}

/// The accounts project `slug` takes text from: its setting, else the recorded account; `None`
/// when there is neither. A stored value that cannot be read trusts nobody.
pub(crate) fn in_force(c: &Connection, slug: &str) -> rusqlite::Result<Option<Ids>> {
    Ok(match super::language::get(c, slug, KEY)? {
        Some(v) => Some(value(&v).unwrap_or_default()),
        None => recorded(c)?.map(|id| Ids::from([id])),
    })
}

/// Record `id` as the account makibad is signed in with, unless one is recorded, and tell the
/// secretary. In a transaction of its own when none is open, so that it stands whatever comes of
/// the dispatch or the read that asked.
pub(crate) fn record_account(w: &StateWriter, id: i64) -> Result<()> {
    w.transaction(|w| {
        if recorded(w.conn())?.is_some() {
            return Ok(());
        }
        write_event(
            w,
            "github_account_recorded",
            "makibad",
            None,
            &json!({"id": id}),
        )?;
        super::door::notice_untasked(
            w,
            crate::spec::AGENT_SECRETARY,
            &format!(
                "makibad recorded the GitHub account it is signed in with: id {id}. A project that sets no {KEY} takes Issues and comments from this account only. Tell the person the id: when it is not theirs, they set the list with makiba config set {KEY} <ids> --project <slug>."
            ),
        )?;
        Ok(())
    })
}

// ---- old reads ---------------------------------------------------------------------------------

/// The events `e` a read of range `?1` must have begun after: the one that holds back the reads
/// made before authors were read, and a set of its project's list.
pub(crate) const HOLDS: &str = "(e.kind = 'issue_authors_held'
    OR (e.kind = 'config_set' AND json_extract(e.payload_json, '$.key') = 'issue_authors'
        AND json_extract(e.payload_json, '$.project') =
            (SELECT hp.slug FROM ranges hg JOIN projects hp ON hp.id = hg.project_id
             WHERE hg.id = ?1)))";

/// At a start, before anything can be dispatched: when a complete read is there whose authors were
/// not read (an older makibad's), hold back every read made so far, and tell the secretary. In the
/// caller's transaction.
pub(crate) fn hold_old_reads(w: &StateWriter) -> Result<()> {
    let old: bool = w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM events r WHERE r.kind = 'range_read'
           AND json_extract(r.payload_json, '$.complete') = 1
           AND json_extract(r.payload_json, '$.authors') IS NOT 1
           AND r.id > (SELECT coalesce(max(h.id), 0) FROM events h
                       WHERE h.kind = 'issue_authors_held'))",
        [],
        |r| r.get(0),
    )?;
    if !old {
        return Ok(());
    }
    write_event(w, "issue_authors_held", "makibad", None, &json!({}))?;
    let ranges: bool = w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM ranges WHERE status IN ('proposed', 'active', 'paused'))",
        [],
        |r| r.get(0),
    )?;
    if ranges {
        super::door::notice_untasked(
            w,
            crate::spec::AGENT_SECRETARY,
            "makibad now reads who wrote each Issue and comment. Nothing starts from a range until makibad has read it again, which it does by itself; no one has to do anything.",
        )?;
    }
    Ok(())
}

/// Whether the read `read`, which an approval of range `id` names, began before the newest set of
/// its project's list: the list may let in an Issue the person was shown as left out.
pub(crate) fn set_since(c: &Connection, id: i64, read: i64) -> rusqlite::Result<bool> {
    c.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM events e WHERE e.kind = 'config_set' AND {HOLDS}
               AND e.id > (SELECT coalesce(max(json_extract(r.payload_json, '$.through')), 0)
                           FROM events r WHERE r.id = ?2 AND r.kind = 'range_read'))"
        ),
        [id, read],
        |r| r.get(0),
    )
}

/// Tell the secretary that a read of range `id` failed (`error`, not yet recorded) because the
/// authors could not be read, unless the range's newest read failed so too.
pub(crate) fn tell_unread(w: &StateWriter, id: i64, slug: &str, error: &str) -> Result<()> {
    if !error.starts_with(UNREAD) {
        return Ok(());
    }
    let before: Option<String> = w
        .conn()
        .query_row(
            "SELECT json_extract(payload_json, '$.error') FROM events WHERE kind = 'range_read'
               AND json_extract(payload_json, '$.range_id') = ?1 ORDER BY id DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    if before.is_some_and(|e| e.starts_with(UNREAD)) {
        return Ok(());
    }
    super::door::notice_untasked(
        w,
        crate::spec::AGENT_SECRETARY,
        &format!(
            "Range {id} of {slug} starts nothing: who wrote its Issues could not be read from GitHub ({error}). makibad tries again by itself; this is told once until a read succeeds."
        ),
    )?;
    Ok(())
}

// ---- the questions to GitHub -------------------------------------------------------------------

/// What GitHub answered of who wrote some Issues: each Issue by its number, each edited comment
/// by its id. One GitHub gave no answer of is not there.
#[derive(Default)]
pub(crate) struct Answer {
    issues: BTreeMap<i64, Value>,
    comments: BTreeMap<String, Value>,
}

/// How a call failed: with `gone`, GitHub said that something asked for is not there, which fails
/// the whole query.
struct Failed {
    why: String,
    gone: bool,
}

fn ask(
    gh: &str,
    args: &[&str],
    cancel: &AtomicBool,
    deadline: Option<Instant>,
) -> std::result::Result<Value, Failed> {
    let failed = |why: String| Failed { why, gone: false };
    let left = match deadline {
        None => GH_TIMEOUT,
        Some(d) => d.saturating_duration_since(Instant::now()).min(GH_TIMEOUT),
    };
    if left == Duration::ZERO {
        return Err(failed("gh timed out".into()));
    }
    let text = run_gh_for(gh, args, cancel, left).map_err(|e| match e {
        GhError::Missing => failed(format!("{gh} not found")),
        GhError::Cancelled => failed("cancelled".into()),
        GhError::Failed(f) => Failed {
            // The repository itself not there is a failed read, not an Issue that is gone.
            gone: f.stderr.contains("Could not resolve to a")
                && !f.stderr.contains("Could not resolve to a Repository"),
            why: f.message,
        },
    })?;
    serde_json::from_str(&text).map_err(|_| failed("gh api wrote no JSON".into()))
}

/// The id of the account `gh` is signed in with. Only a person's account (`User`) is one.
pub(crate) fn account(
    gh: &str,
    cancel: &AtomicBool,
    deadline: Option<Instant>,
) -> std::result::Result<i64, String> {
    let v = ask(
        gh,
        &["api", "--hostname", "github.com", "user"],
        cancel,
        deadline,
    )
    .map_err(|e| format!("{UNREAD}: the GitHub account of gh: {}", e.why))?;
    v["id"]
        .as_i64()
        .filter(|id| *id > 0 && v["type"].as_str() == Some("User"))
        .ok_or_else(|| format!("{UNREAD}: gh is not signed in as a user's GitHub account"))
}

/// The fields of a history: whether it came whole, and who made each entry.
fn history(list: &str, node: &str) -> String {
    format!("{list}{{totalCount pageInfo{{hasNextPage}} nodes{{{node}}}}}")
}

fn edits() -> String {
    history("userContentEdits(first:100)", &format!("editor{WHO}"))
}

/// Who wrote each of `numbers` of `repo`, its title, its comments and their edits.
pub(crate) fn read(
    gh: &str,
    repo: &str,
    numbers: &[i64],
    cancel: &AtomicBool,
    deadline: Option<Instant>,
) -> std::result::Result<Answer, String> {
    let mut out = Answer::default();
    read_into(gh, repo, numbers, cancel, deadline, &mut out)?;
    Ok(out)
}

/// `read` into `out`: after a failure `out` holds what was answered before it.
pub(crate) fn read_into(
    gh: &str,
    repo: &str,
    numbers: &[i64],
    cancel: &AtomicBool,
    deadline: Option<Instant>,
    out: &mut Answer,
) -> std::result::Result<(), String> {
    let said = |e: Failed| format!("{UNREAD}: {}", e.why);
    for some in numbers.chunks(ISSUES_A_QUERY) {
        match read_issues(gh, repo, some, cancel, deadline, out) {
            Ok(()) => {}
            // One that is not there fails them all: each is asked by itself.
            Err(e) if e.gone => {
                for n in some {
                    match read_issues(gh, repo, &[*n], cancel, deadline, out) {
                        Err(e) if !e.gone => return Err(said(e)),
                        _ => {}
                    }
                }
            }
            Err(e) => return Err(said(e)),
        }
    }
    let edited: Vec<String> = out
        .issues
        .values()
        .flat_map(|i| i["comments"]["nodes"].as_array().into_iter().flatten())
        .filter(|c| c["lastEditedAt"].is_string())
        .filter_map(|c| c["id"].as_str().map(String::from))
        .collect();
    for some in edited.chunks(ENTRIES) {
        match read_comments(gh, some, cancel, deadline, out) {
            Ok(()) => {}
            Err(e) if e.gone => {
                for id in some {
                    let one = std::slice::from_ref(id);
                    match read_comments(gh, one, cancel, deadline, out) {
                        Err(e) if !e.gone => return Err(said(e)),
                        _ => {}
                    }
                }
            }
            Err(e) => return Err(said(e)),
        }
    }
    Ok(())
}

fn read_issues(
    gh: &str,
    repo: &str,
    numbers: &[i64],
    cancel: &AtomicBool,
    deadline: Option<Instant>,
    out: &mut Answer,
) -> std::result::Result<(), Failed> {
    let (owner, name) = repo.split_once('/').unwrap_or((repo, ""));
    let vars: String = (0..numbers.len()).map(|i| format!(",$n{i}:Int!")).collect();
    let renames = history(
        "timelineItems(first:100,itemTypes:[RENAMED_TITLE_EVENT])",
        &format!("... on RenamedTitleEvent{{actor{WHO}}}"),
    );
    let fields = format!(
        "... on Issue{{number author{WHO} lastEditedAt {} {renames} comments(first:100){{nodes{{id author{WHO} lastEditedAt}}}}}}",
        edits()
    );
    let asked: Vec<String> = (0..numbers.len())
        .map(|i| format!("i{i}:issueOrPullRequest(number:$n{i}){{{fields}}}"))
        .collect();
    let query = format!(
        "query=query($owner:String!,$name:String!{vars}){{repository(owner:$owner,name:$name){{{}}}}}",
        asked.join(" ")
    );
    let (owner, name) = (format!("owner={owner}"), format!("name={name}"));
    let numbered: Vec<String> = numbers
        .iter()
        .enumerate()
        .map(|(i, n)| format!("n{i}={n}"))
        .collect();
    let mut args = vec![
        "api",
        "graphql",
        "--hostname",
        "github.com",
        "-f",
        &query,
        "-f",
        &owner,
        "-f",
        &name,
    ];
    for n in &numbered {
        args.extend(["-F", n]);
    }
    let v = ask(gh, &args, cancel, deadline)?;
    let Some(found) = v["data"]["repository"].as_object() else {
        return Err(Failed {
            why: "GitHub answered of no repository".into(),
            gone: false,
        });
    };
    for (i, n) in numbers.iter().enumerate() {
        if let Some(a) = found.get(&format!("i{i}"))
            && a["number"].as_i64() == Some(*n)
        {
            out.issues.insert(*n, a.clone());
        }
    }
    Ok(())
}

fn read_comments(
    gh: &str,
    ids: &[String],
    cancel: &AtomicBool,
    deadline: Option<Instant>,
    out: &mut Answer,
) -> std::result::Result<(), Failed> {
    let query = format!(
        "query=query($ids:[ID!]!){{nodes(ids:$ids){{... on IssueComment{{id lastEditedAt {}}}}}}}",
        edits()
    );
    let ids: Vec<String> = ids.iter().map(|id| format!("ids[]={id}")).collect();
    let mut args = vec!["api", "graphql", "--hostname", "github.com", "-f", &query];
    for id in &ids {
        args.extend(["-f", id]);
    }
    let v = ask(gh, &args, cancel, deadline)?;
    let Some(nodes) = v["data"]["nodes"].as_array() else {
        return Err(Failed {
            why: "GitHub answered of no comments".into(),
            gone: false,
        });
    };
    for n in nodes {
        if let Some(id) = n["id"].as_str() {
            out.comments.insert(id.to_string(), n.clone());
        }
    }
    Ok(())
}

// ---- the judgement -----------------------------------------------------------------------------

fn by(actor: &Value, trusted: &Ids) -> bool {
    actor["__typename"].as_str() == Some("User")
        && actor["databaseId"]
            .as_i64()
            .is_some_and(|id| trusted.contains(&id))
}

/// Whether the history `h` came whole, shorter than GitHub's limit, and each entry's `who` is
/// trusted.
fn whole(h: &Value, who: &str, trusted: &Ids) -> bool {
    let Some(entries) = h["nodes"].as_array() else {
        return false;
    };
    h["pageInfo"]["hasNextPage"].as_bool() == Some(false)
        && h["totalCount"].as_u64() == Some(entries.len() as u64)
        && entries.len() < ENTRIES
        && entries.iter().all(|e| by(&e[who], trusted))
}

/// Whether the edits of `v`, an Issue or a comment asked with its edits, are known and trusted.
fn edits_trusted(v: &Value, trusted: &Ids) -> bool {
    let history = &v["userContentEdits"];
    match v.get("lastEditedAt") {
        Some(Value::Null) => whole(history, "editor", trusted),
        Some(Value::String(_)) => {
            whole(history, "editor", trusted)
                && history["nodes"].as_array().is_some_and(|n| !n.is_empty())
        }
        _ => false,
    }
}

/// Whose the title and the body of an Issue are, as far as GitHub answered.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Text {
    Trusted,
    /// Opened by an account neither trusted nor makibad's own.
    Stranger,
    /// Opened by one of these, and not trusted: another account edited or renamed it, or its
    /// history does not come whole.
    Touched,
    /// GitHub did not say who opened it, or gave no history.
    Unknown,
}

impl Answer {
    /// Whose the text of Issue `n` is; `own`: makibad's own account.
    pub(crate) fn text(&self, n: i64, trusted: &Ids, own: Option<i64>) -> Text {
        if self.issue(n, trusted) {
            return Text::Trusted;
        }
        let Some(i) = self.issues.get(&n) else {
            return Text::Unknown;
        };
        let author = &i["author"];
        match (author["__typename"].as_str(), author["databaseId"].as_i64()) {
            // makibad signs in as a user only (`account`).
            (Some("Bot"), _) => return Text::Stranger,
            (Some("User"), Some(id)) if trusted.contains(&id) || own == Some(id) => {}
            // With no account recorded, it may be makibad's own.
            (Some("User"), Some(_)) if own.is_some() => return Text::Stranger,
            _ => return Text::Unknown,
        }
        let histories = [&i["userContentEdits"], &i["timelineItems"]];
        if histories.iter().all(|h| h["nodes"].is_array()) && i.get("lastEditedAt").is_some() {
            Text::Touched
        } else {
            Text::Unknown
        }
    }

    /// Whether the title and the body of Issue `n` are trusted.
    pub(crate) fn issue(&self, n: i64, trusted: &Ids) -> bool {
        self.issues.get(&n).is_some_and(|i| {
            by(&i["author"], trusted)
                && edits_trusted(i, trusted)
                && whole(&i["timelineItems"], "actor", trusted)
        })
    }

    /// Whether the comment `id` of Issue `n` is trusted.
    fn comment(&self, n: i64, id: Option<&str>, trusted: &Ids) -> bool {
        let of = |id: &str| {
            self.issues.get(&n)?["comments"]["nodes"]
                .as_array()?
                .iter()
                .find(|c| c["id"].as_str() == Some(id))
        };
        let Some((id, c)) = id.and_then(|id| Some((id, of(id)?))) else {
            return false;
        };
        by(&c["author"], trusted)
            && match c.get("lastEditedAt") {
                Some(Value::Null) => true,
                // Edited, by the first answer: a second that knows of no edit, or of none as late,
                // does not hold that one. GitHub writes every time in one form, in UTC.
                Some(Value::String(first)) => self.comments.get(id).is_some_and(|e| {
                    e["lastEditedAt"].as_str().is_some_and(|at| at >= first)
                        && edits_trusted(e, trusted)
                }),
                _ => false,
            }
    }
}

/// Mark the Issue `i`, number `n`, as `gh` read it: trusted or not, and each comment that is not
/// replaced by a stub in its place. The title and the body of one not trusted are taken out of
/// where every reader looks (`HELD_KEY`).
pub(crate) fn judge(i: &mut Value, n: i64, answer: &Answer, trusted: &Ids) {
    let ok = answer.issue(n, trusted);
    if let Some(comments) = i.get_mut("comments").and_then(Value::as_array_mut) {
        for c in comments {
            if !ok || !answer.comment(n, c["id"].as_str(), trusted) {
                *c = json!({LEFT_OUT_KEY: true});
            }
        }
    }
    i[TRUSTED_KEY] = json!(ok);
    if !ok {
        i[HELD_KEY] = i["body"].take();
        i["body"] = json!("");
        i["title"] = json!("");
    }
}

/// Whether the Issue `i` was judged and its text is trusted.
pub(crate) fn is_trusted(i: &Value) -> bool {
    i[TRUSTED_KEY].as_bool() == Some(true)
}

/// The body of a judged Issue, `None` for one not trusted, as for one not read.
pub(crate) fn body(i: &Value) -> Option<String> {
    is_trusted(i).then(|| i["body"].as_str().unwrap_or("").to_string())
}

/// The body that tells whether a range names an Issue, also of one not trusted: such an Issue is
/// listed as left out. Nothing else reads it.
pub(crate) fn body_to_match(i: &Value) -> &str {
    let key = if is_trusted(i) { "body" } else { HELD_KEY };
    i[key].as_str().or(i["body"].as_str()).unwrap_or("")
}
