//! Issue 1809: after an `update` the secretary called, `makibad` records the new head of a
//! followed pull request itself when the run's newest recorded head is the update's old head,
//! so the head is watched with no step of the secretary. A branch with no recorded pull request,
//! or one recorded at another head, is not recorded.
//!
//! The world is `tests/worker_told_1642.rs`'s: one `state.db`, the project `p` with a local bare
//! `origin`, one code run per case; `main` moves at origin; `gh` is a stand-in that fails.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::prwatch;
use makiba::db::writer::{RunUpsert, StateWriter};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::json;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// A hang watchdog only: the test waits for the commands' ends.
const WAIT: Duration = Duration::from_secs(60);

/// What is recorded for the case's run before the update.
#[derive(Clone, Copy, PartialEq)]
enum Recorded {
    /// No pull request.
    Nothing,
    /// A pull request, at the branch's head: the update's old head.
    AtOld,
    /// A pull request, at another head than the update's old head.
    Elsewhere,
}

const CASES: [(&str, Recorded); 3] = [
    ("followed", Recorded::AtOld),
    ("none", Recorded::Nothing),
    ("elsewhere", Recorded::Elsewhere),
];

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

/// A commit writing `text` to `name` in `dir`; its id.
fn commit_in(dir: &Path, name: &str, text: &str) -> String {
    std::fs::write(dir.join(name), text).unwrap();
    git(dir, &["add", name]);
    git(dir, &["commit", "-q", "-m", name]);
    git(dir, &["rev-parse", "HEAD"])
}

