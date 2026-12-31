//! The read of a range: what it takes, dependencies, the clone checks, the jobs, and the read of its Issues and pull requests.

use crate::daemon::gh::{GhError, run_gh};
use crate::daemon::issue_authors;
use crate::daemon::request_mark::{self, Origins};
use crate::db::Result;
use crate::db::writer::StateWriter;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use crate::daemon::belt::admission::{local_refs_on_lines, record};
use crate::daemon::belt::fill::{count, current_pr_sql, is_current_pr_sql};
use crate::daemon::belt::lane::is_lane;
use crate::daemon::belt::verb::{Answer, Closed, closed_since, newest_complete_read, read_closed};
use crate::daemon::belt::{CHAIN, ISSUE_LIMIT, PR_LIMIT, RETRY_MS, event, in_clone};

// ---- the read --------------------------------------------------------------------------------

/// The condition of a range: words joined by AND (belt.md 2.1).
#[derive(Clone, Debug, Default)]
pub struct Takes(pub(super) Vec<Cond>);

#[derive(Clone, Debug)]
pub(super) enum Cond {
    Label(String),
    NoLabel(String),
    Milestone(String),
    ClauseAtMost(u32),
    /// Every open Issue: the scope of a triage lane that names no Issues and no condition (Issue
    /// 1430). Not a word of `takes`; the read sets it.
    Every,
}

impl Takes {
    pub fn parse(text: &str) -> std::result::Result<Takes, String> {
        let mut out = Vec::new();
        for word in text.split_whitespace() {
            let (k, v) = word
                .split_once(':')
                .filter(|(_, v)| !v.is_empty())
                .ok_or_else(|| format!("takes: {word:?} is not <key>:<value>"))?;
            out.push(match k {
                "label" => Cond::Label(v.to_lowercase()),
                "no-label" => Cond::NoLabel(v.to_lowercase()),
                "milestone" => Cond::Milestone(v.to_string()),
                "clause" => Cond::ClauseAtMost(
                    v.strip_prefix("<=G")
                        .and_then(|n| n.parse().ok())
                        .ok_or_else(|| format!("takes: {word:?}: the form is clause:<=G<n>"))?,
                ),
                _ => {
                    return Err(format!(
                        "takes: {k:?} is not label, no-label, milestone or clause"
                    ));
                }
            });
        }
        Ok(Takes(out))
    }

    /// An empty condition matches nothing: such a range is its list alone.
    pub(super) fn matches(&self, issue: &Value) -> bool {
        if self.0.is_empty() {
            return false;
        }
        let labels = crate::work_discovery::refs::label_names(issue);
        self.0.iter().all(|c| match c {
            Cond::Label(l) => labels.contains(l),
            Cond::NoLabel(l) => !labels.contains(l),
            Cond::Milestone(m) => issue["milestone"]["title"].as_str() == Some(m.as_str()),
            Cond::ClauseAtMost(n) => {
                crate::work_discovery::goals::named_clause(issue_authors::body_to_match(issue))
                    .is_some_and(|c| c <= *n)
            }
            Cond::Every => true,
        })
    }

    /// Whether the read looks further at an Issue this condition takes (its merges, its
    /// dependencies): with `Every`, only one that names a goal clause, the only kind a lane can
    /// admit; the others are listed, left out, without a lookup of their own.
    pub(super) fn worth_reading(&self, issue: &Value) -> bool {
        self.matches(issue)
            && (!self.0.iter().any(|c| matches!(c, Cond::Every))
                || crate::work_discovery::goals::named_clause(issue["body"].as_str().unwrap_or(""))
                    .is_some())
    }
}

/// The Issues of the repository `repo` (`owner/name`) the body depends on, read by the one parser
/// of dependency lines (`work_discovery::refs::dependency_lines`, Issue 356): every keyword
/// (`Blocked by`, `Depends on`, `Requires`) behind any Markdown lead, and inside a line; and the
/// Issues of other repositories it depends on (`owner/name` as first written, each once whatever
/// its case), whose state the read looks up by itself (Issue 1160). `Err` says why they cannot be
/// read: a dependency line not read whole.
pub(super) type Deps = (Vec<i64>, Vec<(String, i64)>);
pub(super) fn dependencies(body: &str, repo: &str) -> std::result::Result<Deps, String> {
    let d = crate::work_discovery::refs::dependency_lines(body);
    if let Some(line) = d.unreadable {
        return Err(line);
    }
    let (mut home, mut other) = (d.home, Vec::<(String, i64)>::new());
    for (r, n) in d.cross {
        if r.eq_ignore_ascii_case(repo) {
            home.push(n);
        } else if !other
            .iter()
            .any(|(o, m)| *m == n && o.eq_ignore_ascii_case(&r))
        {
            other.push((r, n));
        }
    }
    home.sort_unstable();
    home.dedup();
    Ok((home, other))
}

/// The Issues of the project an admitted candidate's body depends on: its home refs and the cross
/// refs naming `repo`, the project's repository as the range's read recorded it (`read_repo`). A
/// cross ref of another repository names no Issue a run of the project can carry (Issue 1160).
/// With no `repo` known every cross ref is read as home.
pub(super) fn admitted_dependencies(body: &str, repo: Option<&str>) -> Vec<i64> {
    let d = crate::work_discovery::refs::dependency_lines(body);
    let mut out = d.home;
    out.extend(
        d.cross
            .into_iter()
            .filter(|(r, _)| repo.is_none_or(|repo| r.eq_ignore_ascii_case(repo)))
            .map(|(_, n)| n),
    );
    out.sort_unstable();
    out.dedup();
    out
}

/// The project's repository (`owner/name`) as the newest complete read of range `id` recorded it.
pub(super) fn read_repo(c: &Connection, id: i64) -> rusqlite::Result<Option<String>> {
    c.query_row(
        "SELECT json_extract(payload_json, '$.repo') FROM events
         WHERE kind = 'range_read' AND json_valid(payload_json)
           AND json_extract(payload_json, '$.range_id') = ?1
           AND json_extract(payload_json, '$.complete') = 1
         ORDER BY id DESC LIMIT 1",
        [id],
        |r| r.get(0),
    )
    .optional()
    .map(Option::flatten)
}

