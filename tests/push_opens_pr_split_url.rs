//! Issue 1575: a pull request is opened only in the repository the push went to. With a push URL
//! of origin's own that is not that repository, no pull request is read or sent at GitHub: the commit
//! messages would be published where the commits are not, from whatever branch of that name is
//! there. The push's notice is then as before.
//!
//! The project's origin URL names `o/split`, mapped to a local bare repository; its push URL is
//! another one. `gh` is a stand-in (`MAKIBA_GH`) that logs every call. `makibad` runs in this
//! process; the test waits on the push's recorded end. No network and no socket.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(60);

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

fn commit_in(dir: &Path, msg: &str, file: &str) -> String {
    std::fs::write(dir.join(file), msg).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

fn read<T: rusqlite::types::FromSql>(state: &Path, sql: &str) -> Option<T> {
    Connection::open_with_flags(state.join("state.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|c| c.query_row(sql, [], |r| r.get(0)))
        .ok()
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < until, "{what} is not there after {WAIT:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn a_push_url_of_another_repository_opens_nothing() {
    let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    for d in ["repos", "workers", "docs", "state"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let calls = root.join("calls");
    let gh = root.join("gh");
    common::exe::write(
        &gh,
        "#!/bin/sh\necho \"$*\" >> \"$FAKE_GH_CALLS\"\necho '[]'\n",
    );
    // SAFETY: the only test of this process, before it starts a thread.
    unsafe {
        std::env::set_var("MAKIBA_GH", &gh);
        std::env::set_var("FAKE_GH_CALLS", &calls);
        std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
        std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
    }
    let fetched = root.join("fetched.git");
    let pushed = root.join("pushed.git");
    for bare in [&fetched, &pushed] {
        git(&root, &["init", "-q", "--bare", &bare.to_string_lossy()]);
    }
    let url = "https://github.com/o/split";
    let clone = root.join("repos/split");
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    commit_in(&clone, "first", "file.txt");
    git(&clone, &["remote", "add", "origin", url]);
    let instead = format!("url.{}.insteadOf", fetched.display());
    git(&clone, &["config", &instead, url]);
    git(&clone, &["push", "-q", "origin", "main"]);
    git(&clone, &["push", "-q", &pushed.to_string_lossy(), "main"]);
    git(&clone, &["fetch", "-q", "origin"]);
    git(
        &clone,
        &["config", "remote.origin.pushurl", &pushed.to_string_lossy()],
    );
    let state = root.join("state");
    let worktree = root.join("workers/split");
    makiba::daemon::run_repo::create(
        &clone,
        &makiba::daemon::run_repo::dir(&state.join("settings"), "split"),
        &worktree,
        "makiba/split",
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: "split",
            project_slug: "split",
            status: Some("in_use"),
            branch: Some("makiba/split"),
            issue_refs: Some(&["split#7"]),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute("UPDATE projects SET origin_url = ?1", [url])
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, 'split-s1', 'code', 'fake', 'the brief', ?2, 'verified')",
            rusqlite::params![run, worktree.to_string_lossy()],
        )
        .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let head = commit_in(&worktree, "One change", "file1.txt");

    let stop = Arc::new(AtomicBool::new(false));
    let (dir, flag) = (state.clone(), stop.clone());
    let daemon =
        std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
    wait("makibad's first Resync", || {
        read::<i64>(
            &state,
            "SELECT 1 FROM events WHERE kind = 'base_resynced' LIMIT 1",
        )
        .is_some()
    });
    let r = door.handle(
        Some(&secretary),
        "push",
        json!({"task": "split"}),
        None,
        true,
    );
    assert!(r.is_ok(), "push: {r:?}");
    let status = || {
        read::<String>(&state, "SELECT status FROM commands WHERE verb = 'push'")
            .filter(|s| s != "accepted")
    };
    wait("the push", || status().is_some());
    stop.store(true, Ordering::SeqCst);
    let _ = daemon.join();

    assert_eq!(status().as_deref(), Some("done"));
    assert_eq!(
        git(&pushed, &["rev-parse", "refs/heads/makiba/split"]),
        head
    );
    assert_eq!(
        read::<i64>(
            &state,
            "SELECT count(*) FROM events WHERE kind = 'pr_open_attempted'"
        ),
        Some(0)
    );
    // makibad's other passes read the branch's rules through gh; no call is about pull requests.
    let called = std::fs::read_to_string(&calls).unwrap_or_default();
    assert!(!called.contains("/pulls"), "{called}");
    assert_eq!(
        read::<String>(
            &state,
            "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = 'secretary'
               AND body LIKE '%pushed to origin at%'"
        ),
        Some(format!(
            "The branch makiba/split of split is pushed to origin at {head}. Record it with pr \
             (opened or pushed) and this head."
        ))
    );
}
