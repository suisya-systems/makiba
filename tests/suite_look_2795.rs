//! Issue 2795: the look for running suites, by which the full-suite grant is decided (lines S-2
//! and S-20), holds neither the write lock nor the door's lock, and does not ask the file system
//! for the folder of every run of the ledger.
//!
//! - The folders looked up do not grow with the ended runs whose folders are gone; a folder
//!   reached through a link, or spelled in another case, is still looked up.
//! - A grant is decided from a fresh look only: not when a grant was made or ended since, nor from
//!   an old one. An asker that gets no fresh look waits in the queue.
//! - While makibad's loop, the door's `suite` or its `report` looks (held at the debug hold point
//!   `suite_look`, once the processes and folders were read), another connection writes and the
//!   same door answers another worker.
//!
//! A wait for the hold ends at once when the held call ends without it, so a call that never
//! reaches the hold fails at an assertion. The time limit is only a watchdog.

mod common;

use common::{exe, makibad};
use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec};
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::suite::{self, Ask, Folders, Look};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{Role, TAG_ORG, TAG_ROLE, TAG_SPAWN, TAG_TASK_ID, worker_agent_id};
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);

/// The folder of this process's organizations; makibad's own folders lie in it.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        makibad::process_knowledge();
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        }
        root
    })
}

/// A state folder of its own with the runs `tasks`, `in_use`, each with a verified launch and a
/// folder that exists; its door, a second connection, and each worker's key.
struct Org {
    state: PathBuf,
    folders: PathBuf,
    door: Door,
    w: StateWriter,
    keys: BTreeMap<String, String>,
}

fn org(name: &str, tasks: &[&str]) -> Org {
    let state = root().join(format!("state-{name}"));
    let folders = root().join(format!("runs-{name}"));
    std::fs::create_dir_all(&state).unwrap();
    let db = state.join("state.db");
    let w = StateWriter::open(&db).unwrap();
    let mut keys = BTreeMap::new();
    for task in tasks {
        let folder = folders.join(task);
        std::fs::create_dir_all(&folder).unwrap();
        let run = add_run(&w, task, "in_use", &folder);
        let key = issue_key(&w, Role::Worker, &worker_agent_id(task), Some(run), None).unwrap();
        keys.insert(task.to_string(), key);
    }
    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    Org {
        state,
        folders,
        door,
        w,
        keys,
    }
}

/// The run `task` of status `status` whose newest launch has the folder `folder`.
fn add_run(w: &StateWriter, task: &str, status: &str, folder: &Path) -> i64 {
    let run = w
        .upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            title: Some("T"),
            status: Some(status),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'fake', 'b', ?3, 'verified')",
            rusqlite::params![run, format!("spawn-{task}"), folder.to_str().unwrap()],
        )
        .unwrap();
    run
}

fn event(w: &StateWriter, kind: &str, task: &str, payload: Value) -> i64 {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: Some(task),
        ..Default::default()
    })
    .unwrap()
}

fn grant(w: &StateWriter, task: &str) -> i64 {
    event(w, "suite_granted", task, json!({"task_id": task}))
}

fn release(w: &StateWriter, task: &str) {
    event(w, "suite_released", task, json!({"task_id": task}));
}

fn queue(w: &StateWriter, task: &str) {
    event(
        w,
        "suite_refused",
        task,
        json!({"task_id": task, "holder": "gone", "holder_event": 0, "how": "granted", "place": 1}),
    );
}

impl Org {
    fn ask(&self, task: &str) -> Response {
        self.call(task, "suite", json!({"state": "ask", "task": task}))
    }

    fn call(&self, task: &str, verb: &str, args: Value) -> Response {
        self.door
            .handle(Some(&self.keys[task]), verb, args, None, true)
    }

    fn look(&self) -> Look {
        Folders::read(self.w.conn()).unwrap().look()
    }

