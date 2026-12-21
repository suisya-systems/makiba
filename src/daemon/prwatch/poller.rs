//! One CI poller: the thread that reads a watched head's checks.

use super::*;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Concluded(Summary, u32),
    Failed(String),
}

pub(super) struct Done {
    pub(super) id: i64,
    /// The `started_at` of the activation this result is for.
    pub(super) stamp: String,
    pub(super) repo: String,
    pub(super) pr: i64,
    pub(super) head: String,
    pub(super) outcome: Outcome,
    /// What a failed result's notice carries of the failed jobs' logs (Issue 327).
    pub(super) excerpt: Option<String>,
}

/// What a poller's thread sends: its result and, for a failed one, the attempts of the head's
/// workflow runs that result concluded on (Issue 427).
pub(super) struct Finished {
    pub(super) done: Done,
    pub(super) run_attempts: Option<Value>,
    /// A failed result of a head that is its branch's test commit alone (Issue 1564).
    pub(super) lone_test_commit: bool,
    /// Issue 1784: a failed result whose only failed check is `acceptance` and whose job logs
    /// hold only approvable `acceptance-check:` lines.
    pub(super) acceptance_approvable: bool,
    /// Issue 1948: the `acceptance` job's checker lines of a failed result whose log holds
    /// `acceptance-check: not approvable` (`not_approvable_lines`).
    pub(super) acceptance_lines: Option<Vec<String>>,
    /// Issue 2339: a failed result whose failed jobs GitHub never started (`never_started`), and
    /// what the poller did about it.
    pub(super) infra: Option<InfraEnd>,
    /// Issue 2329: of a passed result of a lone test commit, the names of the checks it was
    /// concluded on (a check run's `name`, a status's `context`), sorted; else empty.
    pub(super) checks: Vec<String>,
    /// Issue 2566: of a failed result, its failed checks (`failed_checks`), null when GitHub did
    /// not say which it requires; else null.
    pub(super) failed: Value,
}

/// Issue 2329: the names of the checks of `seen` (a check run's `name`, a status's `context`),
/// sorted, each once.
pub(super) fn check_names(seen: &[Value]) -> Vec<String> {
    let names: std::collections::BTreeSet<String> = seen
        .iter()
        .filter_map(|e| e["name"].as_str().or_else(|| e["context"].as_str()))
        .map(String::from)
        .collect();
    names.into_iter().collect()
}

/// What became of a failed result whose jobs GitHub never started (Issue 2339).
pub(super) enum InfraKind {
    /// The head's failed jobs were rerun, the first time: the head is watched again.
    Rerun,
    /// The head was rerun this many times (the bound) and was not started again (Issue 2383).
    Second(i64),
    /// The rerun call reported failure (it may still have been applied): its text.
    RerunFailed(String),
}

pub(super) struct InfraEnd {
    pub(super) kind: InfraKind,
    /// The workflow runs of the jobs, and the names of the jobs.
    pub(super) runs: Vec<i64>,
    pub(super) names: Vec<String>,
    /// The first run and the attempt makibad's rerun makes of it (the job read's attempt, plus 1).
    pub(super) seen: Option<(i64, i64)>,
}

/// How many times a head whose jobs GitHub never started is rerun (Issue 2383).
pub(super) const MAX_INFRA_RERUNS: i64 = 4;

/// The wait before the rerun after `tries` earlier ones: none for the first, then `base`, twice
/// that, four times that (Issue 2383).
pub(super) fn infra_wait(base: Duration, tries: i64) -> Duration {
    if tries <= 0 {
        return Duration::ZERO;
    }
    base.saturating_mul(1u32 << (tries - 1).min(16))
}

/// Rerun the failed jobs of `never`, unless the head was rerun this way `MAX_INFRA_RERUNS` times
/// before (`tries`), after the wait `infra_wait` gives. `None`: cancelled. A call cancelled by a
/// shutdown may have been applied: the head is then asked once more by the watch that starts
/// again, as after a crash between the call and its record.
pub(super) fn infra_end(
    gh: &str,
    repo: &str,
    never: NeverStarted,
    tries: i64,
    wait: Duration,
    cancel: &AtomicBool,
) -> Option<InfraEnd> {
    let runs: Vec<i64> = never.runs.iter().map(|r| r.0).collect();
    let seen = never.runs.first().map(|(run, attempt)| (*run, attempt + 1));
    let tried = tries >= MAX_INFRA_RERUNS;
    let mut kind = if tried {
        InfraKind::Second(tries)
    } else {
        InfraKind::Rerun
    };
    if !tried {
        sleep_unless(cancel, infra_wait(wait, tries));
        if cancel.load(Ordering::SeqCst) {
            return None;
        }
        for run in &runs {
            match super::gh::rerun_failed_jobs(gh, repo, *run, cancel) {
                Ok(()) => {}
                Err(GhError::Cancelled) => return None,
                Err(e) => {
                    kind = InfraKind::RerunFailed(super::gh::error_text(e));
                    break;
                }
            }
        }
    }
    Some(InfraEnd {
        kind,
        runs,
        names: never.names,
        seen,
    })
}

