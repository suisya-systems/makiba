//! Finishing a `push` (Issue 190, spec section 12). The door accepts it for a run with a code
//! worktree; this pass gives every `accepted` push a thread of its own, which runs git outside
//! the door's transaction and touches no database, and writes what the thread found on a later
//! tick: the command `done` with `branch_pushed` and a notice naming the head, or `failed` with a
//! notice saying why, together.
//!
//! The thread checks, at the time it runs, reading the run's own repository only (Issue 241,
//! `run_repo`): the worktree is strictly under the workers folder and a work tree of the run's
//! repository `<state>/git/<task>`, on the run's branch, with no uncommitted change to a tracked
//! file and nothing half-joined (a merge, rebase, cherry-pick or revert, one commit or a
//! sequence). It hands the head to the project's repository as `refs/makiba/runs/<task>` and,
//! from there, pushes `<head>:refs/heads/<branch>` to `origin`, never forced, with no terminal
//! prompt, so a missing credential fails at once with git's message. A restart runs an
//! `accepted` push again; git finds it pushed already or pushes it.
//!
//! Issue 1575: after a push of a branch that never had a pull request, `makibad` opens one
//! (`pr_open`) and records it. The attempt is written (`pr_open_attempted`) in the transaction of
//! the push's end, sent once by a job of this pass, and ended by `pr_open_ended`; one attempt is
//! made for a repository's branch, and an attempt found without an end after a restart is only
//! read back.
//!
//! `update` (Issue 183) runs here too, after the same checks and the same hand-over, in the
//! project's repository: it fetches the base and the branch from `origin` by their full refs,
//! refuses a branch not at origin or one that moved there (not an ancestor of the worktree's
//! head), merges `origin/<base>` when the head does not hold it (a merge commit made by
//! `git merge-tree --write-tree` and `commit-tree`, as git's own identity or, where git has none,
//! makiba <makiba@localhost>; never a rebase; a conflict names its files and
//! leaves nothing behind), and pushes the result when origin does not have it, never forced. The
//! worktree is not touched: the worker brings the new head in by a fast-forward of its own, which
//! `makibad` itself asks of it, as it asks it to resolve a conflict (Issue 1642). Done:
//! `branch_updated` with the old and new head, or, when nothing was merged or pushed, a notice
//! naming origin's head. A restart runs it again. One job runs per worktree and per project's
//! repository at a time (Issue 369): two jobs of one project would fetch the same
//! `refs/remotes/origin/<base>` at once, and git's ref lock lets only one through.

use super::gate;
use super::pr_open::{self, Commit};
use super::prepare::Places;
use super::review::Form;
use super::run_repo;
use super::serial;
use crate::db::Result;
use crate::db::writer::{StateWriter, write_event};
use crate::hooks::git_hook::find;
use crate::hooks::private_repos;
use crate::hooks::private_strings::{self, Known, Tally};
use crate::spec::AGENT_SECRETARY;
use rusqlite::OptionalExtension;
use serde_json::json;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ','now')";

#[derive(Clone)]
struct Job {
    command: i64,
    /// `push` or `update`.
    verb: String,
    task: String,
    branch: String,
    project: String,
    worktree: Option<String>,
    /// `update`'s base branch.
    base: Option<String>,
    /// `push`'s `head`: the branch's test commit, pushed alone (Issue 307).
    head: Option<String>,
    /// What the check before CI needs from `state.db`, read when the job starts.
    before: Before,
    /// An `update` makibad started on its queue readiness judgement (Issue 475): the
    /// `queue_readiness` event, and the pull request and head it judged, whose new head `finish`
    /// records.
    readiness: Option<Readiness>,
}

#[derive(Clone)]
struct Readiness {
    repo: String,
    pr: i64,
    head: String,
}

/// Issue 307: the project's default branch and the heads with a failed CI run on any pull request
/// of the task's branch (`door::failed_heads`, the gate's reader). Issue 1125: a pull request of
/// the branch is one watched by any run of the same project on the same branch, so a task
/// dispatched to continue a closed task's pull request counts the failed run recorded there at the
/// test commit; the check asks for it by the test commit's full id, which fixes the declared tests.
/// The binding is the recording run's project and branch, as the door recorded it.
#[derive(Clone, Default)]
struct Before {
    /// Issue 2394: the lists the person set at the door for the task's project, which every list
    /// the push reads takes as a third place.
    door: super::design_approval::Door,
    default_branch: String,
    failed: BTreeSet<String>,
    /// Issue 2329: of the same pull requests, the test commits whose CI did not fail and that may
    /// go on without the test-first proof (`door::unproven_heads`): the rest of the branch goes
    /// after them as after a failed run. The merge gate never takes them as one. Issue 2479: under
    /// limits, with the task's test commits of `push_gate::task_proofs`.
    unproven: BTreeSet<String>,
    /// Issue 337: why the task's test commit may not go yet (`design_wait`), read at job start,
    /// whether or not the hold list can be read: that is asked at the fetched base, for
    /// `makibad_opened`.
    design: Option<String>,
    /// Issue 2932: a task a lane started from a `decision` Issue without the person's own yes to
    /// its design (`design_approval::decided`): nothing of it is pushed.
    undecided: bool,
    /// Issue 2812: the held paths of the task's kept change that makibad's yes alone lets go
    /// (`design_approval::opened_by_makibad`).
    makibad_opened: Vec<String>,
    /// Issue 1422: the task's one design approval is makibad's (`design_approval::makibad_only`):
    /// its branch's changes are judged before they go (`design_approval::push_refusal`).
    makibad_approved: bool,
    /// Issue 2812: the task is held while its commits touch the hold list and neither the person
    /// nor the operator has approved a design of it (`design_approval::hold_refusal`).
    hold: bool,
    /// Issue 2812: the files of the design makibad approved (`design_approval::approved_files`).
    approved_files: Vec<String>,
    /// Issue 1758: the everyday tests makibad's design approval covers
    /// (`design_approval::everyday_tests`), whose edits the push lets go.
    designed_tests: Vec<String>,
    /// Issue 1487: the merge approval mode is `acceptance`.
    acceptance: bool,
    /// Issue 1487: the head of the task's newest passed diff review, when that review was asked to
    /// check a refactor-only claim and found no blocker.
    refactor_reviewed: Option<String>,
    /// Issue 1558: the run's open pull request, whose new head a `push` records itself.
    open: Option<Open>,
    /// Issue 1575: no run of the project on this branch has a pull request recorded.
    bare: bool,
    /// Issue 1575: the project's `origin_url`.
    origin_url: Option<String>,
    /// Issue 1768: a push makibad started on a worker's done report (the report's message id, 0
    /// when it is not recorded): the head the report names, pushed only when it is the branch's
    /// test commit.
    reported: Option<i64>,
    /// Issue 1780: that push is of a fix of the run's open pull request.
    fix: bool,
    /// Issue 1902: the last id the report names, when it is not the head.
    last: Option<String>,
    /// Issue 1780: for a fix, `fix_refusal` as read when the job starts. Issue 1640: for a
    /// reported first push, `first_refusal`.
    fix_judged: Option<std::result::Result<String, String>>,
    /// Issue 2266: for a reported first push, the kept hold of the task that stands when the job
    /// starts (`auto_merge::kept_hold`), which stops the push of a test commit alone too.
    held: Option<i64>,
    /// Issue 2312: a rebuild of the run is open (`rebuild::open`) when the job starts: nothing goes,
    /// whoever asked (the door refuses the secretary's; this stops makibad's own on a report).
    rebuilding: bool,
    /// Issue 1845: another task's branch holds a shared push back (`serial::holder`), and the
    /// design's files that tell a test commit of a shared task; read when the job starts.
    held_back: bool,
    design_files: Vec<String>,
    /// Issue 2026: the other open, unlanded runs whose design files meet this task's
    /// (`overlap::others`), read when the job starts.
    overlap: Vec<super::overlap::Other>,
    /// Issue 2001: the folders the job's thread judges the declared tests with before a push
    /// (`local_acceptance`), set when the thread starts; without them nothing is judged.
    local: Option<Places>,
    /// Issue 2001: set by the job's thread when the declared tests could not be judged before the
    /// push (`local_acceptance`): why, for the secretary's notice.
    unjudged: std::cell::RefCell<Option<String>>,
    /// Issue 2246: set by the job's thread when `before_ci` refuses the head for protected paths
    /// changed after the test commit (Issue 1436): the head refused, the test commit and the
    /// paths, which the job's record (`check_change_first`) keeps for the merge order.
    refused_first: std::cell::RefCell<Option<(String, String, Vec<String>)>>,
    /// Issue 2402: set by the job's thread once it knows the head it would send, before the checks
    /// that may refuse it (`stale_gate_heads` reads it).
    candidate: std::cell::RefCell<Option<String>>,
    /// Issue 2402: set by the job's thread when it ends: the heads of `gate_heads` that the head
    /// it tried supersedes, whose entries `finish` withdraws.
    stale: std::cell::RefCell<Vec<String>>,
    /// Issue 2010: the known private strings (`private_strings::read`), read when the job starts,
    /// or why they cannot be, which refuses the job. `None` only where no pass started the job
    /// (this module's own tests): nothing is known then.
    private: Option<std::result::Result<Vec<Known>, String>>,
    /// Issue 2006: the ledger's heads of the task and its open stop entries, read when the job
    /// starts (`tracked_files::push_refusal`).
    tracked: super::tracked_files::Ledger,
    /// Issue 2402: the project's `repository_mode` is `limits`, read when the job starts; the door
    /// refuses a change of it while a push or update of the project is accepted, so it holds for
    /// the whole job.
    limits: bool,
    /// Issue 2402: the heads of the task's branch the person said yes to (`push_gate::passed`).
    passed: BTreeSet<String>,
    /// Issue 2402: the heads of the task's open gate entries, read when the job starts
    /// (`push_gate::waiting_heads`).
    gate_heads: Vec<String>,
}

/// Issue 1558: the run's current pull request as read when the job starts, with what the `pr`
/// verb's check of a `pushed` head takes (`door::pr_before_ci`).
#[derive(Clone)]
struct Open {
    repo: String,
    pr: i64,
    /// The head recorded last, and the id of the newest record.
    head: Option<String>,
    record: Option<i64>,
    /// The heads with a failed CI run on this pull request, and (Issue 2329) its test commits
    /// that may go on without the test-first proof (`door::unproven_heads`; Issue 2479: and under
    /// limits the task's `push_gate::task_proofs`): what the `pr` verb's check before CI takes.
    failed: BTreeSet<String>,
    projects: Vec<(String, Option<String>)>,
}

impl Open {
    fn read(w: &StateWriter, task: &str) -> Result<Option<Open>> {
        let Some((repo, pr)) = open_pr(w.conn(), task)? else {
            return Ok(None);
        };
        Ok(Some(Open {
            head: super::door::newest_head(w, &repo, pr)?,
            record: super::door::newest_watch(w, &repo, pr)?,
            failed: {
                let mut heads = super::door::failed_heads(w.conn(), &repo, pr)?;
                heads.extend(super::door::unproven_heads(w.conn(), &repo, pr)?);
                // Issue 2479: under limits, the task's local proofs, as the `pr` verb takes them.
                heads.extend(super::push_gate::task_proofs(w.conn(), task)?);
                heads
            },
            projects: super::door::active_projects(w)?,
            repo,
            pr,
        }))
    }
}

/// The current pull request of `task`'s run (`belt::current_pr_sql`), unless the ledger reads it
/// closed or merged.
pub(crate) fn open_pr(c: &rusqlite::Connection, task: &str) -> Result<Option<(String, i64)>> {
    let found: Option<(Option<String>, Option<i64>)> = c
        .query_row(
            &format!(
                "SELECT {}, {} FROM runs r WHERE r.task_id = ?1 AND NOT {}",
                super::belt::current_pr_sql("r", "repo"),
                super::belt::current_pr_sql("r", "pr"),
                super::belt::pr_closed_sql("r")
            ),
            [task],
            |r| r.try_into(),
        )
        .optional()?;
    let Some((Some(repo), Some(pr))) = found else {
        return Ok(None);
    };
    let merged: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'pr_merged'
           AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
           AND json_valid(payload_json) AND json_extract(payload_json, '$.pr') = ?2)",
        rusqlite::params![repo, pr],
        |r| r.get(0),
    )?;
    Ok((!merged).then_some((repo, pr)))
}

/// The pauses before the check of a pushed head is tried again: GitHub may move the pull
/// request's head ref a moment after the push.
const RECHECK_AFTER_SECS: [u64; 2] = [1, 3];

/// Issue 1558, in the job's thread: the `pr` verb's check of `head` as `pushed` on `open`. Whether
/// it is a merge of the base (`base_merge`), or why the head may not be recorded.
fn check_pushed(open: &Open, branch: &str, head: &str) -> std::result::Result<bool, String> {
    use super::door::{Before, pr_before_ci};
    let mut pauses = RECHECK_AFTER_SECS.into_iter();
    loop {
        match pr_before_ci(
            &open.projects,
            &open.failed,
            &[],
            &open.repo,
            open.pr,
            head,
            open.head.as_deref(),
            Some(branch),
        ) {
            Ok(passed) => return Ok(passed.base_merge),
            Err(Before::Branch(b)) => {
                return Err(format!(
                    "the head branch of {}#{} at GitHub is {b}, not {branch}",
                    open.repo, open.pr
                ));
            }
            Err(Before::Ci(why)) => match pauses.next() {
                Some(s) => std::thread::sleep(std::time::Duration::from_secs(s)),
                None => return Err(why),
            },
        }
    }
}

impl Before {
    fn read(w: &StateWriter, task: &str, default_branch: String) -> Result<Before> {
        let c = w.conn();
        let mut st = c.prepare(
            "SELECT p.repo, p.pr FROM pr_watches p JOIN runs r ON r.id = p.run_id
             JOIN runs me ON me.task_id = ?1
             WHERE r.project_id = me.project_id
               AND COALESCE(r.branch, 'makiba/' || r.task_id)
                   = COALESCE(me.branch, 'makiba/' || me.task_id)
             ORDER BY p.id DESC",
        )?;
        let prs: Vec<(String, i64)> = st
            .query_map([task], |r| r.try_into())?
            .collect::<std::result::Result<_, _>>()?;
        let (mut failed, mut unproven) = (BTreeSet::new(), BTreeSet::new());
        for (repo, pr) in &prs {
            failed.extend(super::door::failed_heads(c, repo, *pr)?);
            unproven.extend(super::door::unproven_heads(c, repo, *pr)?);
        }
        // Issue 2479: under limits, the test commits the local judgement proved (or the person
        // let go on without the proof) let the rest of the branch go, as Issue 2329's record does.
        unproven.extend(super::push_gate::task_proofs(c, task)?);
        let refactor_reviewed = super::door::newest_diff_review(c, task, true)?
            .map(|(_, r)| r)
            .filter(|r| {
                r["refactor_claimed"] == json!(true)
                    && r["findings"]["blocker"].as_i64().unwrap_or(0) == 0
            })
            .and_then(|r| r["head"].as_str().map(str::to_string));
        let origin_url: Option<String> = c
            .query_row(
                "SELECT p.origin_url FROM runs r JOIN projects p ON p.id = r.project_id
                 WHERE r.task_id = ?1",
                [task],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        // Issue 2394: the lists the person set at the door for the task's project.
        let door = match gate::project_of(c, task)? {
            Some(slug) => super::design_approval::Door::load(c, &slug)?,
            None => Default::default(),
        };
        Ok(Before {
            door,
            bare: prs.is_empty(),
            origin_url,
            acceptance: gate::project_mode(c, gate::project_of(c, task)?.as_deref())?
                == "acceptance",
            refactor_reviewed,
            default_branch,
            failed,
            unproven,
            design: design_wait_with(c, task, &|| Ok(None))?,
            undecided: super::design_approval::decided(c, task)? == Some(false),
            makibad_opened: super::design_approval::opened_by_makibad(c, task)?,
            makibad_approved: super::design_approval::makibad_only(c, task)?,
            hold: super::design_approval::trust_hold(c, task)?
                && !super::design_approval::person_approved(c, task)?,
            approved_files: super::design_approval::approved_files(c, task)?,
            designed_tests: super::design_approval::everyday_tests(c, task)?,
            open: Open::read(w, task)?,
            reported: None,
            last: None,
            fix: false,
            fix_judged: None,
            held: None,
            rebuilding: super::rebuild::open(c, task)?,
            held_back: serial::holder(c, task)?.is_some(),
            design_files: serial::design_files(c, task)?,
            overlap: super::overlap::others(c, task)?,
            local: None,
            unjudged: Default::default(),
            refused_first: Default::default(),
            candidate: Default::default(),
            stale: Default::default(),
            // Set by the pass that starts the job (`Push::private_strings`).
            private: None,
            tracked: super::tracked_files::Ledger::read(c, task)?,
            limits: super::push_gate::limits(c, task)?,
            passed: {
                let branch: Option<String> = c
                    .query_row(
                        "SELECT COALESCE(branch, 'makiba/' || task_id) FROM runs WHERE task_id = ?1",
                        [task],
                        |r| r.get(0),
                    )
                    .optional()?;
                match branch {
                    Some(b) => super::push_gate::passed(c, task, &b)?,
                    None => BTreeSet::new(),
                }
            },
            gate_heads: super::push_gate::waiting_heads(c, task)?,
        })
    }
}

/// Issue 1780: whether a head a worker reported done may go to origin as a fix by makibad's own
/// push: the head of the task's newest passed diff review that names one (`door::newest_diff_review`,
/// the gate's reader), or why not: no such review, a blocker or major it found (or counts it lacks),
/// or a yes of the person awaited (`design_wait`, or an open design or test-edit entry of the task).
pub(crate) fn fix_refusal(
    c: &rusqlite::Connection,
    task: &str,
) -> Result<std::result::Result<String, String>> {
    let review = super::door::newest_diff_review(c, task, true)?;
    let Some((_, r)) = review else {
        return Ok(Err(
            "no passed diff review that names a head is recorded for the task".into(),
        ));
    };
    let head = r["head"].as_str().unwrap_or_default().to_string();
    let count = |k: &str| r["findings"][k].as_i64();
    if (count("blocker"), count("major")) != (Some(0), Some(0)) {
        let show = |n: Option<i64>| n.map_or("unknown".to_string(), |n| n.to_string());
        return Ok(Err(format!(
            "its newest passed diff review (of {head}) found blocker {} and major {}",
            show(count("blocker")),
            show(count("major"))
        )));
    }
    if let Some(why) = design_wait(c, task)? {
        return Ok(Err(why));
    }
    let mut st = c.prepare(
        "SELECT p.id FROM pending p JOIN runs r ON r.id = p.run_id
         WHERE r.task_id = ?1 AND p.status IN ('open', 'escalated')
           AND json_valid(p.context_json)
           AND (json_extract(p.context_json, '$.kind') = 'design'
                OR json_type(p.context_json, '$.edits_tests') IS NOT NULL)
         ORDER BY p.id",
    )?;
    let waiting: Vec<String> = st
        .query_map([task], |r| r.get::<_, i64>(0))?
        .map(|id| id.map(|id| format!("pending entry {id}")))
        .collect::<std::result::Result<_, _>>()?;
    if !waiting.is_empty() {
        return Ok(Err(format!(
            "{} of the task (a design or an edit of an existing test) waits for the person's answer",
            waiting.join(", ")
        )));
    }
    Ok(Ok(head))
}

/// Issue 1640: whether a first head a worker reported done that is not the branch's test commit
/// alone may go to origin by makibad's own push, as `fix_refusal` judges a fix, and also no kept
/// hold of the task stands (`auto_merge::kept_hold`: the secretary's or the person's).
pub(crate) fn first_refusal(
    c: &rusqlite::Connection,
    task: &str,
) -> Result<std::result::Result<String, String>> {
    if let Some(id) = super::auto_merge::kept_hold(c, task)? {
        return Ok(Err(format!(
            "a hold of the task stands (event {id}), and makibad pushes no head of a held task \
             itself"
        )));
    }
    fix_refusal(c, task)
}

/// Issue 337 (line L-K13): why the test commit of `task` may not be committed or pushed yet, or
/// `None`. A task needs the person's approval of its design when its `delegate_sent` carries
/// `design_first` (the secretary's `dispatch`, or a range proposed with it); the approval is a
/// pending entry of the task of stop kind `design` answered `yes` by the person's key. A later
/// design entry does not take an approval back. Issue 2932: of a task a lane started from an Issue
/// with the stop line `decision`, only the person's own yes counts, not the operator's.
/// Issue 2812: any other task whose kept change touches the project's hold list needs a yes too,
/// makibad's included (`design_approval::hold_wait`); its reason holds `design_approval::HOLD_NEXT`. Read by `prepare`
/// for the marker the worker's commit hook reads, and by the push's check before CI, which asks
/// whether the hold list can be read at the base it fetched (`before_ci`).
pub fn design_wait(c: &rusqlite::Connection, task: &str) -> Result<Option<String>> {
    design_wait_with(c, task, &|| {
        let repos = Places::from_env(Path::new("")).repos;
        super::design_approval::hold_unreadable(c, &repos, task)
    })
}

/// `design_wait` with `unreadable` saying whether the project's hold list can be read now, asked
/// only of a held task whose one approval is makibad's.
pub(super) fn design_wait_with(
    c: &rusqlite::Connection,
    task: &str,
    unreadable: &dyn Fn() -> rusqlite::Result<Option<&'static str>>,
) -> Result<Option<String>> {
    let marked: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events e JOIN runs r ON r.id = e.run_id
                        WHERE r.task_id = ?1 AND e.kind = 'delegate_sent'
                          AND json_extract(e.payload_json, '$.design_first') = 1)",
        [task],
        |r| r.get(0),
    )?;
    if !marked {
        return Ok(super::design_approval::hold_wait(c, task, unreadable)?);
    }
    let mut st = c.prepare(
        "SELECT p.id, p.status, p.answer, p.answered_by FROM pending p
         JOIN runs r ON r.id = p.run_id
         WHERE r.task_id = ?1 AND p.kind = 'question'
           AND json_extract(p.context_json, '$.kind') = 'design'
         ORDER BY p.id",
    )?;
    let entries: Vec<(i64, String, Option<String>, Option<String>)> = st
        .query_map([task], |r| r.try_into())?
        .collect::<std::result::Result<_, _>>()?;
    // Issue 2932: for a task a lane started from a `decision` Issue only the person's own yes
    // counts, not the operator's.
    let decided = super::design_approval::decided(c, task)?;
    let approved = |(_, status, answer, by): &(i64, String, Option<String>, Option<String>)| {
        status == "answered"
            && answer.as_deref() == Some("yes")
            && by
                .as_deref()
                .is_some_and(crate::spec::approved_for_the_person)
    };
    if decided.unwrap_or_else(|| entries.iter().any(approved)) {
        return Ok(None);
    }
    if entries.is_empty() {
        return Ok(Some(format!(
            "task {task} was dispatched design-first and no pending entry of stop kind design \
             is recorded for it: its design needs the person's yes"
        )));
    }
    let seen: Vec<String> = entries
        .iter()
        .map(|(id, status, answer, by)| match (answer, by) {
            (Some(a), Some(b)) => format!("pending entry {id}: {status}, answered {a} by {b}"),
            _ => format!("pending entry {id}: {status}"),
        })
        .collect();
    Ok(Some(format!(
        "task {task} was dispatched design-first and its design entries ({}) hold no yes by \
         the person",
        seen.join("; ")
    )))
}

