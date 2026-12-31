//! Issue 2078: a landing that would break another open task's declared test is named before it
//! lands.
//!
//! A declared test cannot change after its test commit. When another pull request lands first and
//! changes what that test needs (#2056 made the door refuse a done report without `lessons` while
//! n2026's declared test sent one), the task learns it only at its own CI, and the work is made
//! again. So when a head P starts waiting for a merge request (its newest `queue_readiness` is
//! `ready`, or its CI failed in `acceptance` alone: `acceptance_approvable`, Issue 1784; the record
//! W), this pass runs the declared tests of the project's other open runs on the tree P's landing
//! would make, and names each it would break to the secretary.
//!
//! - Candidates: the project's other open runs with a current pull request and a recorded head
//!   (`landing::candidates_in`). One whose head declares no test is left out; one whose head is its
//!   test commit is `unchecked` (its declared tests fail there by design).
//! - The trees: B, the base's tip fetched into the project's clone; M1, a merge of B and P's head;
//!   M2, a merge of the candidate's head h and M1, with h as first parent (the candidate's own
//!   commits stay the line the checker reads). The acceptance checker's `--side head M1 M2` runs
//!   through push.rs's `run_checker` (the local acceptance run's boundary and mounts). On a
//!   refusal, the same on M0, a merge of h and B, tells `breaks` (M0 passes) from `fails_without`
//!   (M0 fails too); a baseline that cannot be made or judged is `breaks_unsure`.
//! - Every candidate ends in one outcome; one that could not be run is `unchecked` with why. One
//!   `crosscheck_ended` per job, and one notice to the secretary when any task is named. A job
//!   cut by makibad's stop writes nothing and runs again after the start.
//! - Only makibad's own merge request waits for it (`pending`, read by `auto_merge` and again in the
//!   door's final transaction); the secretary's and the person's requests are answered with its
//!   state (`words`), never held.
//!
//! A `crosscheck_ended` is current while its `landed_through` (the newest `pr_merged` of the
//! project when its job read the base, all of whose recent merges B holds) is the project's newest
//! `pr_merged`, and every current candidate is in its `checked` list at the same head. Otherwise
//! the check runs again for the same W.

use super::landing::{Candidate, candidates_in, still};
use super::prepare::Places;
use super::push::{self, Local};
use crate::db::Result;
use crate::db::writer::{StateWriter, write_event};
use crate::spec::AGENT_SECRETARY;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How often the pass reads what is due, at most.
pub const EVERY: Duration = Duration::from_secs(5);
/// The time one job may take in all (each checker run gets what is left, at most `LOCAL_CAP`).
pub const JOB_CAP: Duration = Duration::from_secs(45 * 60);
/// The test seam that sets `JOB_CAP` in milliseconds.
pub const JOB_CAP_ENV: &str = "MAKIBA_CROSSCHECK_JOB_CAP_MS";
/// How long a recorded landing not yet in the fetched base holds the job (as `landing.rs`).
const MERGE_WAIT: Duration = Duration::from_secs(60 * 60);
/// How long a job that wrote nothing (a recent landing not in the base yet) waits before the next.
const RETRY: Duration = Duration::from_secs(60);
/// The recorded landings a job reads, newest first.
const LANDINGS_READ: i64 = 50;
/// The checker's lines kept per task, and their length (push.rs's).
const LINES: usize = 40;
const LINE_CHARS: usize = 300;
/// The tasks a notice names in full.
const TOLD: usize = 10;

/// The outcomes that name a task to the secretary.
const NAMED: [&str; 5] = [
    "breaks",
    "breaks_unsure",
    "fails_without",
    "conflicts",
    "unchecked",
];

/// A check due: the waiting record W of P's head.
#[derive(Clone, Debug)]
struct Due {
    waits_on: i64,
    task: String,
    repo: String,
    pr: i64,
    head: String,
    project: i64,
    slug: String,
    branch: String,
    candidates: Vec<Candidate>,
    /// The project's recorded landings: event id, merge commit, recorded within `MERGE_WAIT`.
    landings: Vec<(i64, String, bool)>,
}

impl Due {
    /// The newest landing this job read: what a result that could not look at the base is
    /// current through, so that it is not run and told again before the next landing or push.
    fn landings_read(&self) -> i64 {
        self.landings
            .iter()
            .map(|(id, _, _)| *id)
            .max()
            .unwrap_or(0)
    }
}

/// One candidate's result.
#[derive(Clone, Debug)]
struct Checked {
    run: Candidate,
    test_commit: Option<String>,
    declared: Vec<String>,
    /// `None`: left out (no declared test).
    outcome: Option<&'static str>,
    why: Option<String>,
    lines: Vec<String>,
}

/// What a job found, or why it wrote nothing.
enum Found {
    Done {
        landed_through: i64,
        base_tip: Option<String>,
        merged: Option<String>,
        tasks: Vec<Checked>,
        took: Duration,
    },
    /// A recent landing is not in the base yet: tried again later.
    Wait,
    /// Stopped by makibad's stop.
    Cancelled,
}

struct Job {
    due: Due,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    rx: Receiver<Found>,
}

/// The pass of the loop.
pub struct Crosscheck {
    places: Places,
    every: Duration,
    job_cap: Duration,
    next: Instant,
    job: Option<Job>,
    not_before: HashMap<i64, Instant>,
}

