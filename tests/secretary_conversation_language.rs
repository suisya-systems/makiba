//! Issue 770: the secretary reads the organization's `conversation_language` from `makibad` at
//! every launch, first launch and renewal alike, through its `status` tool.
//!
//! The daemon runs in this process on `Local` (tests/common/local.rs), which really runs each
//! terminal's argv: the secretary is the test agent. The base is wrapped to keep every launch
//! spec: the secretary's key is its token in the spec's MCP configuration, which is how the test
//! calls the door as the secretary (`Door::handle`, the handler the MCP server calls). The person
//! sets the language through the door before the daemon starts; makibad's environment is English
//! (`C`), so a Japanese answer comes from the setting.

mod common;

use common::local::Local;
use common::makibad;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, EventStream, LaunchSpec, Terminal, TerminalRef,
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

/// An organization whose `conversation_language` the person set to `code`, in an English locale.
fn org(code: &str) -> Org {
    let env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let dir = root.join("state");
    std::fs::create_dir_all(&dir).unwrap();
    {
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(makiba::base::stub::Stub::new()), "fake".into());
        let args = json!({"action": "set", "key": "conversation_language", "value": code});
        let r = door.handle(Some(&person), "config", args, None, false);
        assert!(r.is_ok(), "config set conversation_language {code}: {r:?}");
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
        std::env::set_var("LC_ALL", "C");
        std::env::set_var("LANG", "C");
        std::env::remove_var("LC_MESSAGES");
    }
    Org {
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
    }
}

impl Org {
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

    /// The newest secretary launch's spawn id.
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
                        && t.status.as_ref().map(|s| s.state) == Some(makiba::base::State::Idle)
                })
        });
        self.newest_secretary().unwrap()
    }

    /// The token of the newest launch of the secretary, from its MCP configuration.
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

    /// `conversation_language` of the secretary's `status`, read with `token`.
    fn language(&self, token: &str) -> Value {
        let v = self.call(token, "status", json!({})).unwrap();
        v.get("conversation_language")
            .cloned()
            .unwrap_or_else(|| panic!("status carries no conversation_language: {v}"))
    }
}

#[test]
fn the_secretary_reads_conversation_language_from_status_at_first_launch_and_after_a_renewal() {
    for code in ["ja", "en"] {
        let mut o = org(code);
        o.start();
        let first = o.running_secretary();
        let token = o.token();
        assert_eq!(o.language(&token), json!(code), "first launch, {code}");

        let r = o.call(&token, "renew", json!({"handover": "Nothing is open."}));
        assert!(r.is_ok(), "renew: {r:?}");
        o.until("secretary_renewed", |o| {
            o.one::<i64>(
                "SELECT count(*) FROM events WHERE kind = 'secretary_renewed'
                   AND json_extract(payload_json, '$.old') = ?1",
                [&first],
            ) == Some(1)
        });
        let renewed = o.running_secretary();
        assert_ne!(renewed, first);
        let new_token = o.token();
        assert_ne!(new_token, token);
        assert_eq!(o.language(&new_token), json!(code), "renewal, {code}");
    }
}
