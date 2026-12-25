//! Issue 2797 (lines S-2 and S-20): no run is given the full-suite grant while the marker of a run
//! that does not hold it is still there (`<state>/git-hooks/suite-grant/<task>`, which the hook
//! `full-suite` reads), and a marker that cannot be removed shows as an anomaly.
//!
//! - makibad's loop does not hand the grant on while such a marker is stuck. After a while the
//!   ledger, a notice to the secretary and the person's screen say so, once, also over a restart.
//!   Once the marker is gone the grant goes on and the anomaly is over, by itself.
//! - An ask at the door is queued while such a marker is there, or while the folder of the markers
//!   cannot be listed.
//! - The markers are listed before the processes are read. An ask is held between the two, at the
//!   debug hold point `suite_listed`.
//!
//! A stuck marker is a folder that is not empty: no user, root included, can unlink it. The time
//! limits are only watchdogs, but for the wait that shows that a second anomaly does not come.

mod common;

use common::{exe, makibad};
use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec};
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::suite;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{Role, TAG_ORG, TAG_ROLE, TAG_SPAWN, TAG_TASK_ID, worker_agent_id};
use makiba::words::Words;
use makiba::{screen, status_local};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const WATCHDOG: Duration = Duration::from_secs(120);
const RULE: &str = "suite_marker_stuck";
/// Longer than makibad waits before a stuck marker is an anomaly (10 seconds).
const PAST_THE_WAIT: Duration = Duration::from_secs(13);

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
        let run = w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                title: Some("T"),
                status: Some("in_use"),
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

impl Org {
    fn event(&self, kind: &str, task: &str, payload: Value) -> i64 {
        self.w
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some(task),
                ..Default::default()
            })
            .unwrap()
    }

    /// A grant of `task` that is over by the ledger. Its marker is not touched.
    fn ended_grant(&self, task: &str) {
        self.event("suite_granted", task, json!({"task_id": task}));
        self.event("suite_released", task, json!({"task_id": task}));
    }

    fn queue(&self, task: &str) {
        self.event(
            "suite_refused",
            task,
            json!({"task_id": task, "holder": "gone", "holder_event": 0, "how": "granted",
                   "place": 1}),
        );
    }

    fn markers(&self) -> PathBuf {
        suite::marker_dir(&self.state)
    }

    fn ask(&self, task: &str) -> Value {
        ask(&self.door, &self.keys[task], task)
    }

    /// The runs granted by the ledger, oldest grant first.
    fn grants(&self) -> Vec<String> {
        self.texts(
            "SELECT r.task_id FROM events e JOIN runs r ON r.id = e.run_id
             WHERE e.kind = 'suite_granted' ORDER BY e.id",
        )
    }

    /// The anomalies of the rule raised and cleared, as `<kind> <path>`, oldest first.
    fn anomalies(&self) -> Vec<String> {
        self.texts(&format!(
            "SELECT kind || ' ' || json_extract(payload_json, '$.path') FROM events
             WHERE kind IN ('anomaly_raised', 'anomaly_cleared')
               AND json_extract(payload_json, '$.rule') = '{RULE}' ORDER BY id"
        ))
    }

    /// The notices to the secretary that name the rule, oldest first.
    fn notices(&self) -> Vec<String> {
        self.texts(&format!(
            "SELECT m.body FROM messages m JOIN event_deliveries d ON d.source_event_id = m.event_id
             WHERE m.kind = 'notice' AND m.sender = 'makibad' AND m.recipient = 'secretary'
               AND d.recipient = 'secretary' AND instr(m.body, '{RULE}') > 0 ORDER BY m.id"
        ))
    }

    fn texts(&self, sql: &str) -> Vec<String> {
        let mut q = self.w.conn().prepare(sql).unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn resyncs(&self) -> usize {
        self.texts("SELECT kind FROM events WHERE kind = 'base_resynced'")
            .len()
    }

    /// makibad on a stand-in base where each run has its worker's terminal, past its first Resync.
    fn makibad(&self) -> Running {
        let before = self.resyncs();
        let org = std::fs::canonicalize(&self.state)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let tasks: Vec<String> = self.keys.keys().cloned().collect();
        let connect = move || -> Box<dyn Base> {
            let s = Stub::new();
            for task in &tasks {
                s.launch(&LaunchSpec {
                    argv: vec![],
                    cwd: "/".into(),
                    name: format!("w-{task}"),
                    tags: BTreeMap::from([
                        (TAG_ORG.to_string(), org.clone()),
                        (TAG_ROLE.to_string(), "worker".to_string()),
                        (TAG_TASK_ID.to_string(), task.clone()),
                        (TAG_SPAWN.to_string(), format!("spawn-{task}")),
                    ]),
                    env: BTreeMap::new(),
                    unset: vec![],
                })
                .unwrap();
            }
            Box::new(s)
        };
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.state.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            let _ = makibad::run_until(&dir, &connect, flag);
        });
        let running = Running(stop, Some(thread));
        until("makibad's first Resync", || self.resyncs() > before);
        running
    }

    /// `task`'s ask, held between the listing of the markers and the reading of the processes
    /// while `meanwhile` runs; its answer.
    fn ask_held(&self, task: &str, meanwhile: impl FnOnce()) -> Value {
        let (at, held) = (
            self.state.join("makibad.hold-at"),
            self.state.join("makibad.held"),
        );
        std::fs::write(&at, "suite_listed").unwrap();
        let (door, key) = (&self.door, &self.keys[task]);
        std::thread::scope(|s| {
            let call = s.spawn(move || ask(door, key, task));
            until("the ask held or answered", || {
                held.exists() || call.is_finished()
            });
            let was_held = held.exists();
            // A failed step must not leave the call held, which the scope waits for.
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                assert!(
                    was_held,
                    "the ask did not list the markers before it read the processes"
                );
                meanwhile();
            }));
            std::fs::remove_file(&at).unwrap();
            let _ = std::fs::remove_file(&held);
            let answer = call.join().unwrap();
            if let Err(e) = r {
                std::panic::resume_unwind(e);
            }
            answer
        })
    }
}

