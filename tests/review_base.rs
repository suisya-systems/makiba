//! Issue 779: a worker's diff review is read against the branch's actual base, the merge-base of
//! its head with the project's `origin/main`, and the answer names that base; a `main` that moved
//! on after the branch started is not the base the review names or diffs from.
//!
//! The door runs in this process on the stand-in base and is called as a tool, as a worker's MCP
//! call is. No model is called: the "other" reader is a stand-in script (answering as `codex exec
//! --json` does) that keeps a copy of the diff it was given. The project `p` is a git repository
//! whose `main` is at a local bare origin.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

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

/// A commit of `name` on the project's `main`, pushed to its origin and fetched back, so the
/// project clone's `origin/main` is at it; returns its id.
fn land(repo: &Path, name: &str) -> String {
    std::fs::write(repo.join(name), format!("{name}\n")).unwrap();
    git(repo, &["add", name]);
    git(repo, &["commit", "-q", "-m", name]);
    git(repo, &["push", "-q", "origin", "main"]);
    git(repo, &["fetch", "-q", "origin"]);
    git(repo, &["rev-parse", "origin/main"])
}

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

/// A stand-in reader at `path`: logged in, it keeps the diff it reads at `<path>.diff` and
/// answers with one read and no findings.
fn reader(path: &Path) {
    common::exe::write(
        path,
        r#"#!/bin/sh
if [ "$1" = login ]; then exit 0; fi
cp MAKIBA_REVIEW.diff "$0.diff"
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"FINDINGS: blocker=0 major=0 minor=0"}}'
"#,
    );
}

/// The project's `main` moves on to a newer commit, the worker's branch starts from it, and then
/// `main` moves on again: the diff review names the commit the branch started from as its base,
/// and the diff it gives the reader holds the branch's change and none of `main`'s later one.
#[test]
fn a_branch_started_from_a_newer_main_is_reviewed_against_that_main() {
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
    let first = git(&repo, &["rev-parse", "origin/main"]);
    let key = root.join("config/makiba/person.key");
    std::fs::create_dir_all(key.parent().unwrap()).unwrap();
    std::fs::write(&key, format!("{}\n", "5e".repeat(32))).unwrap();
    // SAFETY: the one test of this file sets them before it starts a thread.
    unsafe {
        std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
        std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        std::env::set_var("MAKIBA_PERSON_KEY", &key);
    }

    // main moves on before the branch starts: the branch starts from the newer main.
    let started = land(&repo, "newer.txt");
    let task = "rb1";
    let state = root.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let worktree = root.join("workers/p").join(task);
    makiba::daemon::run_repo::create(
        &repo,
        &makiba::daemon::run_repo::dir(&state.join("settings"), task),
        &worktree,
        &branch,
        "origin/main",
        &state.join("git-hooks"),
    )
    .unwrap();
    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), started);
    std::fs::write(worktree.join("change.txt"), "the branch's change\n").unwrap();
    git(&worktree, &["add", "change.txt"]);
    git(&worktree, &["commit", "-q", "-m", "change"]);
    let head = git(&worktree, &["rev-parse", "HEAD"]);

    // main moves on again after the branch started.
    let later = land(&repo, "later.txt");
    assert_ne!(later, started);
    assert_ne!(started, first);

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
    let other = state.join("bin/other/codex");
    let same = state.join("bin/same/claude");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    std::fs::create_dir_all(same.parent().unwrap()).unwrap();
    reader(&other);
    reader(&same);
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same)
    .with_review_boundary(pass_through(&state));

    let v = door
        .handle(Some(&worker), "review", json!({"kind": "diff"}), None, true)
        .unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["head"], head, "{v}");
    assert_eq!(
        v["base"], started,
        "the review names the main the branch started from ({started}), not main's tip ({later}): {v}"
    );
    let diff = std::fs::read_to_string(other.with_extension("diff")).unwrap();
    assert!(diff.contains("+the branch's change"), "{diff}");
    assert!(!diff.contains("later.txt"), "{diff}");
    assert!(!diff.contains("newer.txt"), "{diff}");
}