/// The `#<n>` numbers of the body's lines that start with `prefix` (any case).
pub(super) fn refs_on_lines(body: &str, prefix: &str) -> Vec<i64> {
    let mut out = Vec::new();
    for line in body.lines() {
        let line = line.trim();
        if !line.to_lowercase().starts_with(prefix) {
            continue;
        }
        for part in line.split('#').skip(1) {
            let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(n) = digits.parse() {
                out.push(n);
            }
        }
    }
    out
}

/// The Issues of the open design-only waits of the runs of range `id` and the ranges it replaced
/// (their `belt_dispatched` `issue`), by number.
pub(super) fn design_waiting(c: &Connection, id: i64) -> rusqlite::Result<Vec<i64>> {
    c.prepare(&format!(
        "{CHAIN} SELECT DISTINCT CAST(json_extract(e.payload_json, '$.issue') AS INTEGER)
         FROM runs r
         JOIN events e ON e.id = (SELECT min(b.id) FROM events b WHERE b.run_id = r.id
                                  AND b.kind = 'belt_dispatched')
         WHERE r.range_id IN (SELECT id FROM chain)
           AND r.status IN ('queued', 'in_use', 'suspended', 'parked')
           AND json_extract(e.payload_json, '$.design_only') = 1
           AND json_extract(e.payload_json, '$.issue') IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM events s WHERE s.run_id = r.id
                           AND s.kind = 'ahead_settled')
         ORDER BY 1"
    ))?
    .query_map([id], |r| r.get(0))?
    .collect()
}

/// For each waiting Issue (`waiting`), the Issues its dependency lines name (`depends_on`), and
/// whether all it needs was read (`complete`: its body, its dependency lines read whole, and the
/// body of every Issue up the chains of `Follow-up of` lines above them); and those chains
/// (`<n>`: the Issues of this repository `n`'s `Follow-up of` lines name). `body` gives an Issue's
/// body, `None` when it was not read. Issue 542.
pub(super) fn design_waits(
    repo: &str,
    waiting: &[i64],
    mut body: impl FnMut(i64) -> Option<String>,
) -> (Value, Value) {
    let (mut waits, mut links) = (Map::new(), Map::new());
    for w in waiting {
        let mut complete = true;
        let deps: Vec<i64> = match body(*w) {
            None => {
                complete = false;
                Vec::new()
            }
            Some(b) => {
                let d = crate::work_discovery::refs::dependency_lines(&b);
                complete &= d.unreadable.is_none();
                let mut deps = d.home;
                deps.extend(
                    d.cross
                        .into_iter()
                        .filter(|(r, _)| r.eq_ignore_ascii_case(repo))
                        .map(|(_, n)| n),
                );
                deps.sort_unstable();
                deps.dedup();
                deps
            }
        };
        let (mut up, mut seen) = (deps.clone(), BTreeSet::new());
        while let Some(n) = up.pop() {
            if !seen.insert(n) {
                continue;
            }
            let Some(b) = body(n) else {
                complete = false;
                continue;
            };
            let parents = local_refs_on_lines(&b, "follow-up of", repo);
            if !parents.is_empty() {
                links.insert(n.to_string(), json!(parents));
            }
            up.extend(parents);
        }
        waits.insert(
            w.to_string(),
            json!({"depends_on": deps, "complete": complete}),
        );
    }
    (Value::Object(waits), Value::Object(links))
}

/// What one read is for.
pub(super) struct Spec {
    pub(super) id: i64,
    pub(super) slug: String,
    pub(super) origin: Option<String>,
    pub(super) listed: Vec<i64>,
    pub(super) takes: Takes,
    /// `follow_ups` is `inside`: the dependencies of a follow-up are read too.
    pub(super) follow_inside: bool,
    /// The Issues the range and those it replaced dispatched: a follow-up of one is the range's.
    pub(super) dispatched: BTreeSet<i64>,
    /// The accounts the project takes text from (`issue_authors::in_force`); `None` when no list
    /// is set and no account is recorded: the read asks which account makibad is signed in with.
    pub(super) authors: Option<issue_authors::Ids>,
}

/// What a read brings back from GitHub. `open` and `views` are the one table of its Issues (Issue
/// 2919): the read takes one answer for each, and everything it decides reads that one. `views`:
/// an Issue that is not open, whatever it was asked for, `None` when it could not be read. Each
/// Issue of the table is judged (`issue_authors::judge`), but for one of which the read has nothing
/// but a doubt who wrote it: it has its number alone.
pub(super) struct Fetched {
    pub(super) repo: String,
    pub(super) open: Vec<Value>,
    pub(super) prs: Vec<Value>,
    pub(super) views: BTreeMap<i64, Option<Value>>,
    /// The Issues of `Spec::dispatched` not open any more whose text is trusted.
    pub(super) parents: BTreeSet<i64>,
    /// The accounts the texts were judged by: the read counts only while they are in force.
    pub(super) authors: issue_authors::Ids,
}

impl Fetched {
    /// The Issues of the table that the read has something of.
    pub(super) fn issues(&self) -> impl Iterator<Item = (i64, &Value)> {
        let (open, views) = (self.open.iter(), self.views.iter());
        open.filter_map(|i| Some((i["number"].as_i64()?, i)))
            .chain(views.filter_map(|(n, v)| Some((*n, v.as_ref()?))))
    }
}

/// The key `read` adds to an open Issue that a merged pull request already built (Issue 782):
/// that pull request's number. It is makiba's, not a field GitHub answers.
pub(super) const BUILT_KEY: &str = "makibaBuiltByMergedPr";

/// The key `read` adds to an open Issue the range could admit that depends on Issues of other
/// repositories (Issue 1160): for each, by `<lowercased owner/name>#<n>`, `"OPEN"` or `"CLOSED"`,
/// or `{"error": <why the lookup failed>}`. It is makiba's, not a field GitHub answers.
pub(super) const OTHERS_KEY: &str = "makibaOtherDependencies";

