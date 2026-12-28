//! The triage pass (Issue 40, spec section 10): after a close, and by itself when the newest scan
//! is old enough (Issue 1451), `makibad` runs the work discovery scan (`crate::work_discovery`) over the active projects and
//! queues a notice to the secretary when what it found differs from what was last sent.
//!
//! The facts the pass is driven by are rows of `events`, so a restart keeps them. A close is
//! pending when a `run_closed` is newer than the `through_close_id` of the newest scan that did not
//! fail; its scan is due once the newest scan for a close, of any status, is at least
//! `$MAKIBA_TRIAGE_INTERVAL_MS` old. A close inside that time waits for its end; a close during a
//! scan, or behind a failed or cancelled one, stays due. With no close pending, a scan is due when
//! the newest scan of any kind and status is at least the longer of `$MAKIBA_TRIAGE_EVERY_MS` and
//! `$MAKIBA_TRIAGE_INTERVAL_MS` old, counted from the newest `dispatcher_started` before the first.
//!
//! The reads of GitHub take seconds, so the scan runs on a thread of its own (one at a time); the
//! loop's thread writes the `work_discovery_scanned` event and the notice, in one transaction. No
//! model is called: the order is the scan's (the clause each Issue names, then the carried key).

use super::gh::{GhError, run_gh};
use crate::db::Result;
use crate::db::writer::{StateWriter, write_event};
use crate::spec::AGENT_SECRETARY;
use crate::work_discovery::{self as wd, Fetch, Limits, ScanConfig, Truncation};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread::JoinHandle;

/// The default of `$MAKIBA_TRIAGE_INTERVAL_MS`: 30 minutes.
const DEFAULT_INTERVAL_MS: i64 = 30 * 60 * 1000;

/// The default of `$MAKIBA_TRIAGE_STALLED_ISSUE_MS` (Issue 1454): 14 days.
const DEFAULT_STALLED_ISSUE_MS: i64 = 14 * 24 * 60 * 60 * 1000;

/// The default of `$MAKIBA_TRIAGE_STALLED_RUN_MS` (Issue 1454): 24 hours.
const DEFAULT_STALLED_RUN_MS: i64 = 24 * 60 * 60 * 1000;

/// At most this many stalls are told in one notice (Issue 1454); the rest wait for a later scan.
const STALLS_TOLD_MAX: usize = 10;

/// The default of `$MAKIBA_TRIAGE_BACKLOG_RECHECK_MS` (Issue 851): 7 days.
const DEFAULT_BACKLOG_RECHECK_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// At most this many backlog Issues are told in one notice (Issue 851); the rest wait.
const BACKLOG_TOLD_MAX: usize = 10;

/// How long an Issue goes without an update, and a run without an event, before it is stalled;
/// and how long after a backlog Issue was told it is told again (Issue 851).
#[derive(Clone, Copy)]
struct StallAfter {
    issue_ms: i64,
    run_ms: i64,
    backlog_ms: i64,
}

/// The default of `$MAKIBA_TRIAGE_EVERY_MS` (Issue 1451): 30 minutes.
const DEFAULT_EVERY_MS: i64 = 30 * 60 * 1000;

/// What made a scan due: the `trigger` of its event.
const CLOSE: &str = "close";
const INTERVAL: &str = "interval";

/// A scan that is due.
struct Due {
    /// `CLOSE` or `INTERVAL`.
    trigger: &'static str,
    /// The newest `run_closed`, none when no run was closed yet.
    through: Option<i64>,
}

/// What a scan thread hands back.
struct Outcome {
    /// The scan, or why it could not be made.
    scan: std::result::Result<Value, String>,
    /// The repositories scanned, `owner/repo`.
    repos: Vec<String>,
    /// The projects with no GitHub repository, by slug.
    norepo: Vec<String>,
    /// Every project scanned, by slug, with its repository (Issue 256).
    projects: Vec<(String, String)>,
    /// The same scan with no cut (Issue 256): every candidate found ready. Null when it failed.
    every: Value,
    /// The open Issues a merged pull request names as built (Issue 745), taken out of the scan.
    built: Vec<Built>,
    /// The open Issues read (Issue 1454), of the repositories with a usable goal ledger.
    issues: Vec<OpenIssue>,
    /// The repositories whose open Issues were not read whole, or whose ledger cannot be used.
    unread: BTreeSet<String>,
    /// The repositories with a usable ledger, read whole, no Issue to start in them (Issue 2399).
    starved: Vec<Starved>,
}

/// A repository with a readable goal ledger and no Issue makibad can start (Issue 2399).
struct Starved {
    repo: String,
    /// Its open Issues read, and of them by reason: backlog, blocked, test-only, no clause.
    open: usize,
    by_reason: [usize; 4],
    /// Each open Issue with what left it out, sorted (Issue 2445): a no is kept with this set.
    open_set: Vec<String>,
}

/// An open Issue as the scan read it (Issue 1454).
struct OpenIssue {
    /// `owner/repo#N`.
    reference: String,
    /// `<slug>#N` for each project of its repository, as a run's `issue_refs` names it.
    in_runs: Vec<String>,
    title: Value,
    updated_at: String,
    /// Put aside on purpose, or itself a finding of the triage: never a stall.
    aside: bool,
    /// `Triage: backlog` or the label: makibad adds it to no successor draft (Issue 1858).
    backlog: bool,
    /// Its `Taken up when:` condition as written (Issue 851), none when there is no such line.
    taken_up_when: Option<String>,
}

/// An open Issue a merged pull request of its repository names as built (Issue 745).
struct Built {
    repo: String,
    issue: i64,
    title: Value,
    pr: i64,
    /// How the pull request names it.
    how: &'static str,
}

struct Job {
    /// What made it due, with the newest `run_closed` when the scan started.
    due: Due,
    free: usize,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    rx: Receiver<Outcome>,
    /// Received and not written yet: kept until its transaction commits.
    done: Option<Outcome>,
}

impl Job {
    fn stop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub struct Triage {
    gh: String,
    goals: PathBuf,
    repos_dir: PathBuf,
    interval_ms: i64,
    every_ms: i64,
    stall_after: StallAfter,
    capacity: usize,
    job: Option<Job>,
}

impl Triage {
    /// `$MAKIBA_GH`, `$MAKIBA_GOALS_DIR`, `$MAKIBA_TRIAGE_INTERVAL_MS`,
    /// `$MAKIBA_TRIAGE_EVERY_MS`, `$MAKIBA_TRIAGE_STALLED_ISSUE_MS`,
    /// `$MAKIBA_TRIAGE_STALLED_RUN_MS`, `$MAKIBA_TRIAGE_BACKLOG_RECHECK_MS`; `repos_dir` is where a project's clone is (its `origin`
    /// names the repository when the project has no URL).
    pub fn from_env(repos_dir: PathBuf, capacity: usize) -> Triage {
        let ms = |name: &str, default: i64| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(default)
        };
        Triage {
            gh: super::gh::program(),
            goals: crate::cli::goals_dir(),
            repos_dir,
            interval_ms: ms("MAKIBA_TRIAGE_INTERVAL_MS", DEFAULT_INTERVAL_MS),
            every_ms: ms("MAKIBA_TRIAGE_EVERY_MS", DEFAULT_EVERY_MS),
            stall_after: StallAfter {
                issue_ms: ms("MAKIBA_TRIAGE_STALLED_ISSUE_MS", DEFAULT_STALLED_ISSUE_MS),
                run_ms: ms("MAKIBA_TRIAGE_STALLED_RUN_MS", DEFAULT_STALLED_RUN_MS),
                backlog_ms: ms(
                    "MAKIBA_TRIAGE_BACKLOG_RECHECK_MS",
                    DEFAULT_BACKLOG_RECHECK_MS,
                ),
            },
            capacity,
            job: None,
        }
    }

