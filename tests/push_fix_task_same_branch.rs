//! Issue 1125 (follow-up of Issue 994, line L-K9): a task dispatched to continue the open pull
//! request of another, closed task on the same branch may push past the branch's test commit M
//! once a failed CI run is recorded at M on that pull request, under whichever task recorded it.
//!
//! - A first task (completed) watched pull request 1 of the branch, and a failed `ci_completed` at
//!   M is recorded there. A second task on the same branch and project, whose worktree holds M and
//!   a fix after it, is let push the fix: `push` finishes `done` and origin's branch is the fix.
//! - With no failed run at M on a pull request of that branch, the push is still refused and
//!   nothing reaches origin: a failed run at another head of the branch's pull request, and a
//!   failed run at M on a pull request of another branch of the project or of the same branch name
//!   in another project, do not count.
//!
//! The world is built as the push tests of tests/pr_open_test_commit.rs build theirs: `makibad`
//! runs in this process (tests/common/makibad.rs), the project's clone sits in the repositories
//! folder with a local bare origin of its own, and `gh` is a stand-in that fails every call. The
//! watches and CI runs are written into state.db while no makibad runs. No network and no socket.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

/// Every call fails: the push verb reads no pull request from GitHub.
const STAND_IN: &str = "#!/bin/sh\necho \"unexpected call: $*\" >&2\nexit 1\n";

const TEST_RS: &str = "#[test]\nfn adds() {\n    assert_eq!(2 + 2, 4);\n}\n";
const DECLARES: &str = "test: the failing test\n\nAcceptance-Test: tests/adds.rs";

