//! The checks of the default branch after a landing (Issue 2559).
//!
//! makibad reads the checks of a pull request's head and stops at its landing, so a job that fails
//! only on the default branch was told to nobody. This pass reads the checks of the branch's new
//! tip until they have ended and tells the secretary. It holds no merge and no queue, and it
//! reruns nothing: it reads GitHub and the clone, and writes its own events and notices.
//!
//! - The tip is the one the landing scan recorded (`landing_scanned`, `landing.rs`): the newest
//!   scan of each active project is taken up, with a first `main_checks_read` of its commit. Each
//!   commit taken up is read until its checks have ended, also when a newer landing came.
//! - A reading, on a thread (one at a time), of the workflow runs of the commit, then its check
//!   runs and statuses. Runs of `NOT_THE_BRANCHS` are left out: a merge queue's commit carries the
//!   queue's own finished checks when it becomes the tip. A call that fails makes the reading
//!   unread, and nothing is concluded from it.
//! - A name's state is the worst of its producers' newest checks: `failed`, `not_started` (GitHub
//!   never started the job, `prwatch::job_never_started`), `pending`, `passed` or `skipped`.
//! - A commit has ended when two readings in a row find a check, none pending under any name, and
//!   no run going; with no check and no run `EMPTY_AFTER` after the scan; and `GIVE_UP` after it
//!   whatever is left, which is told. The newest commit of a project is read on, more slowly, while
//!   a check of it is not passed or skipped, so a rerun by hand is seen; a rerun seen under way
//!   opens the commit again.
//! - `main_checks_read`, by this pass alone, holds the commit's states, whether it ended and what
//!   was told of it, in the transaction that stores the notice: a restart tells nothing twice.
//!   Commits are ordered by the id of their scan (`scan`), never by when a record was written.
//! - Told, once per commit and check: a red check, with the commits since the last green one, and
//!   a job never started; and once, that a check that was either is green again. Only a state that
//!   is new on the branch wakes the secretary; the rest is held (`delivery::hold`).
//!
//! An idle tick reads one number, the newest `landing_scanned` id; everything else is read when
//! that moves or a reading is due.

use super::gh::{GhError, error_text, run_gh, run_git_in};
use super::prwatch::{bucket, job_never_started, run_unfinished};
use crate::db::Result;
use crate::db::writer::{NewEvent, StateWriter};
use crate::spec::AGENT_SECRETARY;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Test seam: the least time between two readings of a commit, in milliseconds.
pub const INTERVAL_ENV: &str = "MAKIBA_MAIN_CHECKS_INTERVAL_MS";
/// The rule name of the notices (`notify_gate`).
pub const KIND: &str = "main_checks";
/// The event of what was read of a commit.
pub const EVENT: &str = "main_checks_read";

/// The events whose runs are not the default branch's own checks.
const NOT_THE_BRANCHS: [&str; 3] = ["pull_request", "merge_group", "workflow_dispatch"];
/// A commit with no check and no run ends this long after its scan.
const EMPTY_AFTER: Duration = Duration::from_secs(10 * 60);
/// A failed check whose job cannot be read is told as red, with that said, after this long.
const UNSURE_AFTER: Duration = Duration::from_secs(10 * 60);
/// A commit's checks are given up this long after its scan.
const GIVE_UP: Duration = Duration::from_secs(24 * 60 * 60);
/// An ended commit is read again after this many intervals.
const SLOW: u32 = 5;
/// At most this many failed jobs are judged in one reading.
const JUDGED: usize = 10;
/// At most this many checks, and commits of one check, are named in a notice.
const TOLD: usize = 10;
/// A name or a link from GitHub is cut at this many characters.
const NAME_CHARS: usize = 200;

const FAILED: &str = "failed";
const NOT_STARTED: &str = "not_started";
const PENDING: &str = "pending";
const PASSED: &str = "passed";
const SKIPPED: &str = "skipped";

/// A commit of a project's default branch.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Tip {
    project: String,
    repo: String,
    branch: String,
    commit: String,
}

impl Tip {
    fn same_branch(&self, o: &Tip) -> bool {
        self.project == o.project && self.repo == o.repo && self.branch == o.branch
    }
}

/// What the records of a commit say.
#[derive(Clone, Debug, Default)]
struct Known {
    scan: i64,
    from: String,
    /// The states of the newest record.
    checks: BTreeMap<String, String>,
    /// The last state of each check that is a verdict: a rerun under way does not take it back.
    decided: BTreeMap<String, String>,
    ended: bool,
    told: BTreeSet<(String, String)>,
}

impl Known {
    fn open(&self) -> bool {
        self.checks
            .values()
            .any(|s| s.as_str() != PASSED && s.as_str() != SKIPPED)
    }
}

fn verdict(state: &str) -> bool {
    [FAILED, NOT_STARTED, PASSED].contains(&state)
}

/// Every record, folded by commit.
#[derive(Default)]
struct Fold {
    /// The id of the newest record read.
    seen: i64,
    commits: HashMap<Tip, Known>,
    /// The checks last told as red or never started, by project, repository, branch and name: a
    /// green is told only for one of these, once. A red a rerun brings back at a commit is not
    /// told twice, so the standing alone does not say what the secretary was told last.
    unwell: BTreeSet<[String; 4]>,
}

fn told_key(tip: &Tip, check: &str) -> [String; 4] {
    [&tip.project, &tip.repo, &tip.branch, check].map(String::from)
}

