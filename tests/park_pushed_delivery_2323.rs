//! Issue 2323: a message the channel pushed to a worker, which the delivery pass never confirmed,
//! no longer holds the worker's park, and with it its relaunch, for ever.
//!
//! A push into a worker at work is not confirmed by the delivery pass (it waits for a turn start
//! within its window after a push to an idle terminal), and nothing makes the worker read its box,
//! so the row stays `pending`. The park pass holds such a run only until its terminal is seen past
//! the push, as it does a message the pass confirmed (Issue 332), and records the rows it did not
//! wait for (`run_parked` `unconfirmed`); the unpark sets them back to be pushed again, under the
//! same message id. A typed message still pending holds the run as before: its typing may not have
//! returned.
//!
//! - The recorded sequence (task r225-1 of 2026-12-17): a worker acts on a pushed message that
//!   stays `pending`, reports a refused read inside a tool place that makibad adds itself
//!   (`read_refused` outcome `added`, `read_path_added`), goes idle, and is relaunched with it.
//! - A typed message not seen taken holds the park; a pushed one seen past does not.
//! - The unpark pushes the unconfirmed message again with its id, and never a typed one.
//!
//! One home and one set of makiba folders per test process (`world`), set before any test reads
//! the environment. The relaunch case runs `makibad` in this process on `Local` with the test
//! agent (as tests/read_extend_tools_2080.rs); the others use the park pass and the delivery pass
//! directly on a state of their own.

mod common;

use common::local::Local;
use common::makibad;
use makiba::agents::read_scope::Lists;
use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec, State};
use makiba::daemon::delivery::{Channel, Delivery};
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::park::{self, Park};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role, TAG_ORG, TAG_SPAWN, TAG_TASK_ID};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const AGENT: &str = env!("CARGO_BIN_EXE_makiba-fake-agent");
const PARK_AFTER_MS: u64 = 300;
const WAIT: u64 = 60;

struct World {
    root: PathBuf,
    home: PathBuf,
}