impl Crosscheck {
    /// makibad's pass: its folders, `EVERY`, and `JOB_CAP` or the seam's.
    pub fn new(places: Places) -> Crosscheck {
        let job_cap = std::env::var(JOB_CAP_ENV)
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .map_or(JOB_CAP, Duration::from_millis);
        Crosscheck {
            places,
            every: EVERY,
            job_cap,
            next: Instant::now(),
            job: None,
            not_before: HashMap::new(),
        }
    }

    /// Read what is due at most every `every` (tests pass zero).
    pub fn every(mut self, every: Duration) -> Crosscheck {
        self.every = every;
        self
    }

    /// A job's budget of `cap` in place of `JOB_CAP` or the environment's (tests: a budget of
    /// one pass, not of the process).
    pub fn job_cap(mut self, cap: Duration) -> Crosscheck {
        self.job_cap = cap;
        self
    }

    /// Whether a job is running.
    pub fn running(&self) -> bool {
        self.job.is_some()
    }

    pub fn pass(&mut self, w: &StateWriter) -> Result<()> {
        if let Some(job) = &mut self.job {
            let got = match job.rx.try_recv() {
                Ok(f) => Some(f),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Found::Cancelled),
            };
            let Some(found) = got else {
                return Ok(());
            };
            let mut job = self.job.take().expect("a job is running");
            if let Some(h) = job.handle.take() {
                let _ = h.join();
            }
            match found {
                Found::Done {
                    landed_through,
                    base_tip,
                    merged,
                    tasks,
                    took,
                } => write(
                    w,
                    &job.due,
                    landed_through,
                    base_tip.as_deref(),
                    merged.as_deref(),
                    &tasks,
                    took,
                    &self.places.repos.join(&job.due.slug),
                )?,
                Found::Wait | Found::Cancelled => {
                    self.not_before
                        .insert(job.due.waits_on, Instant::now() + RETRY);
                }
            }
        }
        let now = Instant::now();
        if now < self.next {
            return Ok(());
        }
        self.next = now + self.every;
        let Some(due) = due(w.conn(), super::prwatch::followed_kept(w)?)?
            .into_iter()
            .find(|d| self.not_before.get(&d.waits_on).is_none_or(|t| *t <= now))
        else {
            return Ok(());
        };
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        // Issue 2394: the acceptance check the person set at the door, read once here.
        let door = super::design_approval::Door::load(w.conn(), &due.slug)?;
        let handle = {
            let (places, d, cancel, cap) = (
                self.places.clone(),
                due.clone(),
                cancel.clone(),
                self.job_cap,
            );
            std::thread::spawn(move || {
                let f = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_with(&places, &d, &door, &cancel, cap)
                }))
                .unwrap_or_else(|_| {
                    let why = "the check failed unexpectedly (a panic)".to_string();
                    every_unchecked(&d, why, d.landings_read())
                });
                let _ = tx.send(f);
            })
        };
        self.job = Some(Job {
            due,
            cancel,
            handle: Some(handle),
            rx,
        });
        Ok(())
    }
}

impl Drop for Crosscheck {
    fn drop(&mut self) {
        if let Some(job) = &mut self.job {
            job.cancel.store(true, Ordering::SeqCst);
            if let Some(h) = job.handle.take() {
                let _ = h.join();
            }
        }
    }
}

/// The record a head waits on for a merge request: its newest `queue_readiness` when `ready`,
/// else its `acceptance_approvable` that no `ci_completed` of the head followed.
fn waits_on(c: &Connection, repo: &str, pr: i64, head: &str) -> Result<Option<i64>> {
    if let Some(r) = super::prwatch::newest_readiness(c, repo, pr, head)?
        && r.verdict == "ready"
    {
        return Ok(Some(r.id));
    }
    Ok(c.query_row(
        "SELECT a.id FROM events a WHERE a.kind = 'acceptance_approvable'
           AND json_valid(a.payload_json) AND lower(json_extract(a.payload_json, '$.repo')) = lower(?1)
           AND json_extract(a.payload_json, '$.pr') = ?2
           AND lower(json_extract(a.payload_json, '$.head_oid')) = lower(?3)
           AND NOT EXISTS (SELECT 1 FROM events n WHERE n.kind = 'ci_completed' AND n.id > a.id
                             AND json_valid(n.payload_json)
                             AND lower(json_extract(n.payload_json, '$.repo')) = lower(?1)
                             AND json_extract(n.payload_json, '$.pr') = ?2
                             AND lower(json_extract(n.payload_json, '$.head_oid')) = lower(?3))
         ORDER BY a.id DESC LIMIT 1",
        params![repo, pr, head],
        |q| q.get(0),
    )
    .optional()?)
}

/// The project of `task`'s run.
fn project_of(c: &Connection, task: &str) -> Result<Option<i64>> {
    Ok(c.query_row(
        "SELECT project_id FROM runs WHERE task_id = ?1",
        [task],
        |q| q.get(0),
    )
    .optional()?
    .flatten())
}

/// The id of the project's newest `pr_merged`, 0 with none.
fn newest_landing(c: &Connection, project: i64) -> Result<i64> {
    Ok(c.query_row(
        "SELECT coalesce(max(e.id), 0) FROM events e JOIN runs r ON r.id = e.run_id
         WHERE e.kind = 'pr_merged' AND r.project_id = ?1",
        [project],
        |q| q.get(0),
    )?)
}