/// The key `read` adds to an open Issue the range could admit that names other Issues or asks to
/// read the goal ledger (Issue 2454): the text its brief carries after the Issue's own, read by
/// makibad. It is makiba's, not a field GitHub answers.
pub(super) const NAMED_KEY: &str = "makibaNamedText";

/// The most Issues one read looks up by itself for the text of the Issues named.
const NAMED_VIEWS: usize = 20;

/// The answers of the read's search by an Issue's number among the merged pull requests (Issue
/// 1071), kept from one read to the next (Issue 1088), by repository (lowercased `owner/name`):
/// the window of the newest merged pull requests they were taken under, and the rows each search
/// answered, by Issue. The window is read most recently updated first with its rows' `updatedAt`,
/// so any update of a merged pull request since (the only way one comes to name an Issue) changes
/// it; a changed window drops the repository's answers.
#[derive(Default)]
pub(super) struct NamingCache {
    repos: BTreeMap<String, Naming>,
}

/// One repository's entry of `NamingCache`.
#[derive(Default)]
pub(super) struct Naming {
    /// The window the answers were taken under.
    window: Vec<Value>,
    /// The rows each search answered, by Issue.
    answers: BTreeMap<i64, Vec<Value>>,
}

impl NamingCache {
    /// Take `window` as the repository's current one: the answers taken under another are dropped.
    pub(super) fn see(&mut self, repo: &str, window: &[Value]) {
        let e = self.repos.entry(repo.to_lowercase()).or_default();
        if e.window != window {
            *e = Naming {
                window: window.to_vec(),
                answers: BTreeMap::new(),
            };
        }
    }

    /// The rows the search for `n` answered, if taken under `window`.
    pub(super) fn get(&self, repo: &str, window: &[Value], n: i64) -> Option<Vec<Value>> {
        let e = self.repos.get(&repo.to_lowercase())?;
        (e.window == window)
            .then(|| e.answers.get(&n).cloned())
            .flatten()
    }

    /// Keep the rows the search for `n` answered, unless the repository's window is no longer
    /// `window` (another read saw it change while this one searched).
    pub(super) fn put(&mut self, repo: &str, window: &[Value], n: i64, rows: Vec<Value>) {
        if let Some(e) = self.repos.get_mut(&repo.to_lowercase())
            && e.window == window
        {
            e.answers.insert(n, rows);
        }
    }
}

/// Why a read failed, whether the project cannot be read at all, and what the read had seen.
pub(super) struct Unread {
    pub(super) why: String,
    pub(super) fatal: bool,
    pub(super) seen: Option<Box<Fetched>>,
}

impl Unread {
    /// A read that failed before it had seen anything.
    pub(super) fn of((why, fatal): (String, bool)) -> Unread {
        Unread {
            why,
            fatal,
            seen: None,
        }
    }
}

pub(super) type ReadResult = std::result::Result<Fetched, Unread>;

pub(super) struct Outcome {
    pub(super) range: Option<(Spec, ReadResult)>,
    /// The account the read found makibad signed in with, when it asked.
    pub(super) account: Option<i64>,
    /// A dependency's merge found in the project's clone after a fetch of its default branch.
    pub(super) clones: Vec<InClone>,
}

/// A dependency's merge seen in the project's clone.
#[derive(Debug, PartialEq)]
pub(super) struct InClone {
    pub(super) task: String,
    pub(super) merge: String,
    pub(super) branch: String,
    /// The branch's head there.
    pub(super) head: String,
    /// The pull request the merge is of, `repo` and number (its current one when checked).
    pub(super) pr: Option<(String, i64)>,
}

/// `$MAKIBA_LANDING_RETRY_MS`: how often the clone checks run again (default `RETRY_MS`).
pub const LANDING_RETRY_ENV: &str = "MAKIBA_LANDING_RETRY_MS";

/// A dependency of a design-only run waiting for its landing (belt.md 4.3) whose task closed
/// `completed` and that is not yet seen in the project's clone: (task, project, default branch,
/// its merge commit when its pull request was read merged).
#[derive(Clone)]
pub(super) struct CloneCheck {
    pub(super) task: String,
    pub(super) slug: String,
    pub(super) branch: String,
    /// From its `pr_merged`; a merge recorded before Issue 284 has none, and is read again.
    pub(super) merge: Option<String>,
    /// Its newest pull request, `repo` and number.
    pub(super) pr: Option<(String, i64)>,
}

#[cfg(test)]
pub(super) fn clone_checks(w: &StateWriter) -> Result<Vec<CloneCheck>> {
    Ok(clone_rows(w)?.into_iter().map(|(c, _)| c).collect())
}

/// The clone checks the belt makes: those whose merge is recorded (by the PR watch, Issue 388),
/// kept until the ledger changes (Issue 2970).
pub(super) fn clone_checks_due(w: &StateWriter) -> Result<Vec<CloneCheck>> {
    w.kept("belt: clone_checks", || -> Result<_> {
        Ok(clone_rows(w)?
            .into_iter()
            .filter(|(c, recorded)| c.merge.is_some() || *recorded)
            .map(|(c, _)| c)
            .collect())
    })
}