/// The organization's folders and the stand-in, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let gh = root.join("gh");
        common::exe::write(&gh, STAND_IN);
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_GH", &gh);
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        }
        root
    })
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Write `files` under `dir`, then commit them all with `msg`; the new commit's id.
fn commit_in(dir: &Path, msg: &str, files: &[(&str, &str)]) -> String {
    for (path, text) in files {
        let dest = dir.join(path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, text).unwrap();
        git(dir, &["add", path]);
    }
    git(dir, &["commit", "-q", "--allow-empty", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// Two runs of the project `<name>` on the branch `makiba/<name>-first`: the first task
/// `<name>-first`, completed, with no worktree; the second `<name>-fix`, in use, whose code
/// worktree is on that branch, made from `main` of the project's repository, whose origin is a
/// local bare repository of its own.
struct Org {
    project: String,
    second: String,
    repo: String,
    branch: String,
    origin: PathBuf,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    secretary: String,
    daemon: Option<Daemon>,
}

impl Drop for Org {
    fn drop(&mut self) {
        self.stop();
    }
}

fn org(name: &str) -> Org {
    let root = root();
    let clone = root.join("repos").join(name);
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    commit_in(&clone, "first", &[("file.txt", "first\n")]);
    let origin = root.join(format!("origin-{name}.git"));
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    git(
        &clone,
        &["remote", "add", "origin", &origin.to_string_lossy()],
    );
    git(&clone, &["push", "-q", "origin", "main"]);
    git(&clone, &["fetch", "-q", "origin"]);
    let state = root.join(format!("state-{name}"));
    std::fs::create_dir_all(&state).unwrap();
    let first = format!("{name}-first");
    let second = format!("{name}-fix");
    let branch = format!("makiba/{first}");
    let worktree = root.join("workers").join(&second);
    let gitdir = makiba::daemon::run_repo::dir(&state.join("settings"), &second);
    makiba::daemon::run_repo::create(
        &clone,
        &gitdir,
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: &first,
        project_slug: name,
        status: Some("completed"),
        branch: Some(&branch),
        ..Default::default()
    })
    .unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: &second,
            project_slug: name,
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    let spawn = format!("{second}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, spawn, worktree.to_string_lossy()],
        )
        .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    Org {
        project: name.into(),
        second,
        repo: format!("o/{name}"),
        branch,
        origin,
        state: state.clone(),
        worktree,
        door: Door::new(w, Arc::new(Stub::new()), "fake".into()),
        secretary,
        daemon: None,
    }
}

impl Org {
    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.state.clone(), stop.clone());
        let d =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
        self.daemon = Some((stop, d));
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            let up = self.conn().and_then(|c| {
                c.query_row(
                    "SELECT count(*) FROM events WHERE kind = 'base_resynced'",
                    [],
                    |r| r.get::<_, i64>(0),
                )
            });
            if up.is_ok_and(|n| n > 0) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("makibad did not handle its first Resync within {WAIT:?}");
    }

    fn stop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }

    fn conn(&self) -> rusqlite::Result<Connection> {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
    }

    fn commit(&self, msg: &str, files: &[(&str, &str)]) -> String {
        commit_in(&self.worktree, msg, files)
    }

    fn call(&self, verb: &str, args: Value) -> Response {
        self.door
            .handle(Some(&self.secretary), verb, args, None, true)
    }

    /// A run `task` of project `project` on `branch` (completed), watching pull request `pr` of
    /// `repo` at `head`, written while no makibad runs.
    fn watch(&self, task: &str, project: &str, branch: &str, repo: &str, pr: i64, head: &str) {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        let run = w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: project,
                status: Some("completed"),
                branch: Some(branch),
                ..Default::default()
            })
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id, status, conclusion,
                                         finished_at)
                 VALUES (?1, ?2, ?3, ?4, 'completed', 'failure', '2026-12-01T00:00:00.000Z')",
                rusqlite::params![repo, pr, head, run],
            )
            .unwrap();
    }

    /// A `ci_completed` of `repo#pr` at `head` with `status`, written while no makibad runs.
    fn ci(&self, repo: &str, pr: i64, status: &str, head: &str) {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        w.append_event(&NewEvent {
            kind: "ci_completed",
            actor: Some("makibad"),
            payload: Some(
                &json!({"repo": repo, "pr": pr, "head_oid": head, "status": status,
                        "fail_count": 1, "pending_count": 0, "total_checks": 1,
                        "probe_attempts": 1}),
            ),
            ..Default::default()
        })
        .unwrap();
    }

    /// The status of the second task's newest `push` once makibad has finished it.
    fn finished_push(&self) -> String {
        let sql = "SELECT status FROM commands WHERE verb = 'push'
                   AND json_extract(args_json, '$.task') = ?1 ORDER BY id DESC LIMIT 1";
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            let s: Option<String> = self
                .conn()
                .and_then(|c| c.query_row(sql, [&self.second], |r| r.get(0)).optional())
                .unwrap_or(None);
            if let Some(s) = s.filter(|s| s != "accepted") {
                return s;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("the push of {} is not finished after {WAIT:?}", self.second);
    }

    /// The commit the branch names at the origin, if it is there.
    fn at_origin(&self) -> Option<String> {
        let out = Command::new("git")
            .arg("--git-dir")
            .arg(&self.origin)
            .args([
                "rev-parse",
                "--verify",
                "-q",
                &format!("refs/heads/{}", self.branch),
            ])
            .output()
            .unwrap();
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// The bodies of makibad's notices to the secretary about the second run.
    fn notices(&self) -> Vec<String> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT m.body FROM messages m JOIN runs r ON r.id = m.run_id
                 WHERE m.kind = 'notice' AND m.sender = 'makibad'
                   AND m.recipient = 'secretary' AND r.task_id = ?1 ORDER BY m.id",
            )
            .unwrap();
        q.query_map([&self.second], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

/// The case of r61-994-fix: the failed run at the test commit is recorded on the branch's pull
/// request under the first, closed task; the second task's push of its fix is accepted and sent.
#[test]
fn a_second_task_on_the_branch_pushes_past_a_test_commit_failed_under_the_first() {
    let mut o = org("fix-after-first");
    let m = o.commit(DECLARES, &[("tests/adds.rs", TEST_RS)]);
    let fix = o.commit("fix: the fix", &[("file.txt", "fixed\n")]);
    let later = o.commit("fix: the document row", &[("doc.md", "row\n")]);
    let first = format!("{}-first", o.project);
    let (project, branch, repo) = (o.project.clone(), o.branch.clone(), o.repo.clone());
    o.watch(&first, &project, &branch, &repo, 1, &m);
    o.watch(&first, &project, &branch, &repo, 1, &fix);
    o.ci(&repo, 1, "failed", &m);
    o.start();
    let r = o.call("push", json!({"task": o.second}));
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(o.finished_push(), "done", "{:?}", o.notices());
    assert_eq!(o.at_origin(), Some(later), "the second task's head is sent");
}

/// No failed run at the test commit on a pull request of this branch: a failed run at another
/// head of the branch's pull request, and failed runs at M on a pull request of another branch of
/// the project and of the same branch name in another project, do not count. The push is refused,
/// nothing reaches origin, and the notice names M and the line.
#[test]
fn a_branch_with_no_failed_run_at_its_test_commit_is_still_refused() {
    let mut o = org("fix-no-run");
    let m = o.commit(DECLARES, &[("tests/adds.rs", TEST_RS)]);
    let fix = o.commit("fix: the fix", &[("file.txt", "fixed\n")]);
    let first = format!("{}-first", o.project);
    let (project, branch, repo) = (o.project.clone(), o.branch.clone(), o.repo.clone());
    o.watch(&first, &project, &branch, &repo, 1, &m);
    o.ci(&repo, 1, "passed", &m);
    o.ci(&repo, 1, "failed", &fix);
    let other_branch = format!("{}-other", o.project);
    o.watch(
        &other_branch,
        &project,
        &format!("makiba/{other_branch}"),
        &repo,
        2,
        &m,
    );
    o.ci(&repo, 2, "failed", &m);
    let elsewhere = format!("{}-elsewhere", o.project);
    let other_repo = format!("o/{elsewhere}");
    o.watch(
        &elsewhere,
        &format!("{}-project", o.project),
        &branch,
        &other_repo,
        3,
        &m,
    );
    o.ci(&other_repo, 3, "failed", &m);
    o.start();
    let r = o.call("push", json!({"task": o.second}));
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(o.finished_push(), "failed");
    assert_eq!(o.at_origin(), None, "nothing reaches the origin");
    let why = o.notices().pop().unwrap_or_default();
    assert!(
        why.contains(&m[..12]),
        "the refusal does not name {m}: {why}"
    );
    assert!(
        why.contains("L-K9"),
        "the refusal does not name its line: {why}"
    );
}
