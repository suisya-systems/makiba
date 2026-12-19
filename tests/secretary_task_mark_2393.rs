//! Issue 2393: a secretary that marked itself "in a task until it ends" is not asked to renew
//! while its context is between `CONTEXT_LIMIT` (300 000) and the hard limit (500 000), even
//! when it is idle; past the hard limit the ask goes ahead and names the task. The mark ends
//! with `mark --end` and does not outlive the secretary that set it. `status` shows it.
//!
//! The harness is that of tests/secretary_context_renew.rs: the daemon runs in this process on
//! `Local`, whose secretary is the test agent with the context size in `.fake-context`; the
//! secretary's key is its token in the launch spec's MCP configuration.

mod common;

use common::local::Local;
use common::makibad;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, EventStream, LaunchSpec, State, Terminal, TerminalRef,
};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const AGENT: &str = env!("CARGO_BIN_EXE_makiba-fake-agent");
const WAIT: Duration = Duration::from_secs(60);
const RUNS: &[&str] = &["working", "idle", "hang"];
/// Longer than makibad's time between two reads of the secretary's context.
const SETTLE: Duration = Duration::from_secs(7);
const LARGE: &str = "300000";
const SMALL: &str = "1000";
/// Over the hard limit.
const HUGE: &str = "500000";
const LABEL: &str = "filing the grand-plan Issues";

static ENV: Mutex<()> = Mutex::new(());

#[derive(Clone)]
struct Rec {
    local: Local,
    specs: Arc<Mutex<Vec<LaunchSpec>>>,
}

impl Base for Rec {
    fn name(&self) -> &'static str {
        self.local.name()
    }
    fn hello(&self) -> Result<BaseInfo, BaseError> {
        self.local.hello()
    }
    fn launch(&self, spec: &LaunchSpec) -> Result<TerminalRef, BaseError> {
        self.specs.lock().unwrap().push(spec.clone());
        self.local.launch(spec)
    }
    fn list(&self) -> Result<Vec<Terminal>, BaseError> {
        self.local.list()
    }
    fn get(&self, t: &TerminalRef) -> Result<Terminal, BaseError> {
        self.local.get(t)
    }
    fn read(&self, t: &TerminalRef, lines: usize) -> Result<Vec<String>, BaseError> {
        self.local.read(t, lines)
    }
    fn keys(&self, t: &TerminalRef, keys: &[&str]) -> Result<(), BaseError> {
        self.local.keys(t, keys)
    }
    fn send(&self, t: &TerminalRef, text: &str, only_if_idle: bool) -> Result<(), BaseError> {
        self.local.send(t, text, only_if_idle)
    }
    fn end(&self, t: &TerminalRef) -> Result<(), BaseError> {
        self.local.end(t)
    }
    fn events(&self) -> Result<EventStream, BaseError> {
        self.local.events()
    }
    fn start(&self) -> Result<(), BaseError> {
        self.local.start()
    }
    fn worker_denies(&self) -> BaseDenies {
        self.local.worker_denies()
    }
}

type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

struct Org {
    dir: PathBuf,
    base: Rec,
    door: Option<Door>,
    daemon: Option<Daemon>,
    _tmp: tempfile::TempDir,
    _knowledge: makibad::Knowledge,
    _env: MutexGuard<'static, ()>,
}

impl Drop for Org {
    fn drop(&mut self) {
        if let Some((stop, daemon)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = daemon.join();
        }
        for t in self.base.list().unwrap_or_default() {
            let _ = self.base.end(&t.id);
        }
    }
}

