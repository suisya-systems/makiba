//! Issue 2026: a declared test cannot change once its test commit is at origin, so makibad's own
//! first push of a reported test commit alone does not go while another open, unlanded run of the
//! project plans, in its design's `Files:` list, to change some of the same files. The push is
//! handed to the secretary (the command `rejected`, nothing at origin, a notice naming the shared
//! files and the other task), and the secretary's own push sends it. A commit already at origin
//! (a push replayed after a restart) is not refused; a branch at origin that does not hold it is.
//! A design that shares nothing, or another run that landed or was abandoned, holds nothing.
//!
//! The world is that of tests/serial_shared_folders_1845.rs: several code runs of one project, the
//! project's clone with an origin URL mapped to a local bare origin, and a `gh` stand-in that
//! answers nothing. Design notes are the workers' answered design review commands. `makibad` runs
//! in this process; a case waits on a record. No network and no socket.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{Role, worker_agent_id};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(60);

const STAND_IN: &str = "#!/bin/sh\necho \"unexpected call: $*\" >&2; exit 1\n";

/// The organization's folders and the stand-in, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        common::makibad::process_knowledge();
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs", "share"] {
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
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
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

fn commit_in(dir: &Path, msg: &str, files: &[(&str, &str)]) -> String {
    for (file, text) in files {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        git(dir, &["add", file]);
    }
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// A project `<name>` with its clone and its bare origin, and the tasks `task` makes of it.
struct Org {
    name: String,
    origin: PathBuf,
    state: PathBuf,
    door: Door,
    secretary: String,
    daemon: Option<Daemon>,
}

/// A code run of the project in review, on `makiba/<id>`.
struct Task {
    id: String,
    worktree: PathBuf,
    worker: String,
}

impl Drop for Org {
    fn drop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }
}

fn org(name: &str) -> Org {
    let root = root();
    let origin = root.join(format!("origin-{name}.git"));
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    let url = format!("https://github.com/o/{name}");
    let clone = root.join("repos").join(name);
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    commit_in(&clone, "first", &[("src/lib.rs", "pub fn f() {}\n")]);
    git(&clone, &["remote", "add", "origin", &url]);
    git(
        &clone,
        &[
            "config",
            &format!("url.{}.insteadOf", origin.display()),
            &url,
        ],
    );
    git(&clone, &["push", "-q", "origin", "main"]);
    git(&clone, &["fetch", "-q", "origin"]);
    let state = root.join(format!("state-{name}"));
    std::fs::create_dir_all(&state).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    Org {
        name: name.into(),
        origin,
        state,
        door: Door::new(w, Arc::new(Stub::new()), "fake".into()),
        secretary,
        daemon: None,
    }
}

