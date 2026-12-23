//! Opening a run's pull request after its first push (Issue 1575): the one write makibad sends to
//! GitHub for it, the read of the branch's pull requests, and the text it holds. Nothing here
//! touches the database; `push.rs` keeps the record.
//!
//! The text holds only what the push already published (the commit messages), the Issue's number
//! and makibad's record of the review. Copied text is rewritten (`plain`) so that it holds none of
//! the forms GitHub documents for a mention or an Issue reference: a code block alone is not
//! relied on, since a squash merge may copy the body into a commit message.

use super::gh::{GH_TIMEOUT, GhError, run_gh_for};
use crate::words::Words;
use serde_json::{Value, json};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// The most characters of a title, and of the copied commit messages in a body.
const TITLE_MAX: usize = 200;
const MESSAGES_MAX: usize = 40_000;
/// The list read's page; a full one is not known to be whole.
const PAGE: usize = 100;

/// A pull request of a branch, as the list read gives it.
pub(super) struct Found {
    pub number: i64,
    pub url: String,
    /// `open`, `closed` or `merged`.
    pub state: String,
    /// The commit its branch is at, when GitHub says it.
    pub head: Option<String>,
}

/// One commit's subject and whole message.
#[derive(Clone)]
pub(super) struct Commit {
    pub subject: String,
    pub message: String,
}

fn gh(args: &[&str], timeout: Duration) -> Result<String, String> {
    let never = AtomicBool::new(false);
    run_gh_for(&super::gh::program(), args, &never, timeout).map_err(|e| match e {
        GhError::Missing => "gh is not there".to_string(),
        GhError::Cancelled => "gh was stopped".to_string(),
        GhError::Failed(f) => match f.stderr.trim() {
            "" => f.message,
            said => format!("{}: {said}", f.message),
        },
    })
}

