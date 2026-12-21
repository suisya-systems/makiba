//! Finishing a close (Issue M5-2, spec sections 5.2 and 12). The door accepts `close`: it decides
//! (a done report or `--abandon`, no unsaved work in a code worktree), sets the run `completed` or
//! `abandoned`, fails the launches under way and writes `run_closed`, and records the command
//! `accepted`. This pass, first in each tick of `makibad`'s loop, finishes every `accepted` close in order:
//!
//! 1. every terminal of this organization carrying the task or a spawn of the run is ended, and
//!    the pass goes on only once a new list shows none; every live worker key of the run or of a
//!    spawn of the run is revoked (kill point `close_ended`);
//! 2. each workplace of the run's launches is removed, only when it is strictly under the workers
//!    folder (code) or the documents folder (document): code after the unsaved-work check again
//!    unless `--abandon`, by keeping the run's branch (and a HEAD off it) in the project's
//!    repository, then removing the work tree and the run's git folder `<state>/git/<task>`
//!    (Issue 241), each only under its own folder; document by removing everything but `out/`
//!    and each launch's own temporary folder `<state>/tmp/<launch id>` (Issue 243) is removed
//!    (kill point `close_removed`). Removing is a take-out (Issue 644, `run_repo::take_out`): a
//!    rename into the holding folder `.makiba-removing` of the same folder, which the emptier
//!    empties off the tick, so a close of tens of GB does not stop the heartbeat; a folder on
//!    another file system is removed on the tick, as before, and that is said;
//! 3. the per-task settings file is deleted and the command becomes `done`.
//!
//! The record of a half-done close is its `accepted` row. Every step reads what it has to do from
//! the world (the base's list, `agents`, the folders), so a restart runs the pass again and each
//! step finds its work done or does it. A step that cannot be done (a path outside those folders,
//! unsaved work, git refusing) makes the command `failed` and tells the secretary why; the door
//! then accepts another close of the run. A base that cannot list or end leaves the command
//! `accepted` for the next tick.
//!
//! Each step of a job (ending the terminals, the unsaved and unpushed checks, keep, each take-out,
//! `git worktree prune`, each temporary take-out, the settings file delete) is timed; one of
//! `tick::SLOW_PASS` or longer is said in `makibad.log` as `makibad: close of <task>: <step> took
//! <n> s` (Issue 725), so a stopped tick names the step that held it.

use super::prepare::Places;
use super::run_repo;
use crate::base::Base;
use crate::db::Result;
use crate::db::writer::StateWriter;
use crate::spec::{AGENT_SECRETARY, TAG_ORG, TAG_SPAWN, TAG_TASK_ID, close_command};
use rusqlite::params;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ','now')";

/// `git -C <dir> <args>`, running no hook (Issue 236): its trimmed output, or `None` when it fails.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", run_repo::HOOKS_OFF])
        .args(args)
        .output();
    out.ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// Run the close's step `step` of `task` (Issue 725): a step of `tick::SLOW_PASS` or longer is said
/// on standard error (`makibad.log`), so a stopped tick names the step that held it. What the
/// step returns is returned unchanged.
fn timed<T>(task: &str, step: &str, f: impl FnOnce() -> T) -> T {
    let at = Instant::now();
    let out = f();
    let took = at.elapsed();
    if took >= super::tick::SLOW_PASS {
        eprintln!(
            "makibad: close of {task}: {step} took {:.1} s",
            took.as_secs_f64()
        );
    }
    out
}

/// Whether a line of `git status --porcelain` is a sandbox mask placeholder left in the work tree
/// `path`: untracked, at a path of `run_repo::SANDBOX_MASKS` exactly, and an empty regular file (a
/// symlink, a folder or a device is not one). Anything else is work.
fn mask_leftover(path: &Path, line: &str) -> bool {
    line.strip_prefix("?? ")
        .filter(|p| run_repo::SANDBOX_MASKS.contains(p))
        .and_then(|p| std::fs::symlink_metadata(path.join(p)).ok())
        .is_some_and(|m| m.file_type().is_file() && m.len() == 0)
}