/// Make the home (with a cargo registry, a tool place) and makiba's folders once and point the
/// environment at them, before any test reads it (every test calls this first).
fn world() -> &'static World {
    static WORLD: OnceLock<World> = OnceLock::new();
    WORLD.get_or_init(|| {
        makibad::process_knowledge();
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let home = root.join("home");
        for d in ["tmp", "share", "workers", "docs", "repos"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for d in [".cargo/registry/x", ".claude/shell-snapshots"] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        std::fs::write(home.join(".cargo/registry/x/a.crate"), "stand-in").unwrap();
        // SAFETY: set once, before any test of this process reads the environment: each test
        // waits on this initialiser first.
        unsafe {
            std::env::set_var("HOME", &home);
            std::env::set_var("MAKIBA_DOOR", "none");
            std::env::set_var(
                "MAKIBA_FAKE_AGENT",
                json!([AGENT, "record", "working", "idle", "hang"]).to_string(),
            );
            std::env::set_var("MAKIBA_VERIFY_TIMEOUT_MS", "3000");
            std::env::set_var("MAKIBA_PARK_AFTER_MS", PARK_AFTER_MS.to_string());
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
            std::env::set_var("MAKIBA_PERSON_KEY", root.join("person.key"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("TMPDIR", root.join("tmp"));
        }
        World { root, home }
    })
}

/// Poll until `f` holds, for up to `secs` seconds.
fn wait_for(secs: u64, mut f: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < until {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// The payloads of the events of `kind`, oldest first.
fn events(c: &Connection, kind: &str) -> Vec<Value> {
    let mut q = c
        .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
        .unwrap();
    q.query_map([kind], |r| r.get::<_, Option<String>>(0))
        .unwrap()
        .map(|p| serde_json::from_str(&p.unwrap().unwrap_or_default()).unwrap_or(Value::Null))
        .collect()
}

/// A message from the secretary to `w-<task>`, recorded as the channel's push leaves it: the
/// delivery `pending` at `attempt` 1, pushed `pushed_ago` seconds ago, never confirmed. With
/// `typed`, recorded as `send_typed` does before it types (the launch `spawn`, no turn counter).
/// Returns the message's event id and its message id.
fn pushed(c: &Connection, task: &str, typed: bool, spawn: &str, pushed_ago: f64) -> (i64, i64) {
    let payload = if typed {
        json!({"typed": true, "spawn_id": spawn})
    } else {
        json!({})
    };
    c.execute(
        "INSERT INTO events (kind, actor, payload_json) VALUES ('message_sent', 'secretary', ?1)",
        [payload.to_string()],
    )
    .unwrap();
    let event = c.last_insert_rowid();
    c.execute(
        "INSERT INTO messages (event_id, sender, recipient, kind, run_id, body)
         VALUES (?1, 'secretary', 'w-' || ?2, 'message',
                 (SELECT id FROM runs WHERE task_id = ?2), 'Go on with the task.')",
        params![event, task],
    )
    .unwrap();
    let message = c.last_insert_rowid();
    c.execute(
        "INSERT INTO event_deliveries (source_event_id, recipient, status, attempt,
                                       first_attempt_at, last_attempt_at)
         VALUES (?1, 'w-' || ?2, 'pending', 1,
                 strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?3),
                 strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?3))",
        params![event, task, format!("-{pushed_ago} seconds")],
    )
    .unwrap();
    (event, message)
}

/// The status and attempt of the delivery of the event `event`.
fn delivery(c: &Connection, event: i64) -> (String, i64) {
    c.query_row(
        "SELECT status, attempt FROM event_deliveries WHERE source_event_id = ?1",
        [event],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .unwrap()
}

// ---- the recorded sequence: makibad in this process ---------------------------------------------

/// Ends every terminal of the base when the test ends, passed or failed.
struct EndAll(Local);

impl Drop for EndAll {
    fn drop(&mut self) {
        for t in self.0.list().unwrap_or_default() {
            let _ = self.0.end(&t.id);
        }
    }
}

struct Org {
    state: PathBuf,
    _end_all: EndAll,
    door: Door,
    stop: Arc<AtomicBool>,
    daemon: Option<JoinHandle<Result<(), String>>>,
}

impl Org {
    /// A queued document run `task` of project p in its own workplace; its agent names its
    /// conversation `conv-<task>`, which can be resumed.
    fn new(task: &str) -> Org {
        let World { root, .. } = world();
        let state =
            std::fs::canonicalize(tempfile::tempdir_in(root.join("tmp")).unwrap().keep()).unwrap();
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        w.ensure_project("p", None, None).unwrap();
        let work = state.join(format!("work-{task}"));
        std::fs::create_dir_all(&work).unwrap();
        let conversation = format!("conv-{task}");
        std::fs::write(work.join(".fake-conversation"), &conversation).unwrap();
        std::fs::write(work.join(&conversation), "[]").unwrap();
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("queued"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'spawn-' || ?1,
                         'document', 'fake', 'the brief of ' || ?1, ?2)",
                params![task, work.to_string_lossy()],
            )
            .unwrap();
        let local = Local::new();
        let door = Door::new(w, Arc::new(local.clone()), "fake".into());
        let stop = Arc::new(AtomicBool::new(false));
        let daemon = {
            let (dir, local, flag) = (state.clone(), local.clone(), Arc::clone(&stop));
            Some(std::thread::spawn(move || {
                makibad::run_until(&dir, &|| Box::new(local.clone()), flag)
            }))
        };
        Org {
            state,
            _end_all: EndAll(local),
            door,
            stop,
            daemon,
        }
    }

    fn db(&self) -> Connection {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    fn status(&self, task: &str) -> String {
        self.db()
            .query_row("SELECT status FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// The number of launches of `task`, and whether the newest is verified.
    fn launches(&self, task: &str) -> (i64, bool) {
        self.db()
            .query_row(
                "SELECT count(*), coalesce(max(CASE WHEN l.id = (SELECT max(id) FROM run_launch
                           WHERE run_id = r.id) THEN l.stage = 'verified' END), 0)
                 FROM run_launch l JOIN runs r ON r.id = l.run_id WHERE r.task_id = ?1",
                [task],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    /// The `spawn_id` of the newest launch of `task`.
    fn spawn(&self, task: &str) -> String {
        self.db()
            .query_row(
                "SELECT l.spawn_id FROM run_launch l JOIN runs r ON r.id = l.run_id
                 WHERE r.task_id = ?1 ORDER BY l.id DESC LIMIT 1",
                [task],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// Whether `task` is at work on launch `n`, verified, and its terminal has said `idle` since.
    fn is_at_work_and_idle(&self, task: &str, n: i64) -> bool {
        self.status(task) == "in_use"
            && self.launches(task) == (n, true)
            && self
                .db()
                .query_row(
                    "SELECT count(*) FROM events e WHERE e.kind = 'terminal_status'
                       AND json_extract(e.payload_json, '$.state') = 'idle'
                       AND json_extract(e.payload_json, '$.spawn_id') = (SELECT l.spawn_id
                           FROM run_launch l WHERE l.run_id = e.run_id
                           ORDER BY l.id DESC LIMIT 1)
                       AND e.run_id = (SELECT id FROM runs WHERE task_id = ?1)",
                    [task],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(0)
                >= 1
    }

    /// `report blocked` of the worker of `task`, naming `path` as its refused read.
    fn report(&self, task: &str, path: &str) -> Result<Value, (ErrorKind, String)> {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .unwrap();
        let key = issue_key(&w, Role::Worker, &format!("w-{task}"), Some(run), None).unwrap();
        drop(w);
        self.door
            .handle(
                Some(&key),
                "report",
                json!({"state": "blocked", "task": task,
                       "text": format!("The sandbox refused a read of {path}; the task needs it."),
                       "refused_read": path}),
                None,
                true,
            )
            .map_err(|e| (e.kind, e.message))
    }
}

impl Drop for Org {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.daemon.take() {
            let _ = t.join();
        }
    }
}

/// The recorded sequence: a message pushed to the worker while it was at work stays `pending`
/// although the worker acted on it; the worker then reports a refused read inside a tool place,
/// which makibad adds itself, and goes idle. The run is parked and relaunched on a launch whose
/// settings hold the place, and `run_parked` names the message it did not wait for.
#[test]
fn a_worker_held_by_a_pushed_message_it_acted_on_is_relaunched_for_its_added_read_path() {
    let World { home, .. } = world();
    let org = Org::new("q1");
    assert!(
        wait_for(WAIT, || org.is_at_work_and_idle("q1", 1)),
        "q1 not at work and idle on launch 1: {} {:?}",
        org.status("q1"),
        org.launches("q1")
    );

    // A message pushed while the worker was at work, never confirmed; the worker acts on it.
    let spawn = org.spawn("q1");
    let (event, _) = {
        let c = Connection::open(org.state.join("state.db")).unwrap();
        c.busy_timeout(Duration::from_secs(10)).unwrap();
        let pushed = pushed(&c, "q1", false, &spawn, 2.0);
        for state in ["working", "done"] {
            c.execute(
                "INSERT INTO events (kind, actor, run_id, payload_json)
                 VALUES ('terminal_status', 'makibad', (SELECT id FROM runs WHERE task_id = 'q1'),
                         json_object('role', 'worker', 'task_id', 'q1', 'spawn_id', ?1,
                                     'state', ?2))",
                params![spawn, state],
            )
            .unwrap();
        }
        pushed
    };
    assert_eq!(delivery(&org.db(), event), ("pending".to_string(), 1));

    // The refused read inside a tool place, added by makibad itself.
    let a = "~/.cargo/registry/x/a.crate";
    org.report("q1", a).unwrap();
    let refused = events(&org.db(), "read_refused");
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0]["outcome"], json!("added"), "{refused:?}");
    assert_eq!(events(&org.db(), "read_path_added").len(), 1);

    // Parked once idle, and relaunched with the place.
    assert!(
        wait_for(WAIT, || org.is_at_work_and_idle("q1", 2)),
        "q1 was not relaunched: {} {:?}; run_parked {:?}; the delivery {:?}",
        org.status("q1"),
        org.launches("q1"),
        events(&org.db(), "run_parked"),
        delivery(&org.db(), event)
    );
    let settings: Value = serde_json::from_str(
        &std::fs::read_to_string(org.state.join("settings").join("q1.json")).unwrap(),
    )
    .unwrap();
    assert!(
        Lists::of(&settings, home).may_read(&home.join(".cargo/registry/x/a.crate")),
        "{settings}"
    );
    let parked = events(&org.db(), "run_parked");
    assert_eq!(parked.len(), 1, "{parked:?}");
    assert_eq!(parked[0]["unconfirmed"], json!([event]), "{parked:?}");
}

// ---- the park pass and the delivery pass on a state of their own ---------------------------------

/// A run `t` at work with a verified launch `s1` of conversation `c1`, one live worker key, an
/// escalated question, and an idle status of its terminal written 30 seconds ago.
fn waiting_run(dir: &Path) -> StateWriter {
    let w = StateWriter::open(&dir.join("state.db")).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t",
        project_slug: "p",
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute_batch(
            "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, conversation_id)
             VALUES (1, 's1', 'fake', 'b', '/w', 'verified', 'c1');
             INSERT INTO agents (agent_id, role, run_id, key_sha256, spawn_id)
             VALUES ('w-t', 'worker', 1, 'h1', 's1');
             INSERT INTO pending (run_id, kind, question, status)
             VALUES (1, 'question', 'q?', 'escalated');
             INSERT INTO events (kind, run_id, occurred_at, payload_json)
             VALUES ('terminal_status', 1, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-30 seconds'),
                     json_object('spawn_id', 's1', 'state', 'idle'));",
        )
        .unwrap();
    w
}

/// A terminal record of the launch `s1` that arrived 5 seconds ago, written now.
fn seen(w: &StateWriter) {
    w.conn()
        .execute(
            "INSERT INTO events (kind, run_id, occurred_at, payload_json)
             VALUES ('terminal_status', 1, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-5 seconds'),
                     json_object('spawn_id', 's1', 'state', 'idle'))",
            [],
        )
        .unwrap();
}

/// One park pass on a base where the launch `s1` has one terminal, alive and idle.
fn park_pass(w: &StateWriter) -> Vec<String> {
    let stub = Stub::new();
    let t = stub
        .launch(&LaunchSpec {
            argv: vec![],
            cwd: "/".into(),
            name: "w-t".into(),
            tags: BTreeMap::from([
                (TAG_SPAWN.to_string(), "s1".to_string()),
                (TAG_ORG.to_string(), "/org".to_string()),
                (TAG_TASK_ID.to_string(), "t".to_string()),
            ]),
            env: BTreeMap::new(),
            unset: vec![],
        })
        .unwrap();
    stub.set_state(&t, State::Idle);
    Park::new("/org", Duration::from_millis(1000))
        .pass(w, &stub)
        .unwrap()
}

/// A typed message still pending (its typing not known to have returned) holds the run, even
/// with a terminal record after it; a pushed one seen past does not, and `run_parked` names it.
#[test]
fn a_typed_message_not_yet_seen_taken_still_holds_the_park() {
    world();
    let dir = tempfile::tempdir().unwrap();
    let w = waiting_run(dir.path());
    pushed(w.conn(), "t", true, "s1", 10.0);
    seen(&w);
    assert!(park_pass(&w).is_empty(), "parked over a typed message");

    let dir = tempfile::tempdir().unwrap();
    let w = waiting_run(dir.path());
    let (event, _) = pushed(w.conn(), "t", false, "s1", 10.0);
    seen(&w);
    assert_eq!(park_pass(&w), ["t"], "held by a pushed message seen past");
    let parked = events(w.conn(), "run_parked");
    assert_eq!(parked.len(), 1, "{parked:?}");
    assert_eq!(parked[0]["unconfirmed"], json!([event]), "{parked:?}");
}

/// A channel that reaches every recipient and keeps what it was given.
struct Recording(Arc<Mutex<Vec<(String, String)>>>);

impl Channel for Recording {
    fn reaches(&self, _recipient: &str) -> bool {
        true
    }
    fn push(&self, recipient: &str, text: &str) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .push((recipient.to_string(), text.to_string()));
        Ok(())
    }
}

/// The unpark sets the worker's pushed, unconfirmed message back to be pushed again: the next
/// delivery pass pushes it under its own id. A typed one is never pushed again.
#[test]
fn unpark_pushes_an_unconfirmed_message_again_and_never_a_typed_one() {
    world();
    let dir = tempfile::tempdir().unwrap();
    let w = waiting_run(dir.path());
    let (channel_event, channel_id) = pushed(w.conn(), "t", false, "s1", 10.0);
    let (typed_event, typed_id) = pushed(w.conn(), "t", true, "s1", 10.0);
    w.conn()
        .execute_batch(
            "UPDATE runs SET status = 'parked' WHERE id = 1;
             UPDATE pending SET status = 'answered' WHERE run_id = 1;",
        )
        .unwrap();
    assert!(park::unpark(&w, "t", "answered", json!(null)).unwrap());

    let given = Arc::new(Mutex::new(Vec::new()));
    let mut d = Delivery::new(Box::new(Recording(Arc::clone(&given))));
    d.pass(&w).unwrap();
    let given = given.lock().unwrap().clone();
    let to_worker: Vec<&String> = given
        .iter()
        .filter(|(r, _)| r == "w-t")
        .map(|(_, t)| t)
        .collect();
    assert!(
        to_worker
            .iter()
            .any(|t| t.contains(&format!("id=\"{channel_id}\""))),
        "the unconfirmed message was not pushed again: {given:?}"
    );
    assert!(
        !to_worker
            .iter()
            .any(|t| t.contains(&format!("id=\"{typed_id}\""))),
        "a typed message was pushed: {given:?}"
    );
    assert_eq!(
        delivery(w.conn(), channel_event),
        ("pending".to_string(), 1)
    );
    assert_eq!(delivery(w.conn(), typed_event), ("pending".to_string(), 1));
}