/// Whether `head` is, in the project's clone `dir`, the only commit of its branch over
/// `origin/<branch>`, declares an acceptance test and changes nothing under `.github/` (Issue
/// 1564). What cannot be read is `false`.
pub(super) fn lone_test_commit(dir: &Path, branch: &str, head: &str) -> bool {
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", super::run_repo::HOOKS_OFF])
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
    };
    let base = format!("refs/remotes/origin/{branch}");
    let only = git(&["rev-list", "--max-count=2", &format!("{base}..{head}")])
        .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == head);
    only && matches!(
        super::gate::find_manifest(dir, &base, head),
        Ok(Some((m, _))) if m == head
    ) && git(&[
        "diff",
        "--quiet",
        &format!("{head}^"),
        head,
        "--",
        ".github",
    ])
    .is_some()
}

/// The project's clone in `repos` and its default branch, of the run of watch `id`.
pub(super) fn watched_clone(
    c: &Connection,
    repos: &Path,
    id: i64,
) -> Result<Option<(PathBuf, String)>> {
    let found: Option<(String, String)> = c
        .query_row(
            "SELECT p.slug, coalesce(p.default_branch, 'main')
             FROM pr_watches w JOIN runs r ON r.id = w.run_id
             JOIN projects p ON p.id = r.project_id WHERE w.id = ?1",
            [id],
            |r| r.try_into(),
        )
        .optional()?;
    Ok(found.map(|(slug, branch)| (repos.join(slug), branch)))
}

pub(super) struct Poller {
    pub(super) stamp: String,
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) handle: Option<JoinHandle<()>>,
}

