//! Issue 1845, what the records say of who holds. An update that waits would send a merge commit
//! the worker never saw: the head the worker reported is the one that waits, so it raises no
//! `unpushed_head`. An update that `makibad` pushed and had not recorded when it stopped finds
//! origin holding it: what the default branch says of that head is recorded, and a head that
//! cannot be judged holds. A pull request recorded again after a close holds again.
//!
//! The world is that of tests/serial_shared_folders_1845.rs.

#![allow(dead_code)]

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::anomalies::Anomalies;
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
    repo: String,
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
    commit_in(
        &clone,
        "first",
        &[
            ("src/lib.rs", "pub fn f() {}\n"),
            (".github/serial-folders", "skills/\nroles/\n"),
        ],
    );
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
        repo: format!("o/{name}"),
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
                [&self.name, &format!("https://github.com/{}", self.repo)],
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

    /// The secretary's `push` (or `update`) of `t`, and the command's id.
    fn ask(&self, t: &Task, verb: &str) -> i64 {
        let mut args = json!({"task": t.id});
        if verb == "update" {
            args["base"] = json!("main");
        }
        let r = self
            .door
            .handle(Some(&self.secretary), verb, args, None, true);
        assert!(r.is_ok(), "{verb}: {r:?}");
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

    /// `t`'s push, done.
    fn push(&self, t: &Task) {
        let command = self.ask(t, "push");
        assert_eq!(self.ended(command), "done", "{}", t.id);
        assert_eq!(self.at_origin(t), Some(head(t)), "{}", t.id);
    }

    /// `t`'s push or update, held: recorded as waiting, still `accepted`, nothing new at origin.
    fn waits(&self, t: &Task, verb: &str) -> i64 {
        let before = self.at_origin(t);
        let command = self.ask(t, verb);
        let mark = format!(
            "SELECT count(*) FROM events WHERE kind = 'push_waits'
               AND json_extract(payload_json, '$.command') = {command}"
        );
        wait("the push recorded as waiting, or ended", || {
            self.count(&mark) > 0 || self.status_of(command) != "accepted"
        });
        assert_eq!(self.status_of(command), "accepted", "{} is not held", t.id);
        assert_eq!(self.at_origin(t), before, "{} went to origin", t.id);
        command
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

    /// The record of `t`'s pull request `pr` at its head.
    fn opened(&self, t: &Task, pr: i64) {
        self.event(
            t,
            "pr_opened",
            json!({"repo": self.repo, "pr": pr, "head_oid": head(t)}),
        );
    }

    /// The record that `t`'s pull request `pr` was merged, or read closed.
    fn over(&self, t: &Task, kind: &str, pr: i64) {
        self.event(t, kind, json!({"repo": self.repo, "pr": pr}));
    }

    fn close(&self, t: &Task) {
        self.write()
            .upsert_run(&RunUpsert {
                task_id: &t.id,
                project_slug: &self.name,
                status: Some("abandoned"),
                ..Default::default()
            })
            .unwrap();
    }

    fn model(&self) -> Value {
        makiba::status_local::read(&self.state.join("state.db")).unwrap()
    }

    /// `runs[].waiting` of `t` in the status.
    fn waiting(&self, t: &Task) -> Value {
        let status = self.model();
        let run = status["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["task_id"] == t.id.as_str())
            .expect("an open run is listed");
        run["waiting"].clone()
    }

    /// Whether an anomaly pass long after now has raised `unpushed_head` for `t` at `head`.
    fn unpushed(&self, t: &Task, head: &str) -> bool {
        Anomalies::new()
            .pass_at(&self.write(), "2099-01-01T00:00:00.000Z")
            .unwrap();
        self.count(&format!(
            "SELECT count(*) FROM events WHERE kind = 'anomaly_raised'
               AND json_extract(payload_json, '$.rule') = 'unpushed_head'
               AND json_extract(payload_json, '$.task_id') = '{}'
               AND json_extract(payload_json, '$.head') = '{head}'",
            t.id
        )) > 0
    }

    /// The runs that hold a worker's place.
    fn busy(&self) -> usize {
        makiba::daemon::dispatch::busy(&self.write()).unwrap()
    }
}

/// A done report of the worker's, and the head it named.
fn reported(o: &Org, t: &Task, head: &str) {
    let r = o.door.handle(
        Some(&t.worker),
        "report",
        json!({"state": "done", "task": t.id, "text": "committed.",
               "lessons": "Lessons: none matched"}),
        None,
        true,
    );
    assert!(r.is_ok(), "report: {r:?}");
    o.event(
        t,
        "worker_reported",
        json!({"task": t.id, "state": "done", "head": head}),
    );
}

fn head(t: &Task) -> String {
    git(&t.worktree, &["rev-parse", "HEAD"])
}

/// A commit of `t` that changes the skill `skill`.
fn skill(t: &Task, skill: &str) -> String {
    commit_in(
        &t.worktree,
        "Say how widgets are named",
        &[(&format!("skills/{skill}/SKILL.md"), &format!("{}\n", t.id))],
    )
}

/// A commit of `t` that changes code and neither folder.
fn code(t: &Task) -> String {
    commit_in(
        &t.worktree,
        "Name widgets",
        &[("src/lib.rs", &format!("pub fn f() {{}} // {}\n", t.id))],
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
fn the_reported_head_of_a_waiting_update_is_not_left_behind() {
    let mut o = org("waitingupdate");
    let (a, b) = (o.task("a"), o.task("b"));
    skill(&a, "a");
    code(&b);
    o.start();
    o.push(&a);
    o.push(&b);
    // The base moves, so the update makes a merge commit of its own.
    let clone = root().join("repos").join(&o.name);
    commit_in(&clone, "move", &[("moved.txt", "moved\n")]);
    git(&clone, &["push", "-q", "origin", "main"]);
    let reported_head = skill(&b, "b");
    reported(&o, &b, &reported_head);
    o.waits(&b, "update");
    assert!(!o.unpushed(&b, &reported_head));
}

/// `makibad` stopped between an update's push and its record: origin holds what it sent.
fn recovered(name: &str, merge: bool) {
    let mut o = org(name);
    let (a, b) = (o.task("a"), o.task("b"));
    skill(&a, "a");
    skill(&b, "b");
    let origin = o.origin.to_string_lossy().into_owned();
    let mut sent = head(&b);
    if merge {
        let clone = root().join("repos").join(&o.name);
        commit_in(&clone, "move", &[("moved.txt", "moved\n")]);
        git(&clone, &["push", "-q", "origin", "main"]);
        git(&b.worktree, &["fetch", "-q", &origin, "main"]);
        let tree = git(
            &b.worktree,
            &["merge-tree", "--write-tree", &sent, "FETCH_HEAD"],
        );
        sent = git(
            &b.worktree,
            &[
                "commit-tree",
                &tree,
                "-p",
                &sent,
                "-p",
                "FETCH_HEAD",
                "-m",
                "Merge origin/main",
            ],
        );
    }
    let to = format!("{sent}:refs/heads/makiba/{}", b.id);
    git(&b.worktree, &["push", "-q", &origin, &to]);
    o.start();
    let update = o.ask(&b, "update");
    assert_eq!(o.ended(update), "done");
    // Nothing moved: no record that reads as an update that merged (a wait's release reads it).
    assert_eq!(
        o.count("SELECT count(*) FROM events WHERE kind = 'branch_updated'"),
        0
    );
    o.waits(&a, "push");
}

#[test]
fn a_pushed_merge_found_after_a_restart_holds_the_others() {
    recovered("recoveredmerge", true);
}

#[test]
fn a_pushed_head_found_after_a_restart_holds_the_others() {
    recovered("recoveredhead", false);
}

#[test]
fn a_removal_found_after_a_restart_releases_the_others() {
    let mut o = org("recoveredremoval");
    let (a, b) = (o.task("a"), o.task("b"));
    skill(&a, "a");
    skill(&b, "b");
    o.start();
    o.push(&b);
    std::fs::remove_file(b.worktree.join("skills/b/SKILL.md")).unwrap();
    git(&b.worktree, &["add", "-A", "skills"]);
    code(&b);
    let origin = o.origin.to_string_lossy().into_owned();
    let to = format!("HEAD:refs/heads/makiba/{}", b.id);
    git(&b.worktree, &["push", "-q", &origin, &to]);
    let update = o.ask(&b, "update");
    assert_eq!(o.ended(update), "done");
    o.push(&a);
}

#[test]
fn a_recovered_update_from_another_base_is_judged_against_the_default_branch() {
    let mut o = org("recoveredbase");
    let (a, b) = (o.task("a"), o.task("b"));
    skill(&a, "a");
    code(&b);
    // Another base that holds a skill the default branch does not.
    let clone = root().join("repos").join(&o.name);
    git(&clone, &["checkout", "-q", "-b", "side"]);
    commit_in(&clone, "side", &[("skills/side/SKILL.md", "side\n")]);
    git(&clone, &["push", "-q", "origin", "side"]);
    git(&clone, &["checkout", "-q", "main"]);
    let origin = o.origin.to_string_lossy().into_owned();
    git(&b.worktree, &["fetch", "-q", &origin, "side"]);
    let at = head(&b);
    let tree = git(
        &b.worktree,
        &["merge-tree", "--write-tree", &at, "FETCH_HEAD"],
    );
    let sent = git(
        &b.worktree,
        &[
            "commit-tree",
            &tree,
            "-p",
            &at,
            "-p",
            "FETCH_HEAD",
            "-m",
            "Merge origin/side",
        ],
    );
    let to = format!("{sent}:refs/heads/makiba/{}", b.id);
    git(&b.worktree, &["push", "-q", &origin, &to]);
    o.start();
    let r = o.door.handle(
        Some(&o.secretary),
        "update",
        json!({"task": b.id, "base": "side"}),
        None,
        true,
    );
    assert!(r.is_ok(), "update: {r:?}");
    let update = o.count("SELECT max(id) FROM commands");
    assert_eq!(o.ended(update), "done");
    o.waits(&a, "push");
}

#[test]
fn a_recovered_head_that_cannot_be_judged_holds_the_others() {
    let mut o = org("recoveredunread");
    let (a, b) = (o.task("a"), o.task("b"));
    skill(&a, "a");
    code(&b);
    let origin = o.origin.to_string_lossy().into_owned();
    let to = format!("HEAD:refs/heads/makiba/{}", b.id);
    git(&b.worktree, &["push", "-q", &origin, &to]);
    // The default branch cannot be fetched.
    o.write()
        .conn()
        .execute(
            "UPDATE projects SET default_branch = 'gone' WHERE slug = ?1",
            [&o.name],
        )
        .unwrap();
    o.start();
    let update = o.ask(&b, "update");
    assert_eq!(o.ended(update), "done");
    o.write()
        .conn()
        .execute(
            "UPDATE projects SET default_branch = 'main' WHERE slug = ?1",
            [&o.name],
        )
        .unwrap();
    o.waits(&a, "push");
}

#[test]
fn a_pull_request_recorded_again_after_a_close_holds_again() {
    let mut o = org("recordedagain");
    let (a, b) = (o.task("a"), o.task("b"));
    skill(&a, "a");
    skill(&b, "b");
    o.start();
    o.push(&b);
    o.opened(&b, 2);
    o.over(&b, "pr_closed", 2);
    o.opened(&b, 2);
    o.waits(&a, "push");
}