/// The base the check before CI judges against, fetched from origin first: the project's default
/// branch, the run's starting point. Nothing the secretary passes or records steers it: neither
/// `update`'s base, which is only what is merged in, nor a recorded pull request's base, either of
/// which could name a branch that already holds the test commit and so hide it. Its id; what
/// cannot be read refuses.
fn judged_base(dir: &Path, j: &Job) -> std::result::Result<String, String> {
    let b = &j.before.default_branch;
    let r = format!("refs/remotes/origin/{b}");
    destination::base(dir, b).map_err(|e| {
        format!(
            "the base {b} cannot be fetched from origin ({e}), so the branch cannot be checked \
             before CI (Issue 307); nothing was pushed, push again"
        )
    })?;
    git(dir, &["rev-parse", "--verify", &format!("{r}^{{commit}}")])
}

/// Issue 307: `sent` may go to origin only when it is the branch's test commit or a failed CI run
/// is recorded at that commit on a pull request of the task's branch (`gate::before_ci`). Issue
/// 2329: or that commit's CI did not fail and it may go on without the test-first proof.
fn before_ci(dir: &Path, j: &Job, base: &str, sent: &str) -> std::result::Result<(), String> {
    // Issue 2401: a build manifest is declared only in the test commit, where rule 2 judges it;
    // CI and the merge gate refuse a declaration anywhere else. First, so that its refusal names
    // the commit that declares it whatever else waits.
    if let Some(c) =
        gate::build_outside(dir, base, sent).map_err(|e| format!("{}; nothing was pushed", e.0))?
    {
        return Err(format!(
            "{}; CI and the merge gate would refuse the branch. Issue 2401; nothing was pushed",
            gate::build_outside_words(&c)
        ));
    }
    gate::before_ci(
        dir,
        base,
        sent,
        &|sha| j.before.failed.contains(sha) || j.before.unproven.contains(sha),
        "on this branch's pull requests",
    )
    .map_err(|e| format!("{}; nothing was pushed", e.0))?;
    // Issue 337: a declared test cannot change after its test commit, so it does not go before
    // the design it tests is approved. Issue 2812: whether makibad's yes counts is asked of the
    // hold list at `base`, which was fetched for this push; the clone was older at job start.
    let b = &j.before;
    let wait = b.design.clone().or_else(|| {
        super::design_approval::unreadable_wait(dir, base, &b.door, &j.task, &b.makibad_opened)
    });
    if let Some(why) = &wait
        && let Some((m, paths)) = gate::find_manifest(dir, base, sent)
            .map_err(|e| format!("{}; nothing was pushed", e.0))?
    {
        // Issue 2812: the reason of a held task says itself who may approve.
        let ask = if why.contains(super::design_approval::HOLD_NEXT) {
            ""
        } else {
            ": add the design question with pending add, stop_kind design, escalate it, and the \
             person answers yes"
        };
        return Err(format!(
            "commit {} declares an acceptance test ({}: {}) and {why}. A declared test cannot \
             change after its test commit, so it goes to origin only after the design is \
             approved{ask}. Line L-K13; nothing was pushed",
            &m[..m.len().min(12)],
            gate::TRAILER,
            paths.join(", ")
        ));
    }
    // Issue 1490: CI and the merge gate refuse a test commit that changes a path it may not; such a
    // commit does not go to origin, where it could no longer be made again.
    if gate::find_manifest(dir, base, sent)
        .map_err(|e| format!("{}; nothing was pushed", e.0))?
        .is_some_and(|(m, _)| m == sent)
    {
        let refused = gate::test_commit_refusals(dir, sent)
            .map_err(|e| format!("{}; nothing was pushed", e.0))?;
        if !refused.is_empty() {
            return Err(format!(
                "the test commit {} changes {}, which it neither declares ({}, or {} for a build \
                 manifest it adds or modifies) nor may change as a test helper (a file under \
                 tests/common/ or tests/fixtures/ that is not a test target), or declares as {} \
                 what is no such manifest, so CI and the merge gate would refuse the branch: the \
                 test commit is \
                 made again, with each such path declared or left out, on a branch makibad \
                 rebuilds (Issue 2312): the worker reports blocked naming the paths of the test \
                 commit to keep, and the secretary asks makibad to rebuild the branch (rebuild); \
                 the worker moves no branch itself. Issue 1490; nothing was pushed",
                &sent[..sent.len().min(12)],
                refused.join(", "),
                gate::TRAILER,
                gate::BUILD_TRAILER,
                gate::BUILD_TRAILER
            ));
        }
    }
    // Issue 1436: the acceptance check fails a branch whose commits after its test commit change a
    // path it protects and calls not approvable; such a head does not go to CI.
    if let Some((m, _)) =
        gate::find_manifest(dir, base, sent).map_err(|e| format!("{}; nothing was pushed", e.0))?
        && m != sent
    {
        let refused = gate::after_test_commit_refusals(dir, base, sent).map_err(|e| {
            format!(
                "the commits after the test commit cannot be checked against the acceptance \
                 check's protected paths ({}); nothing was pushed",
                e.0
            )
        })?;
        if !refused.is_empty() {
            // Issue 2246: kept, so the pull request this change is sent to does not wait for this
            // branch's (`gate::merge_order`).
            *j.before.refused_first.borrow_mut() =
                Some((sent.to_string(), m.clone(), refused.clone()));
            return Err(format!(
                "commits after the test commit {} change {}, which the acceptance check protects \
                 once a test commit is made (declared tests, paths the test commit changed, test \
                 infrastructure, test files outside tests/common/ and tests/fixtures/, .github/ \
                 and scripts/acceptance-check.sh), so CI would fail the branch: a declared test \
                 or a test helper goes in the test commit; any other such change lands first in \
                 a pull request of its own, before the test commit. Issue 1436; nothing was \
                 pushed",
                &m[..m.len().min(12)],
                refused.join(", ")
            ));
        }
    }
    Ok(())
}

/// Issue 1487: the build and dependency manifests and lock files (by file name, in any folder)
/// that the first push's check takes for a change no test can be expected to cover.
pub(super) const MANIFESTS: &[&str] = &[
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain",
    "rust-toolchain.toml",
    "package.json",
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "pyproject.toml",
    "requirements.txt",
    "poetry.lock",
    "uv.lock",
    "go.mod",
    "go.sum",
];

/// Issue 1487: the first push of a branch is refused while the branch lacks a test placed first
/// (`untested`) and the base's CI runs on pull requests: once pushed, the order cannot be mended.
/// An early warning, not the bound (the merge gate is): what cannot be read lets the push through.
fn first_push(dir: &Path, j: &Job, base: &str, sent: &str) -> std::result::Result<(), String> {
    let Some(why) = untested(dir, j, base, sent) else {
        return Ok(());
    };
    if !ci_on_pull_requests(dir, base).unwrap_or(false) || at_origin(dir, &j.branch).unwrap_or(true)
    {
        return Ok(());
    }
    Err(format!("{why} Line L-K9, Issue 1487; nothing was pushed"))
}

/// Why the branch at `sent` lacks a test placed first: it declares one in a commit that is not its
/// first (the merge gate refuses that under either mode); or, under `acceptance`, it declares none
/// and changes a file a test could cover (not a document, a test by `gate::is_test`, `.github/`,
/// `.makiba/` (Issue 2330: makiba's own lists) or a manifest), and
/// is not a refactor-only change its diff review checked.
fn untested(dir: &Path, j: &Job, base: &str, sent: &str) -> Option<String> {
    lacks_test(dir, j, base, sent, j.before.acceptance)
        .ok()
        .flatten()
}

/// Whether a change of `path` needs a test placed first: it is not a document (`*.md`, under
/// `docs/`), a test by `gate::is_test` (Issue 2274: what the gate takes for one, not a list of its
/// own), under `.github/` or `.makiba/`, or a manifest. Issue 2504: the door asks it of a design's
/// listed paths too; for a listed folder (ending in `/`) only the prefix rules can hold, so a
/// folder counts as needing a test unless every file under it is exempt.
pub(crate) fn needs_test_first(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    !(path.ends_with(".md")
        || gate::is_test(path)
        || ["docs/", ".github/", super::design_approval::MAKIBA_DIR]
            .iter()
            .any(|d| path.starts_with(d))
        || MANIFESTS.contains(&name))
}

/// `untested`'s question, with the mode given (`acceptance`) and a read that fails returned as
/// such. Issue 1640: makibad's own push of a reported first head asks it as under `acceptance`
/// whatever the mode, and a read that fails refuses that push.
fn lacks_test(
    dir: &Path,
    j: &Job,
    base: &str,
    sent: &str,
    acceptance: bool,
) -> std::result::Result<Option<String>, String> {
    let mend = "the order cannot be mended once it is pushed: send the worker back to the section \
                Test first of its rules";
    if let Some((m, _)) = gate::find_manifest(dir, base, sent).map_err(|e| e.0)? {
        return Ok(gate::check_first(dir, &m, base, sent)
            .err()
            .map(|e| format!("{}, and {mend}.", e.0)));
    }
    if !acceptance {
        return Ok(None);
    }
    let Some(file) = gate::own_paths(dir, base, sent)
        .map_err(|e| e.0)?
        .into_iter()
        .find(|p| needs_test_first(p))
    else {
        return Ok(None);
    };
    // The head the review read, or one past it by clean merges of the base alone, as the gate
    // carries a review.
    let reviewed = j.before.refactor_reviewed.as_deref().is_some_and(|read| {
        gate::descends(dir, read, sent)
            && gate::after_review(dir, base, read, sent).is_ok_and(|(_, others)| others.is_empty())
    });
    if reviewed
        && gate::refactor_declared(dir, base, sent).is_some()
        && gate::leaves_github(dir, base, sent)
    {
        return Ok(None);
    }
    // Issue 2230: a `Refactor-Only:` line git does not read, because it stands outside the
    // message's last paragraph, is named in place of the generic words.
    if gate::refactor_declared(dir, base, sent).is_none()
        && let Some(commit) = refactor_outside(dir, base, sent)
    {
        let key = gate::REFACTOR;
        return Ok(Some(format!(
            "the branch's commit {} holds a `{key}:` line outside the message's last paragraph, \
             where git reads trailers, so git does not read it: the branch declares no \
             refactor-only change for a diff review to check, and its change to {file} stands \
             with no test placed first. Put the line in the last paragraph, with the other \
             trailers such as `Co-Authored-By:` and no blank line between them (`git log -1 \
             --format='%(trailers)'` lists it), as the section Test first of the worker's rules \
             says, then ask the diff review again and push.",
            &commit[..commit.len().min(12)]
        )));
    }
    Ok(Some(format!(
        "the branch declares no acceptance test ({}) and changes {file}, which a test could cover, \
         so the merge gate would not land it by itself, and {mend}, which also says what a change \
         that alters no behaviour carries instead. If no test of the change can fail first, tell \
         the person.",
        gate::TRAILER
    )))
}

/// Issue 2230: the newest own commit of `base..sent` (the commits `gate::refactor_values` reads)
/// whose message has a line starting `Refactor-Only:` (key case ignored, as git matches it) in a
/// paragraph that is not the message's last, where git does not read it as a trailer. A read that
/// fails names none.
fn refactor_outside(dir: &Path, base: &str, sent: &str) -> Option<String> {
    let not_base = format!("^{base}");
    let list = git(
        dir,
        &["rev-list", "--first-parent", "--no-merges", sent, &not_base],
    )
    .ok()?;
    let key = format!("{}:", gate::REFACTOR.to_ascii_lowercase());
    list.split_whitespace()
        .find(|sha| {
            let Ok(text) = git(dir, &["log", "-1", "--no-walk", "--format=%B", sha]) else {
                return false;
            };
            let lines: Vec<&str> = text.trim_end().lines().collect();
            // The start of the last paragraph: after the last line that is blank.
            let last = lines
                .iter()
                .rposition(|l| l.trim().is_empty())
                .map_or(0, |i| i + 1);
            lines[..last].iter().any(|l| {
                let l = l.trim_start();
                l.len() >= key.len()
                    && l.is_char_boundary(key.len())
                    && l[..key.len()].eq_ignore_ascii_case(&key)
            })
        })
        .map(str::to_string)
}

/// Whether a workflow at `base` runs on pull requests (`on_pull_request`). Issue 2876: `test_first`
/// asks it too.
pub(super) fn ci_on_pull_requests(dir: &Path, base: &str) -> std::result::Result<bool, String> {
    let files = git(
        dir,
        &["ls-tree", "-z", "--name-only", base, ".github/workflows/"],
    )?;
    for f in files
        .split('\0')
        .filter(|f| f.ends_with(".yml") || f.ends_with(".yaml"))
    {
        if on_pull_request(&git(dir, &["show", &format!("{base}:{f}")])?) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether the workflow file `text` has the trigger `pull_request` in one of these forms, comments
/// left out: a line `on:` at column 0 with the value `pull_request` or a `[...]` list on that line
/// holding it; or one with no value and, in the indented block below it, at the indent of the
/// block's first line, `pull_request:` or `- pull_request`. No YAML parser: any other spelling is
/// no, which holds nothing.
fn on_pull_request(text: &str) -> bool {
    let code = |l: &str| -> String {
        let end = l
            .char_indices()
            .find(|(i, c)| *c == '#' && (*i == 0 || l[..*i].ends_with([' ', '\t'])))
            .map_or(l.len(), |(i, _)| i);
        l[..end].trim_end().to_string()
    };
    let lines: Vec<String> = text.lines().map(code).filter(|l| !l.is_empty()).collect();
    let Some((at, value)) = lines.iter().enumerate().find_map(|(i, l)| {
        ["on:", "\"on\":", "'on':"]
            .iter()
            .find_map(|k| l.strip_prefix(k))
            .filter(|v| v.is_empty() || v.starts_with(' '))
            .map(|v| (i, v.trim()))
    }) else {
        return false;
    };
    let named = |t: &str| t.trim().trim_matches(['"', '\'']) == "pull_request";
    if !value.is_empty() {
        return named(value)
            || value
                .strip_prefix('[')
                .and_then(|v| v.strip_suffix(']'))
                .is_some_and(|v| v.split(',').any(named));
    }
    let indent = |l: &str| l.len() - l.trim_start_matches(' ').len();
    let block = &lines[at + 1..];
    let first = block.first().map_or(0, |l| indent(l));
    first > 0
        && block
            .iter()
            .take_while(|l| indent(l) > 0)
            .filter(|l| indent(l) == first)
            .any(|l| match l.trim().strip_prefix("- ") {
                Some(item) => named(item),
                None => l
                    .trim()
                    .strip_prefix("pull_request:")
                    .is_some_and(|v| v.is_empty() || v.starts_with(' ')),
            })
}

/// Whether `branch` is already where the push sends it (`destination::push`).
fn at_origin(dir: &Path, branch: &str) -> std::result::Result<bool, String> {
    Ok(destination::head(dir, branch)?.is_some())
}

/// Issue 2312: whether the clone `repo`'s push would find `branch` at origin already.
pub(super) fn branch_at_origin(repo: &Path, branch: &str) -> std::result::Result<bool, String> {
    at_origin(repo, branch)
}

/// `branch_at_origin` for a caller that waits (Issue 2876): the call that connects is ended, with
/// all it started, once `bound` is over, and the answer is then an error.
pub(super) fn branch_at_origin_within(
    repo: &Path,
    branch: &str,
    bound: Duration,
) -> std::result::Result<bool, String> {
    Ok(destination::head_within(repo, branch, bound)?.is_some())
}

/// Issue 2312: the base `branch` fetched from origin into the clone `repo`, as the check before
/// CI judges it; its id.
pub(super) fn fetched_base(repo: &Path, branch: &str) -> std::result::Result<String, String> {
    destination::base(repo, branch)?;
    git(
        repo,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/remotes/origin/{branch}^{{commit}}"),
        ],
    )
}

/// What a thread did.
enum Done {
    /// `push`: the head pushed, and whether it is the branch's test commit alone (Issue 654).
    /// `check` (Issue 1558): for a new head of an open pull request, what `check_pushed` found.
    Pushed {
        head: String,
        test_commit: bool,
        check: Option<std::result::Result<bool, String>>,
        /// Issue 1575: for a branch that never had a pull request, what GitHub holds for it.
        branch_pr: Option<BranchPr>,
        /// Issue 1845: whether the head sent is of a task that goes one at a time.
        shared: bool,
    },
    /// `update`: origin's head of the branch before and after; `base_merge` (a readiness update,
    /// Issue 475): `new` is a merge commit of the base onto the judged head (Issue 1194).
    Updated {
        old: String,
        new: String,
        base_merge: bool,
        shared: bool,
    },
    /// Issue 1845: nothing was sent, the worktree's `head` waits for another task's pull
    /// request.
    Waits { head: String },
    /// `update`: nothing to merge or push; origin's head of the branch, and `base_merge` as above.
    /// `shared` (Issue 1845): whether that head is of a task that goes one at a time; a run of
    /// this command stopped before its record may have sent it.
    Current {
        head: String,
        base_merge: bool,
        shared: bool,
    },
    /// `update`: the merge of the base conflicts in `files`; nothing was merged or pushed. The
    /// command fails, as any `update` that did not do its work.
    Conflict { files: String },
    /// Issue 1768: makibad's own push of a reported head that is not the branch's test commit
    /// (Issue 1780: or a fix its review does not let go): nothing was pushed, and the push is
    /// handed back to the secretary.
    NotPushed { head: String, why: String },
    /// Issue 2001: the acceptance check's judgement of `head`, run locally on one `side`
    /// (`test-commit` or `head`), failed for a reason that is not approvable: nothing was pushed.
    /// `lines` are the checker's, as the worker is shown them.
    AcceptanceRefused {
        head: String,
        side: &'static str,
        lines: Vec<String>,
    },
    /// Issue 2185: the push's check of the content leaving the run (S-27) refused `files` at
    /// `head` against `base`, as it judged them (`tracked_files::push_judged`); nothing was pushed.
    /// `why` is the refusal's words.
    ContentRefused {
        head: String,
        base: String,
        why: String,
        files: Vec<serde_json::Value>,
    },
    /// Issue 2402: under `repository_mode` `limits`, `head` passed every check of the push and
    /// waits for the person's yes to it (`push_gate::wait`); nothing was sent. `base` is the base
    /// it was judged against, `commits` the subjects from there, and `evidence` what the local
    /// acceptance judgement did for it.
    AwaitsPerson {
        head: String,
        base: String,
        commits: Vec<String>,
        evidence: Evidence,
    },
    /// Issue 2479: under `repository_mode` `limits`, `head` is the branch's test commit alone,
    /// which never goes to origin alone: nothing was sent. `evidence` is what the local acceptance
    /// judgement found there against `base`, and `proved` whether it shows the declared tests
    /// fail there (`proves`).
    JudgedLocally {
        head: String,
        base: String,
        evidence: Evidence,
        proved: bool,
    },
}

type Outcome = std::result::Result<Done, String>;

/// Issue 1575: what GitHub holds for a pushed branch that never had a pull request.
enum BranchPr {
    /// None: one may be opened in `repo` (`owner/name`) with the text of `commits`.
    Free { repo: String, commits: Vec<Commit> },
    /// One is there.
    There { url: String, state: String },
    /// Issue 1790: exactly one open one is there: makibad records it, and sends nothing.
    Open { repo: String, commits: Vec<Commit> },
}

/// Issue 1575, in the job's thread, after the push: `None` where no pull request is makibad's to
/// open (the default branch, an origin that is not one GitHub repository or that pushes to
/// another, no commit of the branch's own) or GitHub cannot be read, which leaves the push's
/// notice as it is.
fn branch_pr(dir: &Path, j: &Job, base: &str, sent: &str) -> Option<BranchPr> {
    if j.branch == j.before.default_branch {
        return None;
    }
    let repo = destination::repo_pushed_to(dir, j.before.origin_url.as_deref())?;
    let log = git(
        dir,
        &[
            "log",
            "--reverse",
            "--no-merges",
            "--format=%s%x01%B%x00",
            &format!("{base}..{sent}"),
        ],
    )
    .ok()?;
    let commits: Vec<Commit> = log
        .split('\0')
        .filter_map(|c| c.trim_start_matches('\n').split_once('\u{1}'))
        .map(|(subject, message)| Commit {
            subject: subject.to_string(),
            message: message.to_string(),
        })
        .collect();
    if commits.is_empty() {
        return None;
    }
    match pr_open::list(&repo, &j.branch) {
        Ok(found) => Some(match found.first() {
            Some(_) if found.iter().filter(|p| p.state == "open").count() == 1 => {
                BranchPr::Open { repo, commits }
            }
            Some(p) => BranchPr::There {
                url: p.url.clone(),
                state: p.state.clone(),
            },
            None => BranchPr::Free { repo, commits },
        }),
        Err(why) => {
            eprintln!(
                "makibad: push of {}: no pull request is opened: {why}",
                j.task
            );
            None
        }
    }
}

/// The `owner/name` a pull request of a branch pushed from the project's clone `dir` may be opened
/// in: the one `project_url` names, and only where that clone pushes there (Issue 2733: asked by
/// the verb `pull`).
pub(super) fn opens_in(dir: &Path, project_url: Option<&str>) -> Option<String> {
    destination::repo_pushed_to(dir, project_url)
}

/// Issue 1575: an attempt to open a pull request, as `pr_open_attempted` holds it.
#[derive(Clone)]
struct Attempt {
    id: i64,
    task: String,
    project: String,
    repo: String,
    branch: String,
    base: String,
    head: String,
    /// Issue 2479: under limits, the task's local proofs (`push_gate::task_proofs`), which the
    /// check before CI of the opened pull request takes as the `pr` verb does.
    proofs: BTreeSet<String>,
}

/// What an attempt's thread found: the pull request and the check before CI of it, or why it
/// cannot tell that there is one.
enum Opened {
    Is {
        repo: String,
        pr: i64,
        check: std::result::Result<bool, String>,
    },
    Unknown(String),
}

/// The thread of an attempt. `text` (title and body) is sent once; with none (an attempt of an
/// earlier start) nothing is sent. Without GitHub's answer that names the pull request, the
/// branch's pull requests are read back: one open one is taken as the attempt's.
fn open(a: &Attempt, text: Option<(String, String)>, projects: &Projects) -> Opened {
    let sent = match text {
        Some((title, body)) => pr_open::create(&a.repo, &a.base, &a.branch, &title, &body),
        None => Err("makibad restarted before the attempt ended".to_string()),
    };
    let found = sent.or_else(|why| {
        let open: Vec<i64> = pr_open::list(&a.repo, &a.branch)
            .map_err(|e| format!("{why}; then {e}"))?
            .into_iter()
            .filter(|p| p.state == "open")
            .map(|p| p.number)
            .collect();
        match open[..] {
            [number] => Ok((number, a.repo.clone())),
            _ => Err(why),
        }
    });
    match found {
        Ok((pr, repo)) => {
            let new = Open {
                repo: repo.clone(),
                pr,
                head: None,
                record: None,
                failed: a.proofs.clone(),
                projects: projects.clone(),
            };
            let check = check_pushed(&new, &a.branch, &a.head);
            Opened::Is { repo, pr, check }
        }
        Err(why) => Opened::Unknown(why),
    }
}

/// The active projects (slug, origin URL), as the check before CI takes them.
type Projects = Vec<(String, Option<String>)>;

/// The attempts with no end yet, oldest first.
fn attempts(c: &rusqlite::Connection) -> Result<Vec<Attempt>> {
    let mut st = c.prepare(
        "SELECT e.id, json_extract(e.payload_json, '$.task_id'), COALESCE(p.slug, ''),
                json_extract(e.payload_json, '$.repo'), json_extract(e.payload_json, '$.branch'),
                json_extract(e.payload_json, '$.base'), json_extract(e.payload_json, '$.head')
         FROM events e LEFT JOIN runs r ON r.id = e.run_id
         LEFT JOIN projects p ON p.id = r.project_id
         WHERE e.kind = 'pr_open_attempted'
           AND e.id NOT IN (SELECT json_extract(payload_json, '$.attempt') FROM events
                            WHERE kind = 'pr_open_ended'
                              AND json_extract(payload_json, '$.attempt') IS NOT NULL)
         ORDER BY e.id",
    )?;
    let rows = st.query_map([], |r| {
        Ok(Attempt {
            id: r.get(0)?,
            task: r.get(1)?,
            project: r.get(2)?,
            repo: r.get(3)?,
            branch: r.get(4)?,
            base: r.get(5)?,
            head: r.get(6)?,
            proofs: BTreeSet::new(),
        })
    })?;
    let mut all: Vec<Attempt> = rows.collect::<std::result::Result<_, _>>()?;
    for a in &mut all {
        a.proofs = super::push_gate::task_proofs(c, &a.task)?;
    }
    Ok(all)
}

/// Whether the run `task` is closed.
fn closed(c: &rusqlite::Connection, task: &str) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS (SELECT 1 FROM runs WHERE task_id = ?1
                          AND status IN ('completed', 'abandoned'))",
        [task],
        |r| r.get(0),
    )?)
}