impl Fold {
    /// Take in the records written after the last one read.
    fn refresh(&mut self, c: &Connection) -> Result<()> {
        let rows: Vec<(i64, String)> = c
            .prepare(
                "SELECT id, payload_json FROM events
                 WHERE kind = 'main_checks_read' AND id > ?1 ORDER BY id",
            )?
            .query_map([self.seen], |r| r.try_into())?
            .collect::<rusqlite::Result<_>>()?;
        for (id, payload) in rows {
            self.seen = id;
            self.apply(&serde_json::from_str(&payload).unwrap_or(Value::Null));
        }
        Ok(())
    }

    fn apply(&mut self, p: &Value) {
        let s = |k: &str| p[k].as_str().unwrap_or("").to_string();
        let tip = Tip {
            project: s("project"),
            repo: s("repo"),
            branch: s("branch"),
            commit: s("commit"),
        };
        let scan = p["scan"].as_i64().unwrap_or(0);
        for t in p["told"].as_array().into_iter().flatten() {
            let check = t["check"].as_str().unwrap_or("");
            // A newer commit's verdict stands: a late one on this commit changes nothing.
            if self.standing(&tip, check).is_some_and(|s| s.1 > scan) {
                continue;
            }
            let key = told_key(&tip, check);
            if t["state"] == json!(PASSED) {
                self.unwell.remove(&key);
            } else {
                self.unwell.insert(key);
            }
        }
        let k = self.commits.entry(tip).or_default();
        k.scan = scan;
        k.from = s("from");
        k.ended = p["ended"] == json!(true);
        k.checks = p["checks"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(n, v)| Some((n.clone(), v.as_str()?.to_string())))
            .collect();
        for (name, state) in k.checks.iter().filter(|(_, s)| verdict(s)) {
            k.decided.insert(name.clone(), state.clone());
        }
        for t in p["told"].as_array().into_iter().flatten() {
            if let (Some(c), Some(s)) = (t["check"].as_str(), t["state"].as_str()) {
                k.told.insert((c.to_string(), s.to_string()));
            }
        }
    }

    /// The verdict on `check` that stands on the branch of `tip`: that of the commit scanned
    /// last among those that have one.
    fn standing(&self, tip: &Tip, check: &str) -> Option<(&Tip, i64, &str)> {
        self.commits
            .iter()
            .filter(|(t, _)| t.same_branch(tip))
            .filter_map(|(t, k)| Some((t, k.scan, k.decided.get(check)?.as_str())))
            .max_by_key(|(_, scan, _)| *scan)
    }

    /// Per check, the commit scanned last before `scan` that passed it.
    fn greens(&self, tip: &Tip, scan: i64) -> BTreeMap<String, String> {
        let mut before: Vec<(&Tip, &Known)> = self
            .commits
            .iter()
            .filter(|(t, k)| t.same_branch(tip) && k.scan < scan)
            .collect();
        before.sort_by_key(|(_, k)| k.scan);
        let mut out = BTreeMap::new();
        for (t, k) in before {
            for (name, _) in k.decided.iter().filter(|(_, s)| s.as_str() == PASSED) {
                out.insert(name.clone(), t.commit.clone());
            }
        }
        out
    }

    /// The commits to read: those not ended, and the newest of each project while it is open.
    fn to_read(&self) -> Vec<Tip> {
        let mut newest: HashMap<&str, i64> = HashMap::new();
        for (t, k) in &self.commits {
            let n = newest.entry(&t.project).or_insert(k.scan);
            *n = (*n).max(k.scan);
        }
        self.commits
            .iter()
            .filter(|(t, k)| !k.ended || (k.open() && newest[t.project.as_str()] == k.scan))
            .map(|(t, _)| t.clone())
            .collect()
    }
}

/// The state of one check name in a reading.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Check {
    state: &'static str,
    /// Failed, and whether GitHub started its job could not be read.
    unsure: bool,
    /// GitHub's word for the end (`failure`, `timed_out`).
    word: String,
    url: String,
}

/// What a reading found.
#[derive(Default)]
struct Seen {
    checks: BTreeMap<String, Check>,
    /// The names with a pending check under them, whatever the name's state.
    pending: BTreeSet<String>,
    /// A run of the branch is going.
    going: bool,
    /// The commits after a check's last green one (or after the tip before), oldest first, by the
    /// commit they start after; `None`: git could not list them.
    since: BTreeMap<String, Option<Vec<String>>>,
}

struct Ask {
    tip: Tip,
    from: String,
    clone: PathBuf,
    greens: BTreeMap<String, String>,
    told: BTreeSet<(String, String)>,
    /// Whether GitHub never started the job of a check run, by its id.
    judged: HashMap<i64, bool>,
}

type Reading = std::result::Result<Seen, String>;

struct Job {
    tip: Tip,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    rx: Receiver<(Reading, HashMap<i64, bool>)>,
}

/// What this start knows of a commit it reads: the times, and nothing that is told.
struct Watch {
    next: Instant,
    /// The age of its scan when this was made, and when that was.
    aged: Duration,
    made: Instant,
    /// The last reading found everything ended.
    settled: bool,
    /// Since when a failed check's job could not be read.
    unsure: BTreeMap<String, Instant>,
}

impl Watch {
    fn age(&self) -> Duration {
        self.aged + self.made.elapsed()
    }
}

/// The pass of the loop.
pub struct MainChecks {
    repos: PathBuf,
    interval: Duration,
    /// The newest `landing_scanned` id taken in; `None` before the first pass.
    scans: Option<i64>,
    fold: Fold,
    watches: HashMap<Tip, Watch>,
    judged: HashMap<i64, bool>,
    job: Option<Job>,
}

