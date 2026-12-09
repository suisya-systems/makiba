//! Issue 1800: a push notice that asks the secretary for a `pr` record is a duty (`duties`) until
//! that record appears; a held notice never is. Harness as `tests/push_verb.rs`.
//!
//! `makibad` runs in this process on the stand-in base; the door runs in this process too, on the
//! same `state.db`, and is called as a tool (`tool` true), as the secretary's MCP call is. The
//! project `p` is a git repository under a temporary repositories folder whose `main` is pushed
//! to a local bare `origin`: no network. Each test has its own run, worktree and state folder.
//!
//! The test writes `state.db` only before `makibad` starts and through the door afterwards; it
//! waits on the command row `makibad` finishes, read-only (Issue 181).

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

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

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

struct Org {
    task: String,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    secretary: String,
    daemon: Option<Daemon>,
}

/// Stops the daemon when the test ends, passed or failed.
impl Drop for Org {
    fn drop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }
}

/// An `in_use` code run of `task` with a `verified` launch whose worktree is on `makiba/<task>`,
/// made from `main` of the project's repository, and the keys of the secretary and the worker.
fn org(task: &str) -> Org {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let worktree = root.join("workers/p").join(task);
    let gitdir = makiba::daemon::run_repo::dir(&state.join("settings"), task);
    let hooks = state.join("git-hooks");
    makiba::daemon::run_repo::create(
        &root.join("repos/p"),
        &gitdir,
        &worktree,
        &branch,
        "main",
        &hooks,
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
    let _worker = issue_key(
        &w,
        Role::Worker,
        &format!("w-{task}"),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    Org {
        task: task.into(),
        state: state.clone(),
        worktree,
        door: Door::new(
            StateWriter::open(&state.join("state.db")).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        ),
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
        // The first `Resync` handled: `base_resynced` is written last, after the view is rebuilt
        // (spec section 10), so the door's writes cannot race makibad's start writes (Issue 181).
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

    /// `push` called as a tool, with `key`.
    fn push(&self, key: &str) -> Response {
        self.door
            .handle(Some(key), "push", json!({"task": self.task}), None, true)
    }

    /// A commit in the worktree; returns its id.
    fn commit(&self, name: &str) -> String {
        std::fs::write(self.worktree.join(name), name).unwrap();
        git(&self.worktree, &["add", name]);
        git(&self.worktree, &["commit", "-q", "-m", name]);
        git(&self.worktree, &["rev-parse", "HEAD"])
    }

    /// The status of this task's push command once `makibad` has finished it.
    fn finished(&self) -> String {
        let sql = "SELECT status FROM commands WHERE verb = 'push'
                   AND json_extract(args_json, '$.task') = ?1 ORDER BY id DESC LIMIT 1";
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            let s: Option<String> = self
                .conn()
                .and_then(|c| c.query_row(sql, [&self.task], |r| r.get(0)).optional())
                .unwrap_or(None);
            if let Some(s) = s.filter(|s| s != "accepted") {
                return s;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("the push of {} is not finished after {WAIT:?}", self.task);
    }
}

/// The `notice_asks` duties of this task, read from the records.
fn owed(org: &Org) -> Vec<makiba::daemon::duties::Duty> {
    let c = org.conn().unwrap();
    makiba::daemon::duties::read(&c)
        .unwrap()
        .into_iter()
        .filter(|d| d.kind == "notice_asks" && d.task == org.task)
        .collect()
}

/// A push notice asks for a `pr` record: it is a duty (task, notice id, act, judgment) and its
/// kind and act are in the `message_sent` payload; the record of a pull request ends it.
#[test]
fn a_push_notice_that_asks_for_a_pr_record_is_a_duty_until_the_record() {
    let mut org = org("n1");
    org.commit("one.txt");
    org.start();
    assert!(org.push(&org.secretary).is_ok());
    assert_eq!(org.finished(), "done");
    org.stop();
    // The stand-in base cannot verify the launch, so makibad failed the run on its own; the duty
    // is read of a run still open.
    let w = StateWriter::open(&org.state.join("state.db")).unwrap();
    w.conn()
        .execute(
            "UPDATE runs SET status = 'in_use' WHERE task_id = ?1",
            [&org.task],
        )
        .unwrap();
    let c = org.conn().unwrap();
    let (id, kind, act): (i64, String, String) = c
        .query_row(
            "SELECT m.id, json_extract(e.payload_json, '$.ask_kind'),
                    json_extract(e.payload_json, '$.ask_act')
             FROM messages m JOIN events e ON e.id = m.event_id
             WHERE m.kind = 'notice' AND m.recipient = 'secretary'
               AND json_extract(e.payload_json, '$.ask_act') IS NOT NULL",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((kind.as_str(), act.as_str()), ("record_pr", "pr"));
    let duties = owed(&org);
    assert_eq!(duties.len(), 1, "{duties:?}");
    assert!(
        duties[0].record.contains(&format!("notice {id} ")),
        "{duties:?}"
    );
    assert!(duties[0].ends.contains("pr"), "{duties:?}");
    assert!(duties[0].judgment);
    drop(c);
    // The record of the pull request ends it.
    w.append_event(&NewEvent {
        kind: "pr_opened",
        actor: Some("secretary"),
        payload: Some(&json!({"repo": "o/p", "pr": 1, "head": "abc"})),
        run_task_id: Some(&org.task),
        ..Default::default()
    })
    .unwrap();
    assert!(owed(&org).is_empty(), "{:?}", owed(&org));
}

/// A held notice asks nothing, so it is never a duty, whatever else it carries.
#[test]
fn a_held_notice_is_never_a_duty() {
    let org = org("n2");
    let w = StateWriter::open(&org.state.join("state.db")).unwrap();
    let event = w
        .append_event(&NewEvent {
            kind: "message_sent",
            actor: Some("makibad"),
            payload: Some(&json!({"held": true, "ask_kind": "record_pr", "ask_act": "pr"})),
            run_task_id: Some(&org.task),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO messages (event_id, sender, recipient, kind, run_id, body)
             VALUES (?1, 'makibad', 'secretary', 'notice',
                     (SELECT id FROM runs WHERE task_id = ?2), 'held')",
            rusqlite::params![event, org.task],
        )
        .unwrap();
    assert!(owed(&org).is_empty(), "{:?}", owed(&org));
}