/// Why the run's work tree at `path` holds work a removal would lose, if it does: uncommitted
/// changes (untracked files included, whatever git's settings say, but not the sandbox's empty
/// mask placeholders, Issue 318, which go with the work tree), a submodule checked out, or
/// unpushed commits (`unpushed`). A work tree without a repository of its own, or
/// one git cannot read, counts as unsaved. The mask paths are read past the run's `info/exclude`,
/// which hides them from `git status` (Issue 1428): a real file at one is still work. The run's
/// repository is only read (`run_repo`).
pub(super) fn unsaved(gitdir: &Path, path: &Path, repo: &Path, branch: &str) -> Option<String> {
    uncommitted(gitdir, path).or_else(|| unpushed(gitdir, path, repo, branch))
}

/// `unsaved` but for the commits: what of the work tree at `path` is not in a commit (Issue 2312:
/// what a rebuild of the branch would lose).
pub(super) fn uncommitted(gitdir: &Path, path: &Path) -> Option<String> {
    let shown = path.display();
    if !run_repo::is_run(gitdir, path) {
        return Some(format!(
            "worktree {shown} has no repository of its own at {} (made before Issue 241)",
            gitdir.display()
        ));
    }
    match run_repo::status(gitdir, path, true) {
        Err(_) => return Some(format!("git cannot read the worktree {shown}")),
        Ok(s) if s.lines().any(|l| !mask_leftover(path, l)) => {
            return Some(format!("worktree {shown} has uncommitted changes"));
        }
        Ok(_) => {}
    }
    match run_repo::untracked_at_masks(gitdir, path) {
        Err(_) => return Some(format!("git cannot read the worktree {shown}")),
        Ok(found)
            if found
                .iter()
                .any(|p| !mask_leftover(path, &format!("?? {p}"))) =>
        {
            return Some(format!("worktree {shown} has uncommitted changes"));
        }
        Ok(_) => {}
    }
    match run_repo::checked_out_submodules(gitdir, path) {
        Err(_) => return Some(format!("git cannot read the worktree {shown}")),
        Ok(subs) if !subs.is_empty() => {
            return Some(format!(
                "worktree {shown} has submodules checked out ({}), whose work makibad does not read",
                subs.join(", ")
            ));
        }
        Ok(_) => {}
    }
    None
}

/// Whether the landing of `repo`'s pull request `pr` leaves nothing of `task` to the secretary
/// (Issue 1557), apart from unsaved work, which the close itself reads: a code run in review
/// whose current pull request this is, whose worker's newest done or blocked report is a done
/// that declared nothing open (a fast-forward-only done report, Issue 1808, is no new work and is read past), none of whose reports proposed a follow-up (Issue 2007, a start report too), and
/// with no question or prompt of the run waiting, makibad's own stops included.
pub(super) fn nothing_left(w: &StateWriter, task: &str, repo: &str, pr: i64) -> Result<bool> {
    let current = super::belt::is_current_pr_sql("r", "?2", "?3");
    Ok(w.conn().query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM runs r
             WHERE r.task_id = ?1 AND r.status = 'review' AND {current}
               AND EXISTS (SELECT 1 FROM run_launch l WHERE l.run_id = r.id AND l.kind = 'code')
               AND (SELECT json_extract(e.payload_json, '$.state') = 'done'
                       AND COALESCE(json_extract(e.payload_json, '$.nothing_open'), 0)
                    FROM events e
                    WHERE e.run_id = r.id AND e.kind = 'worker_reported'
                      AND json_extract(e.payload_json, '$.state') IN ('done', 'blocked')
                      AND COALESCE(json_extract(e.payload_json, '$.fast_forward_only'), 0) = 0
                    ORDER BY e.id DESC LIMIT 1)
               AND NOT EXISTS (SELECT 1 FROM events f
                    WHERE f.run_id = r.id AND f.kind = 'worker_reported'
                      AND json_extract(f.payload_json, '$.follow_up') = 1)
               AND NOT EXISTS (SELECT 1 FROM pending q WHERE q.run_id = r.id
                      AND q.kind IN ('question', 'prompt')
                      AND q.status IN ('open', 'escalated')))"
        ),
        params![task, repo, pr],
        |r| r.get(0),
    )?)
}