impl MainChecks {
    pub fn from_env(repos: PathBuf) -> MainChecks {
        let interval = std::env::var(INTERVAL_ENV)
            .ok()
            .and_then(|v| v.parse().ok())
            .map_or(Duration::from_secs(120), Duration::from_millis);
        MainChecks {
            repos,
            interval,
            scans: None,
            fold: Fold::default(),
            watches: HashMap::new(),
            judged: HashMap::new(),
            job: None,
        }
    }

    pub fn pass(&mut self, w: &StateWriter) -> Result<()> {
        self.finish(w)?;
        let newest: i64 = w.conn().query_row(
            "SELECT coalesce(max(id), 0) FROM events WHERE kind = 'landing_scanned'",
            [],
            |r| r.get(0),
        )?;
        if self.scans != Some(newest) {
            self.fold.refresh(w.conn())?;
            take_up(w, &self.fold)?;
            self.rebuild(w)?;
            self.scans = Some(newest);
        }
        if self.job.is_some() {
            return Ok(());
        }
        let now = Instant::now();
        let due = self
            .watches
            .iter()
            .filter(|(_, x)| x.next <= now)
            .min_by_key(|(_, x)| x.next)
            .map(|(t, _)| t.clone());
        match due {
            Some(tip) => self.start(w, tip),
            None => Ok(()),
        }
    }

    /// Take in the records written since, and watch the commits they say are to be read.
    fn rebuild(&mut self, w: &StateWriter) -> Result<()> {
        self.fold.refresh(w.conn())?;
        let tips = self.fold.to_read();
        self.watches.retain(|t, _| tips.contains(t));
        let now = Instant::now();
        for tip in tips {
            if self.watches.contains_key(&tip) {
                continue;
            }
            let aged: Option<f64> = w
                .conn()
                .query_row(
                    "SELECT (julianday('now') - julianday(occurred_at)) * 86400.0
                     FROM events WHERE id = ?1",
                    [self.fold.commits[&tip].scan],
                    |r| r.get(0),
                )
                .optional()?;
            let aged = Duration::from_secs_f64(aged.unwrap_or(0.0).max(0.0));
            self.watches.insert(
                tip,
                Watch {
                    next: now + self.interval.saturating_sub(aged),
                    aged,
                    made: now,
                    settled: false,
                    unsure: BTreeMap::new(),
                },
            );
        }
        Ok(())
    }

    /// Read `tip` on a thread.
    fn start(&mut self, w: &StateWriter, tip: Tip) -> Result<()> {
        let active: bool = w.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM projects WHERE slug = ?1 AND status = 'active')",
            [&tip.project],
            |r| r.get(0),
        )?;
        if !active {
            let next = Instant::now() + self.interval * SLOW;
            if let Some(x) = self.watches.get_mut(&tip) {
                x.next = next;
            }
            return Ok(());
        }
        let known = &self.fold.commits[&tip];
        let ask = Ask {
            from: known.from.clone(),
            clone: self.repos.join(&tip.project),
            greens: self.fold.greens(&tip, known.scan),
            told: known.told.clone(),
            judged: self.judged.clone(),
            tip: tip.clone(),
        };
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let handle = {
            let (cancel, gh) = (cancel.clone(), super::gh::program());
            std::thread::spawn(move || {
                let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut judged = ask.judged.clone();
                    let r = read(&gh, &ask, &mut judged, &cancel);
                    (r, judged)
                }))
                .unwrap_or_else(|_| (Err("the read panicked".into()), HashMap::new()));
                let _ = tx.send(got);
            })
        };
        self.job = Some(Job {
            tip,
            cancel,
            handle: Some(handle),
            rx,
        });
        Ok(())
    }

    /// The result of a reading that has ended, if one has. A result whose write fails is lost, and
    /// the commit is read again at its next turn.
    fn finish(&mut self, w: &StateWriter) -> Result<()> {
        let Some(job) = &self.job else {
            return Ok(());
        };
        let (reading, judged) = match job.rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return Ok(()),
            Err(TryRecvError::Disconnected) => (
                Err("the read ended without an answer".into()),
                HashMap::new(),
            ),
        };
        let mut job = self.job.take().expect("a job is running");
        if let Some(h) = job.handle.take() {
            let _ = h.join();
        }
        self.judged.extend(judged);
        let (Some(watch), Some(known)) = (
            self.watches.get_mut(&job.tip),
            self.fold.commits.get(&job.tip),
        ) else {
            return Ok(());
        };
        let slow = if known.ended { SLOW } else { 1 };
        watch.next = Instant::now() + self.interval * slow;
        if let Err(e) = &reading {
            eprintln!(
                "makibad: the checks of {} of {} at {}: {e}",
                job.tip.branch,
                job.tip.repo,
                short(&job.tip.commit)
            );
        }
        let found = judge(&self.fold, &job.tip, reading, watch);
        if let Some(found) = found {
            write(w, &job.tip, known, &found)?;
            self.rebuild(w)?;
        }
        Ok(())
    }
}

impl Drop for MainChecks {
    fn drop(&mut self) {
        if let Some(job) = &mut self.job {
            job.cancel.store(true, Ordering::SeqCst);
            if let Some(h) = job.handle.take() {
                let _ = h.join();
            }
        }
    }
}

