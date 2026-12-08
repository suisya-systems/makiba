//! Issue 1642: `makibad` tells the worker about its branch update or conflict itself, in the
//! transaction of the update's end, so the secretary no longer relays it by hand.
//!
//! The world: one `state.db`, the project `p` whose repository sits under a temporary repositories
//! folder with a local bare `origin`, and one code run per case, in `review`, its branch at
//! origin. Then `main` moves at origin, the `update` commands are written as the door and the PR
//! watch write them, and `makibad` runs in this process until each has ended. `gh` is a stand-in
//! that fails, so the PR watch concludes nothing. No network, no socket.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::prwatch;
use makiba::db::writer::{RunUpsert, StateWriter};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// A hang watchdog only: the test waits for the commands' ends.
const WAIT: Duration = Duration::from_secs(60);
/// What every notice of this Issue to a worker ends with.
const IN_PLACE: &str = "makibad tells you this in the secretary's place.";
const TOLD: &str = "makibad told the worker";

struct Case {
    task: &'static str,
    /// The run's status when the update ends.
    run: &'static str,
    /// An update `makibad` started on its readiness judgement; else the secretary's.
    readiness: bool,
    /// The branch changes the line `main` changes.
    conflicts: bool,
    /// The pull request is recorded at a newer head than the one judged, so the update's head is
    /// not recorded.
    moved: bool,
}

const fn case(task: &'static str, readiness: bool, conflicts: bool) -> Case {
    Case {
        task,
        run: "review",
        readiness,
        conflicts,
        moved: false,
    }
}

const CASES: [Case; 6] = [
    case("clean", false, false),
    case("conflict", false, true),
    case("auto-clean", true, false),
    case("auto-conflict", true, true),
    Case {
        moved: true,
        ..case("auto-moved", true, false)
    },
    Case {
        run: "completed",
        ..case("closed", true, false)
    },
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

#[test]
fn makibad_tells_the_worker_about_its_update_or_conflict() {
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
    for (pr, case) in (1_i64..).zip(&CASES) {
        let task = case.task;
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
        let file = if case.conflicts {
            "shared.txt".to_string()
        } else {
            format!("{task}.txt")
        };
        let head = commit_in(&worktree, &file, &format!("{task}\n"));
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
                status: Some(case.run),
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
        let (actor, args) = if case.readiness {
            prwatch::register(&w, "pr_opened", task, "o/p", pr, &head).unwrap();
            if case.moved {
                prwatch::register(&w, "fix_pushed", task, "o/p", pr, &"a".repeat(40)).unwrap();
            }
            let args = json!({"task": task, "base": "main", "repo": "o/p", "pr": pr,
                              "head": head, "readiness": 1});
            ("makibad", args)
        } else {
            ("secretary", json!({"task": task, "base": "main"}))
        };
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json) VALUES (?1, 'update', ?2)",
                rusqlite::params![actor, args.to_string()],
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

    for (case, id) in CASES.iter().zip(commands) {
        let task = case.task;
        let said: Vec<(String, bool)> = notices(&c, task, "secretary")
            .into_iter()
            .filter(|(b, _)| {
                b.starts_with(&format!("The branch makiba/{task} "))
                    || b.starts_with(&format!("The update of {task} "))
            })
            .collect();
        assert_eq!(said.len(), 1, "{task}: one notice of the update: {said:?}");
        let (secretary, held) = &said[0];
        let worker: Vec<String> = notices(&c, task, &format!("w-{task}"))
            .into_iter()
            .map(|n| n.0)
            .filter(|b| b.ends_with(IN_PLACE))
            .collect();
        let want = if case.conflicts {
            ("failed".to_string(), Some("conflict".to_string()))
        } else {
            ("done".to_string(), None)
        };
        assert_eq!(command(&c, id), want, "{task}: the command's end");
        let status: String = c
            .query_row("SELECT status FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .unwrap();

        if case.run == "completed" {
            assert!(worker.is_empty(), "{task}: a closed run is told nothing");
            assert!(
                secretary.contains("tell the worker to run git fetch origin") && !held,
                "{task}: the secretary is asked as before: {secretary}"
            );
            assert_eq!(status, "completed", "{task}");
            continue;
        }
        assert_eq!(
            worker.len(),
            1,
            "{task}: one notice to the worker: {worker:?}"
        );
        // The run is at work again until its report, as after the secretary's send. What the
        // stand-in base then makes of a run at work with no terminal is not this test's.
        assert_ne!(status, "review", "{task}: the run is sent back to work");
        assert!(
            secretary.contains(TOLD),
            "{task}: the secretary is told not to send it: {secretary}"
        );
        assert!(
            !secretary.contains("tell the worker to run"),
            "{task}: {secretary}"
        );
        let branch = format!("makiba/{task}");
        if case.conflicts {
            for part in [
                "conflicts in shared.txt".to_string(),
                format!("git merge origin/{branch}"),
                "git merge origin/main".to_string(),
                "report done".to_string(),
            ] {
                assert!(worker[0].contains(&part), "{task}: {part}: {}", worker[0]);
            }
        } else {
            let new = git(
                &origin,
                &["rev-parse", "--verify", &format!("refs/heads/{branch}")],
            );
            for part in [
                format!("git merge --ff-only origin/{branch}"),
                format!("fast-forwarded to {new}, nothing committed"),
            ] {
                assert!(worker[0].contains(&part), "{task}: {part}: {}", worker[0]);
            }
        }
        // Held only where nothing is asked of the secretary now: an update makibad started
        // whose end it need not record. The secretary's own call waits for its end.
        assert_eq!(
            *held,
            case.readiness && !case.moved,
            "{task}: held: {secretary}"
        );
        if case.moved {
            assert!(
                secretary.contains("record it with pr pushed"),
                "{task}: the record is still asked: {secretary}"
            );
        }
    }
}