    pub fn pass(&mut self, w: &StateWriter) -> Result<()> {
        if let Some(job) = self.job.as_mut() {
            if job.done.is_none() {
                match job.rx.try_recv() {
                    Ok(o) => job.done = Some(o),
                    Err(TryRecvError::Empty) => return Ok(()),
                    // Cancelled or crashed: nothing is written, the scan stays due.
                    Err(TryRecvError::Disconnected) => {}
                }
            }
            if let Some(o) = &job.done {
                let places = (self.goals.as_path(), self.repos_dir.as_path());
                record(w, &job.due, job.free, o, places, self.stall_after)?;
            }
            if let Some(mut job) = self.job.take() {
                job.stop();
            }
        }
        let Some(due) = due(w, self.interval_ms, self.every_ms)? else {
            return Ok(());
        };
        let capacity = super::dispatch::stored_capacity(w.conn())?.unwrap_or(self.capacity);
        let free = capacity.saturating_sub(super::dispatch::busy(w)?);
        let projects: Vec<(String, Option<String>)> = {
            let mut st = w.conn().prepare(
                "SELECT slug, origin_url FROM projects WHERE status = 'active' ORDER BY slug",
            )?;
            st.query_map([], |r| r.try_into())?
                .collect::<std::result::Result<_, _>>()?
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let handle = {
            let (gh, goals, repos_dir) =
                (self.gh.clone(), self.goals.clone(), self.repos_dir.clone());
            let (cancel, trigger) = (Arc::clone(&cancel), due.trigger);
            std::thread::spawn(move || {
                let mut f = GhFetch { gh, cancel };
                if let Some(o) = scan(&mut f, &projects, &repos_dir, &goals, free, trigger) {
                    let _ = tx.send(o);
                }
            })
        };
        self.job = Some(Job {
            due,
            free,
            cancel,
            handle: Some(handle),
            rx,
            done: None,
        });
        Ok(())
    }
}

impl Drop for Triage {
    /// A scan under way is cancelled, its `gh` child killed and its thread joined.
    fn drop(&mut self) {
        if let Some(job) = self.job.as_mut() {
            job.stop();
        }
    }
}

/// The scan that is due, else `None`. A pending close alone decides: an interval scan does not
/// delay it (Issue 1451).
fn due(w: &StateWriter, interval_ms: i64, every_ms: i64) -> Result<Option<Due>> {
    let (close, through, age): (Option<i64>, Option<i64>, Option<f64>) = w.conn().query_row(
        "SELECT (SELECT max(id) FROM events WHERE kind = 'run_closed'),
                (SELECT json_extract(payload_json, '$.through_close_id') FROM events
                  WHERE kind = 'work_discovery_scanned'
                    AND json_extract(payload_json, '$.status') != 'error'
                  ORDER BY id DESC LIMIT 1),
                (SELECT (julianday('now') - julianday(occurred_at)) * 86400000.0 FROM events
                  WHERE kind = 'work_discovery_scanned' ORDER BY id DESC LIMIT 1)",
        [],
        |r| r.try_into(),
    )?;
    // Each of the two ages below is read only where it decides, not on every tick: the first walks
    // back over the interval scans since the newest scan for a close.
    if close.is_some_and(|c| c > through.unwrap_or(0)) {
        let age: Option<f64> = w
            .conn()
            .query_row(
                "SELECT (julianday('now') - julianday(occurred_at)) * 86400000.0 FROM events
                  WHERE kind = 'work_discovery_scanned'
                    AND json_extract(payload_json, '$.trigger') IS NOT 'interval'
                  ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        return Ok(age.is_none_or(|a| a >= interval_ms as f64).then_some(Due {
            trigger: CLOSE,
            through: close,
        }));
    }
    let age = match age {
        Some(a) => Some(a),
        None => w
            .conn()
            .query_row(
                "SELECT (julianday('now') - julianday(occurred_at)) * 86400000.0 FROM events
                  WHERE kind = 'dispatcher_started' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?,
    };
    let wait = every_ms.max(interval_ms) as f64;
    Ok(age.is_some_and(|a: f64| a >= wait).then_some(Due {
        trigger: INTERVAL,
        through: close,
    }))
}

// ---- the scan thread -----------------------------------------------------------------------------

/// The `Fetch` of the scan: `gh issue list` / `gh pr list` with the carried arguments, the
/// repository pinned to github.com.
struct GhFetch {
    gh: String,
    cancel: Arc<AtomicBool>,
}

impl GhFetch {
    fn list(
        &self,
        what: &str,
        repo: &str,
        state: &str,
        extra: &[&str],
        limit: usize,
        fields: &str,
    ) -> std::result::Result<Vec<Value>, String> {
        let (host_repo, limit) = (format!("github.com/{repo}"), limit.to_string());
        let mut args = vec![what, "list", "--repo", &host_repo, "--state", state];
        args.extend_from_slice(extra);
        args.extend(["--limit", &limit, "--json", fields]);
        let text = run_gh(&self.gh, &args, &self.cancel).map_err(|e| match e {
            GhError::Missing => format!("{} not found", self.gh),
            GhError::Cancelled => "cancelled".into(),
            GhError::Failed(f) => f.message,
        })?;
        match serde_json::from_str(&text) {
            Ok(Value::Array(rows)) => Ok(rows),
            Ok(_) => Err(format!("gh {what} list returned a non-array JSON payload")),
            Err(_) => Err(format!("gh {what} list wrote no JSON")),
        }
    }
}

pub(crate) const RECENT: &[&str] = &["--search", "sort:updated-desc"];

/// The search of the merged pull requests whose title or body holds the number `n`, most recently
/// updated first (Issue 783): the triage scan and the range's read (Issue 1071) both send it.
pub(crate) fn naming_search(n: i64) -> String {
    format!("{n} in:title,body sort:updated-desc")
}

/// The state of Issue `n` of another repository (`owner/name`) a dependency line names (Issue
/// 1160), as the range's read and the triage scan both read it: `Ok(true)` open, `Ok(false)`
/// closed. `Err` says why it could not be read: the first line gh wrote to stderr, else the
/// failure's message, or a state that is neither `OPEN` nor `CLOSED`.
pub(crate) fn issue_state(
    gh: &str,
    cancel: &AtomicBool,
    repo: &str,
    n: i64,
) -> std::result::Result<bool, String> {
    let (host, num) = (format!("github.com/{repo}"), n.to_string());
    let args = ["issue", "view", &num, "--repo", &host, "--json", "state"];
    let text = run_gh(gh, &args, cancel).map_err(|e| match e {
        GhError::Missing => format!("{gh} not found"),
        GhError::Cancelled => "cancelled".into(),
        GhError::Failed(f) => f
            .stderr
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map_or(f.message, str::to_string),
    })?;
    let v: Value =
        serde_json::from_str(&text).map_err(|_| "gh issue view wrote no JSON".to_string())?;
    match v["state"].as_str() {
        Some("OPEN") => Ok(true),
        Some("CLOSED") => Ok(false),
        other => Err(format!("state {}", other.unwrap_or("(none)"))),
    }
}

impl GhFetch {
    /// The merged pull requests whose title or body holds the number `n`, most recently updated
    /// first (Issue 783): a search by the Issue's number, so a merge older than the window of
    /// `recent_merges` is seen too. Its rows are what `built_by_search` reads.
    fn merges_naming(&mut self, repo: &str, n: i64) -> std::result::Result<Vec<Value>, String> {
        let query = naming_search(n);
        self.list(
            "pr",
            repo,
            "merged",
            &["--search", &query],
            NAMING_MERGES,
            "number,title,body,mergedAt",
        )
    }
}

impl Fetch for GhFetch {
    fn open_issues(&mut self, repo: &str, limit: usize) -> std::result::Result<Vec<Value>, String> {
        self.list(
            "issue",
            repo,
            "open",
            &[],
            limit,
            "number,title,body,labels,updatedAt,createdAt,milestone,comments",
        )
    }
    fn open_prs(&mut self, repo: &str, limit: usize) -> std::result::Result<Vec<Value>, String> {
        self.list("pr", repo, "open", &[], limit, "number")
    }
    fn recent_merges(
        &mut self,
        repo: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Value>, String> {
        self.list(
            "pr",
            repo,
            "merged",
            RECENT,
            limit,
            "number,title,body,mergedAt",
        )
    }
    fn base_merges(
        &mut self,
        repo: &str,
        base: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Value>, String> {
        let extra = ["--base", base, RECENT[0], RECENT[1]];
        self.list(
            "pr",
            repo,
            "merged",
            &extra,
            limit,
            "number,title,body,baseRefName,mergedAt",
        )
    }
    fn effort_history(
        &mut self,
        repo: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Value>, String> {
        self.list(
            "pr",
            repo,
            "merged",
            RECENT,
            limit,
            "number,additions,deletions,changedFiles,reviews,createdAt,mergedAt,closingIssuesReferences",
        )
    }
    fn closed_issues(
        &mut self,
        repo: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Value>, String> {
        self.list("issue", repo, "closed", RECENT, limit, "number,body")
    }
}

/// `owner/repo`, lowercased, of a github.com URL (`https://github.com/o/r(.git)`,
/// `git@github.com:o/r.git`, `ssh://git@github.com/o/r`), as the carried `_owner_repo_from_url`.
/// The host must be `github.com` itself, not a name ending in it; user info is dropped only inside
/// the authority (before the first `/` of a scheme URL, before the `:` of the scp form), so an `@`
/// in a path does not move the host (Issue 198).
pub fn owner_repo_from_url(url: &str) -> Option<String> {
    let s = url.trim().to_lowercase();
    let (authority, rest) = match s.split_once("://") {
        Some((scheme, after)) => {
            ["https", "http", "ssh", "git"]
                .contains(&scheme)
                .then_some(())?;
            after.split_once('/')?
        }
        None => s.split_once(':').filter(|(a, _)| !a.contains('/'))?,
    };
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    (host == "github.com").then_some(())?;
    let mut parts = rest.trim_end_matches('/').splitn(3, '/');
    let owner = parts.next().filter(|p| !p.is_empty())?;
    let repo = parts.next()?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    let ok = |p: &str| {
        !p.is_empty()
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    };
    (ok(owner) && ok(repo) && parts.next().is_none()).then(|| format!("{owner}/{repo}"))
}

/// How long `repo_of`'s git may take to read a clone's configuration (Issue 355): a local read,
/// so far longer than it needs, and shorter than a `gh` call may take.
const REPO_LOOKUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// The project's repository: its URL, else the `origin` of its clone as the clone's own
/// configuration writes it (before any `insteadOf` rewrite), exactly one URL (Issue 211). The git
/// call is ended at `REPO_LOOKUP_TIMEOUT`, and the answer is none then.
pub(crate) fn repo_of(slug: &str, url: Option<&str>, repos_dir: &Path) -> Option<String> {
    repo_with_git("git", slug, url, repos_dir, None)
}

/// `repo_of` whose `git` is ended at `timeout`: none then (a read someone waits for, Issue 317).
pub(crate) fn repo_of_within(
    slug: &str,
    url: Option<&str>,
    repos_dir: &Path,
    timeout: std::time::Duration,
) -> Option<String> {
    repo_with_git("git", slug, url, repos_dir, Some(timeout))
}

fn repo_with_git(
    git: &str,
    slug: &str,
    url: Option<&str>,
    repos_dir: &Path,
    timeout: Option<std::time::Duration>,
) -> Option<String> {
    if let Some(r) = url.and_then(owner_repo_from_url) {
        return Some(r);
    }
    // Issue 355: the bounded runner, so that the deadline holds until the output is collected
    // and a descendant that keeps the pipe open is ended with git. The slug is taken from the
    // repositories folder, where git runs.
    let never = std::sync::atomic::AtomicBool::new(false);
    let out = super::gh::run_bounded(
        git,
        &[
            "-C",
            slug,
            "config",
            "--local",
            "--null",
            "--get-all",
            "remote.origin.url",
        ],
        Some(repos_dir),
        &never,
        timeout.unwrap_or(REPO_LOOKUP_TIMEOUT),
        "git",
    )
    .ok()?;
    let urls = String::from_utf8_lossy(&out);
    let [origin] = urls.strip_suffix('\0')?.split('\0').collect::<Vec<_>>()[..] else {
        return None;
    };
    owner_repo_from_url(origin)
}

/// Merged pull requests read for the built check (Issue 745), most recently updated first: wider
/// than the recent merges of the follow-up axis, which an Issue built some merges back is behind.
pub(crate) const BUILT_MERGES: usize = 100;

/// How `pr` names Issue `n` of `repo` as built, if it does: a home `#N` of its title or a ref of
/// `repo` itself there (the refs reader's: `owner/repo-#N` is another repository's), or a
/// closing keyword in its title or body, home or naming `repo`. The title alone does not count
/// when a line of the body says the pull request is `Part of` the Issue (Issue 2169); a closing
/// keyword still does, as GitHub closes from it.
fn built_how(pr: &Value, n: i64, repo: &str) -> Option<&'static str> {
    let text = |k: &str| pr.get(k).and_then(Value::as_str).unwrap_or("");
    let ours = |r: &str| r.eq_ignore_ascii_case(repo);
    let title = text("title");
    let part = || super::belt::local_refs_on_lines(text("body"), "part of", repo).contains(&n);
    if (wd::refs::home_refs(title).contains(&n)
        || wd::refs::cross_tokens(title)
            .iter()
            .any(|(r, m)| *m == n && ours(r)))
        && !part()
    {
        return Some("it names the Issue in its title");
    }
    let whole = format!("{title}\n{}", text("body"));
    (wd::refs::pr_close_refs(&whole).contains(&n)
        || wd::refs::cross_keyword_refs(&whole, true)
            .iter()
            .any(|(r, m)| *m == n && ours(r)))
    .then_some("it closes the Issue with a closing keyword")
}

/// The merged pull request of `merges` that names the open Issue `issue` of `repo` as built, and
/// how (`built_how`): in its title or with a closing keyword. An Issue opened after the merge was
/// not built by it; the newest merge that names the Issue is the one returned. The triage scan
/// and the range's admission (Issue 782) both ask it.
pub(crate) fn built_by(issue: &Value, repo: &str, merges: &[Value]) -> Option<(i64, &'static str)> {
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let n = issue.get("number").and_then(Value::as_i64)?;
    let mut newest: Vec<&Value> = merges.iter().collect();
    newest.sort_by_key(|p| std::cmp::Reverse(text(p, "mergedAt")));
    let created = text(issue, "createdAt");
    newest.into_iter().find_map(|pr| {
        let at = text(pr, "mergedAt");
        if !created.is_empty() && !at.is_empty() && created > at {
            return None;
        }
        let how = built_how(pr, n, repo)?;
        Some((pr.get("number").and_then(Value::as_i64)?, how))
    })
}

/// Rows asked for by a search by number (`naming_search`, Issue 1072): the most GitHub's search
/// returns for one query; `gh` pages up to it by itself.
pub(crate) const NAMING_MERGES: usize = 1000;

/// `built_by` over the rows of a search by number (`naming_search`) for `issue`. `Err`: no row
/// builds it, and the search returned as many rows as it asked for (`NAMING_MERGES`), so the
/// merge that builds it may be among the rows it did not return (Issue 1072).
pub(crate) fn built_by_search(
    issue: &Value,
    repo: &str,
    rows: &[Value],
) -> std::result::Result<Option<(i64, &'static str)>, ()> {
    match built_by(issue, repo, rows) {
        None if rows.len() >= NAMING_MERGES => Err(()),
        found => Ok(found),
    }
}

/// Take out of `b` every open Issue that one of `merges` names as built (`built_by`).
fn take_built(b: &mut wd::Bundle, repo: &str, merges: &[Value]) -> Vec<Built> {
    let mut built = Vec::new();
    b.issues.retain(|issue| {
        let (Some(n), Some((pr, how))) = (
            issue.get("number").and_then(Value::as_i64),
            built_by(issue, repo, merges),
        ) else {
            return true;
        };
        built.push(Built {
            repo: repo.to_string(),
            issue: n,
            title: issue.get("title").cloned().unwrap_or(Value::Null),
            pr,
            how,
        });
        false
    });
    built
}

/// One scan. `None`: cancelled.
fn scan(
    f: &mut GhFetch,
    projects: &[(String, Option<String>)],
    repos_dir: &Path,
    goals: &Path,
    free: usize,
    trigger: &str,
) -> Option<Outcome> {
    let (mut repos, mut norepo, mut of) = (Vec::<String>::new(), Vec::new(), Vec::new());
    for (slug, url) in projects {
        match repo_of(slug, url.as_deref(), repos_dir) {
            Some(r) => {
                if !repos.contains(&r) {
                    repos.push(r.clone());
                }
                of.push((slug.clone(), r));
            }
            None => norepo.push(slug.clone()),
        }
    }
    let mut built = Vec::new();
    let (mut issues, mut unread) = (Vec::new(), BTreeSet::new());
    let mut ledgered = BTreeSet::<String>::new();
    let mut run = |f: &mut GhFetch| -> std::result::Result<(Value, Value), String> {
        let (mut bundles, mut t) = (Vec::new(), Truncation::default());
        for r in &repos {
            let (mut b, tr) = wd::gather(f, r, None, &Limits::default())?;
            let merges = f.recent_merges(r, BUILT_MERGES)?;
            built.extend(take_built(&mut b, r, &merges));
            bundles.push(b);
            if tr.open_issues {
                unread.insert(r.clone());
            }
            t = t.or(tr);
        }
        // Each blocker of a repository not scanned is looked up by itself, once (Issue 1160):
        // closed is met, open holds the Issue, a failed lookup leaves it out as unreadable.
        let mut others = wd::OtherStates::new();
        for b in &bundles {
            for issue in &b.issues {
                for (r, n) in wd::refs::issue_blocking_refs_q(issue, b.repo.as_deref()) {
                    let Some(r) = r.filter(|r| !repos.iter().any(|s| s.eq_ignore_ascii_case(r)))
                    else {
                        continue;
                    };
                    let key = (r.to_lowercase(), n);
                    if others.contains_key(&key) {
                        continue;
                    }
                    let state = issue_state(&f.gh, &f.cancel, &r, n);
                    if f.cancel.load(Ordering::SeqCst) {
                        return Err("cancelled".into());
                    }
                    others.insert(key, state);
                }
            }
        }
        // The learned model is one repository's (carried): only for a scan of one. Its reads
        // failing leave the heuristic, and say so.
        let model = (repos.len() == 1).then(|| {
            wd::build_effort_model(f, &repos[0], wd::DEFAULT_EFFORT_HISTORY).unwrap_or_else(|_| {
                wd::effort::empty_effort_model(
                    "effort-history fetch failed -> static heuristic retained",
                )
            })
        });
        let cfg = ScanConfig {
            free_slots: Some(free as i64),
            trigger: trigger.into(),
            ..ScanConfig::default()
        };
        // Ranked with no cut, for the record (Issue 256); the notice's cut is taken from that
        // same ranking, so the two agree even if a goal ledger changes meanwhile. Each Issue of
        // the cut is first searched for by its number among all merged pull requests (Issue
        // 783: the window above holds only the last BUILT_MERGES); one found built is taken
        // out, and the ranking is made again until the whole cut has been searched.
        let mut searched = BTreeSet::<(String, i64)>::new();
        let mut naming_cut = false;
        let (mut every, keep) = loop {
            let every = wd::scan_repos_with(
                &bundles,
                &ScanConfig {
                    top_n: -1,
                    ..cfg.clone()
                },
                Some(&t),
                None,
                model.as_ref(),
                Some(goals),
                &others,
            );
            let all = every["candidates"].as_array().map_or(0, Vec::len);
            let keep = all.min(usize::try_from(cfg.top_n).unwrap_or(all));
            let mut found = false;
            for c in every["candidates"]
                .as_array()
                .into_iter()
                .flatten()
                .take(keep)
            {
                let Some(n) = c["issue"].as_i64() else {
                    continue;
                };
                let r = match c["repo"].as_str() {
                    Some(r) => r.to_string(),
                    None if repos.len() == 1 => repos[0].clone(),
                    None => continue,
                };
                if !searched.insert((r.clone(), n)) {
                    continue;
                }
                let merges = f.merges_naming(&r, n)?;
                if f.cancel.load(Ordering::SeqCst) {
                    return Err("cancelled".into());
                }
                let Some(b) = bundles.iter_mut().find(|b| {
                    b.repo
                        .as_deref()
                        .is_some_and(|x| x.eq_ignore_ascii_case(&r))
                }) else {
                    continue;
                };
                let home = b.repo.clone().unwrap_or_default();
                let Some(p) = b
                    .issues
                    .iter()
                    .position(|i| i["number"].as_i64() == Some(n))
                else {
                    continue;
                };
                // A search cut short leaves the Issue a candidate, and says so (Issue 1072).
                let Ok(by) = built_by_search(&b.issues[p], &home, &merges) else {
                    naming_cut = true;
                    continue;
                };
                if let Some((pr, how)) = by {
                    let issue = b.issues.remove(p);
                    built.push(Built {
                        repo: home,
                        issue: n,
                        title: issue.get("title").cloned().unwrap_or(Value::Null),
                        pr,
                        how,
                    });
                    found = true;
                }
            }
            if !found {
                break (every, keep);
            }
        };
        // What the stalls are judged from (Issue 1454), with the Issues named as built taken out.
        for b in &bundles {
            let repo = b.repo.clone().unwrap_or_default();
            match wd::goals::load_goals(goals, &repo).status {
                wd::goals::GoalStatus::Ok => {
                    ledgered.insert(repo.clone());
                    issues.extend(b.issues.iter().filter_map(|i| open_issue(&repo, &of, i)));
                }
                wd::goals::GoalStatus::Unset => {}
                wd::goals::GoalStatus::Error => {
                    unread.insert(repo);
                }
            }
        }
        if naming_cut {
            every["input_truncated"]["naming_merges"] = json!(true);
        }
        let mut cut = every.clone();
        let all = every["candidates"].as_array().map_or(0, Vec::len);
        if let Some(c) = cut["candidates"].as_array_mut() {
            c.truncate(keep);
        }
        cut["candidate_count"] = json!(keep);
        cut["truncated_count"] = json!(all - keep);
        Ok((cut, every))
    };
    let (scan, every) = match run(f) {
        Ok((s, e)) => (Ok(s), e),
        Err(e) => (Err(e), Value::Null),
    };
    if f.cancel.load(Ordering::SeqCst) {
        return None;
    }
    let starved = if scan.is_ok() {
        starved_repos(&every, &repos, &ledgered, &unread, &issues)
    } else {
        Vec::new()
    };
    Some(Outcome {
        starved,
        scan,
        repos,
        norepo,
        projects: of,
        every,
        built,
        issues,
        unread,
    })
}

/// `issue` of `repo` as the stalls read it (Issue 1454). `of`: each project with its repository.
fn open_issue(repo: &str, of: &[(String, String)], issue: &Value) -> Option<OpenIssue> {
    let n = issue.get("number").and_then(Value::as_i64)?;
    let text = |k: &str| issue.get(k).and_then(Value::as_str).unwrap_or("");
    let body = text("body");
    Some(OpenIssue {
        reference: format!("{repo}#{n}"),
        in_runs: of
            .iter()
            .filter(|(_, r)| r == repo)
            .map(|(slug, _)| format!("{slug}#{n}"))
            .collect(),
        title: issue.get("title").cloned().unwrap_or(Value::Null),
        updated_at: text("updatedAt").to_string(),
        aside: wd::triage_tier(body) == 2
            || wd::test_only_line(body).is_some()
            || wd::needs_person_line(body).is_some()
            || wd::refs::has_block_label(issue)
            || wd::refs::label_names(issue)
                .iter()
                .any(|l| l == "backlog" || l == "triage"),
        backlog: wd::triage_tier(body) == 2
            || wd::refs::label_names(issue).iter().any(|l| l == "backlog"),
        taken_up_when: taken_up_when(body),
    })
}

/// The value of the first line of `body` that starts with `Taken up when:` (any case, after
/// leading space), trimmed and whole; none when there is none or it is empty (Issue 851).
fn taken_up_when(body: &str) -> Option<String> {
    const KEY: &str = "taken up when:";
    body.lines()
        .map(str::trim_start)
        .find(|l| {
            l.get(..KEY.len())
                .is_some_and(|k| k.eq_ignore_ascii_case(KEY))
        })
        .map(|l| l[KEY.len()..].trim().to_string())
        .filter(|v| !v.is_empty())
}

// ---- the loop's side: the event and the notice ---------------------------------------------------

/// The keys of the scan: its candidates and its diagnostics (the scan's `unset:` / `error:` lines
/// and a `norepo:<slug>` line per project with no repository, and a key per Issue left out that
/// asks the secretary to act, `left_out_keys`), sorted, comma-joined.
fn keys(o: &Outcome) -> (String, Vec<String>) {
    let Ok(scan) = &o.scan else {
        return (String::new(), Vec::new());
    };
    let k = wd::forward::scan_keys(scan, "");
    let diag: BTreeSet<String> = k
        .diagnostics
        .split(',')
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .chain(o.norepo.iter().map(|s| format!("norepo:{s}")))
        .chain(left_out_keys(scan, &o.built).into_iter().map(|(k, _)| k))
        .collect();
    (k.candidate_refs, diag.into_iter().collect())
}

/// The Issues left out that ask the secretary to act on them (Issue 784), each as its key of the
/// scan's diagnostics and its line of the notice: built by a merged pull request (close it), and a
/// dependency line or a goal clause not in its form (rewrite it).
fn left_out_keys(scan: &Value, built: &[Built]) -> Vec<(String, String)> {
    let arr = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    let mut out: Vec<(String, String)> = built
        .iter()
        .map(|b| {
            (
                format!("built:{}#{}", b.repo, b.issue),
                format!(
                    "Built by a merged pull request: {}#{} {}: #{} ({}); close the Issue instead of dispatching it.",
                    b.repo,
                    b.issue,
                    s(&b.title),
                    b.pr,
                    b.how
                ),
            )
        })
        .collect();
    for d in arr(&scan["excluded_dependency_unreadable"]) {
        let key = format!("dependency_unreadable:{}#{}", s(&d["repo"]), d["issue"]);
        if let Some(e) = d["lookup_error"].as_str() {
            // A dependency of another repository whose lookup failed (Issue 1160).
            out.push((
                key,
                format!(
                    "Dependency of another repository not read: {}#{} {}: {}: {e}; it is read again at the next scan.",
                    s(&d["repo"]),
                    d["issue"],
                    s(&d["title"]),
                    s(&d["line"])
                ),
            ));
            continue;
        }
        out.push((
            key,
            format!(
                "Dependency line not in the one form: {}#{} {}: \"{}\"; write it as Depends on #<n> (one keyword, Issue numbers, nothing else on the line), or remove it.",
                s(&d["repo"]),
                d["issue"],
                s(&d["title"]),
                s(&d["line"])
            ),
        ));
    }
    for d in arr(&scan["excluded_needs_person"]) {
        out.push((
            format!("needs_person:{}#{}", s(&d["repo"]), d["issue"]),
            format!(
                "Waits for the person, taken by no lane or range: {}#{} {}: needs {}; bring it to the person, and remove its Needs the person line once the input is handed over.",
                s(&d["repo"]),
                d["issue"],
                s(&d["title"]),
                s(&d["line"])
            ),
        ));
    }
    for d in arr(&scan["excluded_goal_clause_unreadable"]) {
        out.push((
            format!("goal_clause_unreadable:{}#{}", s(&d["repo"]), d["issue"]),
            format!(
                "Goal clause not in the form `- G<number> ...`: {}#{} {}: \"{}\"; write it as one list line - G<number> <heading>, from the project's goal ledger.",
                s(&d["repo"]),
                d["issue"],
                s(&d["title"]),
                s(&d["line"])
            ),
        ));
    }
    out
}

/// The stalls of this scan (Issue 1454), longest silent first, each `{kind, ref, title,
/// last_update, told}`: the open Issues not updated for `after.issue_ms` and the open runs with no
/// event for `after.run_ms`. A stall is one of the same kind, ref and time, so it is told once:
/// `told` is copied from the newest scan. An Issue's entry there is kept as it was while this scan
/// did not read the Issue.
fn stalls(w: &StateWriter, o: &Outcome, after: StallAfter) -> Result<Vec<Value>> {
    let last: Option<String> = w
        .conn()
        .query_row(
            "SELECT payload_json FROM events WHERE kind = 'work_discovery_scanned'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let last: Value = last
        .and_then(|p| serde_json::from_str(&p).ok())
        .unwrap_or_default();
    let before = last["stalled"].as_array().cloned().unwrap_or_default();
    let entry = |kind: &str, reference: &str, title: &Value, at: &str| {
        let told = before.iter().any(|b| {
            b["kind"] == kind
                && b["ref"] == reference
                && b["last_update"] == at
                && b["told"] == json!(true)
        });
        json!({"kind": kind, "ref": reference, "title": title, "last_update": at, "told": told})
    };
    let mut out = Vec::new();
    if o.scan.is_ok() {
        let mut st = w.conn().prepare(
            "SELECT (julianday('now') - julianday(?1)) * 86400000.0 >= ?2
                AND NOT EXISTS (SELECT 1 FROM runs r
                    JOIN json_each(CASE WHEN json_valid(r.issue_refs) THEN r.issue_refs
                                        ELSE '[]' END) j
                    JOIN json_each(?3) n ON n.value = j.value
                    WHERE r.status NOT IN ('completed', 'abandoned'))",
        )?;
        for i in o.issues.iter().filter(|i| !i.aside) {
            let in_runs = json!(i.in_runs).to_string();
            // No time that can be read: NULL, not a stall.
            let stalled: Option<bool> = st.query_row(
                rusqlite::params![i.updated_at, after.issue_ms, in_runs],
                |r| r.get(0),
            )?;
            if stalled == Some(true) {
                out.push(entry("issue", &i.reference, &i.title, &i.updated_at));
            }
        }
    }
    out.extend(
        before
            .iter()
            .filter(|b| {
                let r = b["ref"].as_str().unwrap_or("");
                let repo = r.rsplit_once('#').map_or(r, |(repo, _)| repo);
                b["kind"] == "issue"
                    && (o.scan.is_err()
                        || o.unread.contains(repo) && !o.issues.iter().any(|i| i.reference == r))
            })
            .cloned(),
    );
    // A run waiting only for the person or for a landing is listed for them already.
    let mut st = w.conn().prepare(&format!(
        "SELECT task_id, title, at FROM (
           SELECT r.task_id, r.title,
                  coalesce((SELECT max(e.occurred_at) FROM events e WHERE e.run_id = r.id),
                           r.dispatched_at) AS at
           FROM runs r
           WHERE r.status NOT IN ('completed', 'abandoned') AND NOT coalesce({}, 0))
         WHERE (julianday('now') - julianday(at)) * 86400000.0 >= ?1",
        super::belt::WAITING
    ))?;
    let runs: Vec<(String, String, String)> = st
        .query_map([after.run_ms], |r| r.try_into())?
        .collect::<std::result::Result<_, _>>()?;
    for (task, title, at) in &runs {
        out.push(entry("run", task, &json!(title), at));
    }
    out.sort_by_key(|e| e["last_update"].as_str().unwrap_or("").to_string());
    Ok(out)
}

/// The notice of the stalls not told yet, if any, marking those it names as told.
fn stall_notice(stalls: &mut [Value]) -> Option<String> {
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    let mut new: Vec<&mut Value> = stalls
        .iter_mut()
        .filter(|e| e["told"] != json!(true))
        .collect();
    let n = new.len();
    if n == 0 {
        return None;
    }
    let mut out = vec![format!("Triage found stalls not told before: {n}.")];
    for e in new.iter_mut().take(STALLS_TOLD_MAX) {
        e["told"] = json!(true);
        let (what, silent) = match e["kind"].as_str() {
            Some("run") => ("Run", "no event since"),
            _ => ("Issue", "not updated since"),
        };
        out.push(format!(
            "{what} {} {}: {silent} {}.",
            s(&e["ref"]),
            s(&e["title"]),
            s(&e["last_update"])
        ));
    }
    if n > STALLS_TOLD_MAX {
        out.push(format!("+{} more at a later scan.", n - STALLS_TOLD_MAX));
    }
    out.push(
        "File each as an Issue labelled triage with the skill makiba:issue (a followup, Triage: now, label triage), with the time above as its evidence, unless an open Issue labelled triage already names it."
            .into(),
    );
    Some(out.join("\n"))
}

// ---- the backlog Issues whose condition the secretary checks (Issue 851) -------------------------

/// The scan's `backlog_checks`: an entry `{ref, title, condition, told_at}` for each open backlog
/// Issue read that no open run names, its `told_at` carried from the previous list's entry of the
/// same ref and condition; then the previous entries of a repository not read whole whose Issue
/// was not read again, or the whole previous list after a failed scan, as they were. Also the
/// positions of the entries due: read in this scan, never told or told at least `recheck_ms`
/// ago. A carried entry is never due.
fn backlog_checks(
    w: &StateWriter,
    o: &Outcome,
    recheck_ms: i64,
) -> Result<(Vec<Value>, Vec<usize>)> {
    let last: Option<String> = w
        .conn()
        .query_row(
            "SELECT payload_json FROM events WHERE kind = 'work_discovery_scanned'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let last: Value = last
        .and_then(|p| serde_json::from_str(&p).ok())
        .unwrap_or_default();
    let before = last["backlog_checks"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if o.scan.is_err() {
        return Ok((before, Vec::new()));
    }
    let mut named = w.conn().prepare(
        "SELECT EXISTS (SELECT 1 FROM runs r
            JOIN json_each(CASE WHEN json_valid(r.issue_refs) THEN r.issue_refs
                                ELSE '[]' END) j
            JOIN json_each(?1) n ON n.value = j.value
            WHERE r.status NOT IN ('completed', 'abandoned'))",
    )?;
    let mut old = w
        .conn()
        .prepare("SELECT (julianday('now') - julianday(?1)) * 86400000.0 >= ?2")?;
    let (mut out, mut due) = (Vec::new(), Vec::new());
    for i in o.issues.iter().filter(|i| i.backlog) {
        let in_runs = json!(i.in_runs).to_string();
        if named.query_row([in_runs], |r| r.get::<_, bool>(0))? {
            continue;
        }
        let condition = json!(i.taken_up_when);
        let told_at = before
            .iter()
            .find(|b| b["ref"] == json!(i.reference) && b["condition"] == condition)
            .map(|b| b["told_at"].clone())
            .unwrap_or(Value::Null);
        // A time that cannot be read is due, as one never told.
        let is_due = match told_at.as_str() {
            None => true,
            Some(at) => old
                .query_row(rusqlite::params![at, recheck_ms], |r| {
                    r.get::<_, Option<bool>>(0)
                })?
                .unwrap_or(true),
        };
        if is_due {
            due.push(out.len());
        }
        out.push(
            json!({"ref": i.reference, "title": i.title, "condition": condition,
                        "told_at": told_at}),
        );
    }
    out.extend(before.into_iter().filter(|b| {
        let r = b["ref"].as_str().unwrap_or("");
        let repo = r.rsplit_once('#').map_or(r, |(repo, _)| repo);
        o.unread.contains(repo) && !o.issues.iter().any(|i| i.reference == r)
    }));
    Ok((out, due))
}

/// The notice of the backlog Issues due, if any: never told first, then the longest untold, then
/// by repository and number; at most `BACKLOG_TOLD_MAX`, each marked told now.
fn backlog_notice(
    w: &StateWriter,
    checks: &mut [Value],
    mut due: Vec<usize>,
    recheck_ms: i64,
) -> Result<Option<String>> {
    let n = due.len();
    if n == 0 {
        return Ok(None);
    }
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    let key = |e: &Value| {
        let r = s(&e["ref"]);
        let (repo, num) = r.rsplit_once('#').unwrap_or((r.as_str(), ""));
        (
            !e["told_at"].is_null(),
            s(&e["told_at"]),
            repo.to_string(),
            num.parse::<i64>().unwrap_or(i64::MAX),
        )
    };
    due.sort_by_key(|&i| key(&checks[i]));
    let now: String =
        w.conn()
            .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| {
                r.get(0)
            })?;
    let mut out = vec![format!(
        "Triage found backlog Issues whose condition to check: {n}."
    )];
    for &i in due.iter().take(BACKLOG_TOLD_MAX) {
        let e = &mut checks[i];
        e["told_at"] = json!(now);
        let what = match e["condition"].as_str() {
            Some(c) => format!("taken up when {c}."),
            None => "no `Taken up when:` line.".into(),
        };
        out.push(format!("Issue {} {}: {what}", s(&e["ref"]), s(&e["title"])));
    }
    if n > BACKLOG_TOLD_MAX {
        out.push(format!("+{} more at a later scan.", n - BACKLOG_TOLD_MAX));
    }
    const DAY_MS: i64 = 24 * 60 * 60 * 1000;
    let days = ((recheck_ms + DAY_MS - 1) / DAY_MS).max(1);
    out.push(format!(
        "Check each condition against the record. Where one holds and no range takes the Issue, bring the person the lift (the line `Triage: now` in place of `Triage: backlog`, and the label backlog removed), with the evidence; the next range then takes it like any other Issue. An Issue left backlog is told again after {days} days."
    ));
    Ok(Some(out.join("\n")))
}

// ---- the heads whose CI failed, then passed after a rerun (Issue 1453) ---------------------------

/// What the key of such a head starts with in the scan's diagnostics.
const CI_KEY: &str = "ci_passed_after_rerun:";

/// How far back the failed and the passed result are looked for.
const CI_WINDOW: &str = "-7 days";

/// The heads of `repos` with a failed `ci_completed`, a `ci_rerun` after it and then a passed
/// `ci_completed`, all in the last 7 days, in the order they passed, each with the newest failed
/// result before the pass as its evidence. makibad writes these events itself, so their ids are
/// their order. The failure an `acceptance_approved` of the head answers is not one: that check
/// fails by construction until the owner approves it, and then passes.
fn ci_passed_after_rerun(c: &Connection, repos: &[String]) -> rusqlite::Result<Vec<Value>> {
    let mut st = c.prepare(
        "SELECT kind, occurred_at, payload_json FROM events
         WHERE kind IN ('ci_completed', 'ci_rerun', 'acceptance_approved')
           AND julianday(occurred_at) >= julianday('now', ?1)
         ORDER BY id",
    )?;
    let rows = st.query_map([CI_WINDOW], |r| <(String, String, String)>::try_from(r))?;
    // By repository, pull request and head: the failed result, when, and whether it was rerun.
    let mut failed = HashMap::<(String, i64, String), (Value, String, bool)>::new();
    let mut out = Vec::new();
    for row in rows {
        let (kind, at, text) = row?;
        let p: Value = serde_json::from_str(&text).unwrap_or_default();
        let head = match kind.as_str() {
            "acceptance_approved" => &p["head"],
            _ => &p["head_oid"],
        };
        let (Some(repo), Some(pr), Some(head)) =
            (p["repo"].as_str(), p["pr"].as_i64(), head.as_str())
        else {
            continue;
        };
        let repo = repo.to_lowercase();
        if !repos.contains(&repo) {
            continue;
        }
        let key = (repo, pr, head.to_string());
        match (kind.as_str(), p["status"].as_str()) {
            ("ci_rerun", _) => {
                if let Some(f) = failed.get_mut(&key) {
                    f.2 = true;
                }
            }
            ("acceptance_approved", _) => {
                failed.remove(&key);
            }
            (_, Some("failed")) => {
                failed.insert(key, (p, at, false));
            }
            (_, Some("passed")) => {
                if let Some((f, failed_at, true)) = failed.remove(&key) {
                    let (repo, pr, head) = key;
                    out.push(json!({
                        "repo": repo, "pr": pr, "head_oid": head,
                        "fail_count": f["fail_count"], "total_checks": f["total_checks"],
                        "run_attempts": f["run_attempts"],
                        "failed_at": failed_at, "passed_at": at,
                    }));
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

fn ci_key(f: &Value) -> String {
    let s = |k: &str| f[k].as_str().unwrap_or("");
    format!("{CI_KEY}{}#{}@{}", s("repo"), f["pr"], s("head_oid"))
}

/// The keys of these heads already in a notice: every notice of the window, not the last one
/// only, since a scan that could not find a repository lists none of its heads.
fn ci_told(c: &Connection) -> rusqlite::Result<BTreeSet<String>> {
    let mut st = c.prepare(
        "SELECT json_extract(payload_json, '$.diagnostics') FROM events
         WHERE kind = 'work_discovery_scanned' AND json_extract(payload_json, '$.notified') = 1
           AND julianday(occurred_at) >= julianday('now', ?1)",
    )?;
    let rows = st.query_map([CI_WINDOW], |r| r.get::<_, Option<String>>(0))?;
    let mut told = BTreeSet::new();
    for row in rows {
        let keys = row?.unwrap_or_default();
        told.extend(
            keys.split(',')
                .filter(|k| k.starts_with(CI_KEY))
                .map(str::to_string),
        );
    }
    Ok(told)
}

/// The notice's line for such a head.
fn ci_line(f: &Value) -> String {
    let s = |k: &str| f[k].as_str().unwrap_or("");
    let runs: Vec<String> = f["run_attempts"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(run, n)| format!("run {run} attempt {n}"))
        .collect();
    let runs = match runs.is_empty() {
        true => String::new(),
        false => format!("; {}", runs.join(", ")),
    };
    let head = s("head_oid");
    format!(
        "CI failed, then passed after a rerun at the same head: {}#{} at {} ({} of {} checks failed{runs}). File an Issue for it with the skill makiba:issue, with --label triage.",
        s("repo"),
        f["pr"],
        &head[..head.len().min(7)],
        f["fail_count"],
        f["total_checks"]
    )
}

/// The repositories of `ledgered` not in `unread` that hold no candidate to start (Issue 2399): a
/// candidate of a backlog Issue is none, the person's own line having put it behind everything.
fn starved_repos(
    every: &Value,
    repos: &[String],
    ledgered: &BTreeSet<String>,
    unread: &BTreeSet<String>,
    issues: &[OpenIssue],
) -> Vec<Starved> {
    let single = (repos.len() == 1).then(|| repos[0].as_str());
    let arr = |v: &Value| v.as_array().cloned().unwrap_or_default();
    // `repo#n` in lower case, the repository being that of the entry or the only one scanned.
    let key = |e: &Value| -> Option<String> {
        let repo = e["repo"].as_str().or(single)?;
        Some(format!("{repo}#{}", e["issue"].as_i64()?).to_lowercase())
    };
    let keys =
        |field: &str| -> BTreeSet<String> { arr(&every[field]).iter().filter_map(key).collect() };
    let (test_only, blocked, no_clause) = (
        keys("excluded_test_only"),
        keys("excluded_blocked"),
        keys("excluded_goal_clause_unreadable"),
    );
    let candidates: Vec<String> = arr(&every["candidates"]).iter().filter_map(key).collect();
    let mut out = Vec::new();
    for repo in ledgered.iter().filter(|r| !unread.contains(*r)) {
        let prefix = format!("{}#", repo.to_lowercase());
        let own = |k: &&String| k.starts_with(&prefix);
        let mine: Vec<&OpenIssue> = issues
            .iter()
            .filter(|i| i.reference.to_lowercase().starts_with(&prefix))
            .collect();
        let backlog: BTreeSet<String> = mine
            .iter()
            .filter(|i| i.backlog)
            .map(|i| i.reference.to_lowercase())
            .collect();
        if candidates.iter().filter(own).any(|c| !backlog.contains(c)) {
            continue;
        }
        let mut by_reason = [0; 4];
        let mut open_set = Vec::new();
        for i in &mine {
            let k = i.reference.to_lowercase();
            let slot = if i.backlog {
                0
            } else if test_only.contains(&k) {
                2
            } else if blocked.contains(&k) {
                1
            } else if no_clause.contains(&k) {
                3
            } else {
                open_set.push(format!("{k}:other"));
                continue;
            };
            open_set.push(format!(
                "{k}:{}",
                ["backlog", "blocked", "test-only", "no-clause"][slot]
            ));
            by_reason[slot] += 1;
        }
        open_set.sort();
        out.push(Starved {
            repo: repo.clone(),
            open: mine.len(),
            by_reason,
            open_set,
        });
    }
    out
}

/// The line of the pending entry of a project with nothing to start (`context_json` `stop_line`).
const STARVED_LINE: &str = "starved_project";

/// Whether the newest scan is of the makibad that runs now and of every close so far, whatever it
/// came to: no scan is due or under way that a start or a close asked for, which may find a
/// project newly starved.
pub(super) fn scan_is_current(c: &Connection) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events s
           WHERE s.id = (SELECT max(id) FROM events WHERE kind = 'work_discovery_scanned')
             AND s.id > (SELECT coalesce(max(id), 0) FROM events WHERE kind = 'dispatcher_started')
             AND coalesce(json_extract(s.payload_json, '$.through_close_id'), 0) >=
                 (SELECT coalesce(max(id), 0) FROM events WHERE kind = 'run_closed'))",
        [],
        |r| r.get(0),
    )
}

/// The projects starved at the newest scan that could tell.
pub(super) fn starved_now(c: &Connection) -> rusqlite::Result<Vec<String>> {
    let newest: Option<String> = c
        .query_row(
            "SELECT json_extract(payload_json, '$.starved') FROM events
             WHERE kind = 'work_discovery_scanned'
               AND json_type(payload_json, '$.starved') = 'array'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(newest
        .and_then(|b| serde_json::from_str(&b).ok())
        .unwrap_or_default())
}

/// Whether the entry that asks the person about project `slug` itself (`STARVED_LINE`) has no
/// answer yet.
pub(super) fn project_question(c: &Connection, slug: &str) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending
           WHERE run_id IS NULL AND status IN ('open', 'escalated', 'set_aside')
             AND json_extract(context_json, '$.stop_line') = ?1
             AND json_extract(context_json, '$.project') = ?2)",
        rusqlite::params![STARVED_LINE, slug],
        |r| r.get(0),
    )
}

/// Whether the newest scan after event `since` that could tell of project `slug` itself, and did
/// not keep its state from an older one (`starved_kept`), found it starved.
pub(super) fn starved_since(c: &Connection, slug: &str, since: i64) -> rusqlite::Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS (SELECT 1 FROM json_each(s.payload_json, '$.starved') p WHERE p.value = ?1)
         FROM events s
         WHERE s.kind = 'work_discovery_scanned' AND s.id > ?2
           AND json_type(s.payload_json, '$.starved') = 'array'
           AND NOT EXISTS (SELECT 1 FROM json_each(s.payload_json, '$.starved_kept') k
                           WHERE k.value = ?1)
         ORDER BY s.id DESC LIMIT 1",
        rusqlite::params![slug, since],
        |r| r.get(0),
    )
    .optional()?
    .unwrap_or(false))
}

/// The projects starved now, as the scan event records them, with the entries this scan raises
/// and withdraws (Issue 2399). A project is starved when its repository is, and no run of it is
/// open. It is told when it was not starved at the newest scan that could tell; a project whose
/// repository could not be read whole keeps its state from that scan, and those of the starved
/// ones that did are the second list. `None` for a failed scan.
fn starvation(w: &StateWriter, o: &Outcome) -> Result<Option<(Vec<String>, Vec<String>)>> {
    if o.scan.is_err() {
        return Ok(None);
    }
    let before = starved_now(w.conn())?;
    let mut open_run = w.conn().prepare(
        "SELECT EXISTS (SELECT 1 FROM runs r JOIN projects p ON p.id = r.project_id
                        WHERE p.slug = ?1 AND r.status NOT IN ('completed', 'failed', 'abandoned'))",
    )?;
    let (mut now, mut kept) = (Vec::new(), Vec::new());
    for (slug, repo) in &o.projects {
        if o.unread.contains(repo) {
            if before.contains(slug) {
                now.push(slug.clone());
                kept.push(slug.clone());
            }
            continue;
        }
        let starved = o.starved.iter().find(|s| s.repo.eq_ignore_ascii_case(repo));
        let running: bool = open_run.query_row([slug], |r| r.get(0))?;
        match starved {
            Some(s) if !running => {
                now.push(slug.clone());
                // Issue 2933: this entry speaks for the project's ranges too.
                super::belt::project_asked(w, slug)?;
                let now_set = json!(s.open_set).to_string();
                let declined = declined_set(w, slug)?;
                // Newly starved: told, unless a no stands on this very set. Still starved: told
                // only when the Issues changed under a no (Issue 2445).
                let ask = match (before.contains(slug), declined) {
                    (false, d) => d.as_deref() != Some(now_set.as_str()),
                    (true, Some(d)) => !d.is_empty() && d != now_set,
                    (true, None) => false,
                };
                if ask {
                    raise_starved(w, slug, s)?;
                }
            }
            _ => {
                w.conn().execute(
                    "UPDATE pending SET status = 'withdrawn',
                       context_json = json_set(context_json, '$.withdrawn_by', 'makibad')
                     WHERE run_id IS NULL AND status IN ('open', 'escalated', 'set_aside')
                       AND json_extract(context_json, '$.stop_line') = ?1
                       AND json_extract(context_json, '$.project') = ?2",
                    rusqlite::params![STARVED_LINE, slug],
                )?;
            }
        }
    }
    now.sort();
    now.dedup();
    Ok(Some((now, kept)))
}

/// The open Issues (as JSON text) the newest entry of `slug` was answered no on (Issue 2445), or
/// none when it was not answered no. An entry from before the set was kept gives an empty text,
/// which no set equals, so it is asked again on a new starvation and never on a standing one.
fn declined_set(w: &StateWriter, slug: &str) -> Result<Option<String>> {
    let last: Option<(String, Option<String>, Option<String>)> = w
        .conn()
        .query_row(
            "SELECT status, answer, json_extract(context_json, '$.open_set') FROM pending
             WHERE run_id IS NULL AND json_extract(context_json, '$.stop_line') = ?1
               AND json_extract(context_json, '$.project') = ?2
             ORDER BY id DESC LIMIT 1",
            rusqlite::params![STARVED_LINE, slug],
            |r| r.try_into(),
        )
        .optional()?;
    Ok(match last {
        Some((st, Some(a), set)) if st == "answered" && a == "no" => Some(set.unwrap_or_default()),
        _ => None,
    })
}

/// The entry for the person that `slug` has nothing to start, and the notice to the secretary,
/// who puts it to them. A yes plans work, a no leaves the project idle.
fn raise_starved(w: &StateWriter, slug: &str, s: &Starved) -> Result<()> {
    let [backlog, blocked, test_only, no_clause] = s.by_reason;
    let question = format!(
        "{slug} has no Issue makibad can start and no run open ({} open Issues in {}: backlog \
         {backlog}, blocked {blocked}, test-only {test_only}, no clause {no_clause}). Plan work \
         (yes: the secretary files a design Issue for it) or leave it idle (no)?",
        s.open, s.repo
    );
    let context = json!({
        "by": "makibad", "to": crate::spec::AGENT_PERSON, "stop_line": STARVED_LINE,
        "project": slug, "repo": s.repo, "owner": true, "open_set": s.open_set,
        "counts": format!(
            "{} open Issues in {}: backlog {backlog}, blocked {blocked}, test-only {test_only}, \
             no clause {no_clause}",
            s.open, s.repo
        ),
        "background": "makibad's scan found a readable goal ledger, no Issue it can start and no \
                       run open for this project. Nothing moves until work is proposed.",
        "if_yes": "the secretary plans work for the project: it files a design Issue for it",
        "if_no": "the project stays idle; makibad does not ask again while its open Issues and what \
                  left each out stay as they are now",
        "recommend": "Plan work.", "why": "an empty belt should be said the same day",
        "recommend_answer": "yes",
    });
    w.conn().execute(
        "INSERT INTO pending (run_id, kind, question, context_json, status)
         VALUES (NULL, 'question', ?1, ?2, 'escalated')",
        rusqlite::params![question, context.to_string()],
    )?;
    let id = w.conn().last_insert_rowid();
    super::door::notice_untasked(
        w,
        AGENT_SECRETARY,
        &format!(
            "{slug} has no Issue makibad can start and no run open; pending entry {id} is \
             escalated for the person: plan work or leave it idle. Put it to the person with its \
             link; the answer comes back to you."
        ),
    )?;
    Ok(())
}

fn record(
    w: &StateWriter,
    due: &Due,
    free: usize,
    o: &Outcome,
    (goals, repos_dir): (&Path, &Path),
    stall_after: StallAfter,
) -> Result<()> {
    let (refs, mut diag) = keys(o);
    let ci = ci_passed_after_rerun(w.conn(), &o.repos)?;
    let told = ci_told(w.conn())?;
    let ci_new: Vec<&Value> = ci.iter().filter(|f| !told.contains(&ci_key(f))).collect();
    let last: Option<(Option<String>, Option<String>)> = w
        .conn()
        .query_row(
            "SELECT json_extract(payload_json, '$.candidate_refs'),
                    json_extract(payload_json, '$.diagnostics')
             FROM events WHERE kind = 'work_discovery_scanned'
               AND json_extract(payload_json, '$.notified') = 1
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.try_into(),
        )
        .optional()?;
    let (last_refs, last_diag) = last.unwrap_or_default();
    // The rest of the diagnostics is compared without the CI findings (Issue 1453): a new one
    // notifies by itself, and one that leaves the list as its days pass does not.
    let last_rest: Option<Vec<&str>> = last_diag.as_deref().map(|d| {
        d.split(',')
            .filter(|k| !k.is_empty() && !k.starts_with(CI_KEY))
            .collect()
    });
    let changed = last_refs.as_deref() != Some(refs.as_str())
        || last_rest != Some(diag.iter().map(String::as_str).collect());
    let notify = o.scan.is_ok()
        && (!ci_new.is_empty() || ((!refs.is_empty() || !diag.is_empty()) && changed));
    if o.scan.is_ok() {
        diag.extend(ci.iter().map(ci_key));
        diag.sort();
    }
    let diagnostics = diag.join(",");
    let (status, count, cut, error) = match &o.scan {
        Ok(s) => (
            s["status"].clone(),
            s["candidate_count"].clone(),
            s["truncated_count"].clone(),
            Value::Null,
        ),
        Err(e) => (json!("error"), json!(0), json!(0), json!(e)),
    };
    let mut payload = json!({
        "trigger": due.trigger, "status": status, "through_close_id": due.through,
        "candidate_refs": refs, "diagnostics": diagnostics,
        "candidate_count": count, "truncated_count": cut, "free_workers": free,
        "repos": o.repos, "notified": notify, "error": error,
        "ci_passed_after_rerun": ci,
    });
    if let (Value::Object(p), Value::Object(more)) = (&mut payload, shown(o, goals)) {
        p.extend(more);
    }
    w.transaction(|w| {
        let mut stalled = stalls(w, o, stall_after)?;
        let stall_body = stall_notice(&mut stalled);
        payload["stalled"] = json!(stalled);
        let (mut checks, to_tell) = backlog_checks(w, o, stall_after.backlog_ms)?;
        let backlog_body = backlog_notice(w, &mut checks, to_tell, stall_after.backlog_ms)?;
        payload["backlog_checks"] = json!(checks);
        let backlog = o.issues.iter().filter(|i| i.backlog);
        payload["backlog_refs"] = json!(backlog.map(|i| &i.reference).collect::<Vec<_>>());
        payload["project_repos"] = json!(o.projects);
        // Written with the entries it raises, so a restart tells nothing twice (Issue 2399).
        if let Some((starved, kept)) = starvation(w, o)? {
            payload["starved"] = json!(starved);
            payload["starved_kept"] = json!(kept);
        }
        write_event(w, "work_discovery_scanned", "makibad", None, &payload)?;
        if notify && let Ok(scan) = &o.scan {
            let seen: BTreeSet<&str> = last_diag
                .as_deref()
                .unwrap_or("")
                .split(',')
                .filter(|l| !l.is_empty())
                .collect();
            let mut body = notice(scan, due.trigger, free, o, &seen, goals, repos_dir);
            for f in &ci_new {
                body.push('\n');
                body.push_str(&ci_line(f));
            }
            super::door::notice_untasked(w, AGENT_SECRETARY, &body)?;
        }
        // Tied to no task: a notice tied to a silent run would be an event of it (Issue 1454).
        if let Some(body) = stall_body {
            super::door::notice_untasked(w, AGENT_SECRETARY, &body)?;
        }
        if let Some(body) = backlog_body {
            super::door::notice_untasked(w, AGENT_SECRETARY, &body)?;
        }
        Ok(())
    })
}

/// What the read surface shows of a scan (Issue 256): the candidates in rank order, what was left
/// out with a reason a person can act on (one entry per project of the repository), and which
/// reads were cut short (comma list).
fn shown(o: &Outcome, goals: &Path) -> Value {
    let Ok(cut) = &o.scan else {
        return json!({"candidates": [], "left_out": [], "input_truncated": "",
                      "candidates_not_recorded": 0, "left_out_not_recorded": 0});
    };
    let scan = &o.every;
    let arr = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    let warnings = arr(&scan["dependency_warnings"]);
    let rec = &scan["recommendation"];
    let forwarded = arr(&cut["candidates"]);
    let mut candidates: Vec<Value> = arr(&scan["candidates"])
        .iter()
        .map(|c| {
            let one = c.as_object().cloned().unwrap_or_default();
            let mut why = vec![s(&wd::make_recommendation(&[one])["reason"])];
            // The qualifiers the notice shows: a dependency only treated as resolved.
            let assumed: Vec<String> = arr(&c["signals"])
                .iter()
                .map(s)
                .filter(|g| g.contains("un-scanned") || g.contains("treated resolved"))
                .collect();
            // The facts of `why`, for the screen to say in the person's language (Issue 1540).
            // Not recorded for an assumed dependency, which the screen has no words for (this
            // scan makes none), so that the screen shows `why` whole.
            let say_facts = assumed.is_empty();
            why.extend(assumed);
            let lines: Vec<String> = warnings
                .iter()
                .filter(|d| d["repo"] == c["repo"] && d["issue"] == c["issue"])
                .map(|d| s(&d["line"]))
                .collect();
            why.extend(lines.iter().map(|l| format!("dependency line not read: {l}")));
            let clause = &c["goal_clause"];
            let mut row = json!({"repo": c["repo"], "issue": c["issue"], "title": c["title"],
                   "clause_id": clause["id"], "clause_heading": clause["heading"],
                   "why": why.join("; "), "size": c["effort"],
                   "size_estimated": c["effort_estimated"],
                   "recommended": rec["repo"] == c["repo"] && rec["issue"] == c["issue"],
                   "forwarded": forwarded.iter().any(|f| f["repo"] == c["repo"] && f["issue"] == c["issue"]),
                   "blocked_by": blocked_by(&c["repo"], &c["blocking_refs"], &json!([]), false)});
            if say_facts {
                row["why_facts"] = json!({"priority": c["priority"],
                    "recent_merge": c["unblocked_by_recent_merge"],
                    "parallel": c["parallelizable"], "lines_not_read": lines});
            }
            row
        })
        .collect();
    let mut left_out = Vec::new();
    // `title` is the Issue's as the scan read it, null for a reason of the whole repository.
    let mut leave = |repo: &Value, issue: Value, title: Value, kind: &str, reason: String| {
        let slugs: Vec<&String> = o
            .projects
            .iter()
            .filter(|(_, r)| repo.as_str().is_some_and(|x| x.eq_ignore_ascii_case(r)))
            .map(|(p, _)| p)
            .collect();
        let entry = |p: Value| {
            json!({"project": p, "repo": repo, "issue": issue, "title": title, "kind": kind,
                   "reason": reason})
        };
        if slugs.is_empty() {
            left_out.push(entry(Value::Null));
        }
        left_out.extend(slugs.into_iter().map(|p| entry(json!(p))));
    };
    let gr = &scan["goal_rank"];
    for u in arr(&gr["goal_unset_repos"]) {
        let reason = format!(
            "no goal ledger, so the ready Issues of it ({}) are not ranked; use the skill makiba:goal-setup, which places {}/{}.md with the goal tool (format in docs/goals.md)",
            u["candidate_count"],
            goals.display(),
            s(&u["repo"])
        );
        leave(
            &u["repo"],
            Value::Null,
            Value::Null,
            "no_goal_ledger",
            reason,
        );
    }
    for e in arr(&gr["goal_errors"]) {
        let reason = format!(
            "the goal ledger cannot be used: {}; fix it with the skill makiba:goal-setup",
            s(&e["error"])
        );
        leave(
            &e["repo"],
            Value::Null,
            Value::Null,
            "goal_ledger_error",
            reason,
        );
    }
    for b in arr(&scan["excluded_blocked"]) {
        let (issue, title) = (b["issue"].clone(), b["title"].clone());
        if arr(&b["blocking_refs"]).is_empty() {
            let reason =
                "put aside by a blocked or on-hold label; remove the label to bring it back";
            leave(&b["repo"], issue, title, "put_aside", reason.into());
        } else {
            let reason = format!("held by {}", s(&b["note"]));
            leave(&b["repo"], issue, title, "blocked", reason);
        }
    }
    for d in arr(&scan["excluded_dependency_unreadable"]) {
        let reason = match d["lookup_error"].as_str() {
            Some(e) => format!(
                "a dependency of another repository could not be read: {}: {e}; it is read again at the next scan",
                s(&d["line"])
            ),
            None => format!(
                "a dependency line is not in the one form: \"{}\"; write it as Depends on #<n> (one keyword, Issue numbers, nothing else on the line), or remove it",
                s(&d["line"])
            ),
        };
        leave(
            &d["repo"],
            d["issue"].clone(),
            d["title"].clone(),
            "dependency_unreadable",
            reason,
        );
    }
    for d in arr(&scan["excluded_goal_clause_unreadable"]) {
        let reason = format!(
            "goal clause not in the form `- G<number> ...`: \"{}\"; write it as one list line - G<number> <heading>, from the project's goal ledger",
            s(&d["line"])
        );
        leave(
            &d["repo"],
            d["issue"].clone(),
            d["title"].clone(),
            "goal_clause_unreadable",
            reason,
        );
    }
    for d in arr(&scan["excluded_needs_person"]) {
        leave(
            &d["repo"],
            d["issue"].clone(),
            d["title"].clone(),
            "needs_person",
            format!("{NEEDS_PERSON_REASON}{}", s(&d["line"])),
        );
    }
    for b in &o.built {
        let reason = format!(
            "built by merged pull request #{} ({}); close the Issue instead of dispatching it",
            b.pr, b.how
        );
        leave(
            &json!(b.repo),
            json!(b.issue),
            b.title.clone(),
            "built_by_merged_pr",
            reason,
        );
    }
    for slug in &o.norepo {
        left_out.push(
            json!({"project": slug, "repo": null, "issue": null, "title": null, "kind": "no_repository",
            "reason": "no GitHub repository: register it with makiba project <slug> <OWNER/NAME>"}),
        );
    }
    let input: Vec<&str> = ["open_issues", "open_prs", "base_merges", "naming_merges"]
        .into_iter()
        .filter(|k| scan["input_truncated"][*k] == json!(true))
        .collect();
    let over = |v: &mut Vec<Value>| {
        let n = v.len().saturating_sub(RECORD_MAX);
        v.truncate(RECORD_MAX);
        n
    };
    // Issue 2386: the blockers of each entry whose blockers the scan read, null for every other
    // entry. A repository whose goal ledger is missing or cannot be used ranks none of its
    // Issues, so no blocker of one is the last thing holding it back. Matched by the repository's
    // name; the error of an unknown repository (no name) holds only an entry with no name.
    let ledger_holds = |repo: &Value| {
        ["goal_unset_repos", "goal_errors"].iter().any(|k| {
            arr(&gr[*k])
                .iter()
                .any(|u| match (u["repo"].as_str(), repo.as_str()) {
                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                    (None, None) => true,
                    _ => false,
                })
        })
    };
    let find = |list: &str, e: &Value| {
        arr(&scan[list])
            .into_iter()
            .find(|b| b["repo"] == e["repo"] && b["issue"] == e["issue"])
    };
    for e in &mut left_out {
        e["blocked_by"] = match e["kind"].as_str() {
            Some("blocked" | "put_aside") => find("excluded_blocked", e).map(|b| {
                let held = !arr(&b["held_besides"]).is_empty() || ledger_holds(&b["repo"]);
                blocked_by(
                    &b["repo"],
                    &b["all_blocking_refs"],
                    &b["blocking_refs"],
                    held,
                )
            }),
            Some("goal_clause_unreadable") => find("excluded_goal_clause_unreadable", e)
                .map(|b| blocked_by(&b["repo"], &b["blocking_refs"], &json!([]), true)),
            _ => None,
        }
        .unwrap_or(Value::Null);
    }
    // What a `needs_person` entry waits for, apart from its sentence, for the screen's count.
    for e in left_out.iter_mut().filter(|e| e["kind"] == "needs_person") {
        e["what"] = json!(
            e["reason"]
                .as_str()
                .and_then(|r| r.strip_prefix(NEEDS_PERSON_REASON))
                .unwrap_or("")
        );
    }
    let (nc, nl) = (over(&mut candidates), over(&mut left_out));
    json!({"candidates": candidates, "left_out": left_out, "input_truncated": input.join(","),
           "candidates_not_recorded": nc, "left_out_not_recorded": nl})
}

/// The blockers of an Issue of `repo` as the read surface shows them (Issue 2386): each ref of
/// `refs` (a bare number, of `repo`, or `"owner/name#N"`) as `{repo, issue, open, alone}`. `open`:
/// it is among `open_refs`, the blockers the scan read as open. `alone`: it is the Issue's one open
/// blocker and nothing else the scan reads from the Issue or its repository's goal ledger holds
/// the Issue back (`held`: a label, a `Test only:` line, a goal clause it cannot read, a missing or
/// unusable goal ledger). Not foreseen: a merged pull request that already built the Issue, which
/// `scan` searches for only among the candidates.
fn blocked_by(repo: &Value, refs: &Value, open_refs: &Value, held: bool) -> Value {
    let open_refs = open_refs.as_array().map_or(&[][..], Vec::as_slice);
    let open_count = open_refs.len();
    let rows: Vec<Value> = refs
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter_map(|r| {
            let (owner_repo, issue) = match (r.as_i64(), r.as_str()) {
                (Some(n), _) => (repo.clone(), n),
                (None, Some(s)) => {
                    let (o, n) = s.rsplit_once('#')?;
                    (json!(o), n.parse().ok()?)
                }
                _ => return None,
            };
            let open = open_refs.contains(r);
            Some(json!({"repo": owner_repo, "issue": issue, "open": open,
                        "alone": open && open_count == 1 && !held}))
        })
        .collect();
    json!(rows)
}

/// The start of the reason of a `needs_person` entry (Issue 2397); what follows is what it needs.
const NEEDS_PERSON_REASON: &str = "waits for the person: ";

/// At most this many candidates, and as many entries left out, are recorded per scan.
const RECORD_MAX: usize = 100;

/// The notice: every candidate in the scan's order with the clause it names, the qualifiers the
/// scan attached, and the diagnostics not in the last notice (`seen`).
fn notice(
    scan: &Value,
    trigger: &str,
    free: usize,
    o: &Outcome,
    seen: &BTreeSet<&str>,
    goals: &Path,
    repos_dir: &Path,
) -> String {
    let arr = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    let candidates = arr(&scan["candidates"]);
    let head = if trigger == INTERVAL {
        "Triage at its interval"
    } else {
        "Triage after a close"
    };
    let mut out = vec![match candidates.len() {
        0 => format!("{head}: no candidates (free workers: {free})."),
        1 => format!("{head}: 1 candidate (free workers: {free})."),
        n => format!("{head}: {n} candidates (free workers: {free})."),
    }];
    let mut listed: Vec<String> = Vec::new();
    for c in &candidates {
        let repo = s(&c["repo"]);
        let clause = match &c["goal_clause"] {
            Value::Object(k) => format!(
                "{} {}",
                k.get("id").map(s).unwrap_or_default(),
                k.get("heading").map(s).unwrap_or_default()
            ),
            _ => "names no clause".into(),
        };
        out.push(format!(
            "{}. {repo}#{} {} - {clause}",
            c["rank"],
            c["issue"],
            s(&c["title"])
        ));
        let est = |k: &str| {
            if c[k] == json!(true) {
                " (estimated)"
            } else {
                ""
            }
        };
        let par = if c["parallelizable"] == json!(true) {
            "parallelizable"
        } else {
            "not parallelizable"
        };
        out.push(format!(
            "   priority {}, effort {}{}, {par}{}",
            s(&c["priority"]),
            s(&c["effort"]),
            est("effort_estimated"),
            est("parallelizable_estimated")
        ));
        out.push(format!("   {}", s(&c["summary"])));
        for sig in arr(&c["signals"]).iter().map(s) {
            if sig.contains("un-scanned") || sig.contains("treated resolved") {
                out.push(format!("   {sig}"));
            }
        }
        if !listed.contains(&repo) {
            listed.push(repo);
        }
    }
    if let Some(n) = scan["truncated_count"].as_u64().filter(|n| *n > 0) {
        out.push(format!("+{n} more not listed."));
    }
    let gr = &scan["goal_rank"];
    for g in arr(&gr["goals"]) {
        if listed.contains(&s(&g["repo"])) {
            let heads: Vec<String> = arr(&g["clauses"])
                .iter()
                .map(|k| format!("{} {}", s(&k["id"]), s(&k["heading"])))
                .collect();
            out.push(format!(
                "Clauses of {}: {}.",
                s(&g["repo"]),
                heads.join("; ")
            ));
        }
    }
    for sig in arr(&gr["signals"]) {
        out.push(format!("Goal signal: {}", s(&sig)));
    }
    // Issues of a project that has a ledger but name no clause of it: the ledger may need a clause.
    for g in arr(&gr["goals"]) {
        let repo = s(&g["repo"]);
        let n = candidates
            .iter()
            .filter(|c| s(&c["repo"]) == repo && !c["goal_clause"].is_object())
            .count();
        if n > 0 {
            out.push(format!(
                "{n} listed Issues of {repo} match no clause of its ledger: the skill makiba:goal-setup can add or revise clauses."
            ));
        }
    }
    // An Issue left out as `dependency_unreadable` has a line of its own (Issue 784), shown while
    // its key is not in the last notice: a warning of the same line in this notice would name it
    // twice (Issue 1076). A warning of another line, or one whose left-out line is not shown
    // again, keeps its line.
    let shown: Vec<(String, Value, String)> = arr(&scan["excluded_dependency_unreadable"])
        .iter()
        .filter(|d| {
            let key = format!("dependency_unreadable:{}#{}", s(&d["repo"]), d["issue"]);
            !seen.contains(key.as_str())
        })
        .map(|d| (s(&d["repo"]), d["issue"].clone(), s(&d["line"])))
        .collect();
    for d in arr(&scan["dependency_warnings"]) {
        if shown.contains(&(s(&d["repo"]), d["issue"].clone(), s(&d["line"]))) {
            continue;
        }
        out.push(format!(
            "Dependency warning: {}#{}: {}",
            s(&d["repo"]),
            d["issue"],
            s(&d["line"])
        ));
    }
    let t = &scan["input_truncated"];
    let cut: Vec<&str> = [
        ("open_issues", "open Issues"),
        ("open_prs", "open PRs"),
        ("base_merges", "base merges"),
        ("naming_merges", "merges naming an Issue"),
    ]
    .iter()
    .filter(|(k, _)| t[*k] == json!(true))
    .map(|(_, n)| *n)
    .collect();
    if !cut.is_empty() {
        out.push(format!(
            "Input truncated (some rows unseen): {}.",
            cut.join(", ")
        ));
    }
    let new = |key: String| !seen.contains(key.as_str());
    for u in arr(&gr["goal_unset_repos"]) {
        let r = s(&u["repo"]);
        if new(format!("unset:{r}")) {
            out.push(format!(
                "No goal ledger: {r} ({} candidates). Use the skill makiba:goal-setup, which places {}/{r}.md with the goal tool (format in docs/goals.md).",
                u["candidate_count"],
                goals.display()
            ));
        }
    }
    for e in arr(&gr["goal_errors"]) {
        let r = s(&e["repo"]);
        if new(format!("error:{r}")) {
            out.push(format!(
                "Goal ledger error: {r}: {}. Fix it with the skill makiba:goal-setup.",
                s(&e["error"])
            ));
        }
    }
    for slug in &o.norepo {
        if new(format!("norepo:{slug}")) {
            out.push(format!(
                "No GitHub repository: project {slug} (no origin URL, and no github.com remote origin in {}).",
                repos_dir.join(slug).display()
            ));
        }
    }
    for (key, line) in left_out_keys(scan, &o.built) {
        if new(key) {
            out.push(line);
        }
    }
    out.join("\n")
}

#[cfg(test)]
pub(super) mod tests {
    use super::owner_repo_from_url as f;

    /// A scan of project `p` with what it records of starvation: starved, or its repository was
    /// not read. The scan's event id.
    pub(in crate::daemon) fn starved_scan(w: &crate::db::writer::StateWriter, unread: bool) -> i64 {
        let o = super::Outcome {
            scan: Ok(serde_json::json!({})),
            repos: vec!["o/p".into()],
            norepo: Vec::new(),
            projects: vec![("p".into(), "o/p".into())],
            every: serde_json::Value::Null,
            built: Vec::new(),
            issues: Vec::new(),
            unread: unread.then(|| "o/p".to_string()).into_iter().collect(),
            starved: (!unread)
                .then(|| super::Starved {
                    repo: "o/p".into(),
                    open: 1,
                    by_reason: [1, 0, 0, 0],
                    open_set: vec!["1 backlog".into()],
                })
                .into_iter()
                .collect(),
        };
        let (starved, kept) = super::starvation(w, &o).unwrap().unwrap();
        let found = serde_json::json!({"starved": starved, "starved_kept": kept,
                                       "through_close_id": 1_000_000});
        w.append_event(&crate::db::writer::NewEvent {
            kind: "work_discovery_scanned",
            actor: Some("makibad"),
            payload: Some(&found),
            ..Default::default()
        })
        .unwrap()
    }

    /// Issue 2933: a project starved once and not read since stays starved, but no scan of it says
    /// so any more.
    #[test]
    fn a_scan_that_did_not_read_a_project_says_nothing_new_of_it() {
        let (_dir, w) = crate::daemon::belt::tests::org();
        let scan = |unread| starved_scan(&w, unread);
        let since = |event| super::starved_since(w.conn(), "p", event).unwrap();
        let first = scan(false);
        assert!(since(0));
        scan(true);
        scan(true);
        assert_eq!(super::starved_now(w.conn()).unwrap(), ["p"]);
        assert!(since(0), "the first scan still says so");
        assert!(!since(first), "none after it does");
    }

    /// Issue 317: a `git` that does not answer is ended at the timeout, and the answer is none.
    #[test]
    fn a_stalled_git_is_ended_at_the_timeout() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let git = dir.path().join("git");
        std::fs::write(&git, "#!/bin/sh\nexec sleep 30\n").unwrap();
        std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
        let started = std::time::Instant::now();
        let r = super::repo_with_git(
            &git.display().to_string(),
            "p",
            None,
            dir.path(),
            Some(std::time::Duration::from_millis(300)),
        );
        assert_eq!(r, None);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        // A URL needs no git at all.
        let url = Some("https://github.com/o/r");
        assert_eq!(
            super::repo_with_git("/nonexistent/git", "p", url, dir.path(), None),
            Some("o/r".into())
        );
    }

    #[test]
    fn a_github_url_gives_its_owner_and_repository() {
        for u in [
            "https://github.com/Suisya-Systems/Makiba",
            "https://github.com/suisya-systems/makiba.git",
            "git@github.com:suisya-systems/makiba.git",
            "ssh://git@github.com/suisya-systems/makiba/",
        ] {
            assert_eq!(f(u).as_deref(), Some("suisya-systems/makiba"), "{u}");
        }
        for u in [
            "",
            "/srv/repo",
            "https://gitlab.com/o/r",
            "https://github.com/o",
            "https://notgithub.com/team/project.git",
            "git@notgithub.com:team/project.git",
            "https://github.com.evil.example/o/r",
        ] {
            assert_eq!(f(u), None, "{u}");
        }
    }

    /// Issue 745: which merged pull requests name Issue 94 of `o/built` as built.
    #[test]
    fn a_merged_pr_names_an_issue_of_its_repository_as_built() {
        let pr = |title: &str, body: &str| serde_json::json!({"title": title, "body": body});
        let how = |p: &serde_json::Value| super::built_how(p, 94, "o/built");
        for p in [
            pr("Do it (#94)", ""),
            pr("Do it (o/Built#94)", ""),
            pr("Do it", "Closes #94"),
            pr("Do it", "Closes o/built#94"),
            pr("Do it", "Fixes https://github.com/o/built/issues/94"),
        ] {
            assert!(how(&p).is_some(), "{p}");
        }
        for p in [
            pr("Port it (other/repo-#94)", ""),
            pr("Port it (other/repo.#94)", ""),
            pr("Port it (o/other#94)", ""),
            pr("Do it (#945)", ""),
            pr("Do it", "Closes o/other#94"),
            pr("Do it", "This does not close #94 yet."),
            pr("Do it", "Refs #94"),
        ] {
            assert_eq!(how(&p), None, "{p}");
        }
    }
}