    /// The runs granted by the ledger, oldest grant first.
    fn grants(&self) -> Vec<String> {
        let mut q = self
            .w
            .conn()
            .prepare(
                "SELECT r.task_id FROM events e JOIN runs r ON r.id = e.run_id
                 WHERE e.kind = 'suite_granted' ORDER BY e.id",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The next call that looks for suites is held at the end of its look.
    fn hold_looks(&self) {
        std::fs::write(self.state.join("makibad.hold-at"), "suite_look").unwrap();
    }

    /// Whether the call was held, waited for until it was or `ended` says that it ended.
    fn held(&self, ended: impl Fn() -> bool) -> bool {
        let until = Instant::now() + WAIT;
        while !self.state.join("makibad.held").exists() {
            if ended() {
                return false;
            }
            assert!(Instant::now() < until, "neither held nor ended");
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }

    /// The held call goes on; no later look is held.
    fn let_go(&self) {
        std::fs::remove_file(self.state.join("makibad.hold-at")).unwrap();
        std::fs::remove_file(self.state.join("makibad.held")).unwrap();
    }

    /// `call` on a thread of its own, held at its look while `meanwhile` runs; its answer.
    fn while_looking(
        &self,
        call: impl FnOnce() -> Response + Send,
        meanwhile: impl FnOnce(&StateWriter),
    ) -> Response {
        self.hold_looks();
        // A connection for this thread; `Org` is shared with the other through its door alone.
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        std::thread::scope(|s| {
            let t = s.spawn(call);
            let held = self.held(|| t.is_finished());
            // A failed assertion must not leave the call held, which the scope waits for.
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                assert!(held, "the call ended without a look outside the locks");
                meanwhile(&w);
            }));
            if held {
                self.let_go();
            }
            let answer = t.join().unwrap();
            if let Err(e) = r {
                std::panic::resume_unwind(e);
            }
            answer
        })
    }
}

/// Another connection writes: refused as locked when a call holds the write lock.
fn write_goes_through(w: &StateWriter, task: &str) {
    let payload = json!({"task_id": task});
    let r = w.append_event(&NewEvent {
        kind: "suite_look_test",
        actor: Some("test"),
        payload: Some(&payload),
        run_task_id: Some(task),
        ..Default::default()
    });
    assert!(r.is_ok(), "a write during the look: {r:?}");
}

/// A stand-in for a running suite: a script named `cargo-nextest` with its working folder `dir`,
/// killed with its process group and reaped when dropped.
struct Running(Child, PathBuf);