/// Each clone check, and whether a merge of its current pull request is recorded.
fn clone_rows(w: &StateWriter) -> Result<Vec<(CloneCheck, bool)>> {
    // The merge of its current pull request (`current_pr_sql`), if read: a merge of another, even
    // one of another repository with the same number, is not its landing. A merge recorded
    // without its commit is seen in the clone only by a `landed_in_clone` of the same pull request.
    let mut q = w.conn().prepare(&format!(
        "SELECT DISTINCT d.task_id, p.slug, coalesce(p.default_branch, 'main'), m.merge,
                {repo}, {pr}, m.run_id IS NOT NULL
         FROM ({landers}) l
         JOIN runs d ON d.id = l.run
         JOIN projects p ON p.id = d.project_id
         LEFT JOIN (SELECT run_id, json_extract(payload_json, '$.repo') AS repo,
                           json_extract(payload_json, '$.pr') AS pr,
                           json_extract(payload_json, '$.merge_commit') AS merge, min(id)
                    FROM events WHERE kind = 'pr_merged'
                    GROUP BY run_id, lower(json_extract(payload_json, '$.repo')), pr) m
              ON m.run_id = d.id AND {merged}
         WHERE d.status = 'completed'
           AND NOT EXISTS (SELECT 1 FROM events x WHERE x.run_id = d.id
                           AND x.kind = 'landed_in_clone' AND m.run_id IS NOT NULL
                           AND (json_extract(x.payload_json, '$.merge_commit') = m.merge
                                OR (m.merge IS NULL
                                    AND lower(json_extract(x.payload_json, '$.repo'))
                                        = lower(m.repo)
                                    AND json_valid(x.payload_json)
                                    AND json_extract(x.payload_json, '$.pr') = +m.pr)))
         ORDER BY d.id",
        landers = crate::daemon::ahead::LANDERS,
        repo = current_pr_sql("d", "repo"),
        pr = current_pr_sql("d", "pr"),
        merged = is_current_pr_sql("d", "m.repo", "m.pr"),
    ))?;
    Ok(q.query_map([], |r| {
        let repo: Option<String> = r.get(4)?;
        let pr: Option<i64> = r.get(5)?;
        let check = CloneCheck {
            task: r.get(0)?,
            slug: r.get(1)?,
            branch: r.get(2)?,
            merge: r.get(3)?,
            pr: repo.zip(pr),
        };
        Ok((check, r.get(6)?))
    })?
    .collect::<std::result::Result<_, _>>()?)
}

/// One clone check on the read's thread: the merge commit (recorded, or, for a merge recorded
/// without one, read again with `gh pr view`), then `in_clone`. The task, merge commit, branch
/// and the branch's head when the merge is there.
pub(super) fn check_clone(
    gh: &str,
    repos_dir: &Path,
    c: &CloneCheck,
    cancel: &AtomicBool,
) -> Option<InClone> {
    let read_again = || -> Option<String> {
        let (repo, pr) = c.pr.as_ref()?;
        let v = gh_json(
            gh,
            &[
                "pr",
                "view",
                &pr.to_string(),
                "--repo",
                &format!("github.com/{repo}"),
                "--json",
                "state,mergeCommit",
            ],
            cancel,
        )
        .ok()?;
        (v["state"].as_str() == Some("MERGED"))
            .then(|| v["mergeCommit"]["oid"].as_str().map(String::from))
            .flatten()
    };
    let merge = c.merge.clone().or_else(read_again)?;
    let head = in_clone(&repos_dir.join(&c.slug), &c.branch, &merge, cancel)?;
    Some(InClone {
        task: c.task.clone(),
        merge,
        branch: c.branch.clone(),
        head,
        pr: c.pr.clone(),
    })
}

/// A job of the belt on a thread of its own: one range's read, or the clone checks (Issue 1157:
/// each range is read in a job of its own, and the clone checks in another, so that a slow or
/// hung job holds back no other's).
pub(super) struct Job<T = Outcome> {
    through: i64,
    activation: Option<i64>,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    rx: Receiver<T>,
    done: Option<T>,
}