/// The first record of the newest scan's tip of each active project, where it has none.
fn take_up(w: &StateWriter, fold: &Fold) -> Result<()> {
    let rows: Vec<(i64, String, String)> = w
        .conn()
        .prepare(
            "SELECT s.id, p.slug, s.payload_json
             FROM events s JOIN runs r ON r.id = s.run_id JOIN projects p ON p.id = r.project_id
             WHERE s.kind = 'landing_scanned' AND p.status = 'active'
               AND s.id IN (SELECT max(s2.id) FROM events s2 JOIN runs r2 ON r2.id = s2.run_id
                            WHERE s2.kind = 'landing_scanned' GROUP BY r2.project_id)
             ORDER BY s.id",
        )?
        .query_map([], |r| r.try_into())?
        .collect::<rusqlite::Result<_>>()?;
    for (scan, project, payload) in rows {
        let p: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
        let (Some(repo), Some(branch), Some(commit)) = (
            p["repo"].as_str(),
            p["base"].as_str(),
            p["base_head"].as_str(),
        ) else {
            continue;
        };
        let tip = Tip {
            project,
            repo: repo.into(),
            branch: branch.into(),
            commit: commit.into(),
        };
        if fold.commits.contains_key(&tip) {
            continue;
        }
        let known = Known {
            scan,
            from: p["from"].as_str().unwrap_or("").into(),
            ..Default::default()
        };
        record(w, &tip, &known, &Found::default())?;
    }
    Ok(())
}

// ---- the reading, on its thread ----------------------------------------------------------------

/// The JSON values `gh api --paginate --jq` wrote, one a line.
fn lines(
    gh: &str,
    path: &str,
    jq: &str,
    cancel: &AtomicBool,
) -> std::result::Result<Vec<Value>, String> {
    let args = [
        "api",
        "--paginate",
        path,
        "--jq",
        jq,
        "--hostname",
        "github.com",
    ];
    run_gh(gh, &args, cancel)
        .map_err(|e| format!("reading {path}: {}", error_text(e)))?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).map_err(|_| format!("reading {path}: gh wrote no JSON")))
        .collect()
}

fn read(gh: &str, ask: &Ask, judged: &mut HashMap<i64, bool>, cancel: &AtomicBool) -> Reading {
    let (repo, commit) = (&ask.tip.repo, &ask.tip.commit);
    // The runs first: a check of a run that began after them is seen as pending below.
    let runs = lines(
        gh,
        &format!("repos/{repo}/actions/runs?head_sha={commit}&per_page=100"),
        ".workflow_runs[] | {suite: .check_suite_id, event, status, workflow: .workflow_id}",
        cancel,
    )?;
    let checks = lines(
        gh,
        &format!("repos/{repo}/commits/{commit}/check-runs?per_page=100"),
        ".check_runs[] | {name, status, conclusion, id, app: .app.slug, url: .html_url, suite: .check_suite.id}",
        cancel,
    )?;
    let statuses = lines(
        gh,
        &format!("repos/{repo}/commits/{commit}/status?per_page=100"),
        ".statuses[] | {context, state, url: .target_url}",
        cancel,
    )?;
    let mut seen = Seen {
        going: runs
            .iter()
            .any(|r| the_branchs(r) && run_unfinished(r["status"].as_str().unwrap_or(""))),
        ..Default::default()
    };
    let mut left = JUDGED;
    let mut started = |e: &Value| -> std::result::Result<Option<bool>, String> {
        let Some(id) = e["id"].as_i64() else {
            return Ok(Some(true));
        };
        if let Some(never) = judged.get(&id) {
            return Ok(Some(!never));
        }
        if left == 0 {
            return Ok(None);
        }
        left -= 1;
        match job_never_started(gh, repo, e, cancel) {
            Ok(never) => {
                judged.insert(id, never.is_some());
                Ok(Some(never.is_none()))
            }
            Err(GhError::Cancelled) => Err("cancelled".into()),
            Err(_) => Ok(None),
        }
    };
    for (name, entries) in by_name(&runs, checks, statuses) {
        let mut worst: Option<Check> = None;
        for e in entries {
            let mut c = check_of(&e);
            if c.state == PENDING {
                seen.pending.insert(name.clone());
            }
            if c.state == FAILED {
                match started(&e)? {
                    Some(true) => {}
                    Some(false) => c.state = NOT_STARTED,
                    None => c.unsure = true,
                }
            }
            if worst.as_ref().is_none_or(|w| rank(&c) > rank(w)) {
                worst = Some(c);
            }
        }
        if let Some(c) = worst {
            seen.checks.insert(name, c);
        }
    }
    for (name, c) in &seen.checks {
        if c.state != FAILED || ask.told.contains(&(name.clone(), FAILED.into())) {
            continue;
        }
        let after = ask.greens.get(name).unwrap_or(&ask.from);
        if !seen.since.contains_key(after) {
            let list = commits(&ask.clone, after, commit, cancel);
            seen.since.insert(after.clone(), list);
        }
    }
    if cancel.load(Ordering::SeqCst) {
        return Err("cancelled".into());
    }
    Ok(seen)
}

/// Whether a workflow run is one GitHub started for the branch itself.
fn the_branchs(run: &Value) -> bool {
    !NOT_THE_BRANCHS.contains(&run["event"].as_str().unwrap_or(""))
}

/// The checks of the branch by name: of each producer (a workflow, an app, the statuses) its
/// newest. A check of a workflow run not among `runs`, which began after they were read, is
/// pending.
fn by_name(
    runs: &[Value],
    checks: Vec<Value>,
    statuses: Vec<Value>,
) -> BTreeMap<String, Vec<Value>> {
    let mut newest: BTreeMap<(String, String), Value> = BTreeMap::new();
    for mut e in checks {
        let app = e["app"].as_str().unwrap_or("").to_string();
        let mut producer = app.clone();
        if app == "github-actions" {
            match runs.iter().find(|r| r["suite"] == e["suite"]) {
                Some(r) if !the_branchs(r) => continue,
                Some(r) => producer = format!("{app} {}", r["workflow"]),
                None => {
                    producer = format!("{app} suite {}", e["suite"]);
                    e["status"] = json!("queued");
                    e["conclusion"] = Value::Null;
                }
            }
        }
        let key = (name_of(&e), producer);
        if newest
            .get(&key)
            .is_none_or(|o| e["id"].as_i64() > o["id"].as_i64())
        {
            newest.insert(key, e);
        }
    }
    for e in statuses {
        newest.insert((name_of(&e), "status".into()), e);
    }
    let mut out: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for ((name, _), e) in newest {
        out.entry(name).or_default().push(e);
    }
    out
}