impl Running {
    fn start(dir: &Path) -> Running {
        use std::os::unix::process::CommandExt;
        let program = tempfile::tempdir().unwrap().keep().join("cargo-nextest");
        // Not the last command, so that the shell does not exec it and keeps its name.
        exe::write(&program, "#!/bin/sh\nsleep 300\ntrue\n");
        let child = Command::new(&program)
            .args(["nextest", "run"])
            .current_dir(dir)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let running = Running(child, dir.to_path_buf());
        let until = Instant::now() + WAIT;
        while !suite::running(dir) {
            assert!(Instant::now() < until, "the stand-in suite is not seen");
            std::thread::sleep(Duration::from_millis(10));
        }
        running
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // SAFETY: kill has no preconditions; the group is the child's own (`process_group(0)`).
        unsafe {
            libc::kill(-(self.0.id() as libc::pid_t), libc::SIGKILL);
        }
        let _ = self.0.wait();
        let until = Instant::now() + WAIT;
        while suite::running(&self.1) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// The folders resolved and the folders listed for links by a look at a ledger of `ended` ended
/// runs whose folders are gone, half of them below a folder that is gone too, beside one suite.
fn lookups(ended: usize) -> (usize, usize) {
    let o = org(&format!("count{ended}"), &["live"]);
    o.w.transaction(|w| {
        for i in 0..ended {
            let task = format!("old{i}");
            let parent = match i % 2 {
                0 => o.folders.clone(),
                _ => PathBuf::from("/nonexistent/workers/p"),
            };
            add_run(w, &task, "completed", &parent.join(&task));
        }
        Ok(())
    })
    .unwrap();
    let (resolved, listed) = (Cell::new(0), Cell::new(0));
    let look = Folders::read(o.w.conn()).unwrap().look_by(
        &[o.folders.join("live/src")],
        &mut |folder| {
            resolved.set(resolved.get() + 1);
            std::fs::canonicalize(folder)
        },
        &mut |folder| {
            listed.set(listed.get() + 1);
            match folder.exists() {
                true => Ok(Vec::new()),
                false => Err(io::ErrorKind::NotFound.into()),
            }
        },
    );
    assert_eq!(look.running(), ["live"]);
    (resolved.get(), listed.get())
}

#[test]
fn the_folders_looked_up_do_not_grow_with_the_ended_runs() {
    let few = lookups(10);
    let many = lookups(300);
    assert_eq!(few, many, "resolved and listed, for 10 and 300 ended runs");
    assert_eq!(few.0, 1, "only the live run's folder is resolved");
    assert!(few.1 <= 2, "each parent is listed at most once: {}", few.1);
}

#[test]
fn a_closed_runs_folder_reached_through_a_link_is_found() {
    let o = org("links", &["above", "bystander"]);
    let real = o.folders.join("above");
    let linked = root().join("links-to-runs");
    std::os::unix::fs::symlink(&o.folders, &linked).unwrap();
    std::os::unix::fs::symlink(&real, o.folders.join("renamed")).unwrap();
    // The same name in another folder that exists.
    let other = root().join("links-other/above");
    std::fs::create_dir_all(&other).unwrap();
    add_run(&o.w, "by-parent", "completed", &linked.join("above"));
    add_run(&o.w, "by-name", "abandoned", &o.folders.join("renamed"));
    add_run(&o.w, "elsewhere", "completed", &other);
    let running = Running::start(&real);
    assert_eq!(o.look().running(), ["above", "by-parent", "by-name"]);
    drop(running);
    assert_eq!(o.look().running(), [""; 0]);
}

/// A file system that takes one name in several spellings: the ledger's differ from the real ones.
#[test]
fn a_folder_spelled_in_another_case_is_still_resolved() {
    let o = org("case", &[]);
    for (task, folder) in [
        ("component", "/w/p/Fix-One"),
        ("link", "/w/p/Linked"),
        ("accent", "/w/p/caf\u{e9}"),
        ("other", "/w/p/two"),
    ] {
        add_run(&o.w, task, "completed", Path::new(folder));
    }
    let mut asked = Vec::new();
    let look = Folders::read(o.w.conn()).unwrap().look_by(
        &[PathBuf::from("/w/p/fix-one/src")],
        &mut |folder| {
            asked.push(folder.to_path_buf());
            Ok(PathBuf::from("/w/p/fix-one"))
        },
        &mut |_| Ok(vec![OsString::from("LINKED")]),
    );
    assert_eq!(look.running(), ["component", "link", "accent"]);
    assert_eq!(asked.len(), 3, "{asked:?}");
}

#[test]
fn a_look_is_fresh_until_a_grant_is_made_or_ends_or_it_is_old() {
    let o = org("fresh", &["a", "b"]);
    let c = o.w.conn();
    let look = o.look();
    write_goes_through(&o.w, "a");
    assert!(look.fresh(c).unwrap(), "an unrelated event");
    let late = Instant::now() + Duration::from_secs(120);
    assert!(!look.fresh_at(c, late).unwrap(), "an old look");
    grant(&o.w, "a");
    assert!(!look.fresh(c).unwrap(), "a grant made since");
    let held = o.look();
    assert!(held.fresh(c).unwrap(), "a grant held at the look");
    release(&o.w, "a");
    assert!(!held.fresh(c).unwrap(), "a grant ended since");
    assert!(!look.fresh(c).unwrap(), "a grant made and ended since");
}

/// An ask answered from a look that is not fresh grants nothing: the asker waits in the queue, and
/// the next fresh look finds it there with no ask of its own.
#[test]
fn an_ask_without_a_fresh_look_waits_in_the_queue() {
    let o = org("stale", &["a", "b"]);
    let c = o.w.conn();
    let look = o.look();
    grant(&o.w, "b");
    release(&o.w, "b");
    let r = suite::ask(c, "a", &look).unwrap();
    assert!(matches!(&r, Ask::Refused(h) if h.task == "a"), "{r:?}");
    queue(&o.w, "a");
    assert_eq!(suite::next(c, &look).unwrap(), None, "from the old look");
    assert_eq!(suite::next(c, &o.look()).unwrap().as_deref(), Some("a"));
}

#[test]
fn writes_go_through_while_the_loop_looks() {
    let o = org("loop", &["q"]);
    queue(&o.w, "q");
    o.hold_looks();
    let name = o.state.to_str().unwrap().to_string();
    let connect = move || -> Box<dyn Base> {
        let s = Stub::new();
        s.launch(&LaunchSpec {
            argv: vec![],
            cwd: "/".into(),
            name: "w-q".into(),
            tags: BTreeMap::from([
                (TAG_ORG.to_string(), name.clone()),
                (TAG_ROLE.to_string(), "worker".to_string()),
                (TAG_TASK_ID.to_string(), "q".to_string()),
                (TAG_SPAWN.to_string(), "spawn-q".to_string()),
            ]),
            env: BTreeMap::new(),
            unset: vec![],
        })
        .unwrap();
        Box::new(s)
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (dir, flag) = (o.state.clone(), stop.clone());
    let daemon = std::thread::spawn(move || makibad::run_until(&dir, &connect, flag));
    let held = o.held(|| daemon.is_finished() || !o.grants().is_empty());
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert!(
            held,
            "the grant was handed on without a look outside the lock"
        );
        write_goes_through(&o.w, "q");
        assert_eq!(o.grants(), [""; 0], "handed on before the look ended");
    }));
    if held {
        o.let_go();
    }
    let until = Instant::now() + WAIT;
    while o.grants().is_empty() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    stop.store(true, Ordering::SeqCst);
    let _ = daemon.join();
    if let Err(e) = r {
        std::panic::resume_unwind(e);
    }
    assert_eq!(o.grants(), ["q"]);
}

