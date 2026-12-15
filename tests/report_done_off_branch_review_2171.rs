//! Issue 2171: `report done` judges the findings of the last diff review only while the head that
//! review read is still on the branch. Findings on a head that is an ancestor of neither the
//! worktree's HEAD nor the reported head do not refuse the report; findings on a head the branch
//! still holds refuse it as before (Issue 135).
//!
//! The door runs in this process on the stand-in base and is called as a tool, as a worker's MCP
//! call is; the "other" reader is a stand-in script that answers as `codex exec --json` does. The
//! fixture follows tests/review_gate.rs: the project `p` is a git repository whose `main` is at a
//! local bare origin, and each test has its own run, worktree and state folder.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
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

/// The root of the organization's folders, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        common::makibad::process_knowledge();
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("file.txt"), "first\n").unwrap();
        git(&repo, &["add", "file.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git");
        git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        }
        root
    })
}

/// The "other" reader's answer: one read of the diff, then one blocker.
const OTHER_BLOCKER: &str = r#"printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"[Blocker] a.txt:1 - broken - fix\nFINDINGS: blocker=1 major=0 minor=0"}}'"#;

/// A stand-in boundary that runs what follows `--`.
fn pass_through(state: &Path) -> PathBuf {
    let p = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    common::exe::write(
        &p,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    p
}

/// A stand-in reader at `path`: it answers `login status` as logged in, and else runs `body`.
fn stand_in(path: &Path, body: &str) {
    let script = format!("#!/bin/sh\nif [ \"$1\" = login ]; then exit 0; fi\n{body}\n");
    common::exe::write(path, script);
}

struct Org {
    task: String,
    worktree: PathBuf,
    door: Door,
    worker: String,
}

/// An `in_use` code run of `task` with its own repository on `makiba/<task>`, the worker's key,
/// and the stand-in readers, the other one answering with one blocker.
fn org(task: &str) -> Org {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let worktree = root.join("workers/p").join(task);
    makiba::daemon::run_repo::create(
        &root.join("repos/p"),
        &makiba::daemon::run_repo::dir(&state.join("settings"), task),
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    let spawn = format!("{task}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, spawn, worktree.to_string_lossy()],
        )
        .unwrap();
    let worker = issue_key(
        &w,
        Role::Worker,
        &format!("w-{task}"),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
    let bin = state.join("bin");
    std::fs::create_dir_all(bin.join("other")).unwrap();
    std::fs::create_dir_all(bin.join("same")).unwrap();
    let other = bin.join("other/codex");
    let same = bin.join("same/claude");
    stand_in(&other, OTHER_BLOCKER);
    stand_in(&same, OTHER_BLOCKER);
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other, same)
    .with_review_boundary(pass_through(&state));
    Org {
        task: task.into(),
        worktree,
        door,
        worker,
    }
}

impl Org {
    fn call(&self, verb: &str, args: serde_json::Value) -> Response {
        self.door.handle(Some(&self.worker), verb, args, None, true)
    }

    /// A commit in the worktree; returns its id.
    fn commit(&self, name: &str) -> String {
        std::fs::write(self.worktree.join(name), format!("{name}\n")).unwrap();
        git(&self.worktree, &["add", name]);
        git(&self.worktree, &["commit", "-q", "-m", name]);
        git(&self.worktree, &["rev-parse", "HEAD"])
    }

    /// A diff review of the committed head, which the stand-in answers with one blocker.
    fn review_with_a_blocker(&self, head: &str) {
        let v = self.call("review", json!({"kind": "diff"})).unwrap();
        assert_eq!(v["findings"]["blocker"], 1, "{v}");
        assert_eq!(v["head"], head, "{v}");
    }

    fn done(&self, head: &str) -> Response {
        self.call(
            "report",
            json!({"state": "done", "task": self.task,
                   "text": format!("test commit {head}: it fails without the change"),
                   "lessons": "Lessons: none matched"}),
        )
    }
}

/// 1. The incident of #987: a diff review found a blocker on a head, the branch went back to the
///    base and was rebuilt as a new test commit, and `report done` at that test commit is taken.
#[test]
fn findings_on_a_head_no_longer_on_the_branch_do_not_refuse_report_done() {
    let o = org("od1");
    let base = git(&o.worktree, &["rev-parse", "HEAD"]);
    let reviewed = o.commit("a.txt");
    o.review_with_a_blocker(&reviewed);
    git(&o.worktree, &["reset", "-q", "--hard", &base]);
    let test_commit = o.commit("t.txt");
    let r = o.done(&test_commit);
    assert!(r.is_ok(), "{r:?}");
}

/// 2. Findings on a head the branch still holds refuse `report done` at a later commit.
#[test]
fn findings_on_a_head_still_on_the_branch_refuse_report_done() {
    let o = org("od2");
    let reviewed = o.commit("a.txt");
    o.review_with_a_blocker(&reviewed);
    let later = o.commit("b.txt");
    match o.done(&later) {
        Err(e) if e.kind == ErrorKind::Conflict => {
            assert!(e.message.contains("blocker"), "{}", e.message)
        }
        other => panic!("expected a refusal over the blocker, got {other:?}"),
    }
}