/// The whole name, which tells one check from another; a notice shows it through `clean`.
pub(super) fn name_of(e: &Value) -> String {
    let name = e["name"].as_str().or(e["context"].as_str());
    name.unwrap_or("?").to_string()
}

/// A text of GitHub's in a notice: no control character, cut at `NAME_CHARS`.
pub(super) fn clean(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(NAME_CHARS)
        .collect()
}

fn check_of(e: &Value) -> Check {
    let word = e["conclusion"].as_str().or(e["state"].as_str());
    Check {
        state: match bucket(e) {
            "fail" => FAILED,
            "pass" => PASSED,
            "skipping" => SKIPPED,
            _ => PENDING,
        },
        unsure: false,
        word: clean(word.unwrap_or("")).to_lowercase(),
        url: clean(e["url"].as_str().unwrap_or("")),
    }
}

/// How much a state says against its name: the greatest is the name's.
fn rank(c: &Check) -> u8 {
    match (c.state, c.unsure) {
        (FAILED, false) => 5,
        (FAILED, true) => 4,
        (NOT_STARTED, _) => 3,
        (PENDING, _) => 2,
        (PASSED, _) => 1,
        _ => 0,
    }
}

/// The commits of the branch after `after` up to `tip`, oldest first.
fn commits(clone: &Path, after: &str, tip: &str, cancel: &AtomicBool) -> Option<Vec<String>> {
    if after.is_empty() {
        return None;
    }
    let args = [
        "-c",
        super::run_repo::HOOKS_OFF,
        "rev-list",
        "--first-parent",
        "--reverse",
        &format!("{after}..{tip}"),
    ];
    let out = run_git_in(clone, &args, cancel).ok()?;
    Some(out.lines().map(String::from).collect())
}

// ---- what a reading changes --------------------------------------------------------------------

/// One line of a notice.
#[derive(Debug, PartialEq, Eq)]
enum Line {
    Red {
        check: String,
        word: String,
        url: String,
        unsure: bool,
        green: Option<String>,
        since: Option<Vec<String>>,
        /// A newer commit that passed it already.
        passed_at: Option<String>,
    },
    NotStarted {
        check: String,
        url: String,
    },
    Green {
        check: String,
        red_at: String,
    },
    /// The commit is given up: what had not ended, or why it could not be read.
    GivenUp(std::result::Result<Vec<String>, String>),
}