fn org(context: &str) -> Org {
    let env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let dir = root.join("state");
    std::fs::create_dir_all(dir.join("secretary")).unwrap();
    {
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        issue_key(&w, Role::Person, "person", None, None).unwrap();
    }
    let steps = root.join("steps.json");
    std::fs::write(&steps, json!(RUNS).to_string()).unwrap();
    let agent = json!([AGENT, "record", format!("steps:{}", steps.display())]).to_string();
    let held_knowledge = makibad::use_knowledge(&root.join("knowledge"));
    // SAFETY: the lock above is held for the whole test; no daemon of an earlier test is running.
    unsafe {
        std::env::set_var("MAKIBA_FAKE_AGENT", agent);
        std::env::set_var("MAKIBA_LAUNCH_AGENT", "fake");
        std::env::set_var("MAKIBA_SECRETARY", "1");
        std::env::set_var("MAKIBA_VERIFY_TIMEOUT_MS", "60000");
        std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        std::env::set_var("MAKIBA_PERSON_KEY", root.join("config/person.key"));
        std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
        std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        std::env::set_var("MAKIBA_CURATOR_TIMEOUT_MS", "600000");
        std::env::remove_var("MAKIBA_SECRETARY_REMOTE_CONTROL");
    }
    let o = Org {
        dir,
        base: Rec {
            local: Local::new(),
            specs: Arc::default(),
        },
        door: None,
        daemon: None,
        _tmp: tmp,
        _knowledge: held_knowledge,
        _env: env,
    };
    o.set_context(context);
    o
}