/// Issue 1575, in the transaction of a push's end: the attempt to open the pull request of
/// `head` in `repo`, written with its title and body made from the ledger as it is now. `None`:
/// the run is closed, a pull request of the branch is recorded by now, or the branch had its one
/// attempt.
fn attempt(
    w: &StateWriter,
    j: &Job,
    head: &str,
    repo: &str,
    commits: &[Commit],
) -> Result<Option<(i64, (String, String))>> {
    let c = w.conn();
    let taken: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'pr_open_attempted'
                          AND lower(json_extract(payload_json, '$.repo')) = lower(?2)
                          AND json_extract(payload_json, '$.branch') = ?3)
             OR EXISTS (SELECT 1 FROM pr_watches p JOIN runs r ON r.id = p.run_id
                          JOIN runs me ON me.task_id = ?1
                         WHERE r.project_id = me.project_id
                           AND COALESCE(r.branch, 'makiba/' || r.task_id) = ?3)",
        rusqlite::params![j.task, repo, j.branch],
        |r| r.get(0),
    )?;
    if taken || closed(c, &j.task)? {
        return Ok(None);
    }
    let refs: Option<String> = c.query_row(
        "SELECT issue_refs FROM runs WHERE task_id = ?1",
        [&j.task],
        |r| r.get(0),
    )?;
    let own = format!("{}#", j.project);
    let issues: Vec<i64> = refs
        .and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok())
        .unwrap_or_default()
        .iter()
        .filter_map(|r| r.strip_prefix(&own)?.parse().ok())
        .collect();
    let issue = match issues[..] {
        [n] => Some(n),
        _ => None,
    };
    let review = super::door::newest_diff_review(c, &j.task, false)?.map(|(_, r)| r);
    let language = super::language::get(c, &j.project, "artifact_language")?;
    let text = pr_open::text(
        commits,
        issue,
        review.as_ref(),
        head,
        language.as_deref().unwrap_or("en"),
    );
    let id = write_event(
        w,
        "pr_open_attempted",
        "makibad",
        Some(&j.task),
        &json!({"task_id": j.task, "repo": repo, "branch": j.branch,
                "base": j.before.default_branch, "head": head}),
    )?;
    Ok(Some((id, text)))
}

/// The end of an attempt, in one transaction: the pull request recorded as `pr opened` does,
/// `pr_open_ended`, and, where it is not recorded, the notice that hands it to the secretary.
fn finish_open(w: &StateWriter, a: &Attempt, opened: &Opened) -> Result<()> {
    w.transaction(|w| {
        let c = w.conn();
        let ended: bool = c.query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'pr_open_ended'
                              AND json_extract(payload_json, '$.attempt') = ?1)",
            [a.id],
            |r| r.get(0),
        )?;
        if ended {
            return Ok(());
        }
        let (outcome, pr, why) = match opened {
            Opened::Unknown(why) => ("unknown", None, Some(why.clone())),
            Opened::Is { repo, pr, check } => {
                let why = if closed(c, &a.task)? {
                    Some("the task is closed".to_string())
                } else if super::door::newest_watch(w, repo, *pr)?.is_some() {
                    None
                } else if open_pr(c, &a.task)?.is_some() {
                    Some("another pull request of the task was recorded meanwhile".to_string())
                } else {
                    match check {
                        Err(why) => Some(why.clone()),
                        Ok(_) => {
                            let args = json!({"state": "opened", "repo": repo, "pr": pr,
                                              "head": a.head, "task": a.task});
                            match super::door::pr(w, &args, false) {
                                Ok(_) => None,
                                Err(e) => {
                                    let why = e.message.clone();
                                    // A failed write rolls all of this back, to be tried again.
                                    not_recorded(e)?;
                                    Some(why)
                                }
                            }
                        }
                    }
                };
                let outcome = if why.is_some() {
                    "not_recorded"
                } else {
                    "recorded"
                };
                (outcome, Some(*pr), why)
            }
        };
        write_event(
            w,
            "pr_open_ended",
            "makibad",
            Some(&a.task),
            &json!({"attempt": a.id, "task_id": a.task, "repo": a.repo, "pr": pr,
                    "outcome": outcome, "why": why}),
        )?;
        if let Some(why) = why {
            eprintln!("makibad: pull request of {}: {why}", a.task);
            let body = format!(
                "The branch {} of {} is pushed to origin at {}. makibad did not open or record \
                 its pull request, or cannot tell that it did ({}); it will not send it again. \
                 Look with the tool pull (action list, this task), open one with it (action open) \
                 only if none is there, and record it with pr opened and this head.",
                a.branch,
                a.task,
                a.head,
                why.replace('\n', " ")
            );
            super::door::notice_asking(w, AGENT_SECRETARY, &a.task, &body, "record_pr", "pr")?;
        }
        Ok(())
    })
}

pub struct Push {
    places: Places,
    /// Issue 2010: how the last write of the known private strings went
    /// (`hooks::private_repos`); while it failed, every job refuses before it reads a file.
    refreshed: std::result::Result<(), String>,
    /// Commands whose thread runs or whose result is not written yet.
    running: HashSet<i64>,
    /// Their worktrees: one job per worktree at a time.
    busy: HashSet<String>,
    /// Their projects: one job per project's repository at a time (Issue 369).
    projects: HashSet<String>,
    tx: Sender<(Job, Outcome)>,
    rx: Receiver<(Job, Outcome)>,
    /// Issue 1575: the title and body of the attempts this start made and has not sent yet. An
    /// attempt with none here is only read back.
    unsent: HashMap<i64, (String, String)>,
    /// Attempts whose thread runs or whose end is not written yet.
    opening: HashSet<i64>,
    opened_tx: Sender<(Attempt, Opened)>,
    opened_rx: Receiver<(Attempt, Opened)>,
}

/// `git -C <dir> <args>` with no terminal prompt and no hook (Issue 236): its trimmed output, or
/// git's message.
fn git(dir: &Path, args: &[&str]) -> std::result::Result<String, String> {
    git_in(dir, args, String::new())
}

/// The command `git` and `git_in` run.
fn git_command(dir: &Path, args: &[&str]) -> Command {
    let mut c = Command::new("git");
    c.arg("-C")
        .arg(dir)
        .args(["-c", run_repo::HOOKS_OFF])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1");
    c
}

/// `git`, ended with all it started once `bound` is over.
fn git_within(dir: &Path, args: &[&str], bound: Duration) -> std::result::Result<String, String> {
    let never = std::sync::atomic::AtomicBool::new(false);
    let ran = super::review::bounded_bytes(git_command(dir, args), None, bound, &never, None)
        .map_err(|e| format!("cannot run git: {e}"))?;
    if ran.ok {
        return Ok(String::from_utf8_lossy(&ran.out).trim().to_string());
    }
    let why = if ran.timed_out {
        format!("no answer within {bound:?}")
    } else {
        ran.err.trim().to_string()
    };
    Err(format!("git {}: {why}", args.join(" ")))
}