/// Close the run of `task` whose pull request just landed, when nothing is left (Issue 1557), in
/// the caller's transaction: the door's close as makibad, its command left `accepted` for
/// `Close::pass`. Whether it closed; a close refused or failed leaves nothing written, and the
/// task to the secretary.
pub(super) fn landed(w: &StateWriter, task: &str, repo: &str, pr: i64) -> Result<bool> {
    if !nothing_left(w, task, repo, pr)? {
        return Ok(false);
    }
    w.conn().execute_batch("SAVEPOINT landed_close")?;
    let closed = super::door::close_by_makibad(w, task);
    if let Err(why) = &closed {
        eprintln!("makibad: the close of {task} at its landing: {why}");
        w.conn().execute_batch("ROLLBACK TO landed_close")?;
    }
    w.conn().execute_batch("RELEASE landed_close")?;
    Ok(closed.is_ok())
}

/// Unpushed commits of the run's repository: commits reachable from HEAD, the run's `branch` or
/// any local branch or tag, and from none of the project repository's `refs/remotes/origin/*`
/// (Issue 241: judged from the clone, which the worker cannot write); in a repository with no
/// remote every commit counts. Read without the work tree, which may be gone.
fn unpushed(gitdir: &Path, path: &Path, repo: &Path, branch: &str) -> Option<String> {
    let shown = path.display();
    let tip = format!("refs/heads/{branch}");
    let count = run_repo::at_origin(repo)
        .and_then(|saved| run_repo::count_not(gitdir, path, &["HEAD", &tip], &saved));
    match count {
        Ok(0) => None,
        Ok(n) => Some(format!(
            "worktree {shown} has unpushed commits ({n} on no remote branch)"
        )),
        Err(why) => Some(format!("git cannot read the commits of {shown}: {why}")),
    }
}

pub struct Close {
    places: Places,
    /// This organization's `makiba.org` tag.
    org: String,
    /// Issue 2312: the tasks whose rebuild job runs (`rebuild::Rebuild::running`); their close
    /// waits for a later tick, so its removal never runs beside the job.
    rebuilding: Option<super::rebuild::Running>,
}

struct Job {
    command: i64,
    task: String,
    branch: String,
    run: i64,
    project: String,
    abandon: bool,
}

impl Close {
    pub fn new(places: Places, org: String) -> Close {
        Close {
            places,
            org,
            rebuilding: None,
        }
    }

    /// Issue 2312: wait for the rebuild jobs `running` names.
    pub fn waiting_for(mut self, running: super::rebuild::Running) -> Close {
        self.rebuilding = Some(running);
        self
    }