impl Org {
    fn set_context(&self, tokens: &str) {
        std::fs::write(self.dir.join("secretary/.fake-context"), tokens).unwrap();
    }

    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, base, flag) = (self.dir.clone(), self.base.clone(), Arc::clone(&stop));
        let daemon =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(base.clone()), flag));
        self.daemon = Some((stop, daemon));
        let until = Instant::now() + WAIT;
        let w = loop {
            match StateWriter::open(&self.dir.join("state.db")) {
                Ok(w) => break w,
                Err(e) if Instant::now() < until => {
                    eprintln!("door open: {e}; again");
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => panic!("cannot open the door's database: {e}"),
            }
        };
        self.door = Some(Door::new(w, Arc::new(self.base.clone()), "fake".into()));
    }

    fn call(&self, key: &str, verb: &str, args: Value) -> Result<Value, String> {
        self.door
            .as_ref()
            .unwrap()
            .handle(Some(key), verb, args, None, true)
            .map_err(|e| format!("{e:?}"))
    }

    fn one<T: rusqlite::types::FromSql>(&self, sql: &str, p: impl rusqlite::Params) -> Option<T> {
        let c = Connection::open_with_flags(
            self.dir.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        c.busy_timeout(Duration::from_secs(5)).unwrap();
        c.query_row(sql, p, |r| r.get(0)).optional().unwrap()
    }

    fn until(&self, what: &str, f: impl Fn(&Org) -> bool) {
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            if f(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("timed out waiting for: {what}");
    }

    fn token(&self) -> String {
        let specs = self.base.specs.lock().unwrap();
        let spec = specs.iter().rev().find(|s| s.name == "secretary").unwrap();
        let i = spec.argv.iter().position(|a| a == "--mcp-config").unwrap();
        let config: Value = serde_json::from_str(&spec.argv[i + 1]).unwrap();
        config["mcpServers"]["makiba"]["headers"]["Authorization"]
            .as_str()
            .unwrap()
            .strip_prefix("Bearer ")
            .unwrap()
            .to_string()
    }

    fn newest_secretary(&self) -> Option<String> {
        self.one(
            "SELECT spawn_id FROM run_launch WHERE role = 'secretary' ORDER BY id DESC LIMIT 1",
            [],
        )
    }

    fn running_secretary(&self) -> String {
        self.until("a verified, idle secretary", |o| {
            let Some(spawn) = o.newest_secretary() else {
                return false;
            };
            let verified = o
                .one::<String>("SELECT stage FROM run_launch WHERE spawn_id = ?1", [&spawn])
                .as_deref()
                == Some("verified");
            verified
                && o.base.list().unwrap().iter().any(|t| {
                    t.name == "secretary"
                        && t.alive
                        && t.tags.get("makiba.spawn") == Some(&spawn)
                        && t.status.as_ref().map(|s| s.state) == Some(State::Idle)
                })
        });
        self.newest_secretary().unwrap()
    }

    fn asks(&self, spawn: &str) -> i64 {
        self.one(
            "SELECT count(*) FROM events WHERE kind = 'message_sent'
               AND json_extract(payload_json, '$.renew_ask.spawn') = ?1",
            [spawn],
        )
        .unwrap()
    }

    /// The body of makibad's ask to the secretary of launch `spawn`.
    fn ask_body(&self, spawn: &str) -> String {
        self.one(
            "SELECT m.body FROM messages m JOIN events e ON e.id = m.event_id
             WHERE e.kind = 'message_sent'
               AND json_extract(e.payload_json, '$.renew_ask.spawn') = ?1",
            [spawn],
        )
        .unwrap()
    }

    fn mark(&self, label: &str) {
        let r = self.call(&self.token(), "mark", json!({"label": label}));
        assert!(r.is_ok(), "mark: {r:?}");
    }

    fn status(&self) -> Value {
        self.call(&self.token(), "status", json!({})).unwrap()
    }
}

/// Marked and idle above `CONTEXT_LIMIT`: no ask. Past the hard limit: asked once, and the ask
/// names the marked task and asks for how far it got.
#[test]
fn a_marked_secretary_is_asked_only_past_the_hard_limit_and_the_ask_names_the_task() {
    let mut o = org(SMALL);
    o.start();
    let old = o.running_secretary();
    o.mark(LABEL);
    o.set_context(LARGE);
    std::thread::sleep(SETTLE);
    assert_eq!(o.asks(&old), 0, "a marked secretary at the limit was asked");

    o.set_context(HUGE);
    o.until("makibad asks the marked secretary to renew", |o| {
        o.asks(&old) == 1
    });
    let body = o.ask_body(&old);
    assert!(body.contains(LABEL), "{body}");
    assert!(
        body.contains("renew") && body.contains("handover"),
        "{body}"
    );
    assert!(body.contains("how far"), "{body}");
}

/// The mark shows in `status` while it stands, and ending it lets the ask go ahead at once.
#[test]
fn the_mark_shows_in_status_and_ending_it_lets_the_ask_go_ahead() {
    let mut o = org(SMALL);
    o.start();
    let old = o.running_secretary();
    assert!(o.status().get("secretary_task").is_none());
    o.mark(LABEL);
    assert_eq!(o.status()["secretary_task"]["label"], LABEL);
    o.set_context(LARGE);
    std::thread::sleep(SETTLE);
    assert_eq!(o.asks(&old), 0);

    let r = o.call(&o.token(), "mark", json!({"end": true}));
    assert!(r.is_ok(), "mark end: {r:?}");
    assert!(o.status().get("secretary_task").is_none());
    o.until("makibad asks once the mark ended", |o| o.asks(&old) == 1);
    let body = o.ask_body(&old);
    assert!(!body.contains(LABEL), "{body}");
}

/// A mark does not outlive the secretary that set it: the one that replaces it is asked at the
/// limit and shows no mark.
#[test]
fn a_mark_does_not_outlive_its_secretary() {
    let mut o = org(SMALL);
    o.start();
    let old = o.running_secretary();
    o.mark(LABEL);
    let r = o.call(
        &o.token(),
        "renew",
        json!({"handover": "Filing the grand-plan Issues; 5 of 19 filed."}),
    );
    assert!(r.is_ok(), "renew: {r:?}");
    o.until("the secretary was replaced", |o| {
        o.newest_secretary().is_some_and(|n| n != old)
            && o.one::<i64>(
                "SELECT count(*) FROM events WHERE kind = 'secretary_renewed'",
                [],
            ) == Some(1)
    });
    let new = o.running_secretary();
    assert!(o.status().get("secretary_task").is_none());
    o.set_context(LARGE);
    o.until("the new secretary is asked", |o| o.asks(&new) == 1);
}
