//! Issue 839 (follow-up of Issue 794): since `resume` replaces, two failed launches of a replaced
//! range's runs pause the range whose resume replaced it, through `acting()` (goal G2: the flow of
//! work does not wait for the person's turn).
//!
//! Range P of `p` is paused and range A active, with two queued runs whose launches will fail. The
//! person resumes P through the door: A ends as `replaced`. Then makibad runs in this process on
//! `Local` (no door, so no Unix socket is needed): each launch fails at `planned`, since the
//! project has no repository, and the second failure in a row pauses P, the range A answers to
//! now, while A stays as it ended.

mod common;

use common::local::Local;
use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

/// One scratch root for the places of spec section 2, kept for the life of the process.
fn setup() -> PathBuf {
    static ONCE: Once = Once::new();
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("makiba-839-{}", std::process::id()));
    ONCE.call_once(|| {
        std::fs::create_dir_all(root.join("repos")).unwrap();
        // SAFETY: the one test calls this before it starts a thread.
        unsafe {
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            // No `gh` is reached: a read of the resumed range fails at once.
            std::env::set_var("MAKIBA_GH", root.join("no-gh"));
            std::env::set_var(
                "MAKIBA_FAKE_AGENT",
                json!(["/nonexistent/makiba-agent", "record"]).to_string(),
            );
        }
    });
    root
}

/// A range of `p` at `status` (`active` or `paused`), approved, with `at_once` 4.
fn range(w: &StateWriter, status: &str) -> i64 {
    w.conn()
        .execute(
            "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                 proposed_by, status, approval_mode, approved_by, approved_at)
             VALUES ((SELECT id FROM projects WHERE slug = 'p'), '[5]', 4, 4, 'Do it.',
                     'secretary', ?1, 'human', 'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            [status],
        )
        .unwrap();
    w.conn().last_insert_rowid()
}

/// A queued run `task` of range `range`, with its `code` launch at `planned`.
fn queued(w: &StateWriter, task: &str, range: i64, work: &Path) {
    w.upsert_run(&RunUpsert {
        task_id: task,
        project_slug: "p",
        title: Some("A task"),
        status: Some("queued"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute(
            "UPDATE runs SET range_id = ?2 WHERE task_id = ?1",
            params![task, range],
        )
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'spawn-' || ?1, 'code',
                     'fake', 'the brief', ?2, 'planned')",
            params![task, work.join(task).to_string_lossy()],
        )
        .unwrap();
}

fn db(dir: &Path) -> Connection {
    Connection::open_with_flags(dir.join("state.db"), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

fn status(c: &Connection, id: i64) -> (String, Option<String>) {
    c.query_row(
        "SELECT status, ended_reason FROM ranges WHERE id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .unwrap()
}

/// The count of rows `sql` counts.
fn count(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn two_failed_launches_of_a_range_a_resume_replaced_pause_the_resumed_range() {
    let root = setup();
    let tmp = tempfile::tempdir().unwrap();
    let dir = std::fs::canonicalize(tmp.path()).unwrap().join("state");
    std::fs::create_dir_all(&dir).unwrap();
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();

    let w = StateWriter::open(&dir.join("state.db")).unwrap();
    w.ensure_project("p", None, None).unwrap();
    let p = range(&w, "paused");
    let a = range(&w, "active");
    queued(&w, "a-1", a, &work);
    queued(&w, "a-2", a, &work);
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let v = door
        .handle(
            Some(&person),
            "range",
            json!({"action": "resume", "id": p}),
            None,
            false,
        )
        .unwrap_or_else(|e| panic!("resume {p} beside active {a}: {e:?}"));
    assert_eq!(v["replaced"], json!([a]), "{v}");
    drop(door);
    {
        let c = db(&dir);
        assert_eq!(status(&c, a), ("ended".into(), Some("replaced".into())));
        assert_eq!(status(&c, p), ("active".into(), None));
    }

    let local = Local::new();
    let daemon_dir = dir.clone();
    std::thread::spawn(move || makibad::run(&daemon_dir, &|| Box::new(local.clone())));

    // The mark: both launches recorded as failed. The cap only guards a hang.
    let until = Instant::now() + Duration::from_secs(60);
    let failed = || {
        count(
            &db(&dir),
            "SELECT count(*) FROM events WHERE kind = 'worker_spawn_failed'",
        )
    };
    while failed() < 2 {
        assert!(Instant::now() < until, "the two launches did not fail");
        std::thread::sleep(Duration::from_millis(25));
    }

    // The failure and the belt's pause are written in one transaction (verify::fail).
    let c = db(&dir);
    assert_eq!(status(&c, p), ("paused".into(), None), "the resumed range");
    assert_eq!(
        status(&c, a),
        ("ended".into(), Some("replaced".into())),
        "the replaced range stays as it ended"
    );
    let mut q = c
        .prepare("SELECT actor, payload_json FROM events WHERE kind = 'range_paused' ORDER BY id")
        .unwrap();
    let paused: Vec<(String, Value)> = q
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                serde_json::from_str(&r.get::<_, String>(1)?).unwrap(),
            ))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(paused.len(), 1, "{paused:?}");
    assert_eq!(paused[0].0, "makibad");
    assert_eq!(paused[0].1["range_id"], json!(p), "{paused:?}");
    assert!(
        paused[0].1["reason"]
            .as_str()
            .is_some_and(|r| r.contains("two launches of the range failed in a row")),
        "{paused:?}"
    );
}