impl<T: Send + 'static> Job<T> {
    /// Start `work` on a thread of its own; its outcome is sent unless it was cancelled.
    pub(super) fn start(
        through: i64,
        activation: Option<i64>,
        work: impl FnOnce(&AtomicBool) -> T + Send + 'static,
    ) -> Job<T> {
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let handle = {
            let cancel = Arc::clone(&cancel);
            std::thread::spawn(move || {
                let o = work(&cancel);
                if !cancel.load(Ordering::SeqCst) {
                    let _ = tx.send(o);
                }
            })
        };
        Job {
            through,
            activation,
            cancel,
            handle: Some(handle),
            rx,
            done: None,
        }
    }

    /// Whether the job has finished: its outcome received (and recorded by `record`, in a
    /// transaction of its own) or its thread gone with the sender dropped (cancelled or crashed:
    /// nothing to write, a read stays due). An outcome is kept until its transaction commits.
    pub(super) fn settle(
        &mut self,
        w: &StateWriter,
        record: impl FnOnce(&StateWriter, i64, Option<i64>, &T) -> Result<()>,
    ) -> Result<bool> {
        let finished = self.finished();
        if finished {
            if let Some(o) = &self.done {
                let (through, activation) = (self.through, self.activation);
                w.transaction(|w| record(w, through, activation, o))?;
            }
            self.stop();
        }
        Ok(finished)
    }

    /// Whether the thread is done; its outcome, when it sent one, is then in `done`.
    fn finished(&mut self) -> bool {
        if self.done.is_some() {
            return true;
        }
        match self.rx.try_recv() {
            Ok(o) => {
                self.done = Some(o);
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => true,
        }
    }

    pub(super) fn stop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Job {
    pub(super) fn finish(&mut self, w: &StateWriter, agent: &str) -> Result<bool> {
        // Asked once: an outcome that comes after this waits for the next call.
        if !self.finished() {
            return Ok(false);
        }
        if let Some(id) = self.done.as_ref().and_then(|o| o.account) {
            issue_authors::record_account(w, id)?;
        }
        self.settle(w, |w, through, activation, o| {
            record(w, through, activation, o, agent)
        })
    }
}

/// Issue 1971: a proposed range's Issues found closed: the range, the read checked and GitHub's
/// answer.
pub(super) type Found = (i64, i64, Closed);

/// Record a check, when what is closed changed, for the read still shown.
pub(super) fn record_closed(w: &StateWriter, (id, read, found): &Found) -> Result<()> {
    match found {
        Err(e) => eprintln!("makibad: range {id}: asking which Issues are closed failed: {e}"),
        Ok(Answer { closed, .. }) => {
            if newest_complete_read(w, *id)? != Some(*read) {
                return Ok(());
            }
            // Written when it differs from what stands: the last check, else the read.
            let known = match closed_since(w.conn(), *id)? {
                Some(known) => known,
                None => read_closed(w.conn(), *id)?,
            };
            if known != *closed {
                // One the read left out as closed is open again: only a new read says
                // whether it is admitted, so the range is due (`due`).
                let reopened = !read_closed(w.conn(), *id)?.is_subset(closed);
                event(
                    w,
                    "range_issues_closed",
                    "makibad",
                    None,
                    json!({"range_id": id, "read_id": read, "issues": closed,
                           "reopened": reopened}),
                )?;
            }
        }
    }
    Ok(())
}

/// A range whose read is due (`due`): what to read, the newest trigger event id, the range's
/// activation and whether it is fresh.
pub(super) type DueRead = (Spec, i64, Option<i64>, bool);

/// The ranges whose read is due, each with the newest trigger event id, the range's activation
/// and whether it is fresh. Due: no read since its proposal, approval, resume or the close of one
/// of its tasks, or since the older reads were held back (`issue_authors::HOLDS`); a newest read
/// that failed, after `RETRY_MS`; an active range's newest read older than the interval; a draft's
/// read that does not show where an Issue of it came from (`request_mark::outdated`). Fresh: no
/// complete read since its proposal, approval or resume. First the fresh ones, oldest first, then
/// the others, oldest first: an active range due again at every turn does not keep a fresh one
/// unread (Issue 1139), and each is read in a job of its own (Issue 1157).
pub(super) fn due(w: &StateWriter, interval_ms: i64) -> Result<Vec<DueRead>> {
    type Due = (i64, String, String, Option<String>, String, String, String);
    let ranges: Vec<Due> = {
        let mut q = w.conn().prepare(
            "SELECT g.id, g.status, p.slug, p.origin_url, g.issues_json, g.takes, g.follow_ups
             FROM ranges g
             JOIN projects p ON p.id = g.project_id
             WHERE g.status IN ('proposed', 'active') ORDER BY g.id",
        )?;
        q.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })?
        .collect::<std::result::Result<_, _>>()?
    };
    let (mut fresh_ones, mut others) = (Vec::new(), Vec::new());
    let origins = if ranges.iter().any(|r| r.1 == "proposed") {
        Origins::load(w.conn())?
    } else {
        Origins::default()
    };
    for (id, status, slug, origin, issues, takes, follow_ups) in ranges {
        let trigger: i64 = count(
            w,
            &format!(
                "{CHAIN} SELECT coalesce(max(e.id), 0) FROM events e WHERE
                   (e.kind IN ('range_proposed', 'range_approved', 'range_resumed')
                    AND json_valid(e.payload_json)
                    AND json_extract(e.payload_json, '$.range_id') = ?1)
                   OR (e.kind = 'range_issues_closed'
                    AND json_valid(e.payload_json)
                    AND json_extract(e.payload_json, '$.range_id') = ?1
                    AND json_extract(e.payload_json, '$.reopened') = 1)
                   OR (e.kind = 'belt_budget_extended'
                    AND json_valid(e.payload_json)
                    AND json_extract(e.payload_json, '$.range_id') = ?1)
                   OR (e.kind IN ('run_closed', 'pr_opened') AND e.run_id IN
                       (SELECT r.id FROM runs r WHERE r.range_id IN (SELECT id FROM chain)))
                   OR (e.kind = 'landed_in_clone' AND e.run_id IN
                       (SELECT l.run FROM ({landers}) l JOIN runs o ON o.task_id = l.waiting
                        WHERE o.range_id IN (SELECT id FROM chain)))
                   OR {holds}",
                landers = crate::daemon::ahead::LANDERS,
                holds = issue_authors::HOLDS,
            ),
            [id],
        )?;
        let activation: Option<i64> = w.conn().query_row(
            "SELECT max(id) FROM events WHERE kind IN ('range_approved', 'range_resumed')
               AND json_valid(payload_json) AND json_extract(payload_json, '$.range_id') = ?1",
            [id],
            |r| r.get(0),
        )?;
        let last: Option<(i64, bool, f64)> = w
            .conn()
            .query_row(
                "SELECT coalesce(json_extract(payload_json, '$.through'), 0),
                        coalesce(json_extract(payload_json, '$.complete'), 0),
                        (julianday('now') - julianday(occurred_at)) * 86400000.0
                 FROM events WHERE kind = 'range_read'
                   AND json_valid(payload_json)
                   AND json_extract(payload_json, '$.range_id') = ?1
                 ORDER BY id DESC LIMIT 1",
                [id],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? == 1, r.get(2)?)),
            )
            .optional()?;
        let is_due = match last {
            None => true,
            Some((through, complete, age)) => {
                trigger > through
                    || (!complete && age >= RETRY_MS as f64)
                    || (status == "active" && age >= interval_ms as f64)
                    || (status == "proposed" && complete && outdated(w, &origins, id)?.is_some())
            }
        };
        if !is_due {
            continue;
        }
        // Fresh: no complete read since its newest proposal, approval or resume.
        let fresh = count(
            w,
            "SELECT NOT EXISTS (SELECT 1 FROM events r WHERE r.kind = 'range_read'
               AND json_valid(r.payload_json) AND json_extract(r.payload_json, '$.range_id') = ?1
               AND json_extract(r.payload_json, '$.complete') = 1
               AND json_extract(r.payload_json, '$.through') >= (SELECT coalesce(max(e.id), 0)
                 FROM events e WHERE e.kind IN ('range_proposed', 'range_approved', 'range_resumed')
                   AND json_valid(e.payload_json)
                   AND json_extract(e.payload_json, '$.range_id') = ?1))",
            [id],
        )? == 1;
        let listed: Vec<i64> = serde_json::from_str(&issues).unwrap_or_default();
        let mut takes = Takes::parse(&takes).unwrap_or_default();
        // Issue 1430: a lane that names nothing is the whole goal ledger's.
        if listed.is_empty() && takes.0.is_empty() && is_lane(w.conn(), id)? {
            takes = Takes(vec![Cond::Every]);
        }
        let dispatched: BTreeSet<i64> = w
            .conn()
            .prepare(&format!(
                "{CHAIN} SELECT CAST(json_extract(payload_json, '$.issue') AS INTEGER) FROM events
                 WHERE kind = 'belt_dispatched'
                   AND json_valid(payload_json)
                   AND json_extract(payload_json, '$.range_id') IN (SELECT id FROM chain)
                   AND json_extract(payload_json, '$.issue') IS NOT NULL"
            ))?
            .query_map([id], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        let spec = Spec {
            id,
            authors: issue_authors::in_force(w.conn(), &slug)?,
            slug,
            origin,
            listed,
            takes,
            follow_inside: follow_ups == "inside",
            dispatched,
        };
        if fresh {
            fresh_ones.push((spec, trigger, activation, true));
        } else {
            others.push((spec, trigger, activation, false));
        }
    }
    fresh_ones.extend(others);
    Ok(fresh_ones)
}

