//! Issue 2277: a project's folders go one task at a time only where the project asks for it, by
//! `.github/serial-folders` at the base (none when the file is absent; a file that cannot be
//! read counts every changed path as shared). Another project's `roles/` is ordinary code.
//!
//! The world is that of tests/serial_shared_folders_1845.rs: one project whose clone has an
//! origin URL mapped to a local bare origin, with several tasks, and a `gh` that answers nothing.
//! The project's base is an Ansible layout (`roles/web/tasks/main.yml`) and has no
//! `.github/serial-folders`. Two tasks each change a file under `roles/`: neither is held by the
//! serial rule, and makibad pushes a reported first head of either by itself. A project whose
//! base names `roles/` still holds them back, and one whose file cannot be read holds every
//! change back.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{Role, worker_agent_id};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(60);

const STAND_IN: &str = "#!/bin/sh\necho \"unexpected call: $*\" >&2; exit 1\n";

const REFACTOR: &str = "Tidy the role\n\nRefactor-Only: the tasks are written otherwise";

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

/// An Ansible project: `serial` is the content of its `.github/serial-folders` at the base, or
/// none for a base without the file.
fn org(name: &str, serial: Option<&str>) -> Org {
    let root = root();
    let origin = root.join(format!("origin-{name}.git"));
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    let url = format!("https://github.com/o/{name}");
    let clone = root.join("repos").join(name);
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    let mut files = vec![
        ("site.yml", "- hosts: all\n"),
        ("roles/web/tasks/main.yml", "- name: web\n"),
        ("roles/db/tasks/main.yml", "- name: db\n"),
    ];
    if let Some(list) = serial {
        files.push((".github/serial-folders", list));
    }
    commit_in(&clone, "first", &files);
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

    /// The secretary's `push` of `t`, and the command's id.
    fn ask(&self, t: &Task) -> i64 {
        let r = self.door.handle(
            Some(&self.secretary),
            "push",
            json!({"task": t.id}),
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

    /// `t`'s push by the secretary, done: it goes to origin and is not held.
    fn push(&self, t: &Task) {
        let command = self.ask(t);
        assert_eq!(self.ended(command), "done", "{}", t.id);
        assert_eq!(self.at_origin(t), Some(head(t)), "{}", t.id);
        self.assert_not_held(t);
    }

    /// `t`'s secretary push is recorded as waiting: it is `accepted` and nothing is at origin.
    fn waits(&self, t: &Task) {
        let command = self.ask(t);
        let mark = format!(
            "SELECT count(*) FROM events WHERE kind = 'push_waits'
               AND json_extract(payload_json, '$.command') = {command}"
        );
        wait("the push recorded as waiting, or ended", || {
            self.count(&mark) > 0 || self.status_of(command) != "accepted"
        });
        assert_eq!(self.status_of(command), "accepted", "{} is not held", t.id);
        assert_eq!(self.at_origin(t), None, "{} went to origin", t.id);
    }

    fn assert_not_held(&self, t: &Task) {
        assert_eq!(
            self.count(&format!(
                "SELECT count(*) FROM events WHERE kind IN ('push_waits', 'merge_held')
                   AND payload_json LIKE '%{}%'",
                t.id
            )),
            0,
            "{} was held",
            t.id
        );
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

    /// The record of `t`'s pull request `pr` at its head.
    fn opened(&self, t: &Task, pr: i64) {
        self.write()
            .append_event(&NewEvent {
                kind: "pr_opened",
                actor: Some("makibad"),
                payload: Some(&json!({"repo": self.repo, "pr": pr, "head_oid": head(t)})),
                run_task_id: Some(&t.id),
                ..Default::default()
            })
            .unwrap();
    }

    /// A passed diff review of `head` that was asked to check a refactor-only claim.
    fn reviewed_refactor(&self, t: &Task, head: &str) {
        self.write()
            .conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                rusqlite::params![
                    worker_agent_id(&t.id),
                    json!({"result": {"kind": "diff", "verdict": "passed", "head": head,
                           "reader": "codex", "round": 1, "allowed": 3,
                           "refactor_claimed": true,
                           "findings": {"blocker": 0, "major": 0, "minor": 0}}})
                    .to_string()
                ],
            )
            .unwrap();
    }

    /// The worker's done report naming `head`.
    fn report_done(&self, t: &Task, head: &str) {
        let r = self.door.handle(
            Some(&t.worker),
            "report",
            json!({"state": "done", "task": t.id, "text": format!("committed {head}."),
                   "lessons": "Lessons: none matched"}),
            None,
            true,
        );
        assert!(r.is_ok(), "report: {r:?}");
    }

    /// makibad's own push of `t`: wait for it to end and return its status.
    fn own_push_ended(&self, t: &Task) -> String {
        let rest = format!(
            "FROM commands WHERE verb = 'push' AND actor = 'makibad'
               AND json_extract(args_json, '$.task') = '{}' AND status != 'accepted'",
            t.id
        );
        wait("makibad's own push", || {
            self.count(&format!("SELECT count(*) {rest}")) > 0
        });
        self.conn()
            .unwrap()
            .query_row(&format!("SELECT status {rest}"), [], |r| r.get(0))
            .unwrap()
    }

    /// `t`'s reported refactor-only first head, reviewed, goes to origin by makibad's own push.
    fn reported_goes_by_itself(&self, t: &Task, file: &str) {
        let head = commit_in(
            &t.worktree,
            REFACTOR,
            &[(file, &format!("- name: {}\n", t.id))],
        );
        self.reviewed_refactor(t, &head);
        self.report_done(t, &head);
        assert_eq!(self.own_push_ended(t), "done", "{}", t.id);
        assert_eq!(self.at_origin(t), Some(head), "{}", t.id);
        self.assert_not_held(t);
    }
}

fn head(t: &Task) -> String {
    git(&t.worktree, &["rev-parse", "HEAD"])
}

/// A commit of `t` that changes a file of the role `role`.
fn role(t: &Task, role: &str) -> String {
    commit_in(
        &t.worktree,
        "Name the tasks",
        &[(
            &format!("roles/{role}/tasks/main.yml"),
            &format!("- name: {}\n", t.id),
        )],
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
fn tasks_that_change_roles_of_an_ansible_project_are_not_held_and_go_by_themselves() {
    let mut o = org("ansible", None);
    let (a, b, c) = (o.task("a"), o.task("b"), o.task("c"));
    o.start();
    // A reported first head of either goes by makibad's own push, while the other's pull request
    // is open.
    o.reported_goes_by_itself(&a, "roles/web/tasks/main.yml");
    o.opened(&a, 1);
    o.reported_goes_by_itself(&b, "roles/db/tasks/main.yml");
    o.opened(&b, 2);
    // The secretary's push of a third such task is admitted as any other change is.
    role(&c, "web");
    o.push(&c);
}

#[test]
fn a_base_that_names_roles_still_holds_such_tasks_one_at_a_time() {
    let mut o = org("named", Some("# serial\nroles/\n"));
    let (a, b) = (o.task("a"), o.task("b"));
    role(&a, "web");
    role(&b, "db");
    o.start();
    o.push(&a);
    o.opened(&a, 1);
    o.waits(&b);
}

#[test]
fn a_serial_file_that_cannot_be_read_holds_every_change_back() {
    let mut o = org("broken", Some("roles/**\n"));
    let (a, b) = (o.task("a"), o.task("b"));
    commit_in(
        &a.worktree,
        "Name widgets",
        &[("src/lib.rs", "pub fn f() {}\n")],
    );
    commit_in(
        &b.worktree,
        "Name more",
        &[("src/more.rs", "pub fn g() {}\n")],
    );
    o.start();
    o.push(&a);
    o.opened(&a, 1);
    o.waits(&b);
}