    /// One pass over the `accepted` closes, oldest first.
    pub fn pass(&self, w: &StateWriter, base: &dyn Base) -> Result<()> {
        let jobs: Vec<Job> = {
            let mut st = w.conn().prepare(&format!(
                "SELECT c.id, r.task_id, COALESCE(r.branch, 'makiba/' || r.task_id), r.id, p.slug,
                        COALESCE({} = 'true', 0)
                 FROM commands c JOIN runs r ON r.task_id = {}
                 JOIN projects p ON p.id = r.project_id
                 WHERE c.verb = '{}' AND c.status = 'accepted' ORDER BY c.id",
                close_command::abandon("c"),
                close_command::task_id("c"),
                close_command::VERB,
            ))?;
            st.query_map([], |r| {
                Ok(Job {
                    command: r.get(0)?,
                    task: r.get(1)?,
                    branch: r.get(2)?,
                    run: r.get(3)?,
                    project: r.get(4)?,
                    abandon: r.get(5)?,
                })
            })?
            .collect::<std::result::Result<_, _>>()?
        };
        for j in jobs {
            if self
                .rebuilding
                .as_ref()
                .is_some_and(|r| super::rebuild::is_running(r, &j.task))
            {
                continue;
            }
            match self.finish(w, base, &j) {
                Ok(true) => {
                    w.transaction(|w| {
                        w.conn().execute(
                            &format!(
                                "UPDATE commands SET status = 'done', finished_at = {NOW}
                                 WHERE id = ?1 AND status = 'accepted'"
                            ),
                            [j.command],
                        )?;
                        // Issue 2312: a rebuild still open ends with the run.
                        super::rebuild::end_closed(w, &j.task)
                    })?;
                }
                Ok(false) => {}
                Err(why) => fail(w, &j, &why)?,
            }
        }
        Ok(())
    }