/// What is to be recorded and told of a commit.
#[derive(Default)]
struct Found {
    checks: BTreeMap<String, String>,
    ended: bool,
    told: Vec<(String, &'static str)>,
    lines: Vec<Line>,
    /// A line says something the secretary does not know yet of the branch.
    wakes: bool,
}

/// What the reading changes of what is recorded; `None`: nothing.
fn judge(fold: &Fold, tip: &Tip, reading: Reading, watch: &mut Watch) -> Option<Found> {
    let known = &fold.commits[tip];
    let late = !known.ended && watch.age() >= GIVE_UP;
    let mut out = Found {
        checks: known.checks.clone(),
        ended: known.ended,
        ..Default::default()
    };
    let seen = match reading {
        Ok(seen) => seen,
        Err(e) => {
            watch.settled = false;
            if !late {
                return None;
            }
            out.ended = true;
            out.wakes = true;
            out.lines.push(Line::GivenUp(Err(clean(&e))));
            return Some(out);
        }
    };
    let now = Instant::now();
    watch
        .unsure
        .retain(|n, _| seen.checks.get(n).is_some_and(|c| c.unsure));
    let mut waits = seen.pending.clone();
    out.checks.clear();
    for (name, c) in &seen.checks {
        let mut state = c.state;
        if c.unsure {
            let since = *watch.unsure.entry(name.clone()).or_insert(now);
            // What was recorded stays; else it waits for a reading that can say which it is.
            state = match known.checks.get(name).map(String::as_str) {
                Some(FAILED) => FAILED,
                Some(NOT_STARTED) => NOT_STARTED,
                _ if late || since.elapsed() >= UNSURE_AFTER => FAILED,
                _ => {
                    waits.insert(name.clone());
                    PENDING
                }
            };
        }
        out.checks.insert(name.clone(), state.to_string());
        let before = fold.standing(tip, name);
        let newer = before.filter(|(_, scan, _)| *scan > known.scan);
        let unwell = fold.unwell.contains(&told_key(tip, name));
        match state {
            FAILED | NOT_STARTED if !known.told.contains(&(name.clone(), state.into())) => {
                out.told.push((name.clone(), state));
                let passed_at = newer
                    .filter(|(_, _, s)| *s == PASSED)
                    .map(|(t, _, _)| t.commit.clone());
                let new = !unwell || before.map(|b| b.2) != Some(state);
                out.wakes |= newer.is_none() && new;
                out.lines.push(if state == NOT_STARTED {
                    Line::NotStarted {
                        check: name.clone(),
                        url: c.url.clone(),
                    }
                } else {
                    let green = fold.greens(tip, known.scan).remove(name);
                    let after = green.as_ref().unwrap_or(&known.from);
                    Line::Red {
                        check: name.clone(),
                        word: c.word.clone(),
                        url: c.url.clone(),
                        unsure: c.unsure,
                        since: seen.since.get(after).cloned().flatten(),
                        green,
                        passed_at,
                    }
                });
            }
            PASSED if newer.is_none() && unwell => {
                if let Some((red, _, FAILED | NOT_STARTED)) = before {
                    out.told.push((name.clone(), PASSED));
                    out.lines.push(Line::Green {
                        check: name.clone(),
                        red_at: red.commit.clone(),
                    });
                }
            }
            _ => {}
        }
    }
    let quiet =
        waits.is_empty() && !seen.going && (!seen.checks.is_empty() || watch.age() >= EMPTY_AFTER);
    if known.ended {
        // A rerun under way opens the commit again, so that its end is read whatever lands next.
        out.ended = quiet || watch.age() >= GIVE_UP;
    } else {
        out.ended = quiet && watch.settled;
        if !out.ended && late {
            out.ended = true;
            if !quiet {
                out.wakes = true;
                out.lines
                    .push(Line::GivenUp(Ok(waits.into_iter().collect())));
            }
        }
    }
    watch.settled = quiet;
    let same = out.checks == known.checks && out.ended == known.ended && out.lines.is_empty();
    (!same).then_some(out)
}

// ---- the record and the notice -----------------------------------------------------------------

fn payload_of(tip: &Tip, known: &Known, found: &Found) -> Value {
    let told: Vec<Value> = found
        .told
        .iter()
        .map(|(check, state)| json!({"check": check, "state": state}))
        .collect();
    json!({
        "project": tip.project, "repo": tip.repo, "branch": tip.branch, "commit": tip.commit,
        "scan": known.scan, "from": known.from, "checks": found.checks, "ended": found.ended,
        "told": told,
    })
}

fn record(w: &StateWriter, tip: &Tip, known: &Known, found: &Found) -> Result<()> {
    w.append_event(&NewEvent {
        kind: EVENT,
        actor: Some("makibad"),
        payload: Some(&payload_of(tip, known, found)),
        project_slug: Some(&tip.project),
        ..Default::default()
    })?;
    Ok(())
}

/// The record and its notice, in one transaction.
fn write(w: &StateWriter, tip: &Tip, known: &Known, found: &Found) -> Result<()> {
    w.transaction(|w| {
        record(w, tip, known, found)?;
        if found.lines.is_empty() || !super::notify_gate::decide(KIND).send {
            return Ok(());
        }
        let body = notice(tip, &found.lines, &landed(w.conn(), &tip.project)?);
        let message = super::door::notice_untasked(w, AGENT_SECRETARY, &body)?;
        if !found.wakes {
            super::delivery::hold(w, message)?;
        }
        eprintln!("makibad: {body}");
        Ok(())
    })
}

/// The pull requests of the project's runs that landed, by merge commit.
fn landed(c: &Connection, project: &str) -> Result<HashMap<String, String>> {
    let rows: Vec<(String, String)> = c
        .prepare(
            "SELECT e.payload_json, r.task_id FROM events e
             JOIN runs r ON r.id = e.run_id JOIN projects p ON p.id = r.project_id
             WHERE e.kind = 'pr_merged' AND p.slug = ?1 ORDER BY e.id",
        )?
        .query_map([project], |r| r.try_into())?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(p, task)| {
            let p: Value = serde_json::from_str(&p).ok()?;
            let commit = p["merge_commit"].as_str()?.to_string();
            Some((commit, format!("#{} (task {task})", p["pr"])))
        })
        .collect())
}

fn short(s: &str) -> &str {
    s.get(..7).unwrap_or(s)
}

/// The first `TOLD` of `items`, and how many more there are.
fn capped(items: &[String]) -> String {
    let mut out = items[..items.len().min(TOLD)].join(", ");
    if items.len() > TOLD {
        out.push_str(&format!(" and {} more", items.len() - TOLD));
    }
    out
}

fn notice(tip: &Tip, lines: &[Line], landed: &HashMap<String, String>) -> String {
    let mut out = format!(
        "CI on {} of {} (project {}) at {}:",
        tip.branch, tip.repo, tip.project, tip.commit
    );
    for l in lines.iter().take(TOLD) {
        out.push_str("\n- ");
        out.push_str(&line(l, landed));
    }
    if lines.len() > TOLD {
        let names: Vec<String> = lines[TOLD..]
            .iter()
            .map(|l| match l {
                Line::Red { check, .. } => format!("{} is red", clean(check)),
                Line::NotStarted { check, .. } => format!("{} was never started", clean(check)),
                Line::Green { check, .. } => format!("{} is green again", clean(check)),
                Line::GivenUp(_) => "makibad reads this commit no more".into(),
            })
            .collect();
        out.push_str(&format!("\n- also: {}", names.join(", ")));
    }
    let any = |f: fn(&Line) -> bool| lines.iter().any(f);
    if any(|l| matches!(l, Line::Red { .. })) {
        out.push_str(
            "\nRead a red check's log with the tool job_log (repo, and job: the number after /job/ in its link): it tells whether the failure is known or new. File an Issue for a red check, or have it fixed.",
        );
    }
    if any(|l| matches!(l, Line::NotStarted { .. })) {
        out.push_str(
            "\nA job GitHub never started says nothing of the change: rerun it by hand at its link, or leave it to the next landing.",
        );
    }
    if any(|l| !matches!(l, Line::Green { .. })) {
        out.push_str("\nNo merge is held for this, and makibad reruns nothing.");
    }
    out
}