/// An Issue of draft `id` whose origin the draft's newest complete read does not show.
pub(super) fn outdated(w: &StateWriter, origins: &Origins, id: i64) -> Result<Option<i64>> {
    let c = w.conn();
    Ok(match (newest_complete_read(w, id)?, read_repo(c, id)?) {
        (Some(read), Some(repo)) if origins.asks() => {
            request_mark::outdated(c, origins, id, read, &repo)?
        }
        _ => None,
    })
}

pub(super) fn gh_json(
    gh: &str,
    args: &[&str],
    cancel: &AtomicBool,
) -> std::result::Result<Value, String> {
    let text = run_gh(gh, args, cancel).map_err(|e| match e {
        GhError::Missing => format!("{gh} not found"),
        GhError::Cancelled => "cancelled".into(),
        GhError::Failed(f) => f.message,
    })?;
    serde_json::from_str(&text).map_err(|_| format!("gh {} {} wrote no JSON", args[0], args[1]))
}

/// The GitHub repository of a range's project. The error's flag, here and in `read`: the project
/// has none (the range cannot be read at all, `scan_error`).
pub(super) fn repository(
    s: &Spec,
    repos_dir: &Path,
) -> std::result::Result<String, (String, bool)> {
    crate::daemon::triage::repo_of(&s.slug, s.origin.as_deref(), repos_dir)
        .ok_or_else(|| (format!("project {} has no GitHub repository", s.slug), true))
}

/// One read of `repo`, on the job's thread. `naming`: the searches' answers kept between reads.
/// `trusted`: the accounts whose text is taken; every text is read first and its authors after.
/// `known`: what is recorded of where Issues came from; empty while no request was ever held.
#[allow(clippy::too_many_arguments)]
pub(super) fn read(
    gh: &str,
    s: &Spec,
    repo: String,
    trusted: &issue_authors::Ids,
    known: &Origins,
    waiting: &[i64],
    naming: &Mutex<NamingCache>,
    cancel: &AtomicBool,
) -> ReadResult {
    let mut f = Fetched {
        repo,
        open: Vec::new(),
        prs: Vec::new(),
        views: BTreeMap::new(),
        parents: BTreeSet::new(),
        authors: trusted.clone(),
    };
    match read_into(gh, s, known, waiting, naming, cancel, &mut f) {
        Ok(()) => Ok(f),
        Err((why, fatal)) => Err(Unread {
            why,
            fatal,
            seen: Some(Box::new(f)),
        }),
    }
}