    /// `Ok(false)`: the base could not list or end; tried again on the next tick.
    fn finish(
        &self,
        w: &StateWriter,
        base: &dyn Base,
        j: &Job,
    ) -> std::result::Result<bool, String> {
        let db = |e: rusqlite::Error| e.to_string();
        let launches: Vec<(String, String, String, i64)> = w
            .conn()
            .prepare("SELECT spawn_id, kind, worktree, id FROM run_launch WHERE run_id = ?1")
            .map_err(db)?
            .query_map([j.run], |r| r.try_into())
            .map_err(db)?
            .collect::<std::result::Result<_, _>>()
            .map_err(db)?;
        let spawns: Vec<&str> = launches.iter().map(|l| l.0.as_str()).collect();

        let ended = timed(&j.task, "ending the terminals", || {
            super::crash::hold("close_terminals");
            self.end_terminals(base, &j.task, &spawns)
        });
        if !ended {
            return Ok(false);
        }
        w.write(|| {
            w.conn().execute(
                &format!(
                    "UPDATE agents SET revoked_at = {NOW}
                     WHERE role = 'worker' AND revoked_at IS NULL
                       AND (run_id = ?1 OR spawn_id IN
                            (SELECT spawn_id FROM run_launch WHERE run_id = ?1))"
                ),
                [j.run],
            )
        })
        .map_err(db)?;
        super::crash::point("close_ended");

        let mut done: Vec<&str> = Vec::new();
        for (_, kind, path, _) in &launches {
            if !done.contains(&path.as_str()) {
                self.remove(j, kind, Path::new(path))?;
                done.push(path);
            }
        }
        // Each launch's own temporary folder (Issue 243).
        let tmp_root = super::prepare::tmp_root(&self.places.settings);
        for (.., id) in &launches {
            timed(&j.task, &format!("take-out of tmp {id}"), || {
                run_repo::take_out(
                    &tmp_root,
                    &super::prepare::tmp_dir(&self.places.settings, *id),
                )
            })?;
        }
        super::crash::point("close_removed");

        if j.task.is_empty() || j.task.starts_with('.') || j.task.contains(['/', '\\']) {
            return Err(format!("task id {:?} is not a plain name", j.task));
        }
        // Issue 2006: the check after the worker's calls ends with its terminals.
        let hooks = self.places.settings.with_file_name("git-hooks");
        timed(&j.task, "the tracked-files folder delete", || {
            super::tracked_files::remove(&hooks, &j.task)
        })?;
        let settings = self.places.settings.join(format!("{}.json", j.task));
        // The run's door file, with its last key (Issue 2509).
        let door = crate::agents::door_config_path(&settings);
        match timed(&j.task, "the door file delete", || {
            std::fs::remove_file(&door)
        }) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
            _ => {}
        }
        match timed(&j.task, "the settings file delete", || {
            std::fs::remove_file(&settings)
        }) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(true),
        }
    }

    /// End every terminal of this organization carrying `task` or one of `spawns`. `true` once a
    /// new list shows none of them.
    fn end_terminals(&self, base: &dyn Base, task: &str, spawns: &[&str]) -> bool {
        let ours = |base: &dyn Base| -> Option<Vec<crate::base::TerminalRef>> {
            let list = base
                .list()
                .map_err(|e| eprintln!("makibad: close of {task}: cannot list: {e}"))
                .ok()?;
            Some(
                list.into_iter()
                    .filter(|t| t.tags.get(TAG_ORG) == Some(&self.org))
                    .filter(|t| {
                        t.tags.get(TAG_TASK_ID).map(String::as_str) == Some(task)
                            || t.tags
                                .get(TAG_SPAWN)
                                .is_some_and(|s| spawns.contains(&s.as_str()))
                    })
                    .map(|t| t.id)
                    .collect(),
            )
        };
        let Some(found) = ours(base) else {
            return false;
        };
        for id in &found {
            if let Err(e) = base.end(id) {
                eprintln!("makibad: close of {task}: cannot end {}: {e}", id.0);
            }
        }
        found.is_empty() || ours(base).is_some_and(|left| left.is_empty())
    }

    /// Remove one workplace of the run, only under the folder of its kind.
    fn remove(&self, j: &Job, kind: &str, path: &Path) -> std::result::Result<(), String> {
        let repo = self.places.repos.join(&j.project);
        let gitdir = run_repo::dir(&self.places.settings, &j.task);
        let git_root = run_repo::root(&self.places.settings);
        let top = if kind == "document" {
            &self.places.docs
        } else {
            &self.places.workers
        };
        match path.symlink_metadata() {
            // Gone (a restart after the removal, or removed by hand): the run's git folder goes
            // too, once its commits are saved or kept as with a work tree.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if kind == "document" {
                    return Ok(());
                }
                if gitdir.join("HEAD").is_file() {
                    if !j.abandon
                        && let Some(why) = timed(&j.task, "the unpushed check", || {
                            super::crash::hold("close_git");
                            unpushed(&gitdir, path, &repo, &j.branch)
                        })
                    {
                        return Err(why);
                    }
                    timed(&j.task, "keep", || keep(&gitdir, path, &repo, j))?;
                }
                return take_out(j, &git_root, &gitdir);
            }
            Err(e) => return Err(format!("{}: {e}", path.display())),
            Ok(_) => {}
        }
        let real = std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let under = std::fs::canonicalize(top).is_ok_and(|t| real.starts_with(&t) && real != t);
        if !under {
            return Err(format!(
                "{} is not under {}: it is not removed",
                path.display(),
                top.display()
            ));
        }
        if kind == "document" {
            let entries = std::fs::read_dir(&real).map_err(|e| e.to_string())?;
            for e in entries {
                let e = e.map_err(|e| e.to_string())?;
                if e.file_name() == "out" {
                    continue;
                }
                let entry = e.path();
                timed(&j.task, &format!("take-out of {}", entry.display()), || {
                    run_repo::take_out_entry(top, &real, &entry)
                })?;
            }
            return Ok(());
        }
        if !j.abandon
            && let Some(why) = timed(&j.task, "the unsaved check", || {
                super::crash::hold("close_git");
                unsaved(&gitdir, &real, &repo, &j.branch)
            })
        {
            return Err(why);
        }
        // The git folder decides, not the work tree's `.git` file, which the worker can delete.
        if gitdir.join("HEAD").is_file() {
            timed(&j.task, "keep", || keep(&gitdir, &real, &repo, j))?;
        }
        take_out(j, top, &real)?;
        take_out(j, &git_root, &gitdir)?;
        // A worktree of the clone from before Issue 241 leaves an entry there.
        timed(&j.task, "git worktree prune", || {
            git(&repo, &["worktree", "prune"])
        });
        Ok(())
    }
}

