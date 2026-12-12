//! Issue 1978: a renewal the secretary asked for waits while the person's last typed prompt is
//! younger than `renew_idle_minutes` (default 5) and goes on once they have been idle that long.
//!
//! The daemon runs in this process on `Local` (tests/common/local.rs); the secretary is the test
//! agent, whose last typed prompt is the time in `.fake-person-input` of its folder
//! (`<state>/secretary`), as the real agent reads it from the conversation's transcript. A folder
//! with no such file is an unreadable transcript, which does not make the renewal wait. The test
//! writes `state.db` only before the daemon starts. A renewal that waited is told by its row
//! having no `old` and by the old secretary still running.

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
/// An agent that starts, reports a turn and waits.
const RUNS: &[&str] = &["working", "idle", "hang"];
/// Longer than makibad's time between two reads of the secretary (a pass, and its reads of the
/// person's last prompt, are at most this far apart).
const SETTLE: Duration = Duration::from_secs(7);
/// Under makibad's context limit: it never asks the secretary to renew by itself.
const SMALL: &str = "1000";

/// The environment is the process's: one test at a time holds it.
static ENV: Mutex<()> = Mutex::new(());

/// `Local`, keeping every launch spec.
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
    /// The person's key, issued before the start.
    person: String,
    base: Rec,
    door: Option<Door>,
    daemon: Option<Daemon>,
    _tmp: tempfile::TempDir,
    _knowledge: makibad::Knowledge,
    _env: MutexGuard<'static, ()>,
}

/// The daemon is stopped and every terminal ended when the test ends, passed or failed.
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

/// An organization whose secretary follows `RUNS` and whose context starts at `context`.
fn org(context: &str) -> Org {
    let env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let dir = root.join("state");
    std::fs::create_dir_all(dir.join("secretary")).unwrap();
    let person = {
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        issue_key(&w, Role::Person, "person", None, None).unwrap()
    };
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
        person,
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
    /// The secretary's context size, as the test agent reports it.
    fn set_context(&self, tokens: &str) {
        std::fs::write(self.dir.join("secretary/.fake-context"), tokens).unwrap();
    }

    /// The person's last typed prompt was `minutes` ago, as the test agent reports it.
    fn typed(&self, minutes: u32) {
        let at: String = Connection::open_in_memory()
            .unwrap()
            .query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1)",
                [format!("-{minutes} minutes")],
                |r| r.get(0),
            )
            .unwrap();
        std::fs::write(self.dir.join("secretary/.fake-person-input"), at).unwrap();
    }

    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, base, flag) = (self.dir.clone(), self.base.clone(), Arc::clone(&stop));
        let daemon =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(base.clone()), flag));
        self.daemon = Some((stop, daemon));
        // The daemon opens the database as it starts: a busy open is tried again.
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

    /// A request through the door, as the agent holding `key`.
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

    /// The token of the newest secretary launch, from its MCP configuration.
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

    /// A secretary that runs: its launch verified, its terminal live and idle. Returns its spawn.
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

    /// The renewal row's result, and whether it is still `accepted`.
    fn renewal(&self) -> (String, Option<Value>) {
        let row: (String, Option<String>) = {
            let c = Connection::open_with_flags(
                self.dir.join("state.db"),
                OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .unwrap();
            c.busy_timeout(Duration::from_secs(5)).unwrap();
            c.query_row(
                "SELECT status, result_json FROM commands WHERE verb = 'renew' ORDER BY id DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        };
        (row.0, row.1.map(|r| serde_json::from_str(&r).unwrap()))
    }

    /// The secretary of launch `spawn` still has its terminal and its key.
    fn still_running(&self, spawn: &str) -> bool {
        self.base.list().unwrap().iter().any(|t| {
            t.name == "secretary"
                && t.alive
                && t.tags.get("makiba.spawn").map(String::as_str) == Some(spawn)
        })
    }

    /// The renewal that replaced `old` is recorded.
    fn renewed(&self, old: &str) -> bool {
        self.one::<i64>(
            "SELECT count(*) FROM events WHERE kind = 'secretary_renewed'
               AND json_extract(payload_json, '$.old') = ?1",
            [old],
        ) == Some(1)
    }

    /// The renewal asked for stays where it is: no `old` is recorded, the secretary runs.
    fn assert_waits(&self, old: &str, why: &str) {
        std::thread::sleep(SETTLE);
        let (status, result) = self.renewal();
        assert_eq!(
            status, "accepted",
            "{why}: the row was finished: {result:?}"
        );
        let recorded = result
            .as_ref()
            .is_some_and(|r| r["result"].get("old").is_some());
        assert!(!recorded, "{why}: the renewal went on: {result:?}");
        assert!(self.still_running(old), "{why}: the secretary was ended");
        assert!(!self.renewed(old), "{why}: the secretary was renewed");
    }
}

/// A person who typed a minute ago is not interrupted, however long the renewal has waited; once
/// the last prompt is older than the five minutes, the renewal goes on.
#[test]
fn a_renewal_waits_for_the_person_and_goes_on_once_they_are_idle() {
    let mut o = org(SMALL);
    o.typed(1);
    o.start();
    let old = o.running_secretary();
    let token = o.token();
    let r = o.call(
        &token,
        "renew",
        json!({"handover": "Waiting on the person."}),
    );
    assert!(r.is_ok(), "renew: {r:?}");
    o.assert_waits(&old, "a prompt one minute old");
    // The person's last prompt is now six minutes old: idle for more than five.
    o.typed(6);
    o.until("secretary_renewed", |o| o.renewed(&old));
    assert!(!o.still_running(&old));
}

/// The wait is the person's setting: ten minutes holds a prompt six minutes old, five lets it go.
#[test]
fn the_idle_time_is_the_persons_setting() {
    let mut o = org(SMALL);
    o.typed(6);
    o.start();
    let old = o.running_secretary();
    let key = o.person.clone();
    // `config` is the person's command, not an agent's tool: the door's other entrance.
    let set = |v: &str| {
        o.door
            .as_ref()
            .unwrap()
            .handle(
                Some(&key),
                "config",
                json!({"action": "set", "key": "renew_idle_minutes", "value": v}),
                None,
                false,
            )
            .map_err(|e| format!("{e:?}"))
    };
    let r = set("10");
    assert!(r.is_ok(), "config set renew_idle_minutes 10: {r:?}");
    let token = o.token();
    let r = o.call(
        &token,
        "renew",
        json!({"handover": "Waiting on the person."}),
    );
    assert!(r.is_ok(), "renew: {r:?}");
    o.assert_waits(&old, "ten minutes set, a prompt six minutes old");
    let r = set("5");
    assert!(r.is_ok(), "config set renew_idle_minutes 5: {r:?}");
    o.until("secretary_renewed", |o| o.renewed(&old));
}