/// `git` with `input` on its standard input.
fn git_in(dir: &Path, args: &[&str], input: String) -> std::result::Result<String, String> {
    use std::io::Write;
    let mut child = git_command(dir, args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("git has no input")?;
    // Written beside the read, so a long output cannot stall a long input.
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let out = child
        .wait_with_output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let _ = writer.join();
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Issue 2402: the heads of the task's open gate entries (`Before::gate_heads`) that the head the
/// job tried supersedes, under `limits`, whatever the job's end but a wait of its own: each that is
/// not that head and does not descend from it. A waiting merge of the base onto the tried head
/// stays answerable; a head the repository does not hold (a rebuilt branch) is superseded.
fn stale_gate_heads(dir: &Path, j: &Job, outcome: &Outcome) -> Vec<String> {
    if !j.before.limits || matches!(outcome, Ok(Done::AwaitsPerson { .. } | Done::Waits { .. })) {
        return Vec::new();
    }
    let tried = match outcome {
        Ok(Done::NotPushed { head, .. }) => Some(head.clone()),
        _ => j.before.candidate.borrow().clone(),
    };
    let Some(tried) = tried else {
        return Vec::new();
    };
    j.before
        .gate_heads
        .iter()
        .filter(|h| **h != tried && !is_ancestor(dir, &tried, h).unwrap_or(false))
        .cloned()
        .collect()
}

/// Whether `a` is an ancestor of (or is) `b`.
fn is_ancestor(dir: &Path, a: &str, b: &str) -> std::result::Result<bool, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            run_repo::HOOKS_OFF,
            "merge-base",
            "--is-ancestor",
            a,
            b,
        ])
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(format!(
            "git merge-base --is-ancestor {a} {b}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

/// Issue 2010: the known private strings the job read when it started; an error when they could
/// not be read, so nothing is pushed.
fn known(j: &Job) -> std::result::Result<Vec<Known>, String> {
    match &j.before.private {
        None => Ok(Vec::new()),
        Some(Ok(list)) => Ok(list.clone()),
        Some(Err(why)) => Err(format!(
            "the list of known private strings cannot be read ({why}), so what would be pushed \
             cannot be checked for them; nothing was pushed"
        )),
    }
}

fn work(places: &Places, j: &Job) -> Outcome {
    if j.before.rebuilding {
        return Err(
            "a rebuild of the run's branch is open: nothing is pushed until makibad has rebuilt \
             it and the worker has committed again (Issue 2312); nothing was pushed"
                .into(),
        );
    }
    // Issue 2932: a task a lane started from a `decision` Issue sends nothing before the person's
    // own yes, whatever the branch holds and whether or not its run is closed; first, so that its
    // head does not even reach the project's clone.
    if j.before.undecided {
        return Err(format!(
            "{}; a triage lane started it from an Issue whose stop line is decision, so nothing of \
             it goes to origin, documents and tests included, before the person themself answers \
             yes: add the design question with pending add, stop_kind design, and escalate it. \
             Line L-K13; nothing was pushed",
            j.before
                .design
                .as_deref()
                .unwrap_or("the design waits for the person's yes")
        ));
    }
    // Issue 2010: before any step that could name the branch in its error.
    let private = known(j)?;
    if let Some((kind, _)) = private_strings::first(j.branch.as_bytes(), &private) {
        return Err(format!(
            "the run's branch name holds {}; text private to the person's machine must not \
             reach the remote, so nothing was pushed",
            kind.words()
        ));
    }
    let (gitdir, real) = checked(places, j)?;
    let repo = places.repos.join(&j.project);
    let head = run_repo::read(&gitdir, &real, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    // Issue 241: the run is only read; the project's repository pushes and merges.
    let to = format!("refs/makiba/runs/{}", j.task);
    run_repo::deliver(&gitdir, &real, &repo, &head, &to, true)?;
    match j.base.as_deref() {
        None => {
            let base = judged_base(&repo, j)?;
            let sent = match &j.head {
                None => head,
                // Issue 1780: a fix, judged again when the job started.
                Some(m) if j.before.reported.is_some() && j.before.fix => {
                    let why = match &j.before.fix_judged {
                        Some(Ok(reviewed)) => not_reviewed(&repo, &base, &head, m, reviewed)?,
                        Some(Err(why)) => Some(why.clone()),
                        None => Some("its review was not judged when the push started".into()),
                    };
                    if let Some(why) = why {
                        return Ok(Done::NotPushed {
                            head: m.clone(),
                            why,
                        });
                    }
                    m.clone()
                }
                Some(m) if j.before.reported.is_some() => {
                    // Issue 1873: a report that writes the base last names it as its head.
                    let m = &lone_test_commit(&repo, &base, &head, &j.branch, m)
                        .unwrap_or_else(|| m.clone());
                    let not = not_test_commit(&repo, &base, &head, m)?;
                    // Issue 1902: a head named before another id goes with no review only where
                    // Issue 1873 takes it in that id's place; else its review decides.
                    let past = j.before.last.as_deref().is_some_and(|last| {
                        lone_test_commit(&repo, &base, &head, &j.branch, last).as_ref() != Some(m)
                    });
                    // Issue 1640: a head that is not the test commit alone goes when the records
                    // let it.
                    if (not.is_some() || past)
                        && let Some(why) = not_ready(&repo, j, &base, &head, m)?
                    {
                        return Ok(Done::NotPushed {
                            head: m.clone(),
                            why: match not {
                                Some(not) => format!("{not}, and {why}"),
                                None => why,
                            },
                        });
                    }
                    // Issue 2266: a hold of the task stops the test commit alone too, but where
                    // origin's branch is exactly that head already (a push replayed after a
                    // restart), whose send is a no-op.
                    if let Some(id) = j.before.held
                        && !at_push_exactly(&repo, &j.branch, m)
                    {
                        return Ok(Done::NotPushed {
                            head: m.clone(),
                            why: format!(
                                "a hold of the task stands (event {id}), and makibad pushes no \
                                 head of a held task itself"
                            ),
                        });
                    }
                    m.clone()
                }
                Some(m) => {
                    test_commit_of(&repo, &base, &head, m)?;
                    m.clone()
                }
            };
            *j.before.candidate.borrow_mut() = Some(sent.clone());
            before_ci(&repo, j, &base, &sent)?;
            first_push(&repo, j, &base, &sent)?;
            approved_changes(&repo, j, &base, &sent)?;
            // Issue 2001: the declared tests, judged by the acceptance check's own rules.
            let (local, evidence) = local_acceptance(places, &repo, j, &base, &sent)?;
            match local {
                Local::Go => {}
                Local::Unjudged(why) => *j.before.unjudged.borrow_mut() = Some(why),
                Local::Refused { side, lines } => {
                    return Ok(Done::AcceptanceRefused {
                        head: sent,
                        side,
                        lines,
                    });
                }
            }
            // Issue 2479: under repository_mode limits the test commit alone never goes to
            // origin: the local judgement is its proof. One the push destination holds already
            // (pushed before) goes on as before; a failed read of the destination refuses.
            if j.before.limits
                && gate::find_manifest(&repo, &base, &sent)
                    .map_err(|e| format!("{}; nothing was pushed", e.0))?
                    .is_some_and(|(t, _)| t == sent)
                && !held_at_push(&repo, &j.branch, &j.task, &sent)?
            {
                let proved = proves(&evidence);
                return Ok(Done::JudgedLocally {
                    head: sent,
                    base,
                    evidence,
                    proved,
                });
            }
            // Issue 2026: makibad's own first push of the test commit alone does not go while
            // another open, unlanded run's design lists some of the same files; the secretary's
            // own push sends it. A commit already at origin (a push replayed after a restart)
            // goes on.
            if j.before.reported.is_some()
                && !j.before.fix
                && !j.before.overlap.is_empty()
                && gate::find_manifest(&repo, &base, &sent)
                    .ok()
                    .flatten()
                    .is_some_and(|(t, _)| t == sent)
                && !held_at_push(&repo, &j.branch, &j.task, &sent)?
            {
                return Ok(Done::NotPushed {
                    head: sent,
                    why: super::overlap::why(&j.before.overlap),
                });
            }
            // Issue 1845: last of the checks, so that a refusal is told at once.
            let shared =
                serial::shared_with(&repo, &base, &sent, &j.before.design_files, &j.before.door)?;
            if shared && j.before.held_back {
                return Ok(Done::Waits { head: sent });
            }
            // Issue 654: whether what is sent is the branch's test commit alone (with `head` or
            // not): the run's fix is then due, and it keeps counting (`belt::FIX_DUE`). A read
            // that fails says no; it never stops the push.
            let test_commit = gate::find_manifest(&repo, &base, &sent)
                .ok()
                .flatten()
                .is_some_and(|(t, _)| t == sent);
            // Issue 2006: the content leaving the run is content a file tool wrote, or trusted.
            if let Some(refused) = tracked_check(places, &repo, j, &base, &sent)? {
                return Ok(refused);
            }
            scan(&repo, &sent, &private)?;
            super::crash::hold("push_sending");
            // Issue 2266: a head a worker reported goes only while the worker's branch still holds
            // it, read again last: the worker may have rebuilt it while the checks ran.
            if j.before.reported.is_some()
                && let Some(why) = no_longer_held(&gitdir, &real, &sent)
                && !at_push_exactly(&repo, &j.branch, &sent)
            {
                return Ok(Done::NotPushed { head: sent, why });
            }
            // Issue 2402: last, the person's gate under repository_mode limits.
            if let Some(waits) = person_gate(&repo, j, &base, &sent, evidence) {
                return Ok(waits);
            }
            destination::push(&repo, &sent, &j.branch)?;
            let check = j
                .before
                .open
                .as_ref()
                .filter(|o| o.head.as_deref() != Some(sent.as_str()))
                .map(|o| check_pushed(o, &j.branch, &sent));
            let branch_pr = (j.before.open.is_none() && j.before.bare)
                .then(|| branch_pr(&repo, j, &base, &sent))
                .flatten();
            Ok(Done::Pushed {
                head: sent,
                test_commit,
                check,
                branch_pr,
                shared,
            })
        }
        Some(base) => update(&repo, j, base, &head).map(|d| judged_merge(&repo, j, base, d)),
    }
}

/// Issue 2402: under `repository_mode` `limits`, `sent` waits for the person's yes to that exact
/// head (`Done::AwaitsPerson`), unless the person said yes to it already or the push destination
/// holds exactly it (sending it changes nothing). Called after every other check, right before the
/// send. A read of the destination that fails asks the person.
fn person_gate(dir: &Path, j: &Job, base: &str, sent: &str, evidence: Evidence) -> Option<Done> {
    if !j.before.limits || j.before.passed.contains(sent) || at_push_exactly(dir, &j.branch, sent) {
        return None;
    }
    let range = format!("{base}..{sent}");
    let max = format!("--max-count={}", super::push_gate::MAX_COMMITS);
    let commits = git(dir, &["log", "--format=%s", &max, &range])
        .map(|out| out.lines().map(str::to_string).collect())
        .unwrap_or_default();
    Some(Done::AwaitsPerson {
        head: sent.to_string(),
        base: base.to_string(),
        commits,
        evidence,
    })
}

/// Issue 2479: whether the local judgement `e` of a test commit alone proves the test first: the
/// checker judged its test-commit side and passed it (every declared test fails there, every kept
/// one passes). Nothing else is a proof, an approvable failure included.
fn proves(e: &Evidence) -> bool {
    matches!(e, Evidence::Judged { side: "test-commit", last } if last == "ACCEPTANCE: pass")
}

/// Issue 2402: the ref of the project's repository that keeps an update's merge commit while it
/// waits for the person's yes, so that the commit the person said yes to is the one pushed (a merge
/// made again would carry another time, and so another id).
fn kept_merge_ref(task: &str) -> String {
    format!("refs/makiba/gate/{task}")
}

/// Issue 2402: the kept merge of `task` when its parents are exactly `head` and `base_id`, in that
/// order: the merge `update` would make again. A read that fails keeps nothing.
fn kept_merge(dir: &Path, task: &str, head: &str, base_id: &str) -> Option<String> {
    let kept = format!("{}^{{commit}}", kept_merge_ref(task));
    let line = git(dir, &["rev-list", "--parents", "-n", "1", &kept]).ok()?;
    let mut ids = line.split_whitespace();
    let (Some(merge), Some(first), Some(second), None) =
        (ids.next(), ids.next(), ids.next(), ids.next())
    else {
        return None;
    };
    (first.eq_ignore_ascii_case(head) && second.eq_ignore_ascii_case(base_id))
        .then(|| merge.to_string())
}

/// Issue 1422: a branch of a task whose one design approval is makibad's goes to origin only when
/// its changes against the judged base touch no trust boundary (`design_approval::push_refusal`).
/// Issue 2812: and the commits of a held task go only when none touches the hold list outside an
/// approved design (`design_approval::hold_refusal`).
fn approved_changes(
    dir: &Path,
    j: &Job,
    base: &str,
    sent: &str,
) -> std::result::Result<(), String> {
    use super::design_approval::{hold_refusal, push_refusal_with};
    let b = &j.before;
    if b.makibad_approved
        && let Some(why) = push_refusal_with(dir, base, sent, &b.designed_tests, &b.door)
    {
        return Err(why);
    }
    if b.hold
        && let Some(why) = hold_refusal(dir, base, sent, &b.approved_files, &b.door)
    {
        return Err(why);
    }
    Ok(())
}

/// Issue 2001: what the acceptance check's judgement, run locally before a push, lets happen.
#[derive(Debug, PartialEq)]
pub(super) enum Local {
    /// Nothing to judge, or the judgement holds (approvable failures go to the person at the
    /// merge, as CI's do).
    Go,
    /// Pushed as before, but the declared tests could not be judged here: why.
    Unjudged(String),
    /// Not pushed: the side judged (`test-commit` or `head`) and the checker's lines.
    Refused {
        side: &'static str,
        lines: Vec<String>,
    },
}

/// Issue 2001: the time a local judgement may take, a hang watchdog only.
pub(super) const LOCAL_CAP: std::time::Duration = std::time::Duration::from_secs(15 * 60);
/// Issue 2001: the checker's lines a worker is shown, and how long each may be.
const LOCAL_LINES: usize = 40;
const LOCAL_LINE_CHARS: usize = 300;

/// Issue 2001: the boundary program the local judgement runs in (`MAKIBA_ACCEPTANCE_BOUNDARY`,
/// default `review::BOUNDARY`, this system's), as `MAKIBA_REVIEW_BOUNDARY` names the review's.
pub(super) fn acceptance_boundary() -> PathBuf {
    std::env::var_os("MAKIBA_ACCEPTANCE_BOUNDARY")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(super::review::BOUNDARY))
}

/// Issue 2001: whether the place `destination::push` sends to already holds `sent` on `branch`: read from
/// the push URL (`destination`), never the fetch URL. Its head is fetched from there when it is not
/// `sent`, so that `sent`'s ancestry can be read. A read that fails is an error, never "not held".
fn held_at_push(
    dir: &Path,
    branch: &str,
    task: &str,
    sent: &str,
) -> std::result::Result<bool, String> {
    let cannot = |e: String| {
        format!(
            "the push destination cannot be read, so whether {sent} is there already cannot be \
             told ({e}); nothing was pushed, push again"
        )
    };
    let Some(there) = destination::head(dir, branch).map_err(cannot)? else {
        return Ok(false);
    };
    if there.eq_ignore_ascii_case(sent) {
        return Ok(true);
    }
    let spec = format!("+refs/heads/{branch}:refs/makiba/held/{task}");
    destination::fetch(dir, &[spec]).map_err(cannot)?;
    is_ancestor(dir, sent, &there).map_err(cannot)
}

/// Issue 2266: whether `branch` at the push destination is exactly `sent`, so that sending it is a
/// no-op. Exact, not `held_at_push`'s ancestry: the push sends `sent` itself, which over a
/// descendant would be refused, not a no-op. A read that fails says no.
fn at_push_exactly(dir: &Path, branch: &str, sent: &str) -> bool {
    destination::head(dir, branch)
        .ok()
        .flatten()
        .is_some_and(|there| there.eq_ignore_ascii_case(sent))
}

/// Issue 2266: why the worker's branch, its work tree's HEAD read now, no longer holds `sent`, or
/// `None` when it does. A read that fails is a reason too.
fn no_longer_held(gitdir: &Path, real: &Path, sent: &str) -> Option<String> {
    let now = match run_repo::read(gitdir, real, &["rev-parse", "--verify", "HEAD^{commit}"]) {
        Ok(now) => now,
        Err(e) => {
            return Some(format!(
                "the worker's branch cannot be read again before the send ({e}), so whether it \
                 still holds it cannot be told"
            ));
        }
    };
    let holds = run_repo::read(gitdir, real, &["merge-base", "--is-ancestor", sent, &now]).is_ok();
    (!holds).then(|| format!("the worker's branch at {now} no longer holds it"))
}

/// Issue 2001: the acceptance check's own judgement of `sent`, before it goes: the test-commit side
/// when `sent` is the branch's test commit alone, the head side for a later head. Only where the
/// base names an acceptance check (`.github/acceptance-check`), `sent` has a test commit, and the
/// push destination does not hold `sent` already (`held_at_push`; a failed read refuses). For
/// `update`, `sent` is the head that goes, a merge of the base included. A head that changes a
/// build or dependency manifest (`MANIFESTS`) is not judged: the boundary has no network to fetch
/// what it adds. Issue 2402: with what it did for `sent` (`Evidence`), which the person's gate shows.
fn local_acceptance(
    places: &Places,
    dir: &Path,
    j: &Job,
    base: &str,
    sent: &str,
) -> std::result::Result<(Local, Evidence), String> {
    let unjudged = |why: String| (Local::Unjudged(why.clone()), Evidence::Unjudged(why));
    match gate::repo_check_with(dir, base, &j.before.door) {
        Ok(Some(_)) => {}
        Ok(None) => return Ok((Local::Go, Evidence::NoCheck)),
        Err(e) => return Ok(unjudged(e.0)),
    }
    let m = match gate::find_manifest(dir, base, sent) {
        Ok(Some((m, _))) => m,
        Ok(None) => return Ok((Local::Go, Evidence::NoTestCommit)),
        Err(e) => return Ok(unjudged(e.0)),
    };
    if held_at_push(dir, &j.branch, &j.task, sent)? {
        return Ok((Local::Go, Evidence::Held));
    }
    let side = if m == sent { "test-commit" } else { "head" };
    match gate::own_paths(dir, base, sent) {
        Ok(paths) => {
            if let Some(p) = paths
                .iter()
                .find(|p| MANIFESTS.contains(&p.rsplit('/').next().unwrap_or(p)))
            {
                return Ok((
                    Local::Unjudged(format!(
                        "the branch changes {p}, and the local check has no network to fetch \
                         what it adds"
                    )),
                    Evidence::Manifest(p.clone()),
                ));
            }
        }
        Err(e) => return Ok(unjudged(e.0)),
    }
    let boundary = acceptance_boundary();
    Ok(
        match run_checker_with_line(
            places,
            dir,
            &format!("acceptance-{}", j.command),
            (base, sent, side),
            &boundary,
            LOCAL_CAP,
            &std::sync::atomic::AtomicBool::new(false),
        ) {
            Ok((Local::Unjudged(why), _)) => unjudged(why),
            // Issue 2533: it goes, and CI judges it; here it is no proof that the test fails first.
            Ok((Local::Go, _))
                if side == "test-commit" && Form::of(&boundary).may_fail_a_test() =>
            {
                (Local::Go, Evidence::Unjudged(MAY_BE_THE_BOUNDARY.into()))
            }
            Ok((local, last)) => (local, Evidence::Judged { side, last }),
            Err(why) => unjudged(why),
        },
    )
}

/// Issue 2402: what the local acceptance judgement did for the head that goes, as the person's
/// gate shows it: why nothing was judged, or the side judged and the checker's last line. It
/// claims nothing wider.
#[derive(Clone, Debug, Default, PartialEq)]
enum Evidence {
    /// The judgement did not run (an `update` whose head is not judged, or none recorded).
    #[default]
    None,
    /// No acceptance check is named.
    NoCheck,
    /// The branch has no test commit.
    NoTestCommit,
    /// The push destination holds the head already.
    Held,
    /// The branch changes this build manifest, and the boundary has no network.
    Manifest(String),
    /// The judgement could not be made: why.
    Unjudged(String),
    /// The checker judged `side` (`test-commit` or `head`) and ended with `last`.
    Judged { side: &'static str, last: String },
}

impl Evidence {
    /// The form kept in the gate's record and entry (`push_gate::evidence_words` reads it).
    fn json(&self) -> serde_json::Value {
        match self {
            Evidence::None => json!({"kind": "none"}),
            Evidence::NoCheck => json!({"kind": "no_check"}),
            Evidence::NoTestCommit => json!({"kind": "no_test_commit"}),
            Evidence::Held => json!({"kind": "held"}),
            Evidence::Manifest(path) => json!({"kind": "manifest", "path": path}),
            Evidence::Unjudged(why) => json!({"kind": "unjudged", "why": why}),
            Evidence::Judged { side, last } => {
                json!({"kind": "judged", "side": side, "last": last})
            }
        }
    }
}

/// Issue 2533: the evidence of a test commit whose tests fail in a boundary that may itself be why.
const MAY_BE_THE_BOUNDARY: &str = "on macOS a failure at the test commit may be the boundary's own";

/// Issue 2078: `run_checker`'s error when its `cancel` flag ended the run.
pub(super) const CHECK_CANCELLED: &str = "the check was stopped";

/// Issue 2078: `run_checker`'s error when its cap was spent before the checker could start.
pub(super) const CHECK_TIME_RAN_OUT: &str = "the check's time ran out before the checker started";

/// Issue 2001: the checker's `--side` mode run on `sent` in a scratch clone of `dir` inside the
/// boundary, and its answer. The scratch folder `<state>/tmp/<scratch>` (a push's is
/// `acceptance-<command>`) is taken out after. An error is a run that could not be made or read,
/// or `CHECK_CANCELLED` when `cancel` was set while it ran (Issue 2078; a push's never is). `cap`
/// counts from the call, the scratch clone and the mount plan included: when it is spent before
/// the checker would start, nothing is started and the error is `CHECK_TIME_RAN_OUT`.
pub(super) fn run_checker(
    places: &Places,
    dir: &Path,
    scratch: &str,
    (base, sent, side): (&str, &str, &'static str),
    boundary: &Path,
    cap: std::time::Duration,
    cancel: &std::sync::atomic::AtomicBool,
) -> std::result::Result<Local, String> {
    run_checker_with_line(
        places,
        dir,
        scratch,
        (base, sent, side),
        boundary,
        cap,
        cancel,
    )
    .map(|(local, _)| local)
}

/// Issue 2402: `run_checker`, with the checker's last line (`read_checker_line`) kept for the
/// person's gate, which shows what the judgement found and claims no more.
pub(super) fn run_checker_with_line(
    places: &Places,
    dir: &Path,
    scratch: &str,
    (base, sent, side): (&str, &str, &'static str),
    boundary: &Path,
    cap: std::time::Duration,
    cancel: &std::sync::atomic::AtomicBool,
) -> std::result::Result<(Local, String), String> {
    // Issue 2078: the cap counts from here, the scratch clone and the mount plan included.
    let until = std::time::Instant::now() + cap;
    let tmp = places
        .state_db
        .parent()
        .ok_or("the state folder is not known")?
        .join("tmp");
    std::fs::create_dir_all(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let form = Form::of(boundary);
    let (scratch, earlier) = form.scratch_name(scratch);
    let scratch = tmp.join(scratch);
    // What a run stopped by a restart left.
    run_repo::take_out(&tmp, &scratch)?;
    if let Some(earlier) = earlier {
        for e in std::fs::read_dir(&tmp).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().starts_with(&earlier) {
                run_repo::take_out(&tmp, &e.path())?;
            }
        }
    }
    std::fs::create_dir(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
    let ran = in_scratch(
        places,
        dir,
        &scratch,
        (base, sent, side),
        boundary,
        until,
        cancel,
    );
    let _ = run_repo::take_out(&tmp, &scratch);
    let (ran, looked) = ran?;
    if ran.cancelled {
        return Err(CHECK_CANCELLED.to_string());
    }
    if form.withholds_output() {
        let declared = gate::find_manifest(dir, base, sent).ok().flatten();
        let declared = declared.map(|(_, paths)| paths).unwrap_or_default();
        let (local, last) = withheld(side, &declared, &ran);
        return Ok((looked.told(local, &declared), last));
    }
    Ok(read_checker_line(
        side,
        ran.code,
        ran.timed_out,
        &ran.out,
        &ran.err,
    ))
}

/// `run_checker`'s run in its scratch folder, and where the toolchains were looked for.
fn in_scratch(
    places: &Places,
    dir: &Path,
    scratch: &Path,
    (base, sent, side): (&str, &str, &'static str),
    boundary: &Path,
    until: std::time::Instant,
    cancel: &std::sync::atomic::AtomicBool,
) -> std::result::Result<(super::review::Ran, Looked), String> {
    let s = |p: &Path| p.to_string_lossy().into_owned();
    let mkdir = |d: &Path| std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()));
    let (repo, home, tmp, cargo) = (
        scratch.join("repo"),
        scratch.join("home"),
        scratch.join("tmp"),
        scratch.join("cargo"),
    );
    for d in [&home, &tmp, &cargo] {
        mkdir(d)?;
    }
    let source = std::fs::canonicalize(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // Issue 2133: hooks are off in the scratch clone's own config, which the checker's worktrees
    // read, not in the environment, which every declared test would inherit: a test's own
    // temporary repositories keep their hooks.
    git(
        scratch,
        &[
            "clone",
            "-q",
            "--shared",
            "--no-checkout",
            "--config",
            run_repo::HOOKS_OFF,
            &s(&source),
            &s(&repo),
        ],
    )?;
    // The base's checker when it knows `--side` (as CI takes the base's copy), else the built-in
    // copy of the same file.
    let checker = match git(dir, &["show", &format!("{base}:{}", gate_checker_path())]) {
        Ok(text) if text.contains("--side") => text + "\n",
        _ => gate::CHECKER.to_string(),
    };
    let script = scratch.join("acceptance-check.sh");
    std::fs::write(&script, checker).map_err(|e| format!("{}: {e}", script.display()))?;
    let alternates = std::fs::read_to_string(repo.join(".git/objects/info/alternates"))
        .map_err(|e| format!("the scratch clone has no alternates: {e}"))?;
    let person = super::review::person_home();
    let in_home = |p: &Path| match person.as_deref().map(|h| p.strip_prefix(h)) {
        Some(Ok(rest)) => format!("~/{}", rest.display()),
        _ => p.display().to_string(),
    };
    let bash = super::review::resolve(Path::new("bash")).ok_or("bash is not on PATH")?;
    let form = Form::of(boundary);
    // One mount plan (Issue 2066): the system folders once, bash's own folders, those of git and
    // python3 where they are installed elsewhere (a Python of its own with pytest in it), the
    // scratch folder read-write, and what is bound into it or beside it read-only (`extra`), with
    // every denied place and credential-named entry masked where any of them shows it.
    let deny = super::review::denied(places, person.as_deref());
    let mut programs = vec![bash.clone()];
    let python = super::review::resolve(Path::new("python3"));
    programs.extend(super::review::resolve(Path::new("git")));
    programs.extend(python.clone());
    // Issue 2358: the toolchains declared tests run, where makibad's PATH finds their own binary
    // in its own install (a Node.js install with its global packages, a GOROOT), never a version
    // manager's shim or a lone link (but on macOS a link to node's own archive, Issue 2659).
    let mut links: Vec<PathBuf> = vec![];
    let mut node = "node was looked for on makibad's PATH and not found".to_string();
    for tool in ["node", "go"] {
        let Some(p) = super::review::resolve(Path::new(tool)) else {
            continue;
        };
        let given = form.toolchain(&p, tool, &deny);
        if tool == "node" {
            let how = match &given {
                Ok(_) => "given to the sandbox".to_string(),
                Err(why) => format!("not given to the sandbox: {why}"),
            };
            node = format!("node was found at {} and {how}", in_home(&p));
        }
        if let Ok((program, link)) = given {
            programs.push(program);
            links.extend(link);
        }
    }
    let mut extra: Vec<(PathBuf, PathBuf)> = vec![];
    let ro = |extra: &mut Vec<(PathBuf, PathBuf)>, from: &Path, to: &Path| {
        if from.exists() {
            extra.push((from.to_path_buf(), to.to_path_buf()));
        }
    };
    for objects in alternates.lines().map(str::trim).filter(|l| !l.is_empty()) {
        ro(&mut extra, Path::new(objects), Path::new(objects));
    }
    let cargo_home = std::env::var_os("CARGO_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| person.as_ref().map(|h| h.join(".cargo")));
    if let Some(ch) = &cargo_home {
        ro(&mut extra, &ch.join("bin"), &ch.join("bin"));
        for sub in ["registry", "git"] {
            if ch.join(sub).exists() {
                extra.push(form.cargo_cache(&ch.join(sub), &cargo.join(sub))?);
            }
        }
    }
    let rustup_home = std::env::var_os("RUSTUP_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| person.as_ref().map(|h| h.join(".rustup")));
    if let Some(rh) = &rustup_home {
        ro(&mut extra, rh, rh);
    }
    // The person's Python user packages (pytest installed with `pip install --user`), found by
    // their place since HOME is the scratch folder's. Issue 2402: makibad's own PYTHONUSERBASE
    // first, as CARGO_HOME and RUSTUP_HOME above: where makibad runs under a HOME that is not the
    // person's (a check run of its own, which sets it), the user packages are still found.
    let user_base = std::env::var_os("PYTHONUSERBASE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| form.python_user_base(person.as_deref(), python.as_deref()))
        .filter(|b| b.join("lib").is_dir());
    if let Some(ub) = &user_base {
        ro(&mut extra, &ub.join("lib"), &ub.join("lib"));
    }
    let packages = match &user_base {
        Some(ub) => format!("your own packages in {}", in_home(&ub.join("lib"))),
        None => "no folder of your own packages".to_string(),
    };
    let looked = Looked {
        python: match &python {
            Some(p) => format!("python3 was found at {}, with {packages}", in_home(p)),
            None => "python3 was looked for on makibad's PATH and not found".to_string(),
        },
        node,
    };
    let mut c = form.judgement(&super::review::Judgement {
        boundary,
        scratch,
        repo: &repo,
        home: &home,
        tmp: &tmp,
        cargo: &cargo,
        bash: &bash,
        programs: &programs,
        person: person.as_deref(),
        deny: &deny,
        extra: &extra,
        links: &links,
        args: &[
            s(&script),
            "--side".into(),
            side.into(),
            base.into(),
            sent.into(),
        ],
    })?;
    if let Some(rh) = &rustup_home {
        c.env("RUSTUP_HOME", rh);
    }
    if let Some(t) = std::env::var_os("RUSTUP_TOOLCHAIN") {
        c.env("RUSTUP_TOOLCHAIN", t);
    }
    if let Some(ub) = &user_base {
        c.env("PYTHONUSERBASE", ub);
    }
    // What is left of the cap once the scratch clone and the mount plan are made; none left
    // starts nothing.
    let left = until.saturating_duration_since(std::time::Instant::now());
    if left.is_zero() {
        return Err(CHECK_TIME_RAN_OUT.to_string());
    }
    let ran = super::review::bounded_until(c, None, left, cancel).map_err(|e| {
        format!(
            "the boundary {} could not start the checker: {e}",
            boundary.display()
        )
    })?;
    Ok((ran, looked))
}

/// Issue 2659: where makibad looked for the toolchains of a judgement, in its own words: nothing of
/// it is from what the run printed.
struct Looked {
    python: String,
    node: String,
}

impl Looked {
    /// `local`, told by `withheld`, with where the toolchain was looked for that its words say was
    /// missing. The checker reads a `package.json` with python3, so that a python3 that does not
    /// start leaves a JavaScript test "left to CI".
    fn told(&self, local: Local, declared: &[String]) -> Local {
        let Local::Unjudged(mut why) = local else {
            return local;
        };
        let script = |p: &String| ["js", "ts", "jsx", "tsx"].iter().any(|e| p.ends_with(e));
        let python = why.contains("cannot ask pytest")
            || (why.contains("left to CI") && declared.iter().any(script));
        let node = why.contains("node is not on PATH");
        for (missing, place) in [(python, &self.python), (node, &self.node)] {
            if missing {
                why.push_str(&format!(" ({place})"));
            }
        }
        Local::Unjudged(why)
    }
}

/// The checker's path in a repository (`gate::CHECKER` is its built-in copy).
fn gate_checker_path() -> &'static str {
    super::landing::CHECKER
}

/// Issue 2001: what the checker's `--side` answer lets happen: exit 0 ending `ACCEPTANCE: pass`
/// (or `none`), or 1 ending `ACCEPTANCE: fail` with only approvable records, goes; 1 ending
/// `ACCEPTANCE: fail` with `acceptance-check: not approvable` is refused with its lines; anything
/// else (3, `ACCEPTANCE: unjudged`; a boundary that exited without running the checker; a run past
/// the cap or ended by a signal) is unjudged.
#[cfg(test)]
fn read_checker(
    side: &'static str,
    code: Option<i32>,
    timed_out: bool,
    out: &str,
    err: &str,
) -> Local {
    read_checker_line(side, code, timed_out, out, err).0
}

/// Issue 2402: `read_checker`, and the checker's last line that is not blank (clipped), or what
/// was printed in its place: the gate shows it to the person as what the judgement found.
fn read_checker_line(
    side: &'static str,
    code: Option<i32>,
    timed_out: bool,
    out: &str,
    err: &str,
) -> (Local, String) {
    let last = out
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .or_else(|| err.lines().rev().find(|l| !l.trim().is_empty()))
        .map(|l| clip_line(l.trim(), LOCAL_LINE_CHARS))
        .unwrap_or_else(|| "it printed nothing".to_string());
    (read_checker_only(side, code, timed_out, out, err), last)
}

/// `read_checker`'s judgement.
fn read_checker_only(
    side: &'static str,
    code: Option<i32>,
    timed_out: bool,
    out: &str,
    err: &str,
) -> Local {
    if timed_out {
        return Local::Unjudged(format!(
            "the check ran past its cap of {} minutes",
            LOCAL_CAP.as_secs() / 60
        ));
    }
    let checker_line = || {
        out.lines()
            .rev()
            .find(|l| l.starts_with("acceptance-check: "))
            .or_else(|| err.lines().map(str::trim).find(|l| !l.is_empty()))
            .map(|l| clip_line(l, LOCAL_LINE_CHARS))
            .unwrap_or_else(|| "it printed nothing".to_string())
    };
    let last = out
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("");
    match code {
        Some(0) if last == "ACCEPTANCE: pass" || last == "ACCEPTANCE: none" => Local::Go,
        Some(1) if last != "ACCEPTANCE: fail" => Local::Unjudged(format!(
            "the checker did not run to its end: {}",
            checker_line()
        )),
        Some(1) if out.lines().any(|l| l == "acceptance-check: not approvable") => {
            let all: Vec<&str> = out.lines().filter(|l| !l.trim().is_empty()).collect();
            let mut lines: Vec<String> = all
                .iter()
                .take(LOCAL_LINES)
                .map(|l| clip_line(l, LOCAL_LINE_CHARS))
                .collect();
            if all.len() > LOCAL_LINES {
                lines.push(format!("({} more lines)", all.len() - LOCAL_LINES));
            }
            Local::Refused { side, lines }
        }
        Some(1)
            if out
                .lines()
                .any(|l| l.starts_with("acceptance-check: approvable ")) =>
        {
            Local::Go
        }
        Some(1) => Local::Unjudged(format!(
            "the checker failed with no record an approval could lift: {}",
            checker_line()
        )),
        Some(3) => Local::Unjudged(checker_line()),
        Some(n) => Local::Unjudged(format!("the checker exited {n}: {}", checker_line())),
        None => Local::Unjudged(format!(
            "the checker was ended by a signal: {}",
            checker_line()
        )),
    }
}

/// Issue 2533: what a checker line that names a declared path may say of it, in the checker's own
/// words (scripts/acceptance-check.sh), and then the reasons of its environment.
const SAID_OF_PATH: [&str; 14] = [
    "passes at the test commit",
    "fails at the test commit",
    "does not pass at the test commit",
    "fails at head",
    "does not pass at head",
    "does not build or load",
    "runs no test",
    "collects no test",
    "was not run by",
    "skips a test",
    "ignores a test",
    "leads outside the tree",
    "is not a file",
    "could not run",
];
const SAID_OF_ENVIRONMENT: [&str; 6] = [
    "cannot ask pytest",
    "node is not on PATH",
    "go is not on PATH",
    "npm ci failed",
    "git worktree add failed",
    "left to CI",
];

/// Issue 2777: what the checker says under `--side` of the failures that no approval lifts: whether
/// the whole output of each failed test held the system's "Operation not permitted". What a test
/// prints is indented there, so neither line can be a test's.
const EACH_MET_A_REFUSAL: &str = "acceptance-check: each failure met a refused operation";
const ONE_MET_NO_REFUSAL: &str = "acceptance-check: a failure met no refused operation";

/// Issue 2533: `read_checker_line` for a run whose output is withheld: the same judgement, told in
/// makibad's words. No byte of what the run printed is in the answer, only which of the fixed words
/// it held, beside the `declared` paths, which makibad read from git, and the exit status. A
/// refusal whose every failed test met a refused act may be the boundary's own, so it is unjudged
/// (Issue 2777). A base's older checker says neither line: there the words are looked for in what
/// it shows, the last lines of each failed test.
fn withheld(side: &'static str, declared: &[String], ran: &super::review::Ran) -> (Local, String) {
    let says = |line: &str| ran.out.lines().any(|l| l == line);
    let refused_act = if says(ONE_MET_NO_REFUSAL) {
        false
    } else {
        says(EACH_MET_A_REFUSAL)
            || ran
                .out
                .to_ascii_lowercase()
                .contains("operation not permitted")
    };
    let local = read_checker_only(side, ran.code, ran.timed_out, &ran.out, &ran.err);
    let last = ran.out.lines().rev().find(|l| !l.trim().is_empty());
    let last = ["pass", "none", "fail", "unjudged"]
        .map(|w| format!("ACCEPTANCE: {w}"))
        .into_iter()
        .find(|w| last == Some(w.as_str()));
    let ended = last.is_some();
    let last = last.unwrap_or_else(|| "it printed no last line of the checker's".to_string());
    let mut said: Vec<String> = vec![];
    let mut add = |s: String| {
        let s = clip_line(&s, LOCAL_LINE_CHARS);
        if said.len() < LOCAL_LINES && !said.contains(&s) {
            said.push(s);
        }
    };
    let mut others = false;
    let lines = ran
        .out
        .lines()
        .filter_map(|l| l.strip_prefix("acceptance-check: "));
    let refusals = [EACH_MET_A_REFUSAL, ONE_MET_NO_REFUSAL]
        .map(|r| r.strip_prefix("acceptance-check: ").unwrap_or(r));
    let lines = lines.filter(|l| !refusals.contains(l));
    for l in lines.filter(|l| !l.ends_with("(expected)") && !l.ends_with(" passes at head")) {
        let path = declared.iter().filter(|p| l.contains(p.as_str()));
        let path = path.max_by_key(|p| p.len());
        let of_path = SAID_OF_PATH.iter().find(|w| l.contains(**w));
        let of_environment = SAID_OF_ENVIRONMENT.iter().find(|w| l.contains(**w));
        if let (Some(p), Some(w)) = (path, of_path) {
            add(format!("{p}: {w}"));
        }
        if let Some(w) = of_environment {
            add(w.to_string());
        }
        others |= l != "not approvable"
            && of_environment.is_none()
            && (path.is_none() || of_path.is_none());
    }
    let local = match local {
        Local::Go => Local::Go,
        Local::Refused { .. } if refused_act => Local::Unjudged(
            "a declared test met \"operation not permitted\" in the macOS boundary, which may be \
             the boundary's own refusal"
                .to_string(),
        ),
        Local::Refused { side, .. } => {
            if others {
                add("the checker said more, which is not shown on macOS".to_string());
            }
            let mut end =
                "What the tests printed is not shown on macOS: run them in your worktree."
                    .to_string();
            // An older checker does not judge by this rule.
            if says(ONE_MET_NO_REFUSAL) {
                end.push_str(
                    " The sandbox of this check may refuse a test something (a local port, the \
                     shared temporary folder). That is left to CI only when every failed test \
                     prints the system's \"Operation not permitted\".",
                );
            }
            said.push(end);
            Local::Refused { side, lines: said }
        }
        Local::Unjudged(_) => {
            let why = match ran.code {
                _ if ran.timed_out => format!(
                    "the check ran past its cap of {} minutes",
                    LOCAL_CAP.as_secs() / 60
                ),
                None => "the checker was ended by a signal".to_string(),
                Some(n) if !ended => {
                    format!("the boundary or the checker ended early, with exit status {n}")
                }
                Some(_) if said.is_empty() => "the checker could not judge it".to_string(),
                Some(_) => format!("the checker could not judge it: {}", said.join("; ")),
            };
            Local::Unjudged(why)
        }
    };
    (local, last)
}

/// `line` cut to `max` characters, with an ellipsis when cut.
fn clip_line(line: &str, max: usize) -> String {
    if line.chars().count() <= max {
        line.to_string()
    } else {
        let mut s: String = line.chars().take(max.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

/// Issue 2001: what the worker is told when the local judgement refused `head`.
fn refused_for_worker(head: &str, side: &str, lines: &[String]) -> String {
    let said = lines.join("\n");
    if side == "test-commit" {
        format!(
            "makibad did not push your test commit {head}: the acceptance check's judgement of the \
             test commit fails, and nothing is at origin, so the commit can still be made again. \
             The checker said:\n{said}\nMake the test commit again so that the judgement holds, \
             and report done with its id."
        )
    } else {
        format!(
            "makibad did not push {head}: the declared tests do not pass at it. The checker \
             said:\n{said}\nFix it in a new commit and report done again."
        )
    }
}

/// The head an update merges into: the worktree's `head`, except for a readiness update (Issue
/// 475), which merges only the head makibad judged. A worktree behind the judged head (`behind`:
/// the worker has not fast-forwarded after an earlier update of makibad) merges the judged head;
/// one that holds commits of its own (the worker's, which go to origin with `push`) is refused.
fn judged_head(
    j: &Job,
    head: &str,
    behind: impl FnOnce(&str) -> std::result::Result<bool, String>,
) -> std::result::Result<String, String> {
    match &j.readiness {
        Some(r) if !r.head.eq_ignore_ascii_case(head) => {
            if behind(&r.head)? {
                Ok(r.head.clone())
            } else {
                Err(format!(
                    "the worktree of {} is at {head}, which is not the head makibad judged for \
                     the queue ({}) nor behind it; nothing was merged or pushed (the worker's \
                     newer commits go to origin with push)",
                    j.task, r.head
                ))
            }
        }
        _ => Ok(head.to_string()),
    }
}

/// For a readiness update (Issue 475): whether the head it ends with is a merge commit of the base
/// onto the judged head (`gate::merge_of_base_onto`, as the door judges `pr pushed`, Issue 1194).
fn judged_merge(dir: &Path, j: &Job, base: &str, d: Done) -> Done {
    let Some(r) = &j.readiness else {
        // Issue 1809: the secretary's update, recorded against the head it started from.
        return match d {
            Done::Updated {
                old, new, shared, ..
            } => {
                let base_merge = gate::merge_of_base_onto(
                    dir,
                    &format!("refs/remotes/origin/{base}"),
                    &old,
                    &new,
                );
                Done::Updated {
                    old,
                    new,
                    base_merge,
                    shared,
                }
            }
            other => other,
        };
    };
    let merged = |head: &str| {
        gate::merge_of_base_onto(dir, &format!("refs/remotes/origin/{base}"), &r.head, head)
    };
    match d {
        Done::Updated {
            old, new, shared, ..
        } => {
            let base_merge = merged(&new);
            Done::Updated {
                old,
                new,
                base_merge,
                shared,
            }
        }
        Done::Current { head, shared, .. } => {
            let base_merge = merged(&head);
            Done::Current {
                head,
                base_merge,
                shared,
            }
        }
        other => other,
    }
}

/// `push` with `head` (Issue 307): it must be the test commit of the branch at `head` (the commit
/// with the `Acceptance-Test` trailer, as the gate finds it).
fn test_commit_of(dir: &Path, base: &str, head: &str, m: &str) -> std::result::Result<(), String> {
    let found = gate::find_manifest(dir, base, head).map_err(|e| e.0)?;
    match found {
        Some((t, _)) if t == m => Ok(()),
        Some((t, _)) => Err(format!(
            "head {m} is not the branch's test commit {t}: push names only the test commit with \
             head; nothing was pushed"
        )),
        None => Err(format!(
            "head {m} was given, but the branch declares no acceptance test: push without head; \
             nothing was pushed"
        )),
    }
}

/// Issue 1768: why the head `m` a done report names is not the test commit of the branch at the
/// worktree's `head` (`test_commit_of`'s question), or `None` when it is.
fn not_test_commit(
    dir: &Path,
    base: &str,
    head: &str,
    m: &str,
) -> std::result::Result<Option<String>, String> {
    Ok(
        match gate::find_manifest(dir, base, head).map_err(|e| e.0)? {
            Some((t, _)) if t == m => None,
            Some((t, _)) => Some(format!("it is not the branch's test commit, {t}")),
            None => Some(format!(
                "the branch at {head} declares no acceptance test ({})",
                gate::TRAILER
            )),
        },
    )
}

/// Issue 1873: the test commit that goes in place of the head `m` a done report names, when `m` is
/// on the base, so no work of the branch: the test commit of the branch at `head` that is its only
/// commit outside the base and either is `head` or is already where the push goes (a push that ran
/// before makibad stopped, the worker having gone on). A read that fails says none.
fn lone_test_commit(dir: &Path, base: &str, head: &str, branch: &str, m: &str) -> Option<String> {
    if !is_ancestor(dir, m, base).ok()? {
        return None;
    }
    let (t, _) = gate::find_manifest(dir, base, head).ok()??;
    let outside = git(dir, &["rev-list", "--count", &format!("{base}..{t}")]).ok()?;
    let alone = outside == "1"
        && (t == head || destination::head(dir, branch).ok()?.as_deref() == Some(t.as_str()));
    alone.then_some(t)
}

/// Issue 1780: why the fix `m` a done report names may not go to origin on the review of
/// `reviewed`, or `None`: the worktree's branch at `head` must hold it, and the review must carry
/// to it as the gate carries one (`m` is `reviewed`, or descends from it with only merges of the
/// base after it, clean or resolving only their conflicts, `gate::after_review_resolved`).
fn not_reviewed(
    dir: &Path,
    base: &str,
    head: &str,
    m: &str,
    reviewed: &str,
) -> std::result::Result<Option<String>, String> {
    if !is_ancestor(dir, m, head).unwrap_or(false) {
        return Ok(Some(format!(
            "the worker's branch at {head} does not hold it"
        )));
    }
    if m == reviewed {
        return Ok(None);
    }
    let read = format!("{reviewed}, the head its newest passed diff review read");
    if !gate::descends(dir, reviewed, m) {
        return Ok(Some(format!("it does not descend from {read}")));
    }
    // Issue 1849: a merge of the base that resolved only its conflicts keeps the review too.
    let (_, others) = gate::after_review_resolved(dir, base, reviewed, m).map_err(|e| e.0)?;
    Ok((!others.is_empty()).then(|| {
        format!(
            "{} after {read}, are not clean merges of the base: a diff round must read them",
            others.join(", ")
        )
    }))
}

/// Issue 1640: why the first head `m` a done report names, not the branch's test commit alone, may
/// not go to origin by makibad's own push, or `None`, all judged on `m`: the review read when the
/// job started (`first_refusal`) carries to it (`not_reviewed`); a test is placed first wherever
/// one could cover the change, as under `acceptance` whatever the mode (`lacks_test`); and it
/// changes nothing under skills/ or roles/, whose tasks go one at a time (Issue 1845,
/// serial.rs).
fn not_ready(
    dir: &Path,
    j: &Job,
    base: &str,
    head: &str,
    m: &str,
) -> std::result::Result<Option<String>, String> {
    let reviewed = match &j.before.fix_judged {
        Some(Ok(reviewed)) => reviewed,
        Some(Err(why)) => return Ok(Some(why.clone())),
        None => {
            return Ok(Some(
                "its review was not judged when the push started".into(),
            ));
        }
    };
    if let Some(why) = not_reviewed(dir, base, head, m, reviewed)? {
        return Ok(Some(why));
    }
    match lacks_test(dir, j, base, m, true) {
        Ok(None) => {}
        Ok(Some(why)) => return Ok(Some(why)),
        Err(e) => {
            return Ok(Some(format!(
                "whether a test is placed first cannot be read ({e})"
            )));
        }
    }
    let paths = match gate::own_paths(dir, base, m) {
        Ok(p) => p,
        Err(e) => return Ok(Some(format!("its changed files cannot be read ({})", e.0))),
    };
    // Issue 2277: the folders the project names at the base, not makiba's own two; Issue 2330:
    // the file named is the one whose entry covers the path (or that closed the list).
    let folders = serial::Folders::at_with(dir, base, &j.before.door);
    Ok(paths
        .iter()
        .find_map(|p| folders.file_of(p).map(|file| (p, file)))
        .map(|(p, file)| {
            format!(
                "it changes {p}: tasks that edit the folders the project's {file} names go one \
                 at a time (Issue 1845), and makibad pushes no such first head by itself"
            )
        }))
}

/// Issue 2028: where this file reads and writes a remote. `push origin` sends to origin's push
/// URL, which may be another repository than the one origin is fetched from: what is about a
/// pushed branch is asked there, and only a base is read from the fetch URL. Nothing outside this
/// module names either (tests/push_destination_2028.rs).
mod destination {
    use super::{git, git_within};
    use std::path::Path;
    use std::time::Duration;

    /// The head of `branch` where `push` sends it, if the branch is there.
    pub(super) fn head(dir: &Path, branch: &str) -> Result<Option<String>, String> {
        head_by(dir, branch, git)
    }

    /// `head`, whose one call that connects is ended after `bound`.
    pub(super) fn head_within(
        dir: &Path,
        branch: &str,
        bound: Duration,
    ) -> Result<Option<String>, String> {
        head_by(dir, branch, |dir, args| git_within(dir, args, bound))
    }

    fn head_by(
        dir: &Path,
        branch: &str,
        connect: impl Fn(&Path, &[&str]) -> Result<String, String>,
    ) -> Result<Option<String>, String> {
        let full = format!("refs/heads/{branch}");
        let args = ["ls-remote", "--heads", &push_url(dir)?, &full];
        let refs = connect(dir, &args).map_err(|e| unread(&message(&args, &e)))?;
        Ok(refs.lines().find_map(|l| {
            let mut words = l.split_whitespace();
            let sha = words.next()?;
            (words.next() == Some(full.as_str())).then(|| sha.to_string())
        }))
    }

    /// Every branch and tag of the place `push` sends to, as `ls-remote` prints them.
    pub(super) fn heads_and_tags(dir: &Path) -> Result<String, String> {
        let url = push_url(dir)?;
        remote(dir, &["ls-remote", "--heads", "--tags", &url])
    }

    /// Fetch `specs` from the place `push` sends to; git's message alone when it fails.
    pub(super) fn fetch(dir: &Path, specs: &[String]) -> Result<(), String> {
        let url = push_url(dir)?;
        let mut args = vec!["fetch", "-q", "--no-tags", &url];
        args.extend(specs.iter().map(String::as_str));
        without_args(dir, &args).map(drop)
    }

    /// Fetch the base `branch` into `refs/remotes/origin/<branch>` from origin's fetch URL. For a
    /// base only, never a branch that was pushed.
    pub(super) fn base(dir: &Path, branch: &str) -> Result<(), String> {
        let spec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
        git(dir, &["fetch", "-q", "origin", &spec]).map(drop)
    }

    /// Send `head` to `branch`; no tag follows.
    pub(super) fn push(dir: &Path, head: &str, branch: &str) -> Result<(), String> {
        let spec = format!("{head}:refs/heads/{branch}");
        git(dir, &["push", "--no-follow-tags", "origin", &spec]).map(drop)
    }

    /// The `owner/name` a pull request of what was pushed may be opened in: origin's one URL and
    /// the project's `origin_url` name it, and the push went there (the URL fetched from, or one
    /// that names the same repository). A push URL of origin's own that names another opens
    /// nothing.
    pub(super) fn repo_pushed_to(dir: &Path, project_url: Option<&str>) -> Option<String> {
        use super::super::owner_repo_from_url;
        let origin = git(dir, &["config", "--get-all", "remote.origin.url"]).ok()?;
        let repo = owner_repo_from_url(&origin).filter(|_| origin.lines().count() == 1)?;
        if owner_repo_from_url(project_url?).as_ref() != Some(&repo) {
            return None;
        }
        let to = push_url(dir).ok()?;
        if git(dir, &["remote", "get-url", "origin"]).ok()? != to
            && owner_repo_from_url(&to).as_ref() != Some(&repo)
        {
            return None;
        }
        Some(repo)
    }

    /// `git` for a command whose arguments hold origin's URL: git's message without the
    /// arguments, which could carry a credential.
    fn without_args(dir: &Path, args: &[&str]) -> Result<String, String> {
        git(dir, args).map_err(|e| message(args, &e))
    }

    /// The error `e` of `git <args>` without the arguments.
    fn message(args: &[&str], e: &str) -> String {
        e.strip_prefix(&format!("git {}: ", args.join(" ")))
            .unwrap_or("")
            .to_string()
    }

    /// `without_args`, saying what then cannot be done.
    fn remote(dir: &Path, args: &[&str]) -> Result<String, String> {
        without_args(dir, args).map_err(|why| unread(&why))
    }

    fn unread(why: &str) -> String {
        format!(
            "origin cannot be read ({why}), so the outgoing commits cannot be scanned; \
             nothing was pushed"
        )
    }

    /// The one URL `push origin` sends to, as it is; what cannot be told refuses.
    fn push_url(dir: &Path) -> Result<String, String> {
        let urls = remote(dir, &["remote", "get-url", "--push", "--all", "origin"])?;
        let mut urls = urls.lines();
        let (Some(url), None) = (urls.next(), urls.next()) else {
            return Err(
                "origin has more than one push URL, so the outgoing commits cannot be \
                        scanned against one remote; nothing was pushed"
                    .into(),
            );
        };
        // `push origin` connects to `url` as it is; `ls-remote <url>` would rewrite it once more.
        if remote(dir, &["ls-remote", "--get-url", url])? != url {
            return Err(
                "origin's push URL is rewritten again by a url insteadOf rule, so the remote \
                        the scan would read is not the one pushed to; nothing was pushed"
                    .into(),
            );
        }
        Ok(url.to_string())
    }
}

/// Issue 231: what pushing `head` would send (every object it reaches that no branch or tag of
/// the remote reaches, as the remote itself says), read with the pre-commit hook's scanner: each
/// new blob raw and each new commit's message. A match refuses naming the commit, the file, the
/// line and the shape, never the text. Anything that cannot be read refuses too. Issue 2010: then
/// the known private strings `private` (`private_scan`); every path a refusal shows is redacted.
fn scan(dir: &Path, head: &str, private: &[Known]) -> std::result::Result<(), String> {
    let refs = destination::heads_and_tags(dir)?;
    // On standard input: a remote with many branches and tags would not fit in the arguments.
    // Each of the remote's ids is left out as `^<id>`, not after a line `--not`: by git's release
    // notes that input takes an option only from 2.42 on, above `run_repo::GIT_LOWEST` (Issue 2569).
    let range: String = std::iter::once(format!("{head}\n"))
        .chain(
            refs.lines()
                .filter_map(|l| l.split_whitespace().next())
                .map(|id| format!("^{id}\n")),
        )
        .collect();
    let objects = git_in(
        dir,
        &["rev-list", "--objects", "--ignore-missing", "--stdin"],
        range.clone(),
    )?;
    let Some((oid, path, shape, line)) = first_match(dir, &objects)? else {
        return private_scan(dir, &range, private);
    };
    let path = path.map(|p| private_strings::redact(&p, private));
    let refuse = "a secret must not reach the remote, so nothing was pushed. A person who finds it \
                  a false positive pushes the branch with their own git; once the remote has it, \
                  push goes on";
    match path {
        None => Err(format!(
            "the message of commit {oid} holds a line shaped like {shape} (line {line}); {refuse}"
        )),
        Some(path) => {
            // The oldest new commit that brings the blob in; a merge's own content too (`-m`).
            let log = [
                "log",
                "-m",
                "--format=%H",
                "--find-object",
                &oid,
                "--ignore-missing",
                "--stdin",
            ];
            let commit = git_in(dir, &log, range)
                .ok()
                .and_then(|l| l.lines().last().map(str::to_string))
                .map_or("a new commit".to_string(), |c| format!("commit {c}"));
            Err(format!(
                "{commit} adds {path}, which holds a line shaped like {shape} (line {line}); \
                 {refuse}"
            ))
        }
    }
}

/// Issue 2010: what a refusal for a known private string asks.
const PRIVATE_REFUSE: &str = "text private to the person's machine must not reach the remote, so \
                              nothing was pushed. A person who wants it published pushes the \
                              branch with their own git";

/// One `git cat-file --batch` read one object at a time, as asked.
struct Batch {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    out: std::io::BufReader<std::process::ChildStdout>,
}

impl Batch {
    fn open(dir: &Path) -> std::result::Result<Batch, String> {
        let mut child = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["cat-file", "--batch"])
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot run git: {e}"))?;
        let stdin = child.stdin.take().ok_or("git cat-file has no input")?;
        let out = std::io::BufReader::new(child.stdout.take().ok_or("git cat-file has no output")?);
        Ok(Batch { child, stdin, out })
    }

    /// The object `oid`: its type and its content.
    fn read(&mut self, oid: &str) -> std::result::Result<(String, Vec<u8>), String> {
        use std::io::{BufRead, Read, Write};
        writeln!(self.stdin, "{oid}")
            .and_then(|()| self.stdin.flush())
            .map_err(|e| format!("cannot ask git cat-file for {oid}: {e}"))?;
        let mut header = String::new();
        self.out
            .read_line(&mut header)
            .map_err(|e| format!("cannot read git cat-file: {e}"))?;
        let parts: Vec<&str> = header.split_whitespace().collect();
        let [_, kind, size] = parts[..] else {
            return Err(format!("cannot read object {oid}: {}", header.trim()));
        };
        let size: usize = size
            .parse()
            .map_err(|_| format!("cannot read object {oid}: {}", header.trim()))?;
        let mut body = vec![0; size + 1];
        self.out
            .read_exact(&mut body)
            .map_err(|e| format!("cannot read object {oid}: {e}"))?;
        body.pop();
        Ok((kind.to_string(), body))
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One entry of `git diff-tree -r -z --raw`: the old and new mode and object, and the path.
struct Entry {
    old_mode: String,
    new_mode: String,
    old_oid: String,
    new_oid: String,
    path: String,
}

/// The entries of `diff-tree -r -z --raw --no-renames` output, read by its exact form.
fn entries(raw: &str) -> std::result::Result<Vec<Entry>, String> {
    let mut fields = raw.split('\0').filter(|f| !f.is_empty());
    let mut out = Vec::new();
    while let Some(meta) = fields.next() {
        let meta = meta.trim_start_matches('\n');
        let path = fields.next().ok_or("git diff-tree ended early")?;
        let parts: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
        let [old_mode, new_mode, old_oid, new_oid, _status] = parts[..] else {
            return Err(format!("cannot read git diff-tree: {meta}"));
        };
        out.push(Entry {
            old_mode: old_mode.to_string(),
            new_mode: new_mode.to_string(),
            old_oid: old_oid.to_string(),
            new_oid: new_oid.to_string(),
            path: path.to_string(),
        });
    }
    Ok(out)
}

/// Issue 2010: whether pushing `range` (`<head>`, then `^<id>` per branch and tag of the remote,
/// one per line) would raise the count of a known private string. Each new commit is judged
/// against each of its parents (the empty tree for a root commit): per kind, the occurrences in the
/// paths and contents of the entries that differ, new side minus old side, a gitlink's path counted
/// and its content not read. A kind that rises against every parent refuses, naming the commit, the
/// first path whose own count rose (redacted) and its line; any occurrence in a commit's message
/// refuses too. Commit headers (author, committer) are not read: git publishes authorship there by
/// design.
fn private_scan(dir: &Path, range: &str, private: &[Known]) -> std::result::Result<(), String> {
    if private.is_empty() {
        return Ok(());
    }
    let commits = git_in(
        dir,
        &[
            "rev-list",
            "--reverse",
            "--parents",
            "--ignore-missing",
            "--stdin",
        ],
        range.to_string(),
    )?;
    let empty = git(dir, &["hash-object", "-t", "tree", "/dev/null"])?;
    // Each tally once: a kind of the machine's strings, or one repository's name.
    let mut tallies: Vec<Tally> = private_strings::counts(b"", private)
        .into_iter()
        .map(|(t, _)| t)
        .collect();
    tallies.sort();
    let mut batch = Batch::open(dir)?;
    let mut seen: HashMap<String, Vec<(Tally, usize)>> = HashMap::new();
    let zero = |oid: &str| oid.bytes().all(|b| b == b'0');
    for line in commits.lines() {
        let mut ids = line.split_whitespace();
        let Some(commit) = ids.next() else { continue };
        let parents: Vec<&str> = ids.collect();
        let (_, body) = batch.read(commit)?;
        if let Some(at) = body.windows(2).position(|w| w == b"\n\n")
            && let Some((kind, n)) = private_strings::first(&body[at + 2..], private)
        {
            return Err(format!(
                "the message of commit {commit} holds {} (line {n}); {PRIVATE_REFUSE}",
                kind.words()
            ));
        }
        let parents = if parents.is_empty() {
            vec![empty.as_str()]
        } else {
            parents
        };
        // Per parent: the rise of each tally; for the first parent, the first path whose own count
        // of each tally rose, with its new object.
        let mut rises: Vec<HashMap<Tally, i64>> = Vec::new();
        let mut where_first: HashMap<Tally, (String, Option<String>)> = HashMap::new();
        for (i, parent) in parents.iter().enumerate() {
            let raw = git(
                dir,
                &[
                    "diff-tree",
                    "-r",
                    "-z",
                    "--raw",
                    "--no-renames",
                    "--no-abbrev",
                    parent,
                    commit,
                ],
            )?;
            let mut rise: HashMap<Tally, i64> = HashMap::new();
            for e in entries(&raw)? {
                let mut side =
                    |mode: &str, oid: &str| -> std::result::Result<HashMap<Tally, i64>, String> {
                        let mut n: HashMap<Tally, i64> = HashMap::new();
                        if zero(oid) {
                            return Ok(n);
                        }
                        for (k, c) in private_strings::counts(e.path.as_bytes(), private) {
                            *n.entry(k).or_default() += c as i64;
                        }
                        if mode != "160000" {
                            if !seen.contains_key(oid) {
                                let (_, blob) = batch.read(oid)?;
                                seen.insert(
                                    oid.to_string(),
                                    private_strings::counts(&blob, private),
                                );
                            }
                            for (k, c) in &seen[oid] {
                                *n.entry(*k).or_default() += *c as i64;
                            }
                        }
                        Ok(n)
                    };
                let new = side(&e.new_mode, &e.new_oid)?;
                let old = side(&e.old_mode, &e.old_oid)?;
                for &k in &tallies {
                    let d = new.get(&k).copied().unwrap_or(0) - old.get(&k).copied().unwrap_or(0);
                    if d == 0 {
                        continue;
                    }
                    if d > 0 && i == 0 && !where_first.contains_key(&k) {
                        let blob = (!zero(&e.new_oid) && e.new_mode != "160000")
                            .then(|| e.new_oid.clone());
                        where_first.insert(k, (e.path.clone(), blob));
                    }
                    *rise.entry(k).or_default() += d;
                }
            }
            rises.push(rise);
        }
        for &tally in &tallies {
            if !rises
                .iter()
                .all(|r| r.get(&tally).copied().unwrap_or(0) > 0)
            {
                continue;
            }
            let (path, blob) = where_first
                .get(&tally)
                .cloned()
                .unwrap_or_else(|| ("a file".to_string(), None));
            let shown = private_strings::redact(&path, private);
            let (kind, one) = tally;
            // The line of the value that rose: the one name, else any value of the kind.
            let of = one.map_or(private, |i| &private[i..=i]);
            let line = match blob {
                Some(oid) => private_strings::line_of_kind(&batch.read(&oid)?.1, of, kind),
                None => None,
            };
            let place = match line {
                Some(n) => format!("to {shown} (line {n})"),
                None => format!("in the path {shown}"),
            };
            return Err(format!(
                "commit {commit} adds {} {place}; {PRIVATE_REFUSE}",
                kind.words()
            ));
        }
    }
    Ok(())
}

/// An object's id, its path (none for a commit), the shape and the line.
type Match = (String, Option<String>, &'static str, usize);

/// The first object of `objects` (`rev-list --objects` lines: an id, and a path for a tree or a
/// blob) whose blob, or commit message, holds a token shape. One `cat-file --batch` reads them,
/// one at a time.
fn first_match(dir: &Path, objects: &str) -> std::result::Result<Option<Match>, String> {
    use std::io::{BufRead, BufReader, Read, Write};
    let mut child = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["cat-file", "--batch"])
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let ids: String = objects
        .lines()
        .map(|l| format!("{}\n", l.split(' ').next().unwrap_or_default()))
        .collect();
    let mut stdin = child.stdin.take().ok_or("git cat-file has no input")?;
    let writer = std::thread::spawn(move || stdin.write_all(ids.as_bytes()));
    let mut out = BufReader::new(child.stdout.take().ok_or("git cat-file has no output")?);
    let mut read = || -> std::result::Result<Option<Match>, String> {
        for l in objects.lines() {
            let (oid, path) = l.split_once(' ').map_or((l, None), |(o, p)| (o, Some(p)));
            let mut header = String::new();
            out.read_line(&mut header)
                .map_err(|e| format!("cannot read git cat-file: {e}"))?;
            let parts: Vec<&str> = header.split_whitespace().collect();
            let [_, kind, size] = parts[..] else {
                return Err(format!("cannot read object {oid}: {}", header.trim()));
            };
            let size: usize = size
                .parse()
                .map_err(|_| format!("cannot read object {oid}: {}", header.trim()))?;
            let mut body = vec![0; size + 1];
            out.read_exact(&mut body)
                .map_err(|e| format!("cannot read object {oid}: {e}"))?;
            body.pop();
            let hit = match kind {
                "blob" => find(&body),
                "commit" => body
                    .windows(2)
                    .position(|w| w == b"\n\n")
                    .and_then(|at| find(&body[at + 2..])),
                _ => None,
            };
            if let Some((shape, line)) = hit {
                let path = (kind == "blob").then(|| path.unwrap_or_default().to_string());
                return Ok(Some((oid.to_string(), path, shape, line)));
            }
        }
        Ok(None)
    };
    let found = read();
    drop(out);
    let _ = child.kill();
    let _ = child.wait();
    let _ = writer.join();
    found
}

/// Issue 2006: `Err` with why `head` may not leave the run while a stop holds it
/// (`tracked_files::push_check`). Issue 2185: content no one wrote, read or approved is
/// `Some(Done::ContentRefused)`, with the head and base judged, so that its record names them.
fn tracked_check(
    places: &Places,
    repo: &Path,
    j: &Job,
    base: &str,
    head: &str,
) -> std::result::Result<Option<Done>, String> {
    use super::tracked_files::Check;
    let hooks = places.settings.with_file_name("git-hooks");
    let (check, files) = super::tracked_files::push_judged(
        &hooks,
        repo,
        &j.task,
        &j.branch,
        base,
        head,
        &j.before.tracked,
    )?;
    match check {
        Check::Pass => Ok(None),
        Check::Stopped(why) => Err(format!("{why}; nothing was pushed")),
        Check::Content { why, .. } => Ok(Some(Done::ContentRefused {
            head: head.to_string(),
            base: base.to_string(),
            why: format!("{why}; nothing was pushed"),
            files,
        })),
    }
}

fn update(dir: &Path, j: &Job, base: &str, head: &str) -> Outcome {
    let branch = &j.branch;
    if base == branch {
        // The base and the branch are read from two places (Issue 2028), and this would write one
        // ref from both.
        return Err(format!(
            "an update's base cannot be the task's own branch {branch}; nothing was merged or \
             pushed"
        ));
    }
    destination::base(dir, base)
        .map_err(|e| format!("the base {base} cannot be fetched from origin: {e}"))?;
    // Issue 2028: the branch is read from where the push goes, into a ref of this job's own, which
    // another fetch of the clone cannot move. `refs/remotes/origin/<branch>` is written too, for
    // the worker's `git fetch origin`; nothing here reads it.
    let own = format!("refs/makiba/update/{}", j.task);
    let specs = [&own, &format!("refs/remotes/origin/{branch}")]
        .map(|to| format!("+refs/heads/{branch}:{to}"));
    destination::fetch(dir, &specs).map_err(|e| {
        format!(
            "the branch {branch} cannot be fetched from where origin pushes (Issue 1487; a branch \
             not pushed yet is the worker's to rebase): {e}"
        )
    })?;
    let id = |r: String| git(dir, &["rev-parse", "--verify", &format!("{r}^{{commit}}")]);
    let base_id = id(format!("refs/remotes/origin/{base}"))?;
    let old = id(own)?;
    let head = &judged_head(j, head, |judged| is_ancestor(dir, head, judged))?;
    // Issue 2006: the worker's head is judged before makibad merges the base into it.
    if let Some(places) = &j.before.local
        && let Some(refused) = tracked_check(places, dir, j, &base_id, head)?
    {
        return Ok(refused);
    }
    if !is_ancestor(dir, &old, head)? {
        // A restart after the merge was pushed and before it was recorded: origin holds the
        // worktree's head and the base, which the worktree does not (it is not written). For a
        // readiness update (Issue 475) the base may have moved on since: a clean merge of the
        // judged head with an older commit of the base is still that update's own push, recorded
        // as it is; its readiness is judged again on its own CI.
        let pushed_before = |old: &str| -> std::result::Result<bool, String> {
            Ok(is_ancestor(dir, &base_id, old)?
                || (j.readiness.is_some()
                    && gate::pushed_base_merge(
                        dir,
                        &format!("refs/remotes/origin/{base}"),
                        head,
                        old,
                    )))
        };
        if is_ancestor(dir, head, &old)? && pushed_before(&old)? {
            return Ok(Done::Current {
                shared: shared_at_origin(dir, j, &old),
                head: old,
                base_merge: false,
            });
        }
        return Err(format!(
            "the branch {} at origin moved to {old}, which the worktree does not hold; nothing \
             was merged or pushed",
            j.branch
        ));
    }
    let new = if is_ancestor(dir, &base_id, head)? {
        head.to_string()
    } else if is_ancestor(dir, head, &base_id)? {
        base_id.clone()
    } else if let Some(kept) = j
        .before
        .limits
        .then(|| kept_merge(dir, &j.task, head, &base_id))
        .flatten()
    {
        // Issue 2402: the merge the person was asked about, made from the same two parents.
        kept
    } else {
        match merge(dir, j, base, head, &base_id)? {
            Merged::Commit(new) => new,
            Merged::Conflict(files) => return Ok(Done::Conflict { files }),
        }
    };
    *j.before.candidate.borrow_mut() = Some(new.clone());
    if new == old {
        return Ok(Done::Current {
            shared: shared_at_origin(dir, j, &new),
            head: new,
            base_merge: false,
        });
    }
    let judged = judged_base(dir, j)?;
    before_ci(dir, j, &judged, &new)?;
    first_push(dir, j, &judged, &new)?;
    // Issue 1422: the head that goes, the merge included (a base other than the default branch
    // can bring changes of its own).
    approved_changes(dir, j, &judged, &new)?;
    // Issue 2001: the head that goes, a merge of the base included (the base can break a declared
    // test as well as the worker's commits can), is judged unless the push destination holds it.
    let mut evidence = Evidence::None;
    if let Some(places) = &j.before.local {
        let (local, found) = local_acceptance(places, dir, j, &judged, &new)?;
        evidence = found;
        match local {
            Local::Go => {}
            Local::Unjudged(why) => *j.before.unjudged.borrow_mut() = Some(why),
            Local::Refused { side, lines } => {
                return Ok(Done::AcceptanceRefused {
                    head: new,
                    side,
                    lines,
                });
            }
        }
    }
    // Issue 1845.
    let shared = serial::shared_with(dir, &judged, &new, &j.before.design_files, &j.before.door)?;
    if shared && j.before.held_back {
        // Not the merge commit, which no report names: the head it was made from waits.
        return Ok(Done::Waits {
            head: head.to_string(),
        });
    }
    let not_pushed = |e: String| {
        format!(
            "the merged head {new} was not pushed: {e}; nothing changed at origin, update or push \
             again"
        )
    };
    scan(dir, &new, &known(j)?).map_err(not_pushed)?;
    // Issue 2402: last, the person's gate under repository_mode limits. The merge is kept, so
    // that the update the person's yes queues again pushes this very commit.
    if let Some(waits) = person_gate(dir, j, &judged, &new, evidence) {
        git(dir, &["update-ref", &kept_merge_ref(&j.task), &new])?;
        return Ok(waits);
    }
    destination::push(dir, &new, &j.branch).map_err(not_pushed)?;
    let _ = git(dir, &["update-ref", "-d", &kept_merge_ref(&j.task)]);
    Ok(Done::Updated {
        old,
        new,
        base_merge: false,
        shared,
    })
}

/// Issue 1845: `serial::shared` of a head an update found at origin, judged against the default
/// branch as a head about to go is (`judged_base`), never the update's own base, which may hold
/// the change. A head that cannot be judged counts as shared: it is at origin, and what it
/// changes is not known.
fn shared_at_origin(dir: &Path, j: &Job, head: &str) -> bool {
    judged_base(dir, j)
        .and_then(|base| {
            serial::shared_with(dir, &base, head, &j.before.design_files, &j.before.door)
        })
        .unwrap_or_else(|e| {
            eprintln!("makibad: update of {}: {e}", j.task);
            true
        })
}

/// What `merge` made: the merge commit, or the files of the conflict.
enum Merged {
    Commit(String),
    Conflict(String),
}

/// The merge commit of `head` and the base commit `base_id`, made in the project's repository with
/// no work tree; a conflict names its files.
fn merge(
    dir: &Path,
    j: &Job,
    base: &str,
    head: &str,
    base_id: &str,
) -> std::result::Result<Merged, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            head,
            base_id,
        ])
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let tree = lines.next().unwrap_or_default().to_string();
    match out.status.code() {
        Some(0) => {}
        Some(1) => {
            return Ok(Merged::Conflict(lines.collect::<Vec<_>>().join(", ")));
        }
        _ => {
            return Err(format!(
                "the merge of origin/{base} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }
    let message = format!("Merge origin/{base} into {}", j.branch);
    // The merge commit is written as git's own identity (the repository's or the person's
    // config). Only where git has none (a CI runner, a bare host) it is makiba <makiba@localhost>,
    // so the merge is made instead of failing with "Author identity unknown".
    let known = ["GIT_AUTHOR_IDENT", "GIT_COMMITTER_IDENT"]
        .iter()
        .all(|v| git(dir, &["var", v]).is_ok());
    let fallback: &[&str] = if known {
        &[]
    } else {
        &[
            "-c",
            "user.name=makiba",
            "-c",
            "user.email=makiba@localhost",
        ]
    };
    git(
        dir,
        &[
            fallback,
            &[
                "commit-tree",
                &tree,
                "-p",
                head,
                "-p",
                base_id,
                "-m",
                &message,
            ],
        ]
        .concat(),
    )
    .map(Merged::Commit)
}

/// The checks of the worktree, reading only: the run's git folder and the worktree's canonical
/// path.
fn checked(places: &Places, j: &Job) -> std::result::Result<(PathBuf, PathBuf), String> {
    let path = j
        .worktree
        .as_deref()
        .ok_or_else(|| format!("task {} has no code worktree", j.task))?;
    let real = std::fs::canonicalize(path).map_err(|e| format!("worktree {path}: {e}"))?;
    let under =
        std::fs::canonicalize(&places.workers).is_ok_and(|t| real.starts_with(&t) && real != t);
    if !under {
        return Err(format!(
            "{path} is not under the workers folder {}",
            places.workers.display()
        ));
    }
    let gitdir = run_repo::dir(&places.settings, &j.task);
    if !run_repo::is_run(&gitdir, &real) {
        return Err(format!(
            "{path} has no repository of its own at {} (made before Issue 241)",
            gitdir.display()
        ));
    }
    let on = run_repo::read(&gitdir, &real, &["symbolic-ref", "--short", "-q", "HEAD"])
        .unwrap_or_default();
    if on != j.branch {
        return Err(format!(
            "worktree {path} is on {}, not on {}",
            if on.is_empty() { "no branch" } else { &on },
            j.branch
        ));
    }
    if !run_repo::status(&gitdir, &real, false)?.is_empty() {
        return Err(format!(
            "worktree {path} has uncommitted changes to tracked files"
        ));
    }
    for half in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-merge",
        "rebase-apply",
        "sequencer",
    ] {
        if gitdir.join(half).symlink_metadata().is_ok() {
            return Err(format!(
                "worktree {path} is in the middle of an operation ({half})"
            ));
        }
    }
    Ok((gitdir, real))
}

impl Push {
    pub fn new(places: Places) -> Push {
        let (tx, rx) = channel();
        let (opened_tx, opened_rx) = channel();
        Push {
            places,
            refreshed: Ok(()),
            running: HashSet::new(),
            busy: HashSet::new(),
            projects: HashSet::new(),
            tx,
            rx,
            unsent: HashMap::new(),
            opening: HashSet::new(),
            opened_tx,
            opened_rx,
        }
    }

    /// Issue 2010: keep how the last write of the known private strings went
    /// (`hooks::private_repos`).
    pub fn private_strings_refreshed(&mut self, done: std::result::Result<(), String>) {
        self.refreshed = done;
    }

    /// Issue 2010: the known private strings a job of `project` reads when it starts, from
    /// makibad's hooks folder, its own repository's name left out (Issue 2051); why they cannot
    /// be read, when the file does not hold what it should or is not the list.
    fn private_strings(
        &self,
        w: &StateWriter,
        project: &str,
    ) -> std::result::Result<Vec<Known>, String> {
        self.refreshed.clone()?;
        let list = private_strings::read(&self.places.settings.with_file_name("git-hooks"))?;
        Ok(private_repos::without_own(list, w.conn(), project))
    }

    /// Issue 1575: write what the attempts' threads found, then start a thread for every attempt
    /// without an end, one job per project's repository as for the pushes.
    fn open_pass(&mut self, w: &StateWriter) -> Result<()> {
        while let Ok((a, opened)) = self.opened_rx.try_recv() {
            match finish_open(w, &a, &opened) {
                Ok(()) => {
                    self.opening.remove(&a.id);
                    self.projects.remove(&a.project);
                }
                Err(e) => {
                    eprintln!(
                        "makibad: pull request of {}: cannot record its result: {e}",
                        a.task
                    );
                    let _ = self.opened_tx.send((a, opened));
                    break;
                }
            }
        }
        for a in attempts(w.conn())? {
            if self.opening.contains(&a.id) || self.projects.contains(&a.project) {
                continue;
            }
            let projects = super::door::active_projects(w)?;
            self.opening.insert(a.id);
            self.projects.insert(a.project.clone());
            let text = self.unsent.remove(&a.id);
            let tx = self.opened_tx.clone();
            std::thread::spawn(move || {
                let opened = open(&a, text, &projects);
                let _ = tx.send((a, opened));
            });
        }
        Ok(())
    }

    /// Write what the threads found, then start a thread for every `accepted` push without one.
    pub fn pass(&mut self, w: &StateWriter) -> Result<()> {
        while let Ok((j, outcome)) = self.rx.try_recv() {
            match finish(w, &j, &outcome) {
                Ok(attempt) => {
                    self.unsent
                        .extend(attempt.and_then(|(id, text)| Some((id, text?))));
                    self.running.remove(&j.command);
                    if let Some(wt) = &j.worktree {
                        self.busy.remove(wt);
                    }
                    self.projects.remove(&j.project);
                }
                Err(e) => {
                    eprintln!(
                        "makibad: {} of {}: cannot record its result: {e}",
                        j.verb, j.task
                    );
                    // Tried again on the next tick.
                    let _ = self.tx.send((j, outcome));
                    break;
                }
            }
        }
        // Before the pushes: an attempt waiting for its project goes first.
        self.open_pass(w)?;
        let jobs: Vec<Job> = {
            let mut st = w.conn().prepare(
                "SELECT c.id, c.verb, r.task_id, COALESCE(r.branch, 'makiba/' || r.task_id),
                        COALESCE(p.slug, ''),
                        (SELECT worktree FROM run_launch WHERE run_id = r.id AND kind = 'code'
                         ORDER BY id DESC LIMIT 1),
                        CASE c.verb WHEN 'update' THEN
                          COALESCE(json_extract(c.args_json, '$.base'), '') END,
                        CASE c.verb WHEN 'push' THEN COALESCE(json_extract(c.args_json, '$.head'),
                          CASE WHEN c.actor = 'makibad'
                                 AND json_type(c.args_json, '$.reported') = 'text'
                               THEN json_extract(c.args_json, '$.reported') END) END,
                        COALESCE(p.default_branch, 'main'),
                        CASE c.verb WHEN 'update' THEN json_extract(c.args_json, '$.readiness') END,
                        json_extract(c.args_json, '$.repo'), json_extract(c.args_json, '$.pr'),
                        json_extract(c.args_json, '$.head'),
                        CASE WHEN c.verb = 'push' AND c.actor = 'makibad'
                               AND json_type(c.args_json, '$.reported') = 'text'
                             THEN CASE json_type(c.args_json, '$.report')
                                  WHEN 'integer' THEN json_extract(c.args_json, '$.report')
                                  ELSE 0 END END,
                        c.verb = 'push' AND c.actor = 'makibad'
                          AND json_type(c.args_json, '$.reported') = 'text'
                          AND json_type(c.args_json, '$.fix') = 'true',
                        json_extract(c.args_json, '$.last')
                 FROM commands c JOIN runs r ON r.task_id = json_extract(c.args_json, '$.task')
                 LEFT JOIN projects p ON p.id = r.project_id
                 WHERE c.verb IN ('push', 'update') AND c.status = 'accepted' ORDER BY c.id",
            )?;
            st.query_map([], |r| {
                Ok(Job {
                    command: r.get(0)?,
                    verb: r.get(1)?,
                    task: r.get(2)?,
                    branch: r.get(3)?,
                    project: r.get(4)?,
                    worktree: r.get(5)?,
                    base: r.get(6)?,
                    head: r.get(7)?,
                    // The rest of what the check before CI needs is read when the job starts.
                    before: Before {
                        default_branch: r.get(8)?,
                        reported: r.get(13)?,
                        fix: r.get::<_, Option<bool>>(14)?.unwrap_or(false),
                        last: r.get(15)?,
                        ..Default::default()
                    },
                    readiness: match (
                        r.get::<_, Option<i64>>(9)?,
                        r.get::<_, Option<String>>(10)?,
                        r.get::<_, Option<i64>>(11)?,
                        r.get::<_, Option<String>>(12)?,
                    ) {
                        (Some(_), Some(repo), Some(pr), Some(head)) => {
                            Some(Readiness { repo, pr, head })
                        }
                        _ => None,
                    },
                })
            })?
            .collect::<std::result::Result<_, _>>()?
        };
        for mut j in jobs {
            if self.running.contains(&j.command)
                || j.worktree.as_ref().is_some_and(|wt| self.busy.contains(wt))
                || self.projects.contains(&j.project)
            {
                continue;
            }
            // Issue 1845: a command that waits starts again once no holder stands.
            if serial::command_waits(w.conn(), j.command)? {
                if closed(w.conn(), &j.task)? {
                    end_closed_wait(w, &j)?;
                    continue;
                }
                if serial::holder(w.conn(), &j.task)?.is_some() {
                    continue;
                }
                append_wait(w, &j, "push_resumes", None)?;
            }
            let default_branch = std::mem::take(&mut j.before.default_branch);
            let (reported, fix) = (j.before.reported, j.before.fix);
            let last = j.before.last.take();
            j.before = Before::read(w, &j.task, default_branch)?;
            j.before.reported = reported;
            j.before.last = last;
            // Issue 1780: a fix is judged again as the job starts: a question for the person or a
            // review round recorded since the report counts, and a fix goes only to a pull
            // request still read open.
            j.before.fix = fix;
            if fix {
                j.before.fix_judged = Some(match &j.before.open {
                    None => Err(
                        "the run's pull request is no longer read open, so there is nothing to \
                         push it as a fix of"
                            .to_string(),
                    ),
                    Some(_) => fix_refusal(w.conn(), &j.task)?,
                });
            } else if reported.is_some() {
                // Issue 1640: a first head that is not the test commit alone is judged as a fix
                // is, and a hold of the task stops it.
                j.before.fix_judged = Some(first_refusal(w.conn(), &j.task)?);
                // Issue 2266: and a hold stops the test commit alone too.
                j.before.held = super::auto_merge::kept_hold(w.conn(), &j.task)?;
            }
            j.before.private = Some(self.private_strings(w, &j.project));
            self.running.insert(j.command);
            if let Some(wt) = &j.worktree {
                self.busy.insert(wt.clone());
            }
            self.projects.insert(j.project.clone());
            let (places, tx) = (self.places.clone(), self.tx.clone());
            // ponytail: no time limit on a push; a hung remote leaves the command `accepted`
            // until makibad restarts. Add a timeout if hosts show it.
            std::thread::spawn(move || {
                let mut j = j;
                j.before.local = Some(places.clone());
                // Issue 2266: a test holds the job at `push_sending`.
                if let Some(state) = places.state_db.parent() {
                    super::crash::arm(state);
                }
                let outcome = work(&places, &j);
                *j.before.stale.borrow_mut() =
                    stale_gate_heads(&places.repos.join(&j.project), &j, &outcome);
                let _ = tx.send((j, outcome));
            });
        }
        Ok(())
    }
}

/// What the secretary asks of the worker after an `update`: the fast-forward of `branch`, ended by
/// a one-line report, so the turn raises no `done_no_report` (Issue 386).
pub fn sync_request(branch: &str) -> String {
    format!(
        "tell the worker to run git fetch origin and git merge --ff-only origin/{branch}, then \
         report done in one line (\"fast-forwarded to <head>, nothing committed\"); if the \
         worker has committed since, the fast-forward fails: it then runs git merge \
         origin/{branch} and reports done again. {AFTER_REPORT}"
    )
}

/// Issue 1780: what the secretary does with a worker's done report after makibad's update: makibad
/// pushes a reviewed head itself and the report says so.
const AFTER_REPORT: &str = "When its report says makibad pushes the head itself, do not push it; \
                            push any other done report as before.";

/// Issue 1780: the update notice's word on the worker, when makibad told it.
fn told_worker() -> String {
    format!(
        "makibad told the worker to bring it in: do not send it that. A worker that has \
         committed since reports done again. {AFTER_REPORT}"
    )
}

/// For an update makibad started on its queue readiness judgement (Issue 475): `head` recorded as
/// the `pr` verb records a `pushed`, in the caller's transaction, so the new head is watched with
/// no step of the secretary. The sentence for the notice; `None` for any other update.
fn record_head(w: &StateWriter, j: &Job, head: &str, base_merge: bool) -> Result<Option<String>> {
    let Some(r) = &j.readiness else {
        return Ok(None);
    };
    // Only while the run's current pull request is still the one judged, at the head judged: a
    // head or a pull request recorded while the update ran is never overwritten by its result.
    let current: Option<(Option<String>, Option<i64>)> = w
        .conn()
        .query_row(
            &format!(
                "SELECT {}, {} FROM runs r WHERE r.task_id = ?1",
                super::belt::current_pr_sql("r", "repo"),
                super::belt::current_pr_sql("r", "pr")
            ),
            [&j.task],
            |q| q.try_into(),
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            e => Err(e),
        })?;
    let same_pr = matches!(&current, Some((Some(cr), Some(cp)))
        if cr.eq_ignore_ascii_case(&r.repo) && *cp == r.pr);
    let same_head = super::prwatch::newest_head(w.conn(), &j.task)?
        .is_some_and(|h| h.eq_ignore_ascii_case(&r.head));
    if !(same_pr && same_head) {
        return Ok(Some(format!(
            "makibad did not record it: {} no longer has {}#{} at {}, the head it judged, as its \
             newest record; record it with pr pushed if it is still wanted.",
            j.task, r.repo, r.pr, r.head
        )));
    }
    let args = json!({"state": "pushed", "repo": r.repo, "pr": r.pr, "head": head,
                      "task": j.task});
    Ok(Some(match super::door::pr(w, &args, base_merge) {
        Ok(_) => format!(
            "makibad recorded it for {}#{} (pr pushed) and watches its CI; you need not record it.",
            r.repo, r.pr
        ),
        Err(e) => not_recorded(e)?,
    }))
}

/// Whether the readiness update's pull request is recorded at `new`.
fn readiness_recorded(w: &StateWriter, j: &Job, new: &str) -> Result<bool> {
    Ok(match &j.readiness {
        Some(r) => super::door::newest_head(w, &r.repo, r.pr)?.as_deref() == Some(new),
        None => false,
    })
}

/// Issue 1809: for an update the secretary called (no readiness judged), `new` recorded as the
/// `pr` verb records a `pushed` when the run follows an open pull request and its newest recorded
/// head is `old`, the head the update started from. `None` otherwise: the notice asks for it.
fn record_followed(
    w: &StateWriter,
    j: &Job,
    old: &str,
    new: &str,
    base_merge: bool,
) -> Result<Option<String>> {
    if j.readiness.is_some() {
        return Ok(None);
    }
    let Some((repo, pr)) = open_pr(w.conn(), &j.task)? else {
        return Ok(None);
    };
    let at_old = super::prwatch::newest_head(w.conn(), &j.task)?
        .is_some_and(|h| h.eq_ignore_ascii_case(old));
    if !at_old {
        return Ok(None);
    }
    let args = json!({"state": "pushed", "repo": repo, "pr": pr, "head": new, "task": j.task});
    Ok(Some(match super::door::pr(w, &args, base_merge) {
        Ok(_) => format!(
            "makibad recorded it for {repo}#{pr} (pr pushed) and watches its CI; you need not \
             record it."
        ),
        Err(e) => not_recorded(e)?,
    }))
}

/// Issue 1642, in the transaction of an update's end: tell the worker of `task` in the
/// secretary's place, as its message would (a run in review is at work again), when the run is
/// open, not parked (any message unparks a run) and not held after auto mode refused its step
/// (`auto_refused::HELD`, true before the run is parked too): giving such a run work stays the
/// secretary's. Whether it was told. makibad never writes the run's repository (Issue 241), so
/// the worker brings the head in itself.
pub(super) fn tell_worker(w: &StateWriter, task: &str, what: &str) -> Result<bool> {
    let open = worker_open(w, task)?;
    if open {
        let agent = crate::spec::worker_agent_id(task);
        let body = format!("{what} makibad tells you this in the secretary's place.");
        super::door::notice(w, &agent, task, &body)?;
        super::door::sent_back(w, &agent)?;
    }
    Ok(open)
}

/// Whether `tell_worker` would tell the worker of `task` now: its run is open, not parked and
/// not held after auto mode refused its step.
pub(super) fn worker_open(w: &StateWriter, task: &str) -> Result<bool> {
    let open: bool = w.conn().query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM runs r WHERE r.task_id = ?1
                            AND r.status IN ('queued', 'in_use', 'review', 'suspended')
                            AND NOT {})",
            super::auto_refused::HELD
        ),
        [task],
        |r| r.get(0),
    )?;
    Ok(open)
}

/// What a notice says when `door::pr` refused makibad's own record. A failed write is an error:
/// the whole transaction is rolled back and tried again on the next tick.
fn not_recorded(e: crate::spec::DoorError) -> Result<String> {
    if e.kind == crate::spec::ErrorKind::Internal {
        return Err(crate::db::Error::Sqlite(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
            Some(e.message),
        )));
    }
    Ok(could_not(&e.message))
}

fn could_not(why: &str) -> String {
    format!("makibad could not record it ({why}): record it with pr pushed and this head.")
}

/// Issue 1558, in the transaction of a push's end: `head` recorded as the `pr` verb records a
/// `pushed`, after the check made in the job's thread. `None`: it is recorded and the secretary
/// has nothing to do. Otherwise what to add to the push's notice: empty when the pull request is
/// closed or merged by now, which neither the record's id nor `door::pr` would show.
fn record_pushed(
    w: &StateWriter,
    j: &Job,
    head: &str,
    check: &std::result::Result<bool, String>,
) -> Result<Option<String>> {
    let Some(open) = &j.before.open else {
        return Ok(Some(String::new()));
    };
    let Some((repo, pr)) = open_pr(w.conn(), &j.task)? else {
        return Ok(Some(String::new()));
    };
    let same_pr = repo.eq_ignore_ascii_case(&open.repo) && pr == open.pr;
    if same_pr && super::door::newest_head(w, &repo, pr)?.as_deref() == Some(head) {
        return Ok(None);
    }
    let base_merge = match check {
        Ok(base_merge) => *base_merge,
        Err(why) => return Ok(Some(could_not(why))),
    };
    if !same_pr || super::door::newest_watch(w, &open.repo, open.pr)? != open.record {
        return Ok(Some(could_not(
            "a pull request of the task was recorded again while the head was checked",
        )));
    }
    let args = json!({"state": "pushed", "repo": open.repo, "pr": open.pr, "head": head,
                      "task": j.task});
    match super::door::pr(w, &args, base_merge) {
        Ok(_) => Ok(None),
        Err(e) => not_recorded(e).map(Some),
    }
}

/// Issue 1845: a `push_waits` (with the head not sent) or a `push_resumes` of the command.
fn append_wait(w: &StateWriter, j: &Job, kind: &str, head: Option<&str>) -> Result<()> {
    let mut payload = json!({"task_id": j.task, "command": j.command});
    if let Some(head) = head {
        payload["head"] = json!(head);
    }
    write_event(w, kind, "makibad", Some(&j.task), &payload)?;
    Ok(())
}

/// Issue 1845: a command that waits for a run closed meanwhile pushes nothing.
fn end_closed_wait(w: &StateWriter, j: &Job) -> Result<()> {
    w.transaction(|w| {
        w.conn().execute(
            &format!(
                "UPDATE commands SET status = 'rejected', finished_at = {NOW}
                 WHERE id = ?1 AND status = 'accepted'"
            ),
            [j.command],
        )?;
        append_wait(w, j, "push_resumes", None)
    })
}

/// Issue 2479, in the transaction of a push's end under `limits` whose test commit `head` was
/// judged locally and not sent: the record (`push_gate::record_judged`, once per test commit) and,
/// the first time, the worker's notice: go on to the fix when `proved`, else wait for the person,
/// who is asked in an entry of its own. Only a run at work, in review, queued or suspended and not
/// held is told (`worker_open`); a parked run is not woken. The secretary's notice, and whether it
/// waits for another message (it asks nothing of the secretary).
fn judged_locally(
    w: &StateWriter,
    j: &Job,
    head: &str,
    base: &str,
    evidence: &Evidence,
    proved: bool,
) -> Result<(String, bool)> {
    let task = &j.task;
    let found = evidence.json();
    let recorded = super::push_gate::record_judged(
        w,
        &super::push_gate::Judged {
            task,
            branch: &j.branch,
            test_commit: head,
            base,
            evidence: found.clone(),
            proved,
        },
    )?;
    let Some(pending) = recorded else {
        return Ok((
            format!(
                "makibad did not push the test commit {head} of {task}: under repository_mode \
                 limits a test commit goes to origin only with its fix, and this one was judged \
                 locally before. Nothing new is recorded; nothing is asked of you."
            ),
            true,
        ));
    };
    let short = &head[..head.len().min(7)];
    let words = super::push_gate::evidence_words(&found);
    // A parked or held run is not told: the secretary's notice says so.
    let open = worker_open(w, task)?;
    let agent = crate::spec::worker_agent_id(task);
    match pending {
        None => {
            let first = format!(
                "makibad did not push your test commit {short}: under repository_mode limits a \
                 test commit goes to origin only with its fix. The local acceptance judgement \
                 shows the declared tests fail there ({words})."
            );
            // Issue 2411: a wait recorded for the run stands; the notice says so and does not
            // say go on.
            let next = match super::auto_merge::standing_wait(w.conn(), task)? {
                Some(wait) => wait,
                None => "Go on: commit the change and report as your rules say; the head is put \
                         to the person before it is pushed."
                    .to_string(),
            };
            if open {
                let body =
                    format!("{first} {next} makibad tells you this in the secretary's place.");
                super::door::notice(w, &agent, task, &body)?;
                super::door::sent_back(w, &agent)?;
            }
            Ok((
                format!(
                    "makibad did not push the test commit {head} of {task}: under repository_mode \
                     limits a test commit goes to origin only with its fix, and the local \
                     acceptance judgement shows its declared tests fail there ({words}). {}",
                    if open {
                        "The worker is told to go on to the fix; nothing is asked of you."
                    } else {
                        "The worker could not be told now (its run is parked, closed or held): \
                         tell it to go on to the fix when it can."
                    }
                ),
                open,
            ))
        }
        Some(id) => {
            if open {
                let body = format!(
                    "makibad did not push your test commit {short}: under repository_mode limits \
                     a test commit goes to origin only with its fix, and the local acceptance \
                     judgement could not show that the declared tests fail there ({words}). \
                     Wait: the person is asked whether to go on without the proof; the secretary \
                     tells you the answer. makibad tells you this in the secretary's place."
                );
                super::door::notice(w, &agent, task, &body)?;
            }
            Ok((
                format!(
                    "makibad did not push the test commit {head} of {task}: under repository_mode \
                     limits a test commit goes to origin only with its fix, and the local \
                     acceptance judgement could not prove it ({words}). The person is asked in \
                     pending entry {id} whether the task goes on without the test-first proof; \
                     tell the worker the answer."
                ),
                false,
            ))
        }
    }
}

/// An attempt's id and the text to send; none where the pull request is there already.
type Made = (i64, Option<(String, String)>);

/// The command `done` with `branch_pushed`, or `failed`, and the notice to the secretary, together;
/// or, in the notice's place (Issue 1575), the attempt to open the pull request, whose id and text
/// are returned to be sent.
fn finish(w: &StateWriter, j: &Job, outcome: &Outcome) -> Result<Option<Made>> {
    let mut made = None;
    // Issue 1845: it stays `accepted`. Issue 1990: the secretary is told once, with the reason,
    // because the call answered `accepted` and nothing else would say where the push is.
    if let Ok(Done::Waits { head }) = outcome {
        w.transaction(|w| {
            let told: bool = w.conn().query_row(
                "SELECT EXISTS (SELECT 1 FROM events e
                   WHERE e.kind = 'push_waits'
                     AND e.run_id = (SELECT id FROM runs WHERE task_id = ?1)
                     AND CASE WHEN json_valid(e.payload_json)
                              THEN json_extract(e.payload_json, '$.command') END = ?2)",
                rusqlite::params![j.task, j.command],
                |r| r.get(0),
            )?;
            append_wait(w, j, "push_waits", Some(head))?;
            if told {
                return Ok(());
            }
            let holder = serial::holder(w.conn(), &j.task)?;
            let behind = match &holder {
                Some(h) => match open_pr(w.conn(), h)? {
                    Some((_, pr)) => format!("{h} (its pull request #{pr})"),
                    None => format!("{h} (its pull request is not recorded yet)"),
                },
                None => "another task".to_string(),
            };
            let body = format!(
                "The {} of {} was not done yet: its head {head} changes skills/ or roles/, and \
                 {behind} has such a change at origin that has not landed, so makibad holds \
                 this push. It stays accepted and goes by itself once that one lands or closes, \
                 and you are told then. Do not call {} again.",
                j.verb, j.task, j.verb
            );
            super::door::notice(w, AGENT_SECRETARY, &j.task, &body)?;
            Ok(())
        })?;
        return Ok(None);
    }
    w.transaction(|w| {
        let (status, kind) = match outcome {
            Err(_) | Ok(Done::Conflict { .. } | Done::ContentRefused { .. }) => {
                ("failed", Some("conflict"))
            }
            Ok(Done::AcceptanceRefused { .. }) => ("failed", None),
            Ok(Done::NotPushed { .. } | Done::AwaitsPerson { .. }) => ("rejected", None),
            Ok(_) => ("done", None),
        };
        let n = w.conn().execute(
            &format!(
                "UPDATE commands SET status = ?1, error_kind = ?2, finished_at = {NOW}
                 WHERE id = ?3 AND status = 'accepted'"
            ),
            rusqlite::params![status, kind, j.command],
        )?;
        if n == 0 {
            return Ok(());
        }
        // Issue 2402: a gate entry of a head the job's tried head supersedes is withdrawn, also
        // when that head was refused before the gate (`stale_gate_heads`; `push_gate::wait`
        // withdraws the others when the tried head waits itself).
        super::push_gate::withdraw_heads(w, &j.task, &j.before.stale.borrow())?;
        // Issue 2246: a refusal for protected paths changed after the test commit (Issue 1436) is
        // recorded, so the merge order of the pull request that change goes to first leaves this
        // branch's out.
        if let (Err(_), Some((head, m, paths))) = (outcome, &*j.before.refused_first.borrow()) {
            write_event(
                w,
                "check_change_first",
                "makibad",
                Some(&j.task),
                &json!({"task_id": j.task, "head": head, "test_commit": m, "paths": paths}),
            )?;
        }
        // Issue 2001: its own notice, before any branch below that returns early (makibad opening
        // or recording the pull request), so a push whose declared tests could not be judged is
        // always told. It asks nothing.
        if let (Some(why), Ok(Done::Pushed { head, .. } | Done::Updated { new: head, .. })) =
            (&*j.before.unjudged.borrow(), outcome)
        {
            let body = format!(
                "makibad could not judge the declared tests of {} before it pushed {head}: {why}. \
                 CI judges them; nothing is asked of you.",
                j.task
            );
            let message = super::door::notice(w, AGENT_SECRETARY, &j.task, &body)?;
            super::delivery::hold(w, message)?;
        }
        let base = j.base.as_deref().unwrap_or_default();
        // Issue 1845: what holds the others back is read from the record of what is at origin.
        // Its own kind: `branch_updated` says the branch moved, which a wait's release reads
        // (`prwatch::wait_released`).
        if let Ok(Done::Current { head, shared, .. }) = outcome
            && *shared != serial::recorded_shared(w.conn(), &j.task)?
        {
            write_event(
                w,
                "branch_found",
                "makibad",
                Some(&j.task),
                &json!({
                    "task_id": j.task, "branch": j.branch, "base": base,
                    "head": head, "shared": shared,
                }),
            )?;
        }
        // Issue 1642: the notice asks nothing of the secretary, so it waits for another message.
        let mut held = false;
        // Issue 1800: a push's notice asks for a `pr` record unless it is held.
        let mut asks_pr = false;
        let body = match outcome {
            Ok(Done::Pushed {
                head,
                test_commit,
                check,
                branch_pr,
                shared,
            }) => {
                write_event(
                    w,
                    "branch_pushed",
                    "makibad",
                    Some(&j.task),
                    &json!({"task_id": j.task, "branch": j.branch, "head": head,
                            "test_commit": test_commit, "shared": shared}),
                )?;
                let plain = format!(
                    "The branch {} of {} is pushed to origin at {head}. Record it with pr \
                     (opened or pushed) and this head.",
                    j.branch, j.task
                );
                let told = match check {
                    // Issue 1575: a branch that never had a pull request.
                    None => match branch_pr {
                        None => plain,
                        Some(BranchPr::There { url, state }) => format!(
                            "{plain} A pull request of this branch is there already: {url} \
                             ({state})."
                        ),
                        Some(BranchPr::Free { repo, commits })
                        | Some(BranchPr::Open { repo, commits }) => {
                            let exists = matches!(branch_pr, Some(BranchPr::Open { .. }));
                            // Issue 1790: for one that is there, nothing is sent, only read.
                            made = attempt(w, j, head, repo, commits)?
                                .map(|(id, text)| (id, if exists { None } else { Some(text) }));
                            match made {
                                // Issue 1768: a push no one asked for is told, asking nothing.
                                // Issue 1640: a reviewed head that is not the test commit.
                                Some(_) if j.before.reported.is_some() && !*test_commit => {
                                    held = true;
                                    format!(
                                        "makibad pushed the head {head} of {} on its done report \
                                         (its diff review passed with no blocker and no major) \
                                         and opens and records its pull request itself; nothing \
                                         is asked of you.",
                                        j.task
                                    )
                                }
                                Some(_) if j.before.reported.is_some() => {
                                    held = true;
                                    format!(
                                        "makibad pushed the test commit {head} of {} on its done \
                                         report (no push was asked) and opens and records its \
                                         pull request itself; nothing is asked of you.",
                                        j.task
                                    )
                                }
                                // makibad opens it, so the secretary is not woken.
                                Some(_) => return Ok(()),
                                None => plain,
                            }
                        }
                    },
                    // Issue 1558: recorded, so the secretary is not woken.
                    Some(check) => match record_pushed(w, j, head, check)? {
                        // Issue 1780: a push no one asked for is told, asking nothing.
                        None if j.before.fix => {
                            held = true;
                            let on = j
                                .before
                                .open
                                .as_ref()
                                .map(|o| format!("{}#{}", o.repo, o.pr))
                                .unwrap_or_default();
                            format!(
                                "makibad pushed the head {head} of {} on its done report (its \
                                 diff review passed with no blocker and no major) and recorded it \
                                 on {on}; nothing is asked of you.",
                                j.task
                            )
                        }
                        None => return Ok(()),
                        Some(more) if more.is_empty() => plain,
                        Some(more) => format!("{plain} {more}"),
                    },
                };
                asks_pr = !held;
                told
            }
            Ok(Done::Updated {
                old,
                new,
                base_merge,
                shared,
            }) => {
                write_event(
                    w,
                    "branch_updated",
                    "makibad",
                    Some(&j.task),
                    &json!({
                        "task_id": j.task, "branch": j.branch, "base": base,
                        "old": old, "new": new, "shared": shared,
                    }),
                )?;
                let (record, recorded) = match record_head(w, j, new, *base_merge)? {
                    Some(said) => (said, readiness_recorded(w, j, new)?),
                    // Issue 1809: the secretary's update, no readiness judged.
                    None => match record_followed(w, j, old, new, *base_merge)? {
                        Some(said) => {
                            let at_new = super::prwatch::newest_head(w.conn(), &j.task)?
                                .is_some_and(|h| h.eq_ignore_ascii_case(new));
                            (said, at_new)
                        }
                        None => ("Record it with pr pushed and this head.".to_string(), false),
                    },
                };
                let told = tell_worker(
                    w,
                    &j.task,
                    &format!(
                        "origin/{branch} is updated to {new} with origin/{base}: run git fetch \
                         origin, then git merge --ff-only origin/{branch}, and report done in one \
                         line (\"fast-forwarded to {new}, nothing committed\"). If you have \
                         committed since, the fast-forward fails: then run git merge \
                         origin/{branch} (a merge, never a rebase) and report done again.",
                        branch = j.branch
                    ),
                )?;
                held = told && recorded;
                // Not recorded: the notice asks for `pr pushed` with this head.
                asks_pr = !recorded;
                let worker = if told {
                    told_worker()
                } else {
                    sync_request(&j.branch)
                };
                format!(
                    "The branch {} of {} holds origin/{base} and is pushed to origin at {new} \
                     (was {old}). {record} The worker's tree is not changed: {worker}",
                    j.branch, j.task
                )
            }
            Ok(Done::Current {
                head, base_merge, ..
            }) if j
                .readiness
                .as_ref()
                .is_some_and(|r| !r.head.eq_ignore_ascii_case(head)) =>
            {
                let record = record_head(w, j, head, *base_merge)?.unwrap_or_default();
                // Asks for `pr pushed` unless makibad recorded this head itself.
                asks_pr = !match &j.readiness {
                    Some(r) => {
                        super::door::newest_head(w, &r.repo, r.pr)?.as_deref()
                            == Some(head.as_str())
                    }
                    None => false,
                };
                format!(
                    "The branch {} of {} already holds origin/{base}; nothing was merged. origin \
                     has it at {head}. {record} If the worker's tree is behind it, {}",
                    j.branch,
                    j.task,
                    sync_request(&j.branch)
                )
            }
            Ok(Done::Current { head, .. }) => format!(
                "The branch {} of {} already holds origin/{base}; nothing was merged. origin has \
                 it at {head}; record it with pr pushed and this head if it is not recorded yet. \
                 If the worker's tree is behind it, {}",
                j.branch,
                j.task,
                sync_request(&j.branch)
            ),
            Ok(Done::Conflict { files }) => {
                let why = format!(
                    "the merge of origin/{base} conflicts in {files}; nothing was merged or pushed"
                );
                eprintln!("makibad: {} of {}: {why}", j.verb, j.task);
                let told = tell_worker(
                    w,
                    &j.task,
                    &format!(
                        "origin/{base} was not merged into {branch}: the merge conflicts in \
                         {files}; nothing was merged or pushed. Run git fetch origin, then git \
                         merge origin/{branch}, then git merge origin/{base} (merge commits, \
                         never a rebase), resolve the conflict, commit, and report done as your \
                         rules say.",
                        branch = j.branch
                    ),
                )?;
                // The secretary that called `update` waits for its end; one makibad started
                // asks nothing until the worker's report.
                held = told && j.readiness.is_some();
                let next = if told {
                    format!(
                        "makibad told the worker to merge it and resolve: do not send it that. \
                         The worker reports done when it has. {AFTER_REPORT}"
                    )
                } else {
                    "Call update again once the cause is dealt with (a conflict or uncommitted \
                     work goes to the worker with send)."
                        .to_string()
                };
                format!(
                    "The {} of {} was not done: {why}. Nothing was forced. {next}",
                    j.verb, j.task
                )
            }
            Ok(Done::NotPushed { head, why }) => {
                w.conn().execute(
                    "UPDATE commands SET result_json = json_set(COALESCE(result_json, '{}'),
                       '$.skipped', ?2) WHERE id = ?1",
                    rusqlite::params![j.command, why],
                )?;
                format!(
                    "makibad did not push the head {head} that {} reported done: {why}. Nothing \
                     was pushed; push it as before when it should go.",
                    j.task
                )
            }
            // Issue 2402: the person is asked, in an entry of its own; the notice asks nothing.
            Ok(Done::AwaitsPerson {
                head,
                base,
                commits,
                evidence,
            }) => {
                let repo = j
                    .before
                    .origin_url
                    .as_deref()
                    .and_then(super::owner_repo_from_url);
                let id = super::push_gate::wait(
                    w,
                    &super::push_gate::Waiting {
                        task: &j.task,
                        branch: &j.branch,
                        command: j.command,
                        head,
                        base,
                        repo: repo.as_deref(),
                        commits,
                        evidence: evidence.json(),
                    },
                )?;
                held = true;
                format!(
                    "makibad did not push {head} of {}: the project's repository_mode is limits, \
                     so it waits for the person's yes to that exact head in pending entry {id}. \
                     Nothing was pushed; the yes queues the {} again, and nothing is asked of you.",
                    j.task, j.verb
                )
            }
            // Issue 2479: the test commit alone was judged locally and not sent.
            Ok(Done::JudgedLocally {
                head,
                base,
                evidence,
                proved,
            }) => {
                let (body, quiet) = judged_locally(w, j, head, base, evidence, *proved)?;
                held = quiet;
                body
            }
            // Issue 2001: the worker is told the checker's lines; the secretary's notice asks
            // nothing unless the worker cannot be told now.
            Ok(Done::AcceptanceRefused { head, side, lines }) => {
                let told = tell_worker(w, &j.task, &refused_for_worker(head, side, lines))?;
                held = told;
                let first = lines
                    .iter()
                    .find(|l| {
                        l.starts_with("acceptance-check: ")
                            && !l.ends_with(" passes at head")
                            && !l.contains(" declares: ")
                            && !l.ends_with("(expected)")
                            && !l.starts_with("acceptance-check: approvable ")
                            && *l != "acceptance-check: not approvable"
                    })
                    .or_else(|| lines.first())
                    .cloned()
                    .unwrap_or_default();
                let next = if told {
                    "The worker is told the checker's lines; nothing is asked of you.".to_string()
                } else {
                    format!(
                        "The worker could not be told now (its run is parked, closed or held): \
                         give it these lines of the checker when it can:\n{}",
                        lines.join("\n")
                    )
                };
                format!(
                    "makibad did not push {head} of {}: the acceptance check's judgement of its \
                     {side} side fails ({first}). Nothing was pushed. {next}",
                    j.task
                )
            }
            // Issue 2185: what was refused is recorded as judged, for the secretary's admit; the
            // worker is told, as for an acceptance refusal.
            Ok(Done::ContentRefused {
                head,
                base,
                why,
                files,
            }) => {
                write_event(
                    w,
                    "push_content_refused",
                    "makibad",
                    Some(&j.task),
                    &json!({
                        "task_id": j.task, "command_id": j.command, "head": head, "base": base,
                        "files": files,
                    }),
                )?;
                let told =
                    tell_worker(w, &j.task, &format!("makibad did not push {head}: {why}."))?;
                let next = if told {
                    format!(
                        "The worker is told. If it says the files are meant to be kept (an image, \
                         a build output), put them to the person with admit (task {}); the \
                         person's yes lets exactly these bytes through.",
                        j.task
                    )
                } else {
                    "The worker could not be told now (its run is parked, closed or held): give \
                     it this refusal when it can."
                        .to_string()
                };
                format!(
                    "The {} of {} was not done: {why}. {} files were refused at {head}. {next}",
                    j.verb,
                    j.task,
                    files.len()
                )
            }
            // Returned above: a waiting command has not ended.
            Ok(Done::Waits { .. }) => return Ok(()),
            Err(why) => {
                eprintln!("makibad: {} of {}: {why}", j.verb, j.task);
                format!(
                    "The {} of {} was not done: {why}. Nothing was forced. Call {} again once \
                     the cause is dealt with (a conflict or uncommitted work goes to the worker \
                     with send).",
                    j.verb, j.task, j.verb
                )
            }
        };
        let message = if asks_pr {
            super::door::notice_asking(w, AGENT_SECRETARY, &j.task, &body, "record_pr", "pr")?
        } else {
            super::door::notice(w, AGENT_SECRETARY, &j.task, &body)?
        };
        if held {
            super::delivery::hold(w, message)?;
        }
        Ok(())
    })?;
    Ok(made)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::writer::RunUpsert;

    /// Issue 2533: the words a withheld run is told in are the checker's own.
    #[test]
    fn the_words_of_a_withheld_run_are_in_the_checker() {
        let code: String = gate::CHECKER
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n");
        for w in SAID_OF_PATH.iter().chain(&SAID_OF_ENVIRONMENT) {
            // The checker names the side in a variable where one line serves both.
            let by_side = w.replace(" the test commit", " $w").replace(" head", " $w");
            assert!(code.contains(w) || code.contains(&by_side), "{w}");
        }
    }

    /// Issue 2533: a withheld run is told by the fixed words and the declared paths alone.
    #[test]
    fn a_withheld_run_is_told_in_fixed_words() {
        let ran = |code: Option<i32>, out: &str| super::super::review::Ran {
            ok: code == Some(0),
            out: out.into(),
            err: "SECRET\n".into(),
            timed_out: false,
            code,
            cancelled: false,
        };
        let declared = ["tests/a.rs".to_string(), "tests/a.rs.rs".to_string()];
        let told = |code, out: &str| withheld("head", &declared, &ran(code, out));
        let refused = "acceptance-check: tests/a.rs.rs fails at head SECRET\n  SECRET\n\
                       acceptance-check: SECRET\nacceptance-check: not approvable\n\
                       ACCEPTANCE: fail\n";
        let (local, last) = told(Some(1), refused);
        let Local::Refused { side, lines } = local else {
            panic!("{refused}");
        };
        assert_eq!((side, last.as_str()), ("head", "ACCEPTANCE: fail"));
        assert_eq!(lines[0], "tests/a.rs.rs: fails at head");
        assert!(lines[1].starts_with("the checker said more"), "{lines:?}");
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(!lines.concat().contains("SECRET"), "{lines:?}");

        let passed = "acceptance-check: tests/a.rs passes at head SECRET\nACCEPTANCE: pass\n";
        let (local, last) = told(Some(0), passed);
        assert!(matches!(local, Local::Go) && last == "ACCEPTANCE: pass");

        let act = refused.replace("  SECRET", "  Operation not permitted");
        let unjudged = "acceptance-check: SECRET\nACCEPTANCE: unjudged\n";
        for (code, out, why) in [
            (Some(1), act.as_str(), "not permitted"),
            (Some(3), unjudged, "could not judge"),
            (Some(7), "SECRET\n", "exit status 7"),
            (None, "SECRET\n", "ended by a signal"),
        ] {
            let (local, last) = told(code, out);
            let Local::Unjudged(said) = local else {
                panic!("{out}");
            };
            assert!(said.contains(why), "{said}");
            let all = said + &last;
            assert!(!all.contains("SECRET"), "{all}");
        }
    }

    fn job(task: &str, judged: Option<&str>) -> Job {
        Job {
            command: 1,
            verb: "update".into(),
            task: task.into(),
            branch: format!("makiba/{task}"),
            project: "p".into(),
            worktree: None,
            base: Some("main".into()),
            head: None,
            before: Before::default(),
            readiness: judged.map(|h| Readiness {
                repo: "o/r".into(),
                pr: 5,
                head: h.into(),
            }),
        }
    }

    /// Issue 2479: only the checker's pass of the test-commit side proves the test first; an
    /// approvable failure, the head side, and every judgement that judged nothing do not.
    #[test]
    fn only_a_passed_test_commit_side_proves_the_test_first() {
        let judged = |side: &'static str, last: &str| Evidence::Judged {
            side,
            last: last.into(),
        };
        assert!(proves(&judged("test-commit", "ACCEPTANCE: pass")));
        for e in [
            judged("test-commit", "ACCEPTANCE: fail"),
            judged("test-commit", "ACCEPTANCE: none"),
            judged("head", "ACCEPTANCE: pass"),
            Evidence::None,
            Evidence::NoCheck,
            Evidence::NoTestCommit,
            Evidence::Held,
            Evidence::Manifest("Cargo.toml".into()),
            Evidence::Unjudged("why".into()),
        ] {
            assert!(!proves(&e), "{e:?}");
        }
    }

    /// Issue 2479: a test commit judged locally is recorded once; only a run at work, not parked
    /// and not held, is told to go on, and a second judgement of it tells nobody again.
    #[test]
    fn a_local_proof_tells_only_an_open_run_and_only_once() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        for (task, status) in [("open", "review"), ("parked", "parked"), ("held", "in_use")] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                status: Some(status),
                ..Default::default()
            })
            .unwrap();
        }
        w.conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json, status)
                 VALUES ((SELECT id FROM runs WHERE task_id = 'held'), 'question', 'q',
                         '{\"stop_line\": \"auto_mode\"}', 'escalated')",
                [],
            )
            .unwrap();
        let told = |task: &str| -> i64 {
            w.conn()
                .query_row(
                    "SELECT COUNT(*) FROM messages WHERE recipient = ?1 AND kind = 'notice'",
                    [crate::spec::worker_agent_id(task)],
                    |r| r.get(0),
                )
                .unwrap()
        };
        let evidence = Evidence::Judged {
            side: "test-commit",
            last: "ACCEPTANCE: pass".into(),
        };
        let m = "m".repeat(40);
        for task in ["open", "parked", "held"] {
            let (said, quiet) =
                judged_locally(&w, &job(task, None), &m, "base", &evidence, true).unwrap();
            assert_eq!(quiet, task == "open", "{task}: {said}");
        }
        assert_eq!(told("open"), 1);
        assert_eq!(told("parked"), 0);
        assert_eq!(told("held"), 0);
        let (said, quiet) =
            judged_locally(&w, &job("open", None), &m, "base", &evidence, true).unwrap();
        assert!(quiet && said.contains("judged locally before"), "{said}");
        assert_eq!(told("open"), 1);
        let judged: i64 = w
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM events WHERE kind = 'test_commit_judged_locally'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(judged, 3);
    }

    /// Issue 475: a readiness update of a worktree the worker committed on since the judgement
    /// merges and pushes nothing; any other update is not held to a head.
    #[test]
    fn a_readiness_update_merges_only_the_judged_head() {
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        let never = |_: &str| -> std::result::Result<bool, String> { panic!("not asked") };
        assert_eq!(judged_head(&job("t", Some(&a)), &a, never).unwrap(), a);
        let e = judged_head(&job("t", Some(&a)), &b, |_| Ok(false)).unwrap_err();
        assert!(e.contains("nothing was merged or pushed"), "{e}");
        assert_eq!(judged_head(&job("t", None), &b, never).unwrap(), b);
        // Two updates of makibad with no fast-forward of the worker between them: the worktree
        // is behind the judged head (the first update's merge), which the second one merges.
        assert_eq!(
            judged_head(&job("t", Some(&a)), &b, |_| Ok(true)).unwrap(),
            a
        );
    }

    /// `git` in `dir` for the tests: a fixed identity, no signing.
    fn git_t(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false", "-c", run_repo::HOOKS_OFF])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Issue 475: a readiness update that pushed its merge and was not recorded (a restart),
    /// while the base moved on meanwhile, finds its own push again instead of failing.
    #[test]
    fn a_readiness_update_pushed_before_a_restart_is_found_after_the_base_moved() {
        let dir = tempfile::tempdir().unwrap();
        let (origin, repo) = (dir.path().join("origin.git"), dir.path().join("repo"));
        git_t(
            dir.path(),
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                &origin.to_string_lossy(),
            ],
        );
        git_t(
            dir.path(),
            &["init", "-q", "-b", "main", &repo.to_string_lossy()],
        );
        let commit = |name: &str| {
            std::fs::write(repo.join(name), name).unwrap();
            git_t(&repo, &["add", name]);
            git_t(&repo, &["commit", "-q", "-m", name]);
            git_t(&repo, &["rev-parse", "HEAD"])
        };
        commit("first");
        git_t(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git_t(&repo, &["checkout", "-q", "-b", "makiba/t"]);
        let head = commit("branch");
        git_t(&repo, &["checkout", "-q", "main"]);
        let b1 = commit("landing-1");
        // The update's own push: a clean merge of the judged head with the base at b1.
        let tree = git_t(&repo, &["merge-tree", "--write-tree", &head, &b1]);
        let merged = git_t(
            &repo,
            &[
                "commit-tree",
                tree.lines().next().unwrap(),
                "-p",
                &head,
                "-p",
                &b1,
                "-m",
                "m",
            ],
        );
        commit("landing-2");
        git_t(
            &repo,
            &[
                "push",
                "-q",
                "origin",
                "main",
                &format!("{merged}:refs/heads/makiba/t"),
            ],
        );
        let j = job("t", Some(&head));
        match update(&repo, &j, "main", &head) {
            Ok(Done::Current { head: found, .. }) => assert_eq!(found, merged),
            Ok(_) => panic!("not found as its own push"),
            Err(e) => panic!("{e}"),
        }
    }

    /// Issue 475: an update that ends after a newer head was recorded does not record its own
    /// result over it; one that ends on the head it judged does.
    #[test]
    fn a_late_readiness_update_does_not_record_over_a_newer_head() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t",
            project_slug: "p",
            status: Some("review"),
            ..Default::default()
        })
        .unwrap();
        let (a, b, c) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
        super::super::prwatch::register(&w, "pr_opened", "t", "o/r", 5, &a).unwrap();
        super::super::prwatch::register(&w, "fix_pushed", "t", "o/r", 5, &b).unwrap();
        let said = record_head(&w, &job("t", Some(&a)), &c, true)
            .unwrap()
            .unwrap();
        assert!(said.contains("did not record"), "{said}");
        assert_eq!(
            super::super::prwatch::newest_head(w.conn(), "t").unwrap(),
            Some(b.clone())
        );
        let said = record_head(&w, &job("t", Some(&b)), &c, true)
            .unwrap()
            .unwrap();
        assert!(said.contains("makibad recorded it"), "{said}");
        assert_eq!(
            super::super::prwatch::newest_head(w.conn(), "t").unwrap(),
            Some(c)
        );
    }

    /// Issue 2001: what each answer of the checker's `--side` mode lets happen.
    #[test]
    fn the_checker_answer_is_read_by_its_exit_and_last_line() {
        let refused = "acceptance-check: test commit m declares: tests/test_a.py\n\
                       acceptance-check: tests/test_a.py passes at the test commit m; it must \
                       fail before the fix\nacceptance-check: not approvable\nACCEPTANCE: fail\n";
        assert_eq!(
            read_checker("test-commit", Some(1), false, refused, ""),
            Local::Refused {
                side: "test-commit",
                lines: refused.lines().map(String::from).collect(),
            }
        );
        let approvable = "acceptance-check: tests/test_a.py ignores a test at head h\n\
                          acceptance-check: approvable ignored 1 tests/test_a.py\nACCEPTANCE: fail\n";
        assert_eq!(
            read_checker("head", Some(1), false, approvable, ""),
            Local::Go
        );
        assert_eq!(
            read_checker("head", Some(0), false, "ACCEPTANCE: pass\n", ""),
            Local::Go
        );
        for (code, timed_out, out, err) in [
            (
                Some(3),
                false,
                "acceptance-check: could not run x\nACCEPTANCE: unjudged\n",
                "",
            ),
            // A boundary that exits 1 without running the checker is not a judgement.
            (
                Some(1),
                false,
                "",
                "bwrap: setting up uid map: Permission denied",
            ),
            (Some(0), false, "", ""),
            // A failure with neither an approvable record nor `not approvable`.
            (
                Some(1),
                false,
                "acceptance-check: x fails at head h\nACCEPTANCE: fail\n",
                "",
            ),
            (Some(2), false, "", "usage"),
            (None, false, "", ""),
            (Some(0), true, "ACCEPTANCE: pass\n", ""),
        ] {
            assert!(
                matches!(
                    read_checker("head", code, timed_out, out, err),
                    Local::Unjudged(_)
                ),
                "{code:?} {timed_out} {out:?} {err:?}"
            );
        }
    }

    /// Issue 2001: a refusal shows the worker at most `LOCAL_LINES` lines of the checker, each cut
    /// to `LOCAL_LINE_CHARS` characters, and says how many it left out.
    #[test]
    fn a_long_refusal_is_cut() {
        let long = "x".repeat(LOCAL_LINE_CHARS + 50);
        let mut out = String::new();
        for _ in 0..LOCAL_LINES + 5 {
            out.push_str(&long);
            out.push('\n');
        }
        out.push_str("acceptance-check: not approvable\nACCEPTANCE: fail\n");
        let Local::Refused { lines, .. } = read_checker("head", Some(1), false, &out, "") else {
            panic!("not refused");
        };
        assert_eq!(lines.len(), LOCAL_LINES + 1);
        assert_eq!(lines[0].chars().count(), LOCAL_LINE_CHARS);
        assert!(lines[0].ends_with('…'));
        assert_eq!(lines[LOCAL_LINES], "(7 more lines)");
    }

    /// Issue 2001: a denied place inside a mount of the local check is hidden where the mount
    /// shows it, after every bind; a mount inside a denied place is not given.
    #[test]
    fn the_local_check_masks_denied_places_in_its_own_mounts() {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        let cache = root.join("cargo-registry");
        std::fs::create_dir_all(cache.join("keys")).unwrap();
        std::fs::write(cache.join("token"), "secret").unwrap();
        let state = root.join("state");
        std::fs::create_dir_all(state.join("inside")).unwrap();
        let to = root.join("scratch/cargo/registry");
        let a = super::super::review::plan_mounts(&super::super::review::MountPlan {
            system: &[],
            programs: &[],
            home: None,
            deny: &[cache.join("keys"), cache.join("token"), state.clone()],
            writable: None,
            extra: &[
                (cache.clone(), to.clone()),
                (state.join("inside"), state.join("inside")),
            ],
        })
        .unwrap();
        let s = |p: &Path| p.to_string_lossy().into_owned();
        assert_eq!(
            a,
            vec![
                "--ro-bind".to_string(),
                s(&cache),
                s(&to),
                "--tmpfs".into(),
                s(&to.join("keys")),
                "--ro-bind".into(),
                "/dev/null".into(),
                s(&to.join("token")),
            ]
        );
    }

    /// Issue 2078: the checker's cap counts from the start of `run_checker`, its scratch clone
    /// and mount plan included; a cap spent before the checker would start starts nothing.
    #[test]
    fn a_cap_spent_before_the_checker_starts_starts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let g = |args: &[&str]| {
            let ok = Command::new("git")
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@example.com",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        g(&["init", "-q"]);
        g(&["commit", "-q", "--allow-empty", "-m", "base"]);
        let started = dir.path().join("started");
        let boundary = dir.path().join("boundary");
        std::fs::write(
            &boundary,
            format!("#!/bin/sh\n: > '{}'\n", started.display()),
        )
        .unwrap();
        std::fs::set_permissions(
            &boundary,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let places = Places {
            workers: dir.path().join("w"),
            docs: dir.path().join("d"),
            repos: dir.path().join("repos"),
            settings: dir.path().join("s"),
            state_db: dir.path().join("state").join("state.db"),
        };
        let r = run_checker(
            &places,
            &repo,
            "cap",
            ("HEAD", "HEAD", "head"),
            &boundary,
            std::time::Duration::ZERO,
            &std::sync::atomic::AtomicBool::new(false),
        );
        assert!(
            matches!(&r, Err(e) if e.contains("time ran out")),
            "{:?}",
            r.as_ref().map(|_| "a judgement")
        );
        assert!(!started.exists(), "the boundary was started");
    }

    /// Issue 2401: the acceptance checker's `BUILD_NAMES`, which rule 2 lets a test commit change
    /// when it declares them (`Acceptance-Build`), is the push's `MANIFESTS`: one widens with the
    /// other (#2282).
    #[test]
    fn the_checkers_build_names_are_the_push_manifests() {
        let line = gate::CHECKER
            .lines()
            .find_map(|l| l.strip_prefix("BUILD_NAMES='"))
            .and_then(|l| l.strip_suffix('\''))
            .expect("the checker has a BUILD_NAMES='...' line");
        let checker: std::collections::BTreeSet<&str> = line.split(' ').collect();
        let push: std::collections::BTreeSet<&str> = MANIFESTS.iter().copied().collect();
        assert_eq!(checker, push);
    }

    /// Issue 2812, diff review round 1: whether makibad's yes opens a hold is asked of the hold
    /// list at the base fetched for the push. The project's clone still holds a readable list when
    /// the job starts; origin's cannot be read, so a test commit alone waits for the person.
    #[test]
    fn makibads_yes_is_judged_by_the_list_the_push_fetches() {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        let (origin, clone) = (root.join("origin"), root.join("clone"));
        let g = |dir: &Path, args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        let commit = |dir: &Path, path: &str, text: &str, message: &str| {
            let file = dir.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
            g(dir, &["add", "-A"]);
            g(dir, &["commit", "-q", "-m", message]);
            g(dir, &["rev-parse", "HEAD"])
        };
        std::fs::create_dir_all(&origin).unwrap();
        g(&origin, &["init", "-q", "-b", "main"]);
        let list = ".github/design-hold";
        commit(&origin, list, "src/held.rs\n", "first");
        let (from, to) = (origin.to_str().unwrap(), clone.to_str().unwrap());
        g(&root, &["clone", "-q", from, to]);
        g(&clone, &["checkout", "-q", "-b", "makiba/t"]);
        let test = "a test\n\nAcceptance-Test: tests/a.rs";
        let sent = commit(&clone, "tests/a.rs", "// a\n", test);

        let w = StateWriter::open(&root.join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t",
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        for (kind, payload) in [
            ("delegate_sent", json!({"kind": "code", "trust_hold": true})),
            ("change_kept", json!({"held": ["src/held.rs"]})),
        ] {
            write_event(&w, kind, "makibad", Some("t"), &payload).unwrap();
        }
        w.conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json, status, answer,
                                      answered_by)
                 VALUES ((SELECT id FROM runs WHERE task_id = 't'), 'question', 'q',
                         '{\"kind\": \"design\"}', 'answered', 'yes', 'makibad')",
                [],
            )
            .unwrap();
        let judge = || {
            let mut j = job("t", None);
            j.before = Before::read(&w, "t", "main".into()).unwrap();
            let base = judged_base(&clone, &j).unwrap();
            before_ci(&clone, &j, &base, &sent)
        };
        assert_eq!(judge(), Ok(()), "the list can be read");
        commit(&origin, list, "src/held.rs and more\n", "broken");
        let why = judge().unwrap_err();
        assert!(why.contains("by the person") && why.contains(list), "{why}");
        w.conn()
            .execute("UPDATE pending SET answered_by = 'person'", [])
            .unwrap();
        assert_eq!(judge(), Ok(()), "the person's yes opens it");
    }
}