fn ask(door: &Door, key: &str, task: &str) -> Value {
    let args = json!({"state": "ask", "task": task});
    door.handle(Some(key), "suite", args, None, true)
        .unwrap_or_else(|e| panic!("the ask of {task}: {e:?}"))
}

#[track_caller]
fn until(what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + WATCHDOG;
    while !done() {
        assert!(Instant::now() < end, "watchdog: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// makibad in a thread, stopped when dropped.
struct Running(Arc<AtomicBool>, Option<std::thread::JoinHandle<()>>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
        if let Some(thread) = self.1.take() {
            let _ = thread.join();
        }
    }
}

/// A stand-in for a running suite: a script named `cargo-nextest` with its working folder `dir`,
/// killed with its process group and reaped when dropped.
struct Suite(Child);

impl Suite {
    fn start(dir: &Path) -> Suite {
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
        let running = Suite(child);
        until("the stand-in suite to be seen", || suite::running(dir));
        running
    }
}

impl Drop for Suite {
    fn drop(&mut self) {
        // SAFETY: kill has no preconditions; the group is the child's own (`process_group(0)`).
        unsafe {
            libc::kill(-(self.0.id() as libc::pid_t), libc::SIGKILL);
        }
        let _ = self.0.wait();
    }
}

/// The words of the screen's rows about the rule, in the band of the whole organization.
fn band_words(o: &Org, lang: &str) -> Vec<String> {
    let status = status_local::read(&o.state.join("state.db")).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let m = screen::model(&status, now.as_millis() as i64, &Words::new(lang));
    m["band"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["kind"] == RULE)
        .map(|r| r["words"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn a_marker_that_cannot_be_removed_holds_the_grant_and_shows() {
    let o = org("stuck", &["h", "q"]);
    o.ended_grant("h");
    let stuck = o.markers().join("h");
    std::fs::create_dir_all(stuck.join("kept")).unwrap();
    suite::write_marker(&o.markers(), "plain", 7).unwrap();
    o.queue("q");
    let path = stuck.display().to_string();
    let raised = format!("anomaly_raised {path}");

    let daemon = o.makibad();
    until("the anomaly, or a grant", || {
        !o.anomalies().is_empty() || o.grants().len() > 1
    });
    assert_eq!(
        o.grants(),
        ["h"],
        "the grant was handed on while the marker of an ended grant is there"
    );
    assert_eq!(o.anomalies(), [raised.as_str()]);
    assert_eq!(suite::queued(o.w.conn()).unwrap(), ["q"], "its place");
    assert!(
        !o.markers().join("plain").exists(),
        "a marker that can be removed is still there"
    );
    let notices = o.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains(&path), "{}", notices[0]);
    assert!(
        !notices[0].contains("remove what"),
        "the notice has the person delete what makibad did not make: {}",
        notices[0]
    );
    assert_eq!(
        band_words(&o, "en"),
        ["makiba cannot clear old permits for full test runs, so no new one can start"]
    );
    assert_eq!(
        band_words(&o, "ja"),
        [
            "\u{53e4}\u{3044}\u{5168}\u{30c6}\u{30b9}\u{30c8}\u{306e}\u{8a31}\u{53ef}\u{3092}\u{53d6}\u{308a}\u{6d88}\u{305b}\u{305a}\u{3001}\u{65b0}\u{3057}\u{3044}\u{5168}\u{30c6}\u{30b9}\u{30c8}\u{3092}\u{59cb}\u{3081}\u{3089}\u{308c}\u{306a}\u{3044}"
        ]
    );
    drop(daemon);

    let _daemon = o.makibad();
    std::thread::sleep(PAST_THE_WAIT);
    assert_eq!(o.anomalies(), [raised.as_str()], "after a restart");
    assert_eq!(o.notices().len(), 1, "after a restart");
    assert_eq!(o.grants(), ["h"], "after a restart");

    std::fs::rename(&stuck, o.state.join("moved-away")).unwrap();
    until("the grant handed on and the anomaly over", || {
        o.grants().len() > 1 && o.anomalies().len() > 1 && o.markers().join("q").exists()
    });
    assert_eq!(o.grants(), ["h", "q"]);
    assert_eq!(o.anomalies(), [raised, format!("anomaly_cleared {path}")]);
    let notices = o.notices();
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert!(notices[1].contains(&path), "{}", notices[1]);
    assert_eq!(band_words(&o, "en"), [""; 0]);
}

#[test]
fn an_ask_is_queued_while_the_marker_of_an_ended_grant_is_there() {
    let o = org("ask", &["h", "b"]);
    o.ended_grant("h");
    suite::write_marker(&o.markers(), "h", 1).unwrap();
    let r = o.ask("b");
    assert_eq!(r["granted"], json!(false), "{r}");
    assert_eq!(r["how"], json!("marker"), "{r}");
    assert_eq!(r["holder"], Value::Null, "{r}");
    assert_eq!(r["queued"], json!(true), "{r}");
    assert_eq!(r["place"], json!(1), "{r}");
    std::fs::remove_file(o.markers().join("h")).unwrap();
    let r = o.ask("b");
    assert_eq!(r["granted"], json!(true), "once the marker is gone: {r}");
}

#[test]
fn an_ask_is_queued_while_the_marker_folder_cannot_be_listed() {
    let o = org("folder", &["b"]);
    let folder = o.markers();
    std::fs::create_dir_all(folder.parent().unwrap()).unwrap();
    std::fs::write(&folder, "not a folder").unwrap();
    let r = o.ask("b");
    assert_eq!(r["granted"], json!(false), "{r}");
    assert_eq!(r["how"], json!("marker"), "{r}");
    std::fs::remove_file(&folder).unwrap();
    let r = o.ask("b");
    assert_eq!(r["granted"], json!(true), "once the folder is right: {r}");
}

#[test]
fn the_markers_are_listed_before_the_processes_are_read() {
    // The marker goes while the ask is between the two: it was seen.
    let o = org("order-marker", &["h", "b"]);
    o.ended_grant("h");
    suite::write_marker(&o.markers(), "h", 1).unwrap();
    let r = o.ask_held("b", || {
        std::fs::remove_file(o.markers().join("h")).unwrap();
    });
    assert_eq!(r["granted"], json!(false), "{r}");
    assert_eq!(r["how"], json!("marker"), "{r}");

    // A suite starts while the ask is between the two: it is seen.
    let o = org("order-suite", &["h", "b"]);
    o.ended_grant("h");
    let mut started = None;
    let r = o.ask_held("b", || started = Some(Suite::start(&o.folders.join("h"))));
    assert_eq!(r["granted"], json!(false), "{r}");
    assert_eq!(r["how"], json!("running"), "{r}");
    assert_eq!(r["holder"], json!("h"), "{r}");
    drop(started);
}