/// `run_repo::take_out` of `path` from `top`, timed as the close's step `take-out of <path>`.
fn take_out(j: &Job, top: &Path, path: &Path) -> std::result::Result<(), String> {
    timed(&j.task, &format!("take-out of {}", path.display()), || {
        run_repo::take_out(top, path)
    })
}

/// The run's commits, kept in the project's repository before the run's own repository goes: the
/// branch as `refs/heads/<branch>` when the clone has none or it moves forward, else as
/// `refs/makiba/closed/<task>/<commit>`, and HEAD and every other local branch or tag that holds a
/// commit nothing kept holds as `refs/makiba/closed/<task>/<commit>` (one ref per commit, so two
/// workplaces of the run never overwrite each other's). Each is checked in the clone; the
/// hand-over ref goes.
fn keep(gitdir: &Path, real: &Path, repo: &Path, j: &Job) -> std::result::Result<(), String> {
    let closed = |c: &str| format!("refs/makiba/closed/{}/{c}", j.task);
    let tip = run_repo::commit(gitdir, real, &format!("refs/heads/{}", j.branch));
    let mut kept = Vec::new();
    if let Some(tip) = &tip {
        let on_branch = format!("refs/heads/{}", j.branch);
        if run_repo::deliver(gitdir, real, repo, tip, &on_branch, false).is_err() {
            run_repo::deliver(gitdir, real, repo, tip, &closed(tip), true)?;
        }
        kept.push(tip.clone());
    }
    let others = run_repo::read(
        gitdir,
        real,
        &[
            "for-each-ref",
            "--format=%(objectname)",
            "refs/heads",
            "refs/tags",
        ],
    )?;
    for r in std::iter::once("HEAD").chain(others.lines()) {
        let Some(c) = run_repo::commit(gitdir, real, r) else {
            continue;
        };
        let held = kept
            .iter()
            .any(|k| run_repo::read(gitdir, real, &["merge-base", "--is-ancestor", &c, k]).is_ok());
        if !held {
            run_repo::deliver(gitdir, real, repo, &c, &closed(&c), true)?;
            kept.push(c);
        }
    }
    for c in &kept {
        git(repo, &["cat-file", "-e", &format!("{c}^{{commit}}")]).ok_or_else(|| {
            format!(
                "{c} of {} is not kept in {}",
                real.display(),
                repo.display()
            )
        })?;
    }
    let hand_over = format!("refs/makiba/runs/{}", j.task);
    if git(repo, &["rev-parse", "--verify", "-q", &hand_over]).is_some() {
        git(repo, &["update-ref", "-d", &hand_over])
            .ok_or_else(|| format!("cannot delete {hand_over} in {}", repo.display()))?;
    }
    Ok(())
}

/// The close could not be finished: the command `failed` and a notice to the secretary, together.
fn fail(w: &StateWriter, j: &Job, why: &str) -> Result<()> {
    eprintln!("makibad: close of {}: {why}", j.task);
    w.transaction(|w| {
        w.conn().execute(
            &format!(
                "UPDATE commands SET status = 'failed', error_kind = 'conflict', finished_at = {NOW},
                   result_json = json_set(COALESCE(result_json, '{{}}'), '$.error', json(?2))
                 WHERE id = ?1 AND status = 'accepted'"
            ),
            params![
                j.command,
                serde_json::json!({"kind": "conflict", "message": why, "hint": ""}).to_string()
            ],
        )?;
        let body = format!(
            "The close of {} could not be finished: {why}. Close it again (with --abandon to \
             remove unsaved work) once the cause is dealt with.",
            j.task
        );
        super::door::notice(w, AGENT_SECRETARY, &j.task, &body)?;
        Ok(())
    })
}