/// The command's status and error kind.
fn command(c: &Connection, id: i64) -> (String, Option<String>) {
    c.query_row(
        "SELECT status, error_kind FROM commands WHERE id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .unwrap()
}

/// `makibad`'s notices to `recipient` about `task`: each body and whether it is held.
fn notices(c: &Connection, task: &str, recipient: &str) -> Vec<(String, bool)> {
    let mut q = c
        .prepare(
            "SELECT m.body, COALESCE(json_extract(e.payload_json, '$.held'), 0)
             FROM messages m JOIN events e ON e.id = m.event_id JOIN runs r ON r.id = m.run_id
             WHERE m.kind = 'notice' AND m.sender = 'makibad'
               AND m.recipient = ?2 AND r.task_id = ?1 ORDER BY m.id",
        )
        .unwrap();
    q.query_map([task, recipient], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn newest(c: &Connection, task: &str) -> Option<String> {
    c.query_row(
        "SELECT json_extract(e.payload_json, '$.head_oid') FROM events e
         JOIN runs u ON u.id = e.run_id
         WHERE u.task_id = ?1 AND e.kind IN ('pr_opened', 'fix_pushed')
         ORDER BY e.id DESC LIMIT 1",
        [task],
        |q| q.get(0),
    )
    .optional()
    .unwrap()
}

#[test]
fn makibad_records_the_head_after_the_secretarys_update() {
    let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    for d in ["repos", "workers", "docs"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let gh = root.join("gh");
    common::exe::write(&gh, "#!/bin/sh\nexit 1\n");
    // SAFETY: set before any thread of this test starts; this file has one test.
    unsafe {
        std::env::set_var("MAKIBA_GH", &gh);
        std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
        std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
    }
    let repo = root.join("repos/p");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    commit_in(&repo, "shared.txt", "base\n");
    let origin = root.join("origin.git");
    git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    git(
        &origin,
        &["fetch", "-q", &repo.to_string_lossy(), "main:main"],
    );
    git(
        &repo,
        &["remote", "add", "origin", &origin.to_string_lossy()],
    );
    git(&repo, &["fetch", "-q", "origin"]);

    let state = root.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let mut commands = Vec::new();
    let mut olds = Vec::new();
    for (pr, (task, recorded)) in (1_i64..).zip(CASES) {
        let branch = format!("makiba/{task}");
        let worktree = root.join("workers/p").join(task);
        makiba::daemon::run_repo::create(
            &repo,
            &makiba::daemon::run_repo::dir(&state.join("settings"), task),
            &worktree,
            &branch,
            "main",
            &state.join("git-hooks"),
        )
        .unwrap();
        let head = commit_in(&worktree, &format!("{task}.txt"), &format!("{task}\n"));
        olds.push(head.clone());
        git(
            &origin,
            &[
                "fetch",
                "-q",
                &worktree.to_string_lossy(),
                &format!("{branch}:refs/heads/{branch}"),
            ],
        );
        let run = w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                status: Some("review"),
                branch: Some(&branch),
                ..Default::default()
            })
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
                rusqlite::params![run, format!("{task}-s1"), worktree.to_string_lossy()],
            )
            .unwrap();
        match recorded {
            Recorded::Nothing => {}
            Recorded::AtOld => {
                prwatch::register(&w, "pr_opened", task, "o/p", pr, &head).unwrap();
            }
            Recorded::Elsewhere => {
                prwatch::register(&w, "pr_opened", task, "o/p", pr, &"a".repeat(40)).unwrap();
            }
        }
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json) VALUES ('secretary', 'update', ?1)",
                [json!({"task": task, "base": "main"}).to_string()],
            )
            .unwrap();
        commands.push(w.conn().last_insert_rowid());
    }
    drop(w);

    // main moves at origin, as when a pull request lands.
    let author = root.join("author");
    git(
        &root,
        &[
            "clone",
            "-q",
            &origin.to_string_lossy(),
            &author.to_string_lossy(),
        ],
    );
    commit_in(&author, "shared.txt", "landed\n");
    git(
        &origin,
        &["fetch", "-q", &author.to_string_lossy(), "main:main"],
    );

    makibad::process_knowledge();
    let stop = Arc::new(AtomicBool::new(false));
    let (dir, flag) = (state.clone(), stop.clone());
    let daemon =
        std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
    let c = Connection::open_with_flags(state.join("state.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap();
    c.busy_timeout(WAIT).unwrap();
    let until = Instant::now() + WAIT;
    while commands.iter().any(|id| command(&c, *id).0 == "accepted") {
        assert!(Instant::now() < until, "the updates did not end");
        std::thread::sleep(Duration::from_millis(25));
    }
    stop.store(true, Ordering::SeqCst);
    let _ = daemon.join();

    for ((task, recorded), old) in CASES.iter().zip(&olds) {
        let new = git(
            &origin,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/heads/makiba/{task}"),
            ],
        );
        assert_ne!(&new, old, "{task}: the update pushed a new head");
        let said: Vec<String> = notices(&c, task, "secretary")
            .into_iter()
            .map(|n| n.0)
            .filter(|b| b.starts_with(&format!("The branch makiba/{task} ")))
            .collect();
        assert_eq!(said.len(), 1, "{task}: one notice of the update: {said:?}");
        match recorded {
            Recorded::AtOld => {
                assert_eq!(newest(&c, task), Some(new), "{task}: recorded");
                // A clean merge of the base is no fix: it must not consume the fix budget.
                let merge: Option<i64> = c
                    .query_row(
                        "SELECT json_extract(e.payload_json, '$.base_merge') FROM events e
                         JOIN runs u ON u.id = e.run_id
                         WHERE u.task_id = ?1 AND e.kind = 'fix_pushed'
                         ORDER BY e.id DESC LIMIT 1",
                        [task],
                        |q| q.get(0),
                    )
                    .unwrap();
                assert_eq!(merge, Some(1), "{task}: recorded as a base merge");
                assert!(
                    said[0].contains("makibad recorded it"),
                    "{task}: {}",
                    said[0]
                );
                assert!(
                    !said[0].contains("Record it with pr pushed"),
                    "{task}: {}",
                    said[0]
                );
            }
            Recorded::Nothing => {
                assert_eq!(newest(&c, task), None, "{task}: nothing is recorded");
                assert!(
                    said[0].contains("Record it with pr pushed"),
                    "{task}: {}",
                    said[0]
                );
            }
            Recorded::Elsewhere => {
                assert_eq!(
                    newest(&c, task),
                    Some("a".repeat(40)),
                    "{task}: another head is not overwritten"
                );
                assert!(
                    said[0].contains("Record it with pr pushed"),
                    "{task}: {}",
                    said[0]
                );
            }
        }
    }
}

/// The step moved into makibad leaves the prompts: the skill that walks the secretary through an
/// update no longer tells it to record the head unconditionally.
#[test]
fn the_update_skill_leaves_the_record_to_makibad() {
    let skill = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/update-branch/SKILL.md"),
    )
    .unwrap();
    assert!(
        !skill.contains("Record the head the notice names"),
        "the skill still tells the secretary to record the head after every update"
    );
    assert!(
        !skill.contains("`state` `pushed`"),
        "the skill still has a step that calls pr pushed after update"
    );
}