impl Org {
    fn task(&self, short: &str) -> Task {
        let id = format!("{}-{short}", self.name);
        let worktree = root().join("workers").join(&id);
        let clone = root().join("repos").join(&self.name);
        let branch = format!("makiba/{id}");
        makiba::daemon::run_repo::create(
            &clone,
            &makiba::daemon::run_repo::dir(&self.state.join("settings"), &id),
            &worktree,
            &branch,
            "main",
            &self.state.join("git-hooks"),
        )
        .unwrap();
        let w = self.write();
        let run = w
            .upsert_run(&RunUpsert {
                task_id: &id,
                project_slug: &self.name,
                status: Some("review"),
                branch: Some(&branch),
                ..Default::default()
            })
            .unwrap();
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [&self.name, &format!("https://github.com/o/{}", self.name)],
            )
            .unwrap();
        w.append_event(&NewEvent {
            kind: "config_set",
            actor: Some("person"),
            payload: Some(
                &json!({"project": self.name, "key": "merge_approval_mode", "value": "human"}),
            ),
            ..Default::default()
        })
        .unwrap();
        let spawn = format!("{id}-s1");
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
            &worker_agent_id(&id),
            Some(run),
            Some(&spawn),
        )
        .unwrap();
        Task {
            id,
            worktree,
            worker,
        }
    }

    fn write(&self) -> StateWriter {
        StateWriter::open(&self.state.join("state.db")).unwrap()
    }

    fn conn(&self) -> Option<Connection> {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .ok()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn()
            .and_then(|c| c.query_row(sql, [], |r| r.get(0)).ok())
            .unwrap_or(0)
    }

    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.state.clone(), stop.clone());
        let d =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
        self.daemon = Some((stop, d));
        wait("makibad's first Resync", || {
            self.count("SELECT count(*) FROM events WHERE kind = 'base_resynced'") > 0
        });
    }

    /// `t`'s answered design review, whose note lists `files`.
    fn design(&self, t: &Task, files: &[&str]) {
        let list: String = files.iter().map(|f| format!("- {f}\n")).collect();
        self.write()
            .conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, args_json, result_json)
                 VALUES (?1, 'review', 'done', ?2, ?3)",
                rusqlite::params![
                    worker_agent_id(&t.id),
                    json!({"kind": "design", "note": format!("Name them.\n\nFiles:\n{list}")})
                        .to_string(),
                    json!({"result": {"kind": "design", "verdict": "passed"}}).to_string()
                ],
            )
            .unwrap();
    }

    /// `t`'s done report naming `head`, and the command of makibad's own push it starts.
    fn report(&self, t: &Task, head: &str) -> i64 {
        let r = self.door.handle(
            Some(&t.worker),
            "report",
            json!({"state": "done", "task": t.id,
                   "text": format!("test commit {head}: the declared test fails without the change."),
                   "lessons": "Lessons: none matched"}),
            None,
            true,
        );
        assert!(r.is_ok(), "report: {r:?}");
        let id = self.count(&format!(
            "SELECT max(id) FROM commands WHERE verb = 'push' AND actor = 'makibad'
               AND json_extract(args_json, '$.task') = '{}'",
            t.id
        ));
        assert!(id > 0, "makibad recorded no push of its own for {}", t.id);
        id
    }

    /// The secretary's push of `head` of `t`, and the command's id.
    fn push_head(&self, t: &Task, head: &str) -> i64 {
        let r = self.door.handle(
            Some(&self.secretary),
            "push",
            json!({"task": t.id, "head": head}),
            None,
            true,
        );
        assert!(r.is_ok(), "push: {r:?}");
        self.count("SELECT max(id) FROM commands")
    }

    fn status_of(&self, command: i64) -> String {
        self.conn()
            .unwrap()
            .query_row(
                "SELECT status FROM commands WHERE id = ?1",
                [command],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// Wait for `command` to end, and return how it did.
    fn ended(&self, command: i64) -> String {
        wait("the command's end", || {
            self.status_of(command) != "accepted"
        });
        self.status_of(command)
    }

    fn skipped(&self, command: i64) -> String {
        self.conn()
            .unwrap()
            .query_row(
                "SELECT COALESCE(json_extract(result_json, '$.skipped'), '') FROM commands
                 WHERE id = ?1",
                [command],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn at_origin(&self, t: &Task) -> Option<String> {
        let out = Command::new("git")
            .arg("--git-dir")
            .arg(&self.origin)
            .args(["rev-parse", "--verify", "-q"])
            .arg(format!("refs/heads/makiba/{}", t.id))
            .output()
            .unwrap();
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Put `commit` at origin as `t`'s branch, as a push made outside this world.
    fn put_at_origin(&self, t: &Task, commit: &str) {
        git(
            &t.worktree,
            &[
                "push",
                "-q",
                &self.origin.to_string_lossy(),
                &format!("{commit}:refs/heads/makiba/{}", t.id),
            ],
        );
    }

    /// makibad's notices to the secretary about `t`, in order.
    fn notices(&self, t: &Task) -> Vec<String> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT m.body FROM messages m
                 WHERE m.kind = 'notice' AND m.sender = 'makibad' AND m.recipient = 'secretary'
                   AND m.run_id = (SELECT id FROM runs WHERE task_id = ?1)
                 ORDER BY m.id",
            )
            .unwrap();
        q.query_map([&t.id], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn event(&self, t: &Task, kind: &str, payload: Value) {
        self.write()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some(&t.id),
                ..Default::default()
            })
            .unwrap();
    }

    fn abandon(&self, t: &Task) {
        self.write()
            .upsert_run(&RunUpsert {
                task_id: &t.id,
                project_slug: &self.name,
                status: Some("abandoned"),
                ..Default::default()
            })
            .unwrap();
    }

    /// makibad's own push of `t`'s test commit went: done, at origin.
    fn pushed(&self, t: &Task, head: &str) {
        let command = self.report(t, head);
        assert_eq!(
            self.ended(command),
            "done",
            "{}: {}",
            t.id,
            self.skipped(command)
        );
        assert_eq!(self.at_origin(t).as_deref(), Some(head), "{}", t.id);
    }

    /// makibad's own push of `t`'s test commit was handed to the secretary: rejected, origin's
    /// branch as it was, and the reason names `other` and `file`. The command's id.
    fn handed_back(&self, t: &Task, head: &str, other: &Task, file: &str) -> i64 {
        let before = self.at_origin(t);
        let command = self.report(t, head);
        assert_eq!(self.ended(command), "rejected", "{}", t.id);
        assert_eq!(self.at_origin(t), before, "{} went to origin", t.id);
        let why = self.skipped(command);
        assert!(why.contains(&other.id), "{why}");
        assert!(why.contains(file), "{why}");
        command
    }
}

/// `t`'s test commit alone: its declared test.
fn test_commit(t: &Task) -> String {
    let file = format!("tests/{}.rs", t.id.replace('-', "_"));
    commit_in(
        &t.worktree,
        &format!("Widgets name their owner\n\nAcceptance-Test: {file}"),
        &[(&file, "#[test]\nfn widgets() {}\n")],
    )
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < until, "{what} is not there after {WAIT:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn a_reported_test_commit_whose_design_overlaps_an_open_run_is_handed_to_the_secretary() {
    let mut o = org("overlap");
    let (a, b) = (o.task("a"), o.task("b"));
    o.design(&a, &["src/daemon/", "src/lines.rs"]);
    o.design(&b, &["src/lines.rs", "tests/b.rs"]);
    let h = test_commit(&b);
    o.start();
    o.handed_back(&b, &h, &a, "src/lines.rs");
    let notices = o.notices(&b);
    assert_eq!(notices.len(), 1, "{notices:?}");
    let said = &notices[0];
    assert!(
        said.starts_with(&format!(
            "makibad did not push the head {h} that {} reported done",
            b.id
        )),
        "{said}"
    );
    assert!(said.contains(&a.id), "{said}");
    assert!(said.contains("src/lines.rs"), "{said}");
    // The secretary's answer: its own push sends it.
    let push = o.push_head(&b, &h);
    assert_eq!(o.ended(push), "done");
    assert_eq!(o.at_origin(&b).as_deref(), Some(h.as_str()));
}

#[test]
fn a_folder_entry_overlaps_a_file_under_it() {
    let mut o = org("folder");
    let (a, b) = (o.task("a"), o.task("b"));
    o.design(&a, &["src/daemon/"]);
    o.design(&b, &["src/daemon/push.rs"]);
    let h = test_commit(&b);
    o.start();
    o.handed_back(&b, &h, &a, "src/daemon/push.rs");
}

#[test]
fn a_branch_at_origin_without_the_test_commit_is_still_refused() {
    let mut o = org("atbase");
    let (a, b) = (o.task("a"), o.task("b"));
    o.design(&a, &["src/lines.rs"]);
    o.design(&b, &["src/lines.rs"]);
    let main = git(&b.worktree, &["rev-parse", "HEAD"]);
    o.put_at_origin(&b, &main);
    let h = test_commit(&b);
    o.start();
    o.handed_back(&b, &h, &a, "src/lines.rs");
    assert_eq!(o.at_origin(&b), Some(main));
}

#[test]
fn a_replayed_push_already_at_origin_is_not_refused() {
    let mut o = org("replayed");
    let (a, b) = (o.task("a"), o.task("b"));
    o.design(&a, &["src/lines.rs"]);
    o.design(&b, &["src/lines.rs"]);
    let h = test_commit(&b);
    // As a push that reached origin before makibad restarted, with nothing recorded.
    o.put_at_origin(&b, &h);
    o.start();
    o.pushed(&b, &h);
    assert_eq!(
        o.count(&format!(
            "SELECT count(*) FROM events WHERE kind = 'branch_pushed'
               AND json_extract(payload_json, '$.head') = '{h}'"
        )),
        1
    );
}

#[test]
fn no_overlap_or_a_landed_or_closed_other_lets_makibads_push_go() {
    let mut o = org("goes");
    let (a, b, c, d, e) = (
        o.task("a"),
        o.task("b"),
        o.task("c"),
        o.task("d"),
        o.task("e"),
    );
    o.design(&a, &["src/lines.rs"]);
    o.design(&b, &["src/lib.rs", "tests/b.rs"]);
    o.design(&c, &["src/lines.rs"]);
    o.design(&d, &["src/daemon/push.rs"]);
    o.design(&e, &["src/daemon/push.rs"]);
    let (hb, hc, hd) = (test_commit(&b), test_commit(&c), test_commit(&d));
    o.start();
    // Nothing shared with any other.
    o.pushed(&b, &hb);
    // The other that shares src/lines.rs has landed.
    o.event(
        &a,
        "pr_merged",
        json!({"repo": format!("o/{}", o.name), "pr": 1}),
    );
    o.pushed(&c, &hc);
    // The other that shares src/daemon/push.rs was abandoned.
    o.abandon(&e);
    o.pushed(&d, &hd);
}