/// The newest `crosscheck_ended` of the record `waits_on`: its id and payload.
fn newest_ended(c: &Connection, waits_on: i64) -> Result<Option<(i64, Value)>> {
    let row: Option<(i64, String)> = c
        .query_row(
            "SELECT id, payload_json FROM events WHERE kind = 'crosscheck_ended'
               AND json_extract(payload_json, '$.waits_on') = ?1
             ORDER BY id DESC LIMIT 1",
            [waits_on],
            |q| q.try_into(),
        )
        .optional()?;
    Ok(row.map(|(id, p)| (id, serde_json::from_str(&p).unwrap_or(Value::Null))))
}

/// Whether the recorded check `ended` still covers the base and the candidates now.
fn current(c: &Connection, project: i64, ended: &Value, candidates: &[Candidate]) -> Result<bool> {
    let through = ended["landed_through"].as_i64().unwrap_or(-1);
    if through < newest_landing(c, project)? {
        return Ok(false);
    }
    let checked = ended["checked"].as_array().cloned().unwrap_or_default();
    Ok(candidates.iter().all(|(task, _, _, head)| {
        checked.iter().any(|x| {
            x["task_id"].as_str() == Some(task.as_str())
                && x["head"]
                    .as_str()
                    .is_some_and(|h| h.eq_ignore_ascii_case(head))
        })
    }))
}

/// The state of `task`'s head `head` of `repo#pr` for the check: the record it waits on, the
/// candidates, and the newest recorded check with whether it is current. `None`: nothing waits,
/// or nothing to check.
struct State {
    waits_on: i64,
    project: i64,
    candidates: Vec<Candidate>,
    ended: Option<(i64, Value, bool)>,
}

fn state(c: &Connection, task: &str, repo: &str, pr: i64, head: &str) -> Result<Option<State>> {
    let Some(waits_on) = waits_on(c, repo, pr, head)? else {
        return Ok(None);
    };
    let Some(project) = project_of(c, task)? else {
        return Ok(None);
    };
    let candidates = candidates_in(c, project, task)?;
    if candidates.is_empty() {
        return Ok(None);
    }
    let ended = match newest_ended(c, waits_on)? {
        Some((id, p)) => {
            let cur = current(c, project, &p, &candidates)?;
            Some((id, p, cur))
        }
        None => None,
    };
    Ok(Some(State {
        waits_on,
        project,
        candidates,
        ended,
    }))
}

/// Whether makibad's own merge request of `task`'s head `head` of `repo#pr` waits for the check:
/// the head waits on a record, the project has a candidate, and no current check of that record
/// is recorded.
pub fn pending(c: &Connection, task: &str, repo: &str, pr: i64, head: &str) -> Result<bool> {
    Ok(state(c, task, repo, pr, head)?.is_some_and(|s| !s.ended.is_some_and(|(_, _, cur)| cur)))
}