/// The suite seen by the look ends while the ask is held: the answer is still the look's, so the
/// transaction read no processes again.
#[test]
fn writes_and_other_requests_go_through_while_an_ask_looks() {
    let o = org("ask", &["a", "b", "c"]);
    let running = Running::start(&o.folders.join("b"));
    let (door, key) = (&o.door, o.keys["a"].clone());
    let r = o.while_looking(
        move || {
            let args = json!({"state": "ask", "task": "a"});
            door.handle(Some(&key), "suite", args, None, true)
        },
        |w| {
            write_goes_through(w, "a");
            let args = json!({"state": "blocked", "task": "c", "text": "a question"});
            let r = o.call("c", "report", args);
            assert!(r.is_ok(), "another worker's report: {r:?}");
            drop(running);
        },
    );
    let r = r.unwrap();
    assert_eq!(r["granted"], json!(false), "{r}");
    assert_eq!(r["how"], json!("running"), "{r}");
    assert_eq!(r["holder"], json!("b"), "{r}");
    let r = o.ask("a").unwrap();
    assert_eq!(r["granted"], json!(true), "once the suite ended: {r}");
}

#[test]
fn a_report_is_committed_before_its_look_and_hands_the_grant_on() {
    let o = org("report", &["h", "q"]);
    grant(&o.w, "h");
    queue(&o.w, "q");
    let (door, key) = (&o.door, o.keys["h"].clone());
    let r = o.while_looking(
        move || {
            let args = json!({"state": "blocked", "task": "h", "text": "a question"});
            door.handle(Some(&key), "report", args, None, true)
        },
        |w| {
            write_goes_through(w, "q");
            assert!(
                suite::granted(w.conn()).unwrap().is_empty(),
                "not committed"
            );
        },
    );
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(o.grants(), ["h", "q"]);
}

/// The holder asks again and its grant ends during the look; a suite it started after the look
/// read the processes still runs. Neither the queued run nor the asker is granted while it does.
#[test]
fn a_suite_started_during_the_look_of_a_grant_that_ended_holds_it() {
    let o = org("late", &["a", "b"]);
    grant(&o.w, "a");
    queue(&o.w, "b");
    let mut running = None;
    let (door, key) = (&o.door, o.keys["a"].clone());
    let r = o.while_looking(
        move || {
            let args = json!({"state": "ask", "task": "a"});
            door.handle(Some(&key), "suite", args, None, true)
        },
        |w| {
            running = Some(Running::start(&o.folders.join("a")));
            release(w, "a");
        },
    );
    let r = r.unwrap();
    assert_eq!(r["granted"], json!(false), "ahead of the queue: {r}");
    assert_eq!(r["place"], json!(2), "{r}");
    assert_eq!(o.grants(), ["a"], "granted while the suite runs");
    drop(running);
    let r = o.ask("a").unwrap();
    assert_eq!(r["granted"], json!(false), "{r}");
    assert_eq!(r["holder"], json!("b"), "{r}");
    assert_eq!(o.grants(), ["a", "b"], "the first in the queue");
}

#[test]
fn an_asker_whose_grant_ends_during_its_look_goes_behind_the_queue() {
    let o = org("fifo", &["a", "b"]);
    grant(&o.w, "a");
    queue(&o.w, "b");
    let (door, key) = (&o.door, o.keys["a"].clone());
    let r = o.while_looking(
        move || {
            let args = json!({"state": "ask", "task": "a"});
            door.handle(Some(&key), "suite", args, None, true)
        },
        |w| release(w, "a"),
    );
    let r = r.unwrap();
    assert_eq!(r["granted"], json!(false), "{r}");
    assert_eq!(r["holder"], json!("b"), "{r}");
    assert_eq!(o.grants(), ["a", "b"]);
}

#[test]
fn a_key_revoked_during_the_look_gets_no_grant() {
    let o = org("revoked", &["a"]);
    let (door, key) = (&o.door, o.keys["a"].clone());
    let r = o.while_looking(
        move || {
            let args = json!({"state": "ask", "task": "a"});
            door.handle(Some(&key), "suite", args, None, true)
        },
        |w| {
            w.conn()
                .execute(
                    "UPDATE agents SET revoked_at = '2026-01-01T00:00:00.000Z'
                     WHERE role = 'worker'",
                    [],
                )
                .unwrap();
        },
    );
    let e = r.expect_err("a revoked key was answered");
    assert_eq!(e.kind.as_str(), "denied", "{e:?}");
    assert_eq!(o.grants(), [""; 0]);
}