/// `s` for a query value: every byte but those git branch names commonly hold, percent-encoded.
pub(super) fn query(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Every pull request, whatever its state, whose head is `branch` of `repo` (`owner/name`).
pub(super) fn list(repo: &str, branch: &str) -> Result<Vec<Found>, String> {
    list_for(repo, branch, GH_TIMEOUT)
}

/// `list` with the caller's timeout: a read someone waits for (Issue 2733).
pub(super) fn list_for(repo: &str, branch: &str, timeout: Duration) -> Result<Vec<Found>, String> {
    let owner = repo.split('/').next().unwrap_or_default();
    let path = format!(
        "repos/{repo}/pulls?head={}:{}&state=all&per_page={PAGE}",
        query(owner),
        query(branch)
    );
    let out = gh(&["api", &path, "--hostname", "github.com"], timeout)?;
    let rows: Vec<Value> = serde_json::from_str(&out)
        .map_err(|e| format!("the list of pull requests cannot be read: {e}"))?;
    if rows.len() >= PAGE {
        return Err(format!("{PAGE} or more pull requests have the branch"));
    }
    let mut found = Vec::new();
    for r in rows {
        let (Some(number), Some(url), Some(state)) = (
            r["number"].as_i64(),
            r["html_url"].as_str(),
            r["state"].as_str(),
        ) else {
            return Err("the list of pull requests cannot be read".into());
        };
        // A branch of the same name in another repository of the owner is not this one.
        if !r["head"]["repo"]["full_name"]
            .as_str()
            .is_some_and(|n| n.eq_ignore_ascii_case(repo))
        {
            continue;
        }
        found.push(Found {
            number,
            url: url.to_string(),
            state: if r["merged_at"].is_null() {
                state.to_string()
            } else {
                "merged".to_string()
            },
            head: r["head"]["sha"].as_str().map(String::from),
        });
    }
    Ok(found)
}

/// The one POST: the new pull request's number and its repository as GitHub spells it.
pub(super) fn create(
    repo: &str,
    base: &str,
    branch: &str,
    title: &str,
    body: &str,
) -> Result<(i64, String), String> {
    let out = gh(
        &[
            "api",
            "-X",
            "POST",
            &format!("repos/{repo}/pulls"),
            // `-f` takes each value as it is: none is read as a file or a number.
            "-f",
            &format!("title={title}"),
            "-f",
            &format!("head={branch}"),
            "-f",
            &format!("base={base}"),
            "-f",
            &format!("body={body}"),
            "--hostname",
            "github.com",
        ],
        GH_TIMEOUT,
    )?;
    let v: Value = serde_json::from_str(&out).unwrap_or(json!(null));
    let number = v["number"]
        .as_i64()
        .ok_or("GitHub's answer names no pull request")?;
    let spelled = v["base"]["repo"]["full_name"]
        .as_str()
        .filter(|n| n.eq_ignore_ascii_case(repo))
        .unwrap_or(repo);
    Ok((number, spelled.to_string()))
}

/// `text` with no mention and no Issue reference left: `#` before a digit, `@` before a letter or
/// digit, `GH-` before a digit and `github.com/` are written another way.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let next = |n: usize| rest[n..].chars().next();
        let starts = |p: &str| {
            rest.get(..p.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(p))
        };
        if c == '#' && next(1).is_some_and(|d| d.is_ascii_digit()) {
            out.push_str("no. ");
            rest = &rest[1..];
        } else if c == '@' && next(1).is_some_and(|d| d.is_ascii_alphanumeric()) {
            out.push_str("(at)");
            rest = &rest[1..];
        } else if starts("GH-") && next(3).is_some_and(|d| d.is_ascii_digit()) {
            out.push_str(&rest[..2]);
            out.push(' ');
            rest = &rest[3..];
        } else if starts("github.com/") {
            out.push_str(&rest[..10]);
            out.push_str(" /");
            rest = &rest[11..];
        } else {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

/// The first `max` characters of `s`, and whether anything was dropped.
fn first(s: &str, max: usize) -> (&str, bool) {
    match s.char_indices().nth(max) {
        Some((at, _)) => (&s[..at], true),
        None => (s, false),
    }
}

/// The review line's state: `review` is the task's newest diff review as the door recorded it,
/// `head` the head pushed.
fn review_words(w: &Words, review: Option<&Value>, head: &str) -> String {
    let Some(r) = review else {
        return w.get("merge.review.none");
    };
    if r["head"].as_str().is_some_and(|h| h != head) {
        return w.get("merge.review.stale");
    }
    if r["verdict"] != json!("passed") || r["head"].is_null() {
        return w.get("merge.review.not_established");
    }
    let count = |k: &str| r["findings"][k].as_i64().unwrap_or(0);
    let (blocker, major, minor) = (count("blocker"), count("major"), count("minor"));
    let key = if blocker + major + minor == 0 {
        "merge.review.passed_only"
    } else {
        "pr.open.found"
    };
    let counts = w.fill(
        "pr.open.counts",
        &[
            ("r", plain(r["reader"].as_str().unwrap_or("?"))),
            ("b", blocker.to_string()),
            ("m", major.to_string()),
            ("n", minor.to_string()),
        ],
    );
    format!("{}{counts}", w.get(key))
}

/// The title and body of the pull request of `commits` (oldest first, at least one) at `head`:
/// `issue` is the run's own Issue, `review` as in `review_words`, `language` the project's
/// artifact language.
pub(super) fn text(
    commits: &[Commit],
    issue: Option<i64>,
    review: Option<&Value>,
    head: &str,
    language: &str,
) -> (String, String) {
    let w = Words::new(language);
    let subject = commits.first().map_or("", |c| c.subject.as_str());
    let title = first(&plain(subject), TITLE_MAX).0.to_string();
    let mut parts = Vec::new();
    if let Some(n) = issue {
        // GitHub's own words, in every language. The Issue is closed unless a commit says the run
        // builds a part of it (Issue 1857). A closing line wins: GitHub closes from the commit.
        let (closes, part) = (format!("Closes #{n}"), format!("Part of #{n}"));
        let says = |line: &str| {
            commits
                .iter()
                .any(|c| c.message.lines().any(|l| l.trim() == line))
        };
        parts.push(if says(&part) && !says(&closes) {
            part
        } else {
            closes
        });
    }
    parts.push(w.fill("pr.open.review", &[("s", review_words(&w, review, head))]));
    parts.push(w.get("pr.open.messages"));
    let all: Vec<String> = commits.iter().map(|c| plain(c.message.trim())).collect();
    let all = all.join("\n\n");
    let (kept, cut) = first(&all, MESSAGES_MAX);
    // A fence longer than any run of backticks inside it.
    let longest = kept.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(3.max(longest + 1));
    parts.push(format!("{fence}\n{kept}\n{fence}"));
    if cut {
        parts.push(w.get("pr.open.cut"));
    }
    (title, parts.join("\n\n"))
}