/// The check's state for a merge request's answer (`crosscheck`): `None` when the project has no
/// candidate; `ended` with what a current check named; `not_ended` otherwise.
pub fn words(c: &Connection, task: &str, repo: &str, pr: i64, head: &str) -> Result<Option<Value>> {
    let Some(project) = project_of(c, task)? else {
        return Ok(None);
    };
    let candidates = candidates_in(c, project, task)?;
    if candidates.is_empty() {
        return Ok(None);
    }
    let list = |cs: &[Candidate]| -> String {
        cs.iter()
            .map(|(t, r, p, _)| format!("{t} ({r}#{p})"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let Some(s) = state(c, task, repo, pr, head)? else {
        return Ok(Some(json!({
            "state": "not_ended",
            "text": format!(
                "no check of the other open tasks' declared tests runs for a head that is not told \
                 ready: {} are not checked", list(&candidates)),
        })));
    };
    match s.ended {
        Some((id, p, true)) => {
            let tasks = p["tasks"].as_array().cloned().unwrap_or_default();
            let named: Vec<Value> = tasks
                .iter()
                .filter(|t| t["outcome"].as_str().is_some_and(|o| NAMED.contains(&o)))
                .cloned()
                .collect();
            let text = ended_text(&tasks, &named);
            Ok(Some(
                json!({"state": "ended", "event": id, "named": named, "text": text}),
            ))
        }
        other => {
            let mut text = format!(
                "the check of the other open tasks' declared tests on the merged tree has not \
                 ended for this head: {} are not checked yet",
                list(&s.candidates)
            );
            if let Some((id, _, false)) = other {
                text.push_str(&format!(
                    " (check {id} is of an older base or of other heads)"
                ));
            }
            Ok(Some(json!({"state": "not_ended", "text": text})))
        }
    }
}

/// One line per named task of a recorded check.
/// The answer's text of a current check whose record holds `tasks`, `named` of them named.
fn ended_text(tasks: &[Value], named: &[Value]) -> String {
    if !named.is_empty() {
        return format!("the check named: {}", named_text(named));
    }
    let of = |outcome: &str| -> Vec<String> {
        tasks
            .iter()
            .filter(|t| t["outcome"].as_str().unwrap_or("left_out") == outcome)
            .map(|t| {
                format!(
                    "{} ({}#{})",
                    t["task_id"].as_str().unwrap_or("?"),
                    t["repo"].as_str().unwrap_or("?"),
                    t["pr"]
                )
            })
            .collect()
    };
    let (passes, left) = (of("passes"), of("left_out"));
    let mut parts = Vec::new();
    if !passes.is_empty() {
        parts.push(format!(
            "the other open tasks' declared tests pass on the merged tree ({})",
            passes.join(", ")
        ));
    }
    if !left.is_empty() {
        parts.push(format!(
            "{} have no declared test, so nothing of theirs was run",
            left.join(", ")
        ));
    }
    parts.join("; ")
}

fn named_text(named: &[Value]) -> String {
    let mut parts: Vec<String> = named
        .iter()
        .take(TOLD)
        .map(|t| {
            let what = match t["outcome"].as_str().unwrap_or("") {
                "breaks" => "breaks",
                "breaks_unsure" => "may break (unsure)",
                "fails_without" => "fails on the base without this landing too",
                "conflicts" => "conflicts with the merged tree",
                _ => "not checked",
            };
            let mut s = format!(
                "{} ({}#{}): {what}",
                t["task_id"].as_str().unwrap_or("?"),
                t["repo"].as_str().unwrap_or("?"),
                t["pr"]
            );
            if let Some(d) = t["declared"].as_array().filter(|d| !d.is_empty()) {
                let d: Vec<&str> = d.iter().filter_map(Value::as_str).collect();
                s.push_str(&format!(", declared {}", d.join(", ")));
            }
            if let Some(why) = t["why"].as_str() {
                s.push_str(&format!(", {why}"));
            }
            s
        })
        .collect();
    if named.len() > TOLD {
        parts.push(format!("and {} more", named.len() - TOLD));
    }
    parts.join("; ")
}

/// The checks due of the followed pull requests `follows`, oldest record first.
fn due(c: &Connection, follows: Vec<super::prwatch::Followed>) -> Result<Vec<Due>> {
    let mut out = Vec::new();
    for f in follows {
        if f.closed {
            continue;
        }
        let Some(head) = super::prwatch::newest_head(c, &f.task)? else {
            continue;
        };
        let Some(s) = state(c, &f.task, &f.repo, f.pr, &head)? else {
            continue;
        };
        if s.ended.as_ref().is_some_and(|(_, _, cur)| *cur) {
            continue;
        }
        let Some((slug, branch)) = c
            .query_row(
                "SELECT slug, coalesce(default_branch, 'main') FROM projects WHERE id = ?1",
                [s.project],
                |q| <(String, String)>::try_from(q),
            )
            .optional()?
        else {
            continue;
        };
        let landings: Vec<(i64, String, bool)> = c
            .prepare(
                "SELECT e.id, json_extract(e.payload_json, '$.merge_commit'),
                        julianday('now') - julianday(e.occurred_at) < ?2 / 86400.0
                 FROM events e JOIN runs r ON r.id = e.run_id
                 WHERE e.kind = 'pr_merged' AND r.project_id = ?1
                 ORDER BY e.id DESC LIMIT ?3",
            )?
            .query_map(
                params![s.project, MERGE_WAIT.as_secs() as i64, LANDINGS_READ],
                |q| <(i64, Option<String>, bool)>::try_from(q),
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?
            .into_iter()
            .map(|(id, m, recent)| (id, m.unwrap_or_default(), recent))
            .collect();
        out.push(Due {
            waits_on: s.waits_on,
            task: f.task.clone(),
            repo: f.repo.clone(),
            pr: f.pr,
            head,
            project: s.project,
            slug,
            branch,
            candidates: s.candidates,
            landings,
        });
    }
    out.sort_by_key(|d| d.waits_on);
    Ok(out)
}

/// Every candidate `unchecked` with `why`.
fn every_unchecked(d: &Due, why: String, landed_through: i64) -> Found {
    Found::Done {
        landed_through,
        base_tip: None,
        merged: None,
        tasks: d
            .candidates
            .iter()
            .map(|run| Checked {
                run: run.clone(),
                test_commit: None,
                declared: Vec::new(),
                outcome: Some("unchecked"),
                why: Some(why.clone()),
                lines: Vec::new(),
            })
            .collect(),
        took: Duration::ZERO,
    }
}

/// A git command in `dir` with no hooks and makiba's identity; its stdout, or its exit code and
/// stdout and stderr.
fn git(dir: &Path, args: &[&str]) -> std::result::Result<String, (Option<i32>, String, String)> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", super::run_repo::HOOKS_OFF])
        .args(args)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_AUTHOR_NAME", "makiba")
        .env("GIT_AUTHOR_EMAIL", "makiba@localhost")
        .env("GIT_COMMITTER_NAME", "makiba")
        .env("GIT_COMMITTER_EMAIL", "makiba@localhost")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| (None, String::new(), e.to_string()))?;
    let so = String::from_utf8_lossy(&out.stdout).into_owned();
    if out.status.success() {
        Ok(so)
    } else {
        Err((
            out.status.code(),
            so,
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ))
    }
}

/// A merge commit of `first` and `second` (first parent `first`), made by `merge-tree` and
/// `commit-tree` and held by `hold`: `Ok(Ok(commit))`, `Ok(Err(files))` for a conflict.
fn merge(
    dir: &Path,
    first: &str,
    second: &str,
    hold: &str,
) -> std::result::Result<std::result::Result<String, String>, String> {
    let tree = match git(
        dir,
        &[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            first,
            second,
        ],
    ) {
        Ok(t) => t.lines().next().unwrap_or_default().trim().to_string(),
        Err((Some(1), so, _)) => {
            let files: Vec<&str> = so.lines().skip(1).filter(|l| !l.is_empty()).collect();
            return Ok(Err(files.join(", ")));
        }
        Err((_, _, e)) => return Err(format!("git merge-tree failed: {e}")),
    };
    let commit = git(
        dir,
        &[
            "commit-tree",
            &tree,
            "-p",
            first,
            "-p",
            second,
            "-m",
            "makiba crosscheck",
        ],
    )
    .map_err(|(_, _, e)| format!("git commit-tree failed: {e}"))?
    .trim()
    .to_string();
    git(dir, &["update-ref", hold, &commit])
        .map_err(|(_, _, e)| format!("git update-ref failed: {e}"))?;
    Ok(Ok(commit))
}

fn short(s: &str) -> &str {
    &s[..s.len().min(12)]
}

fn clip(line: &str) -> String {
    if line.chars().count() <= LINE_CHARS {
        line.to_string()
    } else {
        let mut s: String = line.chars().take(LINE_CHARS - 1).collect();
        s.push('…');
        s
    }
}

fn kept(lines: &[String]) -> Vec<String> {
    lines.iter().take(LINES).map(|l| clip(l)).collect()
}

/// The job on its thread.
#[cfg(test)]
fn run(places: &Places, d: &Due, cancel: &AtomicBool, cap: Duration) -> Found {
    run_with(
        places,
        d,
        &super::design_approval::Door::none(),
        cancel,
        cap,
    )
}

/// `run` with the acceptance check set at the door (Issue 2394).
fn run_with(
    places: &Places,
    d: &Due,
    door: &super::design_approval::Door,
    cancel: &AtomicBool,
    cap: Duration,
) -> Found {
    let start = Instant::now();
    let clone = places.repos.join(&d.slug);
    let tracking = format!("refs/remotes/origin/{}", d.branch);
    let Some(base) = super::belt::in_clone(&clone, &d.branch, &tracking, cancel) else {
        if cancel.load(Ordering::SeqCst) {
            return Found::Cancelled;
        }
        // Named against the landings this job read: the result stays current until the next
        // landing or push, and is not run and told again on every pass.
        return every_unchecked(
            d,
            format!("the base origin/{} could not be fetched", d.branch),
            d.landings_read(),
        );
    };
    // The recorded landings: a recent one not in the base yet holds the job; an older one that is
    // not there (a landing into another branch) does not.
    let mut landed_through = 0;
    for (id, m, recent) in &d.landings {
        let held = m.is_empty() || git(&clone, &["merge-base", "--is-ancestor", m, &base]).is_ok();
        if !held && *recent {
            return Found::Wait;
        }
        landed_through = landed_through.max(*id);
    }
    let unchecked_all = |why: String| -> Found {
        match every_unchecked(d, why, landed_through) {
            Found::Done { tasks, .. } => Found::Done {
                landed_through,
                base_tip: Some(base.clone()),
                merged: None,
                tasks,
                took: start.elapsed(),
            },
            f => f,
        }
    };
    match super::gate::repo_check_with(&clone, &base, door) {
        Ok(Some(_)) => {}
        Ok(None) => {
            // No acceptance check on the base: no declared test to run.
            return Found::Done {
                landed_through,
                base_tip: Some(base.clone()),
                merged: None,
                tasks: d
                    .candidates
                    .iter()
                    .map(|run| Checked {
                        run: run.clone(),
                        test_commit: None,
                        declared: Vec::new(),
                        outcome: None,
                        why: None,
                        lines: Vec::new(),
                    })
                    .collect(),
                took: start.elapsed(),
            };
        }
        Err(e) => return unchecked_all(format!("the base's acceptance check: {}", e.0)),
    }
    let program = super::gh::program();
    match super::gate::fetch_with(&clone, &d.repo, d.pr, &d.branch, cancel) {
        Ok((_, h)) if h.eq_ignore_ascii_case(&d.head) => {}
        // Issue 2360: a pull ref behind the head, which GitHub's API and the head branch name.
        Ok((_, h)) => {
            let lag = super::gate::past_lagging_pull_ref(
                &clone,
                &program,
                &d.repo,
                d.pr,
                &d.head,
                &h,
                Some(cancel),
            );
            if let Err(lag) = lag {
                if cancel.load(Ordering::SeqCst) {
                    return Found::Cancelled;
                }
                return unchecked_all(format!(
                    "{}#{} has the head {}",
                    d.repo,
                    d.pr,
                    lag.names(&d.head)
                ));
            }
        }
        Err(e) => {
            if cancel.load(Ordering::SeqCst) {
                return Found::Cancelled;
            }
            return unchecked_all(format!("{}#{} could not be fetched: {}", d.repo, d.pr, e.0));
        }
    }
    let hold = format!("refs/makiba/crosscheck/{}", d.waits_on);
    let m1 = match merge(&clone, &base, &d.head, &format!("{hold}/m1")) {
        Ok(Ok(m)) => m,
        Ok(Err(files)) => {
            let _ = git(&clone, &["update-ref", "-d", &format!("{hold}/m1")]);
            return unchecked_all(format!(
                "{}#{} conflicts with the base ({files})",
                d.repo, d.pr
            ));
        }
        Err(e) => return unchecked_all(e),
    };
    let boundary = push::acceptance_boundary();
    let mut tasks = Vec::new();
    let mut cancelled = false;
    for (i, run) in d.candidates.iter().enumerate() {
        let mut c = Checked {
            run: run.clone(),
            test_commit: None,
            declared: Vec::new(),
            outcome: Some("unchecked"),
            why: None,
            lines: Vec::new(),
        };
        if cancelled || cancel.load(Ordering::SeqCst) {
            cancelled = true;
            break;
        }
        let left = cap.saturating_sub(start.elapsed());
        if left.is_zero() {
            c.why = Some("the check's time ran out".into());
            tasks.push(c);
            continue;
        }
        let (_, repo, pr, h) = run;
        match super::gate::fetch_with(&clone, repo, *pr, &d.branch, cancel) {
            Ok((_, at)) if at.eq_ignore_ascii_case(h) => {}
            // Issue 2360: a pull ref behind the recorded head, which GitHub's API and the head
            // branch name.
            Ok((_, at)) => {
                let lag = super::gate::past_lagging_pull_ref(
                    &clone,
                    &program,
                    repo,
                    *pr,
                    h,
                    &at,
                    Some(cancel),
                );
                if let Err(lag) = lag {
                    if cancel.load(Ordering::SeqCst) {
                        cancelled = true;
                        break;
                    }
                    c.why = Some(format!(
                        "{repo}#{pr} has the head {} (its recorded head)",
                        lag.names(h)
                    ));
                    tasks.push(c);
                    continue;
                }
            }
            Err(e) => {
                if cancel.load(Ordering::SeqCst) {
                    cancelled = true;
                    break;
                }
                c.why = Some(format!("{repo}#{pr} could not be fetched: {}", e.0));
                tasks.push(c);
                continue;
            }
        }
        match super::gate::find_manifest(&clone, &base, h) {
            Ok(None) => {
                c.outcome = None;
                tasks.push(c);
                continue;
            }
            Ok(Some((m, declared))) => {
                c.declared = declared;
                if m.eq_ignore_ascii_case(h) {
                    c.why = Some(
                        "only its test commit is pushed; its declared tests fail there by design, \
                         so a landing cannot be told to break them"
                            .into(),
                    );
                    c.test_commit = Some(m);
                    tasks.push(c);
                    continue;
                }
                c.test_commit = Some(m);
            }
            Err(e) => {
                c.why = Some(format!("its test commit could not be read: {}", e.0));
                tasks.push(c);
                continue;
            }
        }
        let held = format!("{hold}/{i}");
        let m2 = match merge(&clone, h, &m1, &format!("{held}/m2")) {
            Ok(Ok(m)) => m,
            Ok(Err(files)) => {
                c.outcome = Some("conflicts");
                c.why = Some(format!("its head conflicts with the merged tree ({files})"));
                tasks.push(c);
                continue;
            }
            Err(e) => {
                c.why = Some(e);
                tasks.push(c);
                continue;
            }
        };
        match git(&clone, &["diff", "--name-only", "--no-renames", &base, &m2]) {
            Ok(paths) => {
                if let Some(p) = paths
                    .lines()
                    .find(|p| push::MANIFESTS.contains(&p.rsplit('/').next().unwrap_or(p)))
                {
                    c.why = Some(format!(
                        "the merged tree changes {p}, and the local check has no network to \
                         fetch what it adds"
                    ));
                    tasks.push(c);
                    continue;
                }
            }
            Err((_, _, e)) => {
                c.why = Some(format!("the merged tree's paths could not be read: {e}"));
                tasks.push(c);
                continue;
            }
        }
        let scratch = format!("crosscheck-{}-{i}", d.waits_on);
        let check = |b: &str, s: &str, bound: Duration| {
            push::run_checker(
                places,
                &clone,
                &scratch,
                (b, s, "head"),
                &boundary,
                bound,
                cancel,
            )
        };
        // What is left of the job's time now, after this candidate's fetch and merges.
        let left = cap.saturating_sub(start.elapsed());
        if left.is_zero() {
            c.why = Some("the check's time ran out".into());
            tasks.push(c);
            continue;
        }
        let bound = left.min(push::LOCAL_CAP);
        let ran_out = |t0: Instant| bound < push::LOCAL_CAP && t0.elapsed() >= bound;
        let t0 = Instant::now();
        let first = check(&m1, &m2, bound);
        match first {
            Err(e) if e == push::CHECK_CANCELLED => {
                cancelled = true;
                break;
            }
            Err(e) => c.why = Some(e),
            Ok(Local::Go) => {
                c.outcome = Some("passes");
            }
            Ok(Local::Unjudged(_)) if ran_out(t0) => {
                c.why = Some("the check's time ran out".into());
            }
            Ok(Local::Unjudged(why)) => c.why = Some(why),
            Ok(Local::Refused { lines, .. }) => {
                c.lines = kept(&lines);
                let m0 = match merge(&clone, h, &base, &format!("{held}/m0")) {
                    Ok(Ok(m)) => Some(m),
                    Ok(Err(files)) => {
                        c.outcome = Some("breaks_unsure");
                        c.why = Some(format!(
                            "the base alone does not merge with its head (conflict in {files}), \
                             so whether this landing breaks it cannot be told"
                        ));
                        None
                    }
                    Err(e) => {
                        c.outcome = Some("breaks_unsure");
                        c.why = Some(format!(
                            "{e}, so whether this landing breaks it cannot be told"
                        ));
                        None
                    }
                };
                if let Some(m0) = m0 {
                    // What is left of the job's time once the baseline is merged.
                    let base_left = cap.saturating_sub(start.elapsed());
                    if base_left.is_zero() {
                        c.outcome = Some("breaks_unsure");
                        c.why = Some(
                            "the check's time ran out before the base alone was checked".into(),
                        );
                    } else {
                        let base_bound = base_left.min(push::LOCAL_CAP);
                        let t0 = Instant::now();
                        match check(&base, &m0, base_bound) {
                            Err(e) if e == push::CHECK_CANCELLED => {
                                cancelled = true;
                                break;
                            }
                            Ok(Local::Go) => c.outcome = Some("breaks"),
                            Ok(Local::Refused { lines, .. }) => {
                                c.outcome = Some("fails_without");
                                c.why =
                                    Some("it fails on the base without this landing too".into());
                                c.lines = kept(&lines);
                            }
                            // The checker's own words name its cap of LOCAL_CAP; a run bounded
                            // by the rest of the job's budget is told as that.
                            Ok(Local::Unjudged(_))
                                if base_bound < push::LOCAL_CAP && t0.elapsed() >= base_bound =>
                            {
                                c.outcome = Some("breaks_unsure");
                                c.why = Some(
                                    "the check's time ran out before the base alone was checked"
                                        .into(),
                                );
                            }
                            Ok(Local::Unjudged(why)) | Err(why) => {
                                c.outcome = Some("breaks_unsure");
                                c.why = Some(format!(
                                    "the base alone could not be checked ({why}), so whether \
                                     this landing breaks it cannot be told"
                                ));
                            }
                        }
                    }
                }
            }
        }
        tasks.push(c);
    }
    // The held merges are let go.
    if let Ok(refs) = git(
        &clone,
        &["for-each-ref", "--format=%(refname)", &format!("{hold}/")],
    ) {
        for r in refs.lines().filter(|r| !r.is_empty()) {
            let _ = git(&clone, &["update-ref", "-d", r]);
        }
    }
    let _ = git(&clone, &["update-ref", "-d", &format!("{hold}/m1")]);
    if cancelled {
        return Found::Cancelled;
    }
    Found::Done {
        landed_through,
        base_tip: Some(base),
        merged: Some(m1),
        tasks,
        took: start.elapsed(),
    }
}

/// Issue 2810: the notice's last sentence, what makibad does with P's head now: it does not ask
/// while a question waits for the person (step S-29) or when the head waits for no request, else
/// it asks, and `review`, the state the gate will read, says whether the gate then refuses it or
/// puts it to the person.
fn what_next(c: &Connection, d: &Due, review: Option<&Value>) -> Result<String> {
    let of = (d.repo.as_str(), d.pr, d.head.as_str());
    let settle = " Settle the order before it lands: makibad";
    if let Some(a) = super::auto_merge::answer_waits(c, of.0, of.1)? {
        let why = if a.answered {
            "was answered other than yes, and no new head was pushed since"
        } else {
            "waits for the person's answer"
        };
        return Ok(format!(
            "{settle} does not ask for its merge now, because pending entry {} of {} {why}.",
            a.entry, a.task
        ));
    }
    if super::serial::push_held(c, &d.task)? || !super::auto_merge::will_ask(c, of.0, of.1, of.2)? {
        return Ok(format!(
            "{settle} does not ask for its merge now (a hold, a push or an update of it stands, or \
             a merge request for this head was made already)."
        ));
    }
    // A landing or a candidate's push during the check: the ask waits for the next one.
    if pending(c, &d.task, of.0, of.1, of.2)? {
        return Ok(format!(
            "{settle} does not ask for its merge now: this check is due again first."
        ));
    }
    // A head asked for before is asked for again only after a pause, its CI or an answer.
    let when = if super::auto_merge::requested(c, of.0, of.1, of.2)? {
        "asks for its merge again by itself (after a pause, or once its CI has ended)"
    } else {
        "asks for its merge now"
    };
    let asks = format!("{settle} {when}, unless you hold it (merge action hold)");
    let mode = super::gate::project_mode(c, Some(&d.slug))?;
    let Some(r) = review.filter(|r| r["unread_error"].is_null()) else {
        return Ok(format!("{asks}."));
    };
    let state = r["state"].as_str().unwrap_or_default();
    let acceptance = mode == "acceptance";
    // As the gate judges it: a stale review is refused under either mode, another bad one under
    // acceptance, where the person decides a change of makiba's lists alone.
    let bad = acceptance && ["none", "not-established", "blockers"].contains(&state);
    let line = super::door::review_warning(r).line;
    let left = if bad {
        line.clone()
    } else {
        format!("its diff review left {} finding(s) to fix", r["left"]["n"])
    };
    Ok(
        if state == "stale" || bad && r["lists_only"] != json!(true) {
            format!("{asks}, and the merge gate will refuse it: {line}.")
        } else if bad || acceptance && !r["left"].is_null() {
            format!(
                "{asks}, and it lands only once the person approves its merge entry (makiba merge \
             approve <id>): {left}."
            )
        } else {
            format!("{asks}.")
        },
    )
}

/// The job's record and notice, in one transaction.
#[allow(clippy::too_many_arguments)]
fn write(
    w: &StateWriter,
    d: &Due,
    landed_through: i64,
    base_tip: Option<&str>,
    merged: Option<&str>,
    tasks: &[Checked],
    took: Duration,
    clone: &Path,
) -> Result<()> {
    // Issue 2810: read before the transaction, since it runs git; only a notice needs it.
    let told = tasks
        .iter()
        .any(|t| t.outcome.is_some_and(|o| NAMED.contains(&o)));
    let review = match base_tip {
        Some(base) if told => Some(super::door::review_at(
            w.conn(),
            clone,
            base,
            &d.head,
            &d.task,
        )?),
        _ => None,
    };
    w.transaction(|w| {
        // A current check of the record written meanwhile (not by this pass: it runs one job at a
        // time) leaves nothing to write.
        let candidates = candidates_in(w.conn(), d.project, &d.task)?;
        if let Some((_, p)) = newest_ended(w.conn(), d.waits_on)?
            && current(w.conn(), d.project, &p, &candidates)?
        {
            return Ok(());
        }
        let mut kept_tasks = Vec::new();
        for t in tasks {
            if still(w, &t.run)? {
                kept_tasks.push(t);
            }
        }
        let checked: Vec<Value> = tasks
            .iter()
            .map(|t| json!({"task_id": t.run.0, "head": t.run.3}))
            .collect();
        let shown: Vec<Value> = kept_tasks
            .iter()
            .map(|t| {
                let mut v = json!({"task_id": t.run.0, "repo": t.run.1, "pr": t.run.2,
                    "head": t.run.3, "test_commit": t.test_commit, "declared": t.declared,
                    "outcome": t.outcome.unwrap_or("left_out")});
                if let Some(why) = &t.why {
                    v["why"] = json!(why);
                }
                if !t.lines.is_empty() {
                    v["lines"] = json!(t.lines);
                }
                v
            })
            .collect();
        let payload = json!({
            "repo": d.repo, "pr": d.pr, "head_oid": d.head, "waits_on": d.waits_on,
            "landed_through": landed_through, "base": d.branch, "base_tip": base_tip,
            "merged": merged, "checked": checked, "tasks": shown,
            "took_ms": took.as_millis() as i64,
        });
        write_event(w, "crosscheck_ended", "makibad", Some(&d.task), &payload)?;
        let named: Vec<Value> = shown
            .into_iter()
            .filter(|t| t["outcome"].as_str().is_some_and(|o| NAMED.contains(&o)))
            .collect();
        if named.is_empty() {
            return Ok(());
        }
        let mut body = format!(
            "Landing {}#{} at {} on origin/{} at {}: {}.",
            d.repo,
            d.pr,
            short(&d.head),
            d.branch,
            base_tip.map_or("?", short),
            named_text(&named)
        );
        for t in named.iter().take(TOLD) {
            if let Some(lines) = t["lines"].as_array().filter(|l| !l.is_empty()) {
                let l: Vec<&str> = lines.iter().take(8).filter_map(Value::as_str).collect();
                body.push_str(&format!(
                    " {} checker lines: {}",
                    t["task_id"].as_str().unwrap_or("?"),
                    l.join(" | ")
                ));
            }
        }
        body.push_str(&what_next(w.conn(), d, review.as_ref())?);
        super::door::notice(w, AGENT_SECRETARY, &d.task, &body)?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn due(landings: Vec<(i64, String, bool)>) -> Due {
        Due {
            waits_on: 3,
            task: "p".into(),
            repo: "o/r".into(),
            pr: 7,
            head: "h".into(),
            project: 1,
            slug: "no-such-clone".into(),
            branch: "main".into(),
            candidates: vec![("c1".into(), "o/r".into(), 11, "c".into())],
            landings,
        }
    }

    /// A base that cannot be fetched is named unchecked against the landings the job read, so the
    /// result is current until the next landing and is not run and told again on every pass.
    #[test]
    fn a_base_that_cannot_be_fetched_is_checked_through_the_landings_read() {
        let dir = tempfile::tempdir().unwrap();
        let places = Places {
            workers: dir.path().join("w"),
            docs: dir.path().join("d"),
            repos: dir.path().join("repos"),
            settings: dir.path().join("s"),
            state_db: dir.path().join("state.db"),
        };
        let d = due(vec![(5, "abc".into(), false), (9, String::new(), true)]);
        match run(&places, &d, &AtomicBool::new(false), JOB_CAP) {
            Found::Done {
                landed_through,
                tasks,
                ..
            } => {
                assert_eq!(landed_through, 9);
                assert_eq!(tasks[0].outcome, Some("unchecked"));
                assert!(
                    tasks[0]
                        .why
                        .as_deref()
                        .unwrap()
                        .contains("could not be fetched")
                );
            }
            _ => panic!("not done"),
        }
    }

    /// A check that left a task out for having no declared test does not say that task's tests
    /// pass.
    #[test]
    fn a_task_left_out_is_not_said_to_pass() {
        let tasks = vec![
            json!({"task_id": "c1", "repo": "o/r", "pr": 11, "outcome": "passes"}),
            json!({"task_id": "c2", "repo": "o/r", "pr": 12, "outcome": "left_out"}),
        ];
        let text = ended_text(&tasks, &[]);
        assert!(
            text.contains("pass on the merged tree (c1 (o/r#11))"),
            "{text}"
        );
        assert!(
            text.contains("c2 (o/r#12)") && text.contains("no declared test"),
            "{text}"
        );
        let only_left = ended_text(&tasks[1..], &[]);
        assert!(!only_left.contains("pass"), "{only_left}");
    }
}