impl Poller {
    pub(super) fn stop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub(super) fn sleep_unless(cancel: &AtomicBool, d: Duration) {
    let until = Instant::now() + d;
    while Instant::now() < until && !cancel.load(Ordering::SeqCst) {
        std::thread::sleep(SLICE.min(until - Instant::now()));
    }
}

/// The poll of one activation: `poll_rerun` for a rerun of the head's failed jobs (Issue 375),
/// `poll` for any other; `(interval, budget)` are the poll's. A `Concluded` outcome leaves in
/// `seen` the entries it was concluded from (Issue 327).
fn poll_activation(
    gh: &str,
    repo: &str,
    head: &str,
    (interval, budget): (Duration, Duration),
    rerun: bool,
    cancel: &AtomicBool,
    seen: &mut Vec<Value>,
) -> Option<Outcome> {
    if rerun {
        poll_rerun(gh, repo, head, interval, budget, cancel, seen)
    } else {
        poll_into(gh, repo, head, interval, budget, cancel, seen)
    }
}

/// `poll_activation` until a result: a failed conclusion is kept only once `after_failed` reads
/// the checks decided failed again, with the runs it concluded on (Issue 427); otherwise the
/// poll goes on. A failed result leaves in `seen` the entries of that second reading, which it
/// was concluded from (Issue 327). `None`: cancelled.
pub(super) fn poll_finished(
    gh: &str,
    repo: &str,
    head: &str,
    (interval, budget): (Duration, Duration),
    rerun: bool,
    cancel: &AtomicBool,
    seen: &mut Vec<Value>,
) -> Option<(Outcome, Option<Value>)> {
    loop {
        match poll_activation(gh, repo, head, (interval, budget), rerun, cancel, seen)? {
            Outcome::Concluded(s, attempts) if s.status == "failed" => {
                match after_failed(gh, repo, head, cancel) {
                    AfterFailed::Failed(s, runs, entries) => {
                        *seen = entries;
                        return Some((Outcome::Concluded(s, attempts), runs));
                    }
                    AfterFailed::GoOn => sleep_unless(cancel, interval),
                    AfterFailed::Cancelled => return None,
                }
            }
            other => return Some((other, None)),
        }
    }
}

/// Watch `head` until the checks are decided or the watch cannot go on (carried
/// `_self_poll_watch` and `_resolve_final_status`). `None`: cancelled. A `Concluded` outcome
/// leaves in `seen` the entries of the reading it was concluded from (Issue 327).
pub(super) fn poll_into(
    gh: &str,
    repo: &str,
    head: &str,
    interval: Duration,
    budget: Duration,
    cancel: &AtomicBool,
    seen: &mut Vec<Value>,
) -> Option<Outcome> {
    let (mut attempts, mut bad_since) = (0u32, None::<Instant>);
    loop {
        if cancel.load(Ordering::SeqCst) {
            return None;
        }
        attempts += 1;
        // Why this observation did not settle anything, if it did not.
        let bad = match observe(gh, repo, head, cancel) {
            Err(GhError::Missing) => return Some(Outcome::Failed("gh_missing".into())),
            Err(GhError::Cancelled) => return None,
            Err(GhError::Failed(f)) => Some(format!("gh_unreadable: {}", f.message)),
            Ok(entries) => {
                let s = summarize(&entries);
                if s.total == 0 {
                    Some("no_checks: the head has no check runs and no statuses".to_string())
                } else {
                    bad_since = None;
                    // A failed check with a sibling still running waits for the sibling.
                    if s.pending_count == 0 {
                        if s.status != "passed" {
                            *seen = entries;
                            return Some(Outcome::Concluded(s, attempts));
                        }
                        // The checks are read again once no workflow run is going: one that
                        // started and failed meanwhile is in them, and it is the verdict.
                        if !unfinished_runs(gh, repo, head, cancel) {
                            match observe(gh, repo, head, cancel) {
                                Ok(again) => {
                                    let s = summarize(&again);
                                    if s.pending_count == 0 && s.total > 0 {
                                        *seen = again;
                                        return Some(Outcome::Concluded(s, attempts));
                                    }
                                }
                                Err(GhError::Cancelled) => return None,
                                Err(_) => {}
                            }
                        }
                    }
                    None
                }
            }
        };
        if let Some(reason) = bad {
            let since = *bad_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= budget {
                return Some(Outcome::Failed(reason));
            }
        }
        sleep_unless(cancel, interval);
    }
}

/// The watch of a rerun (Issue 375). Right after `gh run rerun --failed` the checks may still
/// read the old failed attempt while the workflow run is queued, so a verdict, failed or passed,
/// is taken only from a reading with no pending check, a readable list of workflow runs none of
/// which is going, and a second reading of the checks that is decided; and only once the rerun
/// was seen going (a pending check or an unfinished run), or once the budget has passed since
/// this poller started with decided readings only (the rerun ended before it was recorded, or
/// never started: what is read is the head's result either way). What cannot be read, the runs
/// included, is retried until the budget has passed since the first such reading, and then ends
/// the watch without a result.
fn poll_rerun(
    gh: &str,
    repo: &str,
    head: &str,
    interval: Duration,
    budget: Duration,
    cancel: &AtomicBool,
    seen: &mut Vec<Value>,
) -> Option<Outcome> {
    let started = Instant::now();
    let (mut attempts, mut bad_since, mut seen_going) = (0u32, None::<Instant>, false);
    loop {
        if cancel.load(Ordering::SeqCst) {
            return None;
        }
        attempts += 1;
        let unreadable = |e: GhError| match e {
            GhError::Missing => Err(Outcome::Failed("gh_missing".into())),
            GhError::Cancelled => Ok(None),
            GhError::Failed(f) => Ok(Some(format!("gh_unreadable: {}", f.message))),
        };
        // `Err`: the watch ends with that outcome; `Ok(None)` with `cancel` set: cancelled.
        let step = (|| -> std::result::Result<Option<String>, Outcome> {
            let s = match observe(gh, repo, head, cancel) {
                Ok(entries) => summarize(&entries),
                Err(e) => return unreadable(e),
            };
            if s.total == 0 {
                return Ok(Some(
                    "no_checks: the head has no check runs and no statuses".into(),
                ));
            }
            if s.pending_count > 0 {
                seen_going = true;
                return Ok(None);
            }
            match runs_going(gh, repo, head, cancel) {
                Ok(true) => {
                    seen_going = true;
                    return Ok(None);
                }
                Ok(false) => {}
                Err(e) => return unreadable(e),
            }
            if !seen_going && started.elapsed() < budget {
                return Ok(None);
            }
            match observe(gh, repo, head, cancel) {
                Ok(again) => {
                    let s = summarize(&again);
                    if s.pending_count == 0 && s.total > 0 {
                        *seen = again;
                        return Err(Outcome::Concluded(s, attempts));
                    }
                    Ok(None)
                }
                Err(e) => unreadable(e),
            }
        })();
        let bad = match step {
            Err(outcome) => return Some(outcome),
            Ok(bad) => bad,
        };
        if cancel.load(Ordering::SeqCst) {
            return None;
        }
        match bad {
            Some(reason) => {
                let since = *bad_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= budget {
                    return Some(Outcome::Failed(reason));
                }
            }
            None => bad_since = None,
        }
        sleep_unless(cancel, interval);
    }
}