/// `read` into `f`: after a failure `f` holds what was read before it.
fn read_into(
    gh: &str,
    s: &Spec,
    known: &Origins,
    waiting: &[i64],
    naming: &Mutex<NamingCache>,
    cancel: &AtomicBool,
    f: &mut Fetched,
) -> std::result::Result<(), (String, bool)> {
    let Fetched {
        repo,
        open,
        prs,
        views,
        parents,
        authors: trusted,
    } = f;
    let (repo, trusted): (&str, &issue_authors::Ids) = (repo, trusted);
    let host = format!("github.com/{repo}");
    let list = |what: &str,
                limit: usize,
                fields: &str|
     -> std::result::Result<Vec<Value>, (String, bool)> {
        let limit_s = limit.to_string();
        let v = gh_json(
            gh,
            &[
                what, "list", "--repo", &host, "--state", "open", "--limit", &limit_s, "--json",
                fields,
            ],
            cancel,
        )
        .map_err(|e| (e, false))?;
        let rows = v
            .as_array()
            .cloned()
            .ok_or_else(|| (format!("gh {what} list returned no array"), false))?;
        if rows.len() >= limit {
            return Err((
                format!("{limit} or more open {what}s: the read is not known to be whole"),
                false,
            ));
        }
        Ok(rows)
    };
    *open = list(
        "issue",
        ISSUE_LIMIT,
        "number,title,body,labels,milestone,comments,createdAt",
    )?;
    // An Issue the list gives twice is the one of its first row.
    let mut rows = BTreeSet::new();
    open.retain(|i| i["number"].as_i64().is_none_or(|n| rows.insert(n)));
    // A project whose list was set before any account was recorded still needs makibad's own.
    let own = match known.own {
        None if known.asks() => issue_authors::account(gh, cancel, None).ok(),
        own => own,
    };
    // Who wrote the texts: what was answered, and whether all of it was.
    let authors_of = |numbers: &[i64]| {
        let mut answer = issue_authors::Answer::default();
        let all = issue_authors::read_into(gh, repo, numbers, cancel, None, &mut answer);
        (answer, all.map_err(|e| (e, false)))
    };
    // With no answer who wrote it, an Issue is not trusted, and is no stranger's either.
    let judge = |i: &mut Value, n: i64, answer: &issue_authors::Answer| {
        issue_authors::judge(i, n, answer, trusted);
        if answer.text(n, trusted, own) == issue_authors::Text::Stranger {
            i[issue_authors::NO_FILING_KEY] = json!(true);
        }
    };
    let numbers: Vec<i64> = open.iter().filter_map(|i| i["number"].as_i64()).collect();
    let (answer, all) = authors_of(&numbers);
    for i in open.iter_mut() {
        let n = i["number"].as_i64().unwrap_or(0);
        judge(i, n, &answer);
    }
    all?;
    *prs = list("pr", PR_LIMIT, "number,closingIssuesReferences")?;
    // Merged pull requests, most recently updated first, with the search `search` (Issue 782),
    // at most `limit` of them.
    let merged = |search: &str, limit: usize| -> std::result::Result<Vec<Value>, (String, bool)> {
        let limit = limit.to_string();
        gh_json(
            gh,
            &[
                "pr",
                "list",
                "--repo",
                &host,
                "--state",
                "merged",
                "--search",
                search,
                "--limit",
                &limit,
                "--json",
                "number,title,body,mergedAt,updatedAt",
            ],
            cancel,
        )
        .map_err(|e| (e, false))?
        .as_array()
        .cloned()
        .ok_or_else(|| ("gh pr list returned no array".to_string(), false))
    };
    // An open Issue the range could admit: listed, taken by `takes`, or a follow-up with `inside`.
    // One whose text is not trusted is left out, so nothing more is read for it.
    let admissible = |i: &Value| -> bool {
        if !issue_authors::is_trusted(i) {
            return false;
        }
        let n = i["number"].as_i64().unwrap_or(0);
        let follow_up = s.follow_inside
            && !refs_on_lines(i["body"].as_str().unwrap_or(""), "follow-up of").is_empty();
        s.listed.contains(&n) || s.takes.worth_reading(i) || follow_up
    };
    // The last merged pull requests, as the triage scan reads them for its built check (Issue
    // 782): a window, not a read known to be whole. Each Issue the range could admit that the
    // window does not name as built is then searched for by its number among all merged pull
    // requests (Issue 1071, as the triage scan after Issue 783). A search's answer is kept until
    // the window changes (Issue 1088, `NamingCache`).
    let merges = merged(
        crate::daemon::triage::RECENT[1],
        crate::daemon::triage::BUILT_MERGES,
    )?;
    let lock = || naming.lock().unwrap_or_else(|e| e.into_inner());
    lock().see(repo, &merges);
    for i in open.iter_mut() {
        if let Some((pr, _)) = crate::daemon::triage::built_by(i, repo, &merges) {
            i[BUILT_KEY] = json!(pr);
        } else if admissible(i)
            && let Some(n) = i["number"].as_i64()
        {
            let kept = lock().get(repo, &merges, n);
            let found = match kept {
                Some(rows) => rows,
                None => {
                    let rows = merged(
                        &crate::daemon::triage::naming_search(n),
                        crate::daemon::triage::NAMING_MERGES,
                    )?;
                    if cancel.load(Ordering::SeqCst) {
                        return Err(("cancelled".into(), false));
                    }
                    // A search that may have been cut short (Issue 1072) is not kept.
                    if rows.len() < crate::daemon::triage::NAMING_MERGES {
                        lock().put(repo, &merges, n, rows.clone());
                    }
                    rows
                }
            };
            // A search cut short cannot tell the Issue built: the read is not whole (Issue 1072).
            let by = crate::daemon::triage::built_by_search(i, repo, &found).map_err(|()| {
                (
                    format!(
                        "{} or more merged pull requests name #{n}: the read is not known to be whole",
                        crate::daemon::triage::NAMING_MERGES
                    ),
                    false,
                )
            })?;
            if let Some((pr, _)) = by {
                i[BUILT_KEY] = json!(pr);
            }
        }
    }
    let open_numbers: BTreeSet<i64> = open.iter().filter_map(|i| i["number"].as_i64()).collect();
    let mut need: BTreeSet<i64> = s
        .listed
        .iter()
        .copied()
        .filter(|n| !open_numbers.contains(n))
        .collect();
    let mut others = crate::work_discovery::OtherStates::new();
    for i in open.iter_mut() {
        if !admissible(i) {
            continue;
        }
        let (home, other) =
            dependencies(i["body"].as_str().unwrap_or(""), repo).unwrap_or_default();
        need.extend(home.into_iter().filter(|d| !open_numbers.contains(d)));
        // A dependency of another repository is looked up by itself, once (Issue 1160).
        let mut states = Map::new();
        for (r, n) in other {
            let key = (r.to_lowercase(), n);
            if !others.contains_key(&key) {
                let state = crate::daemon::triage::issue_state(gh, cancel, &r, n);
                if cancel.load(Ordering::SeqCst) {
                    return Err(("cancelled".into(), false));
                }
                others.insert(key.clone(), state);
            }
            let state = match &others[&key] {
                Ok(true) => json!("OPEN"),
                Ok(false) => json!("CLOSED"),
                Err(e) => json!({ "error": e }),
            };
            states.insert(format!("{}#{n}", key.0), state);
        }
        if !states.is_empty() {
            i[OTHERS_KEY] = Value::Object(states);
        }
    }
    // The Issues not open whose text a brief may carry (Issue 2454): those each admissible Issue
    // names. One leaves the set when its comments, or who wrote it, could not be read whole.
    let mut carry: BTreeSet<i64> = BTreeSet::new();
    for i in open.iter().filter(|i| admissible(i)) {
        let own = i["number"].as_i64().unwrap_or(0);
        let refs = crate::daemon::belt::named::refs(i["body"].as_str().unwrap_or(""), own);
        for n in crate::daemon::belt::named::limit(refs).0 {
            if !open_numbers.contains(&n) && carry.len() < NAMED_VIEWS {
                carry.insert(n);
            }
        }
    }
    // The one place that asks about Issues that are not open (Issue 2919): each of `numbers` that
    // is not in the table yet, its text first and who wrote it after. Of one of `parents` it is
    // asked who wrote it also when no text came. An error says that who wrote them was not answered
    // whole; the table then holds what was. The uses come in the order of what a failure means for
    // them, so that an Issue with two is asked under the stricter one.
    let take = |numbers: &BTreeSet<i64>,
                parents: &BTreeSet<i64>,
                views: &mut BTreeMap<i64, Option<Value>>,
                carry: &mut BTreeSet<i64>|
     -> std::result::Result<issue_authors::Answer, (String, bool)> {
        use issue_authors::Text::{Stranger, Trusted};
        let view = |n: i64, fields: &str| -> Option<Value> {
            let n = n.to_string();
            let args = ["issue", "view", &n, "--repo", &host, "--json", fields];
            gh_json(gh, &args, cancel).ok()
        };
        let mut found = BTreeMap::new();
        for n in numbers {
            if open_numbers.contains(n) || views.contains_key(n) {
                continue;
            }
            let mut v = None;
            if carry.contains(n) {
                v = view(*n, "number,title,state,body,comments");
                if v.is_none() {
                    carry.remove(n);
                }
            }
            // Only a brief needs the comments: every other use goes on without them.
            let v = v.or_else(|| view(*n, "number,title,state,body"));
            if cancel.load(Ordering::SeqCst) {
                return Err(("cancelled".into(), false));
            }
            found.insert(*n, v);
        }
        let asked = found
            .iter()
            .filter(|(n, v)| v.is_some() || parents.contains(n));
        let (answer, all) = authors_of(&asked.map(|(n, _)| *n).collect::<Vec<_>>());
        if all.is_err() {
            carry.retain(|n| !found.contains_key(n));
        }
        for (n, mut v) in found {
            if let Some(i) = &mut v {
                judge(i, n, &answer);
            } else if parents.contains(&n)
                && !matches!(answer.text(n, trusted, own), Trusted | Stranger)
            {
                // The doubt who wrote it holds its follow-ups.
                v = Some(json!({"number": n}));
            }
            views.insert(n, v);
        }
        all.map(|()| answer)
    };
    let none = BTreeSet::new();
    // The Issues the range dispatched that are not open any more and that a follow-up names: one
    // is followed only when its own text is trusted.
    let closed_parents: BTreeSet<i64> = open
        .iter()
        .filter(|_| s.follow_inside)
        .flat_map(|i| local_refs_on_lines(issue_authors::body_to_match(i), "follow-up of", repo))
        .filter(|n| s.dispatched.contains(n) && !open_numbers.contains(n))
        .collect();
    need.extend(&closed_parents);
    let answer = take(&need, &closed_parents, views, &mut carry)?;
    *parents = closed_parents
        .into_iter()
        .filter(|n| answer.issue(*n, trusted))
        .collect();
    // The Issues of the range's open design-only waits and the `Follow-up of` chains above what
    // they depend on (Issue 542). The body of one not trusted is taken as not read.
    let mut failed = None;
    design_waits(repo, waiting, |n| {
        if let Some(i) = open.iter().find(|i| i["number"].as_i64() == Some(n)) {
            return issue_authors::body(i);
        }
        if !cancel.load(Ordering::SeqCst) && failed.is_none() {
            failed = take(&BTreeSet::from([n]), &none, views, &mut carry).err();
        }
        views.get(&n)?.as_ref().and_then(issue_authors::body)
    });
    if cancel.load(Ordering::SeqCst) {
        return Err(("cancelled".into(), false));
    }
    if let Some(e) = failed {
        return Err(e);
    }
    // What only a brief names. When who wrote them cannot be read, the brief says so.
    let _ = take(&carry.clone(), &none, views, &mut carry);
    if cancel.load(Ordering::SeqCst) {
        return Err(("cancelled".into(), false));
    }
    // Issue 2454: the text of the Issues each admissible Issue names, and the ledger it asks for.
    let snapshot = open.clone();
    let mut ledger: Option<std::result::Result<String, String>> = None;
    for i in open.iter_mut() {
        if !admissible(i) {
            continue;
        }
        let own = i["number"].as_i64().unwrap_or(0);
        let body = i["body"].as_str().unwrap_or("");
        let refs = crate::daemon::belt::named::refs(body, own);
        let asks = crate::daemon::belt::named::asks_ledger(body);
        if refs.is_empty() && !asks {
            continue;
        }
        let mut read = Vec::new();
        let (refs, mut unread) = crate::daemon::belt::named::limit(refs);
        for n in refs {
            let found = snapshot.iter().find(|o| o["number"].as_i64() == Some(n));
            let carried = || views.get(&n).filter(|_| carry.contains(&n))?.as_ref();
            match found.or_else(carried) {
                Some(v) if issue_authors::is_trusted(v) => {
                    read.push(crate::daemon::belt::named::issue_of(n, v))
                }
                Some(_) => unread.push((n, crate::daemon::belt::named::NOT_TAKEN_FROM.into())),
                None => unread.push((n, "it could not be read".to_string())),
            }
        }
        let led = asks.then(|| {
            let l = ledger.get_or_insert_with(|| crate::daemon::belt::named::ledger_text(repo));
            (repo, l.clone())
        });
        let text = crate::daemon::belt::named::section(&read, &unread, led);
        if !text.is_empty() {
            i[NAMED_KEY] = Value::String(text);
        }
    }
    // While a request is held, every Issue of this repository named as an origin that no read has
    // given yet, until none is left. One that cannot be read stays so, and holds its follow-ups.
    if known.asks() {
        let named = |i: &Value| {
            let body = issue_authors::body(i).unwrap_or_default();
            known.unread_of(repo, &request_mark::named(&body, repo).follows)
        };
        let mut next = known.unread_in(repo);
        next.extend(open.iter().chain(views.values().flatten()).flat_map(named));
        loop {
            next.retain(|n| !open_numbers.contains(n) && !views.contains_key(n));
            if next.is_empty() {
                break;
            }
            let _ = take(&next, &none, views, &mut carry);
            if cancel.load(Ordering::SeqCst) {
                return Err(("cancelled".into(), false));
            }
            let found = next.iter().filter_map(|n| views.get(n)?.as_ref());
            next = found.flat_map(named).collect();
        }
    }
    Ok(())
}
