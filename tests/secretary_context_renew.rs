//! Issue 275: makibad asks the secretary to renew itself when its context is large.
//!
//! The daemon runs in this process on `Local` (tests/common/local.rs), which really runs each
//! terminal's argv: the secretary is the test agent, whose context size is the number in
//! `.fake-context` of its folder (`<state>/secretary`). The base is wrapped to keep every launch
//! spec: the secretary's key is its token in the spec's MCP configuration, which is how the test
//! calls the door as the secretary. The test writes `state.db` only before the daemon starts.
//!
//! The ask is named by its `message_sent` event, whose `renew_ask` carries the spawn it was for,
//! never counted in total among other notices.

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
/// Longer than makibad's time between two reads of the secretary's context.
const SETTLE: Duration = Duration::from_secs(7);
/// At the limit (Issue 818: 300 000 tokens), and under it.
const LARGE: &str = "300000";
const SMALL: &str = "1000";
/// Over the limit before Issue 818 (150 000 tokens), under the limit after it.
const MIDDLE: &str = "200000";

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
    /// The secretary's context size, as the test agent reports it.
    fn set_context(&self, tokens: &str) {
        std::fs::write(self.dir.join("secretary/.fake-context"), tokens).unwrap();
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

    /// How many times makibad asked the secretary of launch `spawn` to renew.
    fn asks(&self, spawn: &str) -> i64 {
        self.one(
            "SELECT count(*) FROM events WHERE kind = 'message_sent'
               AND json_extract(payload_json, '$.renew_ask.spawn') = ?1",
            [spawn],
        )
        .unwrap()
    }

    /// The `renew_ask` of makibad's ask to the secretary of launch `spawn`.
    fn ask_payload(&self, spawn: &str) -> Value {
        let payload: String = self
            .one(
                "SELECT json_extract(payload_json, '$.renew_ask') FROM events
                 WHERE kind = 'message_sent' AND json_extract(payload_json, '$.renew_ask.spawn') = ?1",
                [spawn],
            )
            .unwrap();
        serde_json::from_str(&payload).unwrap()
    }

    /// The message of makibad's ask to the secretary of launch `spawn`.
    fn ask_message(&self, spawn: &str) -> i64 {
        self.one(
            "SELECT json_extract(payload_json, '$.message_id') FROM events
             WHERE kind = 'message_sent' AND json_extract(payload_json, '$.renew_ask.spawn') = ?1",
            [spawn],
        )
        .unwrap()
    }

    /// The delivery state of message `id` to the secretary.
    fn delivery(&self, id: i64) -> Option<String> {
        self.one(
            "SELECT d.status FROM event_deliveries d JOIN messages m ON m.event_id = d.source_event_id
             WHERE m.id = ?1 AND d.recipient = 'secretary'",
            [id],
        )
    }

    /// The ids of the messages `inbox` returns to the holder of `token`.
    fn inbox(&self, token: &str) -> Vec<i64> {
        let r = self.call(token, "inbox", json!({})).unwrap();
        r["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_i64().unwrap())
            .collect()
    }

    /// The secretary of `token` renews itself; the spawn of the secretary that replaced `old`.
    fn renew(&self, token: &str, old: &str) -> String {
        let r = self.call(
            token,
            "renew",
            json!({"handover": "Waiting on the person's answer."}),
        );
        assert!(r.is_ok(), "renew: {r:?}");
        self.until("secretary_renewed", |o| {
            o.one::<i64>(
                "SELECT count(*) FROM events WHERE kind = 'secretary_renewed'
                   AND json_extract(payload_json, '$.old') = ?1",
                [old],
            ) == Some(1)
        });
        let new = self.newest_secretary().unwrap();
        assert_ne!(new, old);
        new
    }
}

/// A secretary under the limit is not asked; once over it, it is asked once, by a notice of
/// makibad that names `renew`, and it renews from that ask.
#[test]
fn a_secretary_over_the_context_limit_is_asked_once_to_renew() {
    let mut o = org(SMALL);
    o.start();
    let old = o.running_secretary();
    std::thread::sleep(SETTLE);
    assert_eq!(o.asks(&old), 0, "a secretary under the limit was asked");

    o.set_context(LARGE);
    o.until("makibad asks the secretary to renew", |o| o.asks(&old) == 1);
    let ask = o.ask_message(&old);
    let (sender, kind, body): (Option<String>, Option<String>, Option<String>) = (
        o.one("SELECT sender FROM messages WHERE id = ?1", [ask]),
        o.one("SELECT kind FROM messages WHERE id = ?1", [ask]),
        o.one("SELECT body FROM messages WHERE id = ?1", [ask]),
    );
    assert_eq!(sender.as_deref(), Some("makibad"));
    assert_eq!(kind.as_deref(), Some("notice"));
    let body = body.unwrap();
    assert!(
        body.contains("renew") && body.contains("handover"),
        "{body}"
    );
    // Still over the limit, still idle: once per launch.
    std::thread::sleep(SETTLE);
    assert_eq!(o.asks(&old), 1, "the secretary was asked again");

    // The secretary reads the ask and renews; the next one is small and is not asked.
    let token = o.token();
    assert!(o.inbox(&token).contains(&ask));
    o.set_context(SMALL);
    let new = o.renew(&token, &old);
    o.running_secretary();
    std::thread::sleep(SETTLE);
    assert_eq!(o.asks(&new), 0, "the new secretary was asked");
}

/// An ask the old secretary never read does not reach the secretary that replaced it.
#[test]
fn an_unread_ask_does_not_reach_the_next_secretary() {
    let mut o = org(LARGE);
    o.start();
    let old = o.running_secretary();
    o.until("makibad asks the secretary to renew", |o| o.asks(&old) == 1);
    let ask = o.ask_message(&old);
    assert_eq!(o.delivery(ask).as_deref(), Some("pending"));

    o.set_context(SMALL);
    let new = o.renew(&o.token(), &old);
    o.running_secretary();
    assert!(
        !o.inbox(&o.token()).contains(&ask),
        "the old secretary's ask reached the new one"
    );
    assert_eq!(o.delivery(ask).as_deref(), Some("failed"));
    assert_eq!(o.asks(&new), 0);
}

/// Issue 818: the limit is 300 000 tokens. A secretary at 200 000 (over the old limit of 150 000)
/// is not asked; at 300 000 it is asked once, and the ask names the new limit.
#[test]
fn a_secretary_between_the_old_and_new_limits_is_not_asked() {
    let mut o = org(MIDDLE);
    o.start();
    let old = o.running_secretary();
    std::thread::sleep(SETTLE);
    assert_eq!(o.asks(&old), 0, "a secretary at 200000 tokens was asked");

    o.set_context(LARGE);
    o.until("makibad asks the secretary to renew", |o| o.asks(&old) == 1);
    let ask = o.ask_payload(&old);
    assert_eq!(ask["limit"], 300_000, "{ask}");
    assert_eq!(ask["tokens"], 300_000, "{ask}");
}