fn line(l: &Line, landed: &HashMap<String, String>) -> String {
    let link = |url: &str| {
        if url.is_empty() {
            String::new()
        } else {
            format!(" {url}")
        }
    };
    match l {
        Line::Red {
            check,
            word,
            url,
            unsure,
            green,
            since,
            passed_at,
        } => {
            let mut out = format!("{} is red ({word}).{}", clean(check), link(url));
            if *unsure {
                out.push_str(
                    " makibad could not read whether GitHub started its job, so this may be a missing runner.",
                );
            }
            let start = match green {
                Some(g) => format!("the last commit where it was green, {}", short(g)),
                None => "the tip before; makibad has no commit on record where it was green".into(),
            };
            out.push_str(&match since {
                None => format!(" makibad could not list what landed since {start}."),
                Some(all) => {
                    let (mut prs, mut other) = (Vec::new(), Vec::new());
                    for c in all {
                        match landed.get(c) {
                            Some(pr) => prs.push(pr.clone()),
                            None => other.push(short(c).to_string()),
                        }
                    }
                    let mut parts = Vec::new();
                    if !prs.is_empty() {
                        parts.push(capped(&prs));
                    }
                    if !other.is_empty() {
                        parts.push(format!("commits of no makiba run: {}", capped(&other)));
                    }
                    if parts.is_empty() {
                        parts.push("nothing".into());
                    }
                    format!(" Landed since {start}: {}.", parts.join("; "))
                }
            });
            if let Some(c) = passed_at {
                out.push_str(&format!(" The newer commit {} passed it.", short(c)));
            }
            out
        }
        Line::NotStarted { check, url } => format!(
            "GitHub never started {}: no runner took the job. This is not a failure of the change.{}",
            clean(check),
            link(url)
        ),
        Line::Green { check, red_at } => {
            format!(
                "{} is green again; it was last not green at {}.",
                clean(check),
                short(red_at)
            )
        }
        Line::GivenUp(Ok(names)) if names.is_empty() => {
            "a workflow run has not ended a day after the landing; makibad waits for it no more."
                .into()
        }
        Line::GivenUp(Ok(names)) => format!(
            "not ended a day after the landing, and makibad waits for them no more: {}.",
            capped(&names.iter().map(|n| clean(n)).collect::<Vec<_>>())
        ),
        Line::GivenUp(Err(why)) => format!(
            "makibad could not read the checks for a day after the landing, and reads them no more: {why}."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tip(commit: &str) -> Tip {
        Tip {
            project: "p".into(),
            repo: "o/p".into(),
            branch: "main".into(),
            commit: commit.into(),
        }
    }

    fn unsure() -> Reading {
        let mut seen = Seen::default();
        seen.checks.insert(
            "mac".into(),
            Check {
                state: FAILED,
                unsure: true,
                word: "failure".into(),
                url: String::new(),
            },
        );
        Ok(seen)
    }

    /// A rerun under way on an ended commit opens it again, so that its end is read although a
    /// newer landing came; a day after its scan it is not opened again.
    #[test]
    fn a_rerun_under_way_opens_an_ended_commit_again() {
        let payload = |commit: &str, scan: i64, state: &str, ended: bool| {
            json!({"project": "p", "repo": "o/p", "branch": "main", "commit": commit,
                   "scan": scan, "from": "", "checks": {"mac": state}, "ended": ended, "told": []})
        };
        let going = || {
            let mut seen = Seen {
                going: true,
                ..Default::default()
            };
            seen.pending.insert("mac".into());
            let c = json!({"name": "mac", "status": "queued", "app": "github-actions"});
            seen.checks.insert("mac".into(), check_of(&c));
            Ok(seen)
        };
        let now = Instant::now();
        let watch = |aged| Watch {
            next: now,
            aged,
            made: now,
            settled: true,
            unsure: BTreeMap::new(),
        };
        let mut fold = Fold::default();
        fold.apply(&payload("a", 1, FAILED, true));
        let found = judge(&fold, &tip("a"), going(), &mut watch(Duration::ZERO)).unwrap();
        assert!(!found.ended, "its rerun is not over");
        assert!(found.lines.is_empty());
        fold.apply(&payload("a", 1, PENDING, found.ended));
        fold.apply(&payload("b", 2, PASSED, true));
        assert_eq!(fold.to_read(), vec![tip("a")]);

        let mut fold = Fold::default();
        fold.apply(&payload("a", 1, FAILED, true));
        let found = judge(&fold, &tip("a"), going(), &mut watch(GIVE_UP)).unwrap();
        assert!(found.ended && found.lines.is_empty());
    }

    /// Reads `mac` as `conclusion` at `commit` and records what that changes; the notice's lines
    /// and whether it wakes.
    fn step(fold: &mut Fold, commit: &str, scan: i64, conclusion: &str) -> (Vec<Line>, bool) {
        fold.commits.entry(tip(commit)).or_default().scan = scan;
        let mut seen = Seen::default();
        // Another check keeps the commit open.
        seen.pending.insert("slow".into());
        let c = json!({"name": "mac", "status": "completed", "conclusion": conclusion});
        seen.checks.insert("mac".into(), check_of(&c));
        let now = Instant::now();
        let mut watch = Watch {
            next: now,
            aged: Duration::ZERO,
            made: now,
            settled: false,
            unsure: BTreeMap::new(),
        };
        let Some(found) = judge(fold, &tip(commit), Ok(seen), &mut watch) else {
            return (Vec::new(), false);
        };
        let known = fold.commits[&tip(commit)].clone();
        fold.apply(&payload_of(&tip(commit), &known, &found));
        (found.lines, found.wakes)
    }

    /// Reruns that go red, green, red, green at one commit tell one red and one green.
    #[test]
    fn a_green_is_told_once_for_each_red_told() {
        let mut fold = Fold::default();
        let red = |l: &[Line]| matches!(l, [Line::Red { .. }]);
        let green = |l: &[Line]| matches!(l, [Line::Green { .. }]);
        assert!(red(&step(&mut fold, "a", 1, "failure").0));
        assert!(green(&step(&mut fold, "a", 1, "success").0));
        assert_eq!(step(&mut fold, "a", 1, "failure").0, vec![]);
        assert_eq!(step(&mut fold, "a", 1, "success").0, vec![]);

        // A red that was not told again does not keep the next commit's from waking.
        assert_eq!(step(&mut fold, "a", 1, "failure").0, vec![]);
        let (lines, wakes) = step(&mut fold, "b", 2, "failure");
        assert!(red(&lines) && wakes, "the secretary was last told green");
        let (lines, wakes) = step(&mut fold, "c", 3, "failure");
        assert!(red(&lines) && !wakes, "a repeat");

        // Green at a commit, then red there by a rerun, then green: each is told.
        assert!(green(&step(&mut fold, "d", 4, "success").0));
        assert!(red(&step(&mut fold, "d", 4, "failure").0));
        assert!(green(&step(&mut fold, "d", 4, "success").0));
    }

    /// A verdict on an older commit that comes after a newer commit's is told and held, whatever
    /// the newer one is, and does not change what the secretary was last told of the branch.
    #[test]
    fn a_late_verdict_on_an_older_commit_wakes_nobody() {
        let mut fold = Fold::default();
        assert!(step(&mut fold, "b", 2, "failure").1);
        // `not_started` at the older commit, as its record has it.
        let mut seen = Seen::default();
        seen.checks.insert(
            "mac".into(),
            Check {
                state: NOT_STARTED,
                unsure: false,
                word: String::new(),
                url: String::new(),
            },
        );
        fold.commits.entry(tip("a")).or_default().scan = 1;
        let mut watch = Watch {
            next: Instant::now(),
            aged: Duration::ZERO,
            made: Instant::now(),
            settled: false,
            unsure: BTreeMap::new(),
        };
        let found = judge(&fold, &tip("a"), Ok(seen), &mut watch).unwrap();
        assert!(matches!(found.lines[..], [Line::NotStarted { .. }]) && !found.wakes);

        // The other order: never started at the newer commit, red at the older one.
        let mut fold = Fold::default();
        let newer = json!({"project": "p", "repo": "o/p", "branch": "main", "commit": "b",
            "scan": 2, "from": "", "checks": {"mac": NOT_STARTED}, "ended": true,
            "told": [{"check": "mac", "state": NOT_STARTED}]});
        fold.apply(&newer);
        let (lines, wakes) = step(&mut fold, "a", 1, "failure");
        assert!(matches!(lines[..], [Line::Red { .. }]) && !wakes);

        // A newer pass stands: the late red leaves nothing that a green would have to end.
        let mut fold = Fold::default();
        step(&mut fold, "b", 2, "failure");
        step(&mut fold, "b", 2, "success");
        let (lines, wakes) = step(&mut fold, "a", 1, "failure");
        assert!(matches!(lines[..], [Line::Red { .. }]) && !wakes);
        assert_eq!(step(&mut fold, "b", 2, "failure").0, vec![]);
        assert_eq!(step(&mut fold, "b", 2, "success").0, vec![]);
    }

    /// Two checks whose names differ only past the length a notice shows are two checks.
    #[test]
    fn long_names_are_cut_in_the_notice_only() {
        let long = "x".repeat(NAME_CHARS);
        let runs = [json!({"suite": 1, "event": "push", "workflow": 7})];
        let one = |tail: &str, id: i64| {
            json!({"name": format!("{long}{tail}"), "id": id, "suite": 1, "app": "github-actions",
                   "status": "completed", "conclusion": "success"})
        };
        let named = by_name(&runs, vec![one(" a", 1), one("\nb", 2)], Vec::new());
        assert_eq!(named.len(), 2);
        let red = Line::NotStarted {
            check: format!("m\nac{long}"),
            url: String::new(),
        };
        let body = line(&red, &HashMap::new());
        assert!(!body.contains('\n') && !body.contains(&long), "{body}");
        let left = Line::GivenUp(Ok(vec![format!("m\nac{long}")]));
        let body = line(&left, &HashMap::new());
        assert!(!body.contains('\n') && !body.contains(&long), "{body}");
    }

    /// A failed check whose job cannot be read waits; after `UNSURE_AFTER` it is told as red with
    /// that said, and never before.
    #[test]
    fn a_job_that_cannot_be_read_is_told_as_red_only_after_its_time() {
        let mut fold = Fold::default();
        fold.commits.insert(tip("a"), Known::default());
        let now = Instant::now();
        let mut watch = Watch {
            next: now,
            aged: Duration::ZERO,
            made: now,
            settled: false,
            unsure: BTreeMap::new(),
        };
        let first = judge(&fold, &tip("a"), unsure(), &mut watch).expect("recorded as pending");
        assert_eq!(first.checks["mac"], PENDING);
        assert!(first.lines.is_empty() && !first.ended);
        let Some(long_ago) = now.checked_sub(UNSURE_AFTER) else {
            return; // the machine has run for less than that
        };
        watch.unsure.insert("mac".into(), long_ago);
        let later = judge(&fold, &tip("a"), unsure(), &mut watch).expect("told");
        assert_eq!(later.told, vec![("mac".to_string(), FAILED)]);
        let body = notice(&tip("a"), &later.lines, &HashMap::new());
        assert!(
            body.contains("could not read whether GitHub started its job"),
            "{body}"
        );
    }
}
