//! Issue 1845: tasks that edit skills/ or roles/ go to origin one at a time. While one task's
//! change of those folders is at origin and neither landed nor closed, another such task's push
//! (the secretary's `push`, makibad's own, `update`) waits, is shown waiting for that pull
//! request, and goes by itself once the first lands or is closed, or its task is closed. A task
//! whose change touches neither folder is not held.
//!
//! The world is that of tests/auto_push_first_1640.rs with several tasks of one project: the
//! project's clone has an origin URL mapped to a local bare origin, and `gh` is a stand-in that
//! answers nothing. A pull request and its landing are records appended to the ledger. `makibad`
//! runs in this process; a case waits on a record. No network and no socket.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::anomalies::Anomalies;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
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
fn two_tasks_that_edit_skills_go_one_at_a_time_and_a_code_only_task_goes_on() {
    let mut o = org("serial");
    let (a, b, c, d) = (o.task("a"), o.task("b"), o.task("c"), o.task("d"));
    skill(&a, "a");
    let h1 = skill(&b, "b");
    code(&c);
    o.start();
    o.push(&a);
    o.opened(&a, 1);
    reported(&o, &b, &h1);
    let held = o.waits(&b, "push");
    // The code-only task goes while the first is open and the second waits.
    o.push(&c);
    assert_eq!(o.waiting(&c), Value::Null);

    assert_eq!(
        o.waiting(&b),
        json!({"for": "landing", "pr": 1, "why": "waits for #1 to land"})
    );
    let screen = screen::model(&o.model(), 0, &Words::new("en")).to_string();
    assert!(screen.contains("waits for #1 to land"), "{screen}");
    // A range's item says the same.
    o.write()
        .conn()
        .execute(
            "INSERT INTO ranges (project_id, at_once, budget_tasks, brief_head, proposed_by, status)
             SELECT project_id, 1, 1, 'b', 'secretary', 'paused' FROM runs WHERE task_id = ?1",
            [&b.id],
        )
        .unwrap();
    o.write()
        .conn()
        .execute(
            "UPDATE runs SET range_id = (SELECT max(id) FROM ranges) WHERE task_id = ?1",
            [&b.id],
        )
        .unwrap();
    let range: i64 = o.count("SELECT max(id) FROM ranges");
    o.event(
        &b,
        "belt_dispatched",
        json!({"range_id": range, "issue": 7, "task_id": b.id}),
    );
    let ranges = o.model()["ranges"].to_string();
    assert!(ranges.contains("\"waits_landing #1\""), "{ranges}");
    assert_eq!(o.busy(), 0, "a waiting task holds no worker's place");
    assert!(!o.unpushed(&b, &h1), "the waiting head is not left behind");
    let h2 = skill(&b, "b2");
    o.event(
        &b,
        "worker_reported",
        json!({"task": b.id, "state": "done", "head": h2}),
    );
    assert!(o.unpushed(&b, &h2), "a newer head is not the waiting one");
    // A run with no wait record is told as before.
    reported(&o, &d, &h1);
    assert!(o.unpushed(&d, &h1));

    o.over(&a, "pr_merged", 1);
    assert_eq!(o.ended(held), "done");
    assert_eq!(o.at_origin(&b), Some(h2));
    assert_eq!(o.waiting(&b), Value::Null);
}

#[test]
fn a_closed_task_or_a_closed_pull_request_releases_and_a_closed_waiter_pushes_nothing() {
    let mut o = org("closed");
    let (a, b, c, d) = (o.task("a"), o.task("b"), o.task("c"), o.task("d"));
    for (t, name) in [(&a, "a"), (&b, "b"), (&c, "c"), (&d, "d")] {
        skill(t, name);
    }
    o.start();
    o.push(&a);
    let b_held = o.waits(&b, "push");
    let c_held = o.waits(&c, "push");
    // A waiter closed meanwhile is never pushed.
    o.close(&c);
    assert_eq!(o.ended(c_held), "rejected");
    // The first task is closed: the second goes.
    o.close(&a);
    assert_eq!(o.ended(b_held), "done");
    assert_eq!(o.at_origin(&c), None);
    // The second's pull request is read closed: the next goes.
    o.opened(&b, 2);
    let d_held = o.waits(&d, "push");
    o.over(&b, "pr_closed", 2);
    assert_eq!(o.ended(d_held), "done");
}

#[test]
fn a_design_files_list_marks_a_test_commit_and_a_reverted_change_releases() {
    let mut o = org("design");
    let (a, b, e, f) = (o.task("a"), o.task("b"), o.task("e"), o.task("f"));
    for t in [&a, &e] {
        o.write()
            .conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, args_json, result_json)
                 VALUES (?1, 'review', 'done', ?2, ?3)",
                rusqlite::params![
                    worker_agent_id(&t.id),
                    json!({"kind": "design", "note": "Name them.\n\nFiles:\n- roles/x.md\n"})
                        .to_string(),
                    json!({"result": {"kind": "design", "verdict": "passed"}}).to_string()
                ],
            )
            .unwrap();
    }
    commit_in(
        &a.worktree,
        "Widgets name their owner\n\nAcceptance-Test: tests/widgets.rs",
        &[("tests/widgets.rs", "#[test]\nfn widgets() {}\n")],
    );
    skill(&b, "b");
    o.start();
    o.push(&a);
    let b_held = o.waits(&b, "push");
    o.close(&a);
    assert_eq!(o.ended(b_held), "done");
    o.close(&b);

    // The design names roles/, but the change at origin no longer touches either folder.
    skill(&e, "e");
    skill(&f, "f");
    o.push(&e);
    let f_held = o.waits(&f, "push");
    std::fs::remove_file(e.worktree.join("skills/e/SKILL.md")).unwrap();
    git(&e.worktree, &["add", "-A", "skills"]);
    code(&e);
    o.push(&e);
    assert_eq!(o.ended(f_held), "done");
    // The change added again waits for the task that took its place.
    skill(&e, "e2");
    o.waits(&e, "push");
}

#[test]
fn an_update_that_adds_such_a_change_waits_and_its_pull_request_says_for_what() {
    let mut o = org("update");
    let (a, b) = (o.task("a"), o.task("b"));
    skill(&a, "a");
    code(&b);
    o.start();
    o.push(&a);
    o.opened(&a, 1);
    o.push(&b);
    o.opened(&b, 2);
    let at = head(&b);
    o.write()
        .conn()
        .execute(
            "INSERT INTO pr_watches (repo, pr, head_oid, run_id, status, conclusion)
             VALUES (?1, 2, ?2, (SELECT id FROM runs WHERE task_id = ?3), 'completed', 'passed')",
            [&o.repo, &at, &b.id],
        )
        .unwrap();
    o.event(
        &b,
        "ci_completed",
        json!({"repo": o.repo, "pr": 2, "head_oid": at, "status": "passed"}),
    );
    skill(&b, "b");
    o.waits(&b, "update");
    let status = o.model();
    let pr = status["pull_requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["pr"] == 2)
        .expect("the pull request is listed")
        .clone();
    assert_eq!(
        pr["waiting"]["for"],
        json!([{"what": "pr", "number": 1, "words": "after pull request #1"}]),
        "{pr}"
    );
}
