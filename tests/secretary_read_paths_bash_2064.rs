//! Issue 2064: `config set secretary_read_paths` says when the change reaches the secretary, and
//! it does there, for its file tools and for its Bash. The Bash sandbox reads `allowRead` from the
//! settings file once, at launch (`Prepare::secretary_read_scope`), so what Bash may read is the
//! live secretary launch's settings file: an added path reaches it at the next launch, and a
//! revoked one renews the secretary at once, whatever renewal is under way.
//!
//! The daemon runs in this process on `Local` (tests/common/local.rs), which runs each terminal's
//! argv: every agent is the test agent, whose steps are read from one steps file at its launch.
//! The person and the secretary call the door as the MCP server would (`Door::handle`).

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
/// An agent that takes 6 s to start: its launch stays unverified for that long.
const SLOW: &[&str] = &["sleep:6000", "working", "idle", "hang"];
/// A time of the person's last typed prompt that is always within the idle window: the person is
/// typing (the test agent reads it from the secretary's folder).
const TYPING: &str = "2999-01-01T00:00:00.000Z";
/// The head of a brief's records part (`secretary::RECORDS`).
const RECORDS: &str = "--- Read from the records (state.db) at this launch";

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
    root: PathBuf,
    dir: PathBuf,
    steps: PathBuf,
    base: Rec,
    door: Option<Door>,
    person: String,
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

/// An organization whose secretary is launched at the start when `secretary`, with the person's
/// `secretary_read_paths` set to `named` (folders under the test's root) before the start.
fn org(secretary: bool, named: &[&str]) -> Org {
    let env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let dir = root.join("state");
    for f in ["state", "home/.claude/shell-snapshots", "claude", "a", "b"] {
        std::fs::create_dir_all(root.join(f)).unwrap();
    }
    let steps = root.join("steps.json");
    let agent = json!([AGENT, "record", format!("steps:{}", steps.display())]).to_string();
    let held_knowledge = makibad::use_knowledge(&root.join("knowledge"));
    // SAFETY: the lock above is held for the whole test; no daemon of an earlier test is running.
    unsafe {
        std::env::set_var("HOME", root.join("home"));
        std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude"));
        std::env::remove_var("GH_CONFIG_DIR");
        std::env::remove_var("XDG_CONFIG_HOME");
        std::env::remove_var("MAKIBA_MERGE_APPROVAL_MODE");
        std::env::set_var("MAKIBA_FAKE_AGENT", agent);
        std::env::set_var("MAKIBA_LAUNCH_AGENT", "fake");
        std::env::set_var("MAKIBA_SECRETARY", if secretary { "1" } else { "0" });
        std::env::set_var("MAKIBA_VERIFY_TIMEOUT_MS", "60000");
        std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        std::env::set_var("MAKIBA_PERSON_KEY", root.join("config/person.key"));
        std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
        std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        std::env::set_var("MAKIBA_CURATOR_TIMEOUT_MS", "600000");
        std::env::remove_var("MAKIBA_SECRETARY_REMOTE_CONTROL");
    }
    let person = {
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        issue_key(&w, Role::Person, "person", None, None).unwrap()
    };
    let o = Org {
        root,
        dir,
        steps,
        base: Rec {
            local: Local::new(),
            specs: Arc::default(),
        },
        door: None,
        person,
        daemon: None,
        _tmp: tmp,
        _knowledge: held_knowledge,
        _env: env,
    };
    o.set_steps(RUNS);
    if !named.is_empty() {
        let w = StateWriter::open(&o.dir.join("state.db")).unwrap();
        let door = Door::new(w, Arc::new(o.base.clone()), "fake".into());
        let r = door.handle(Some(&o.person), "config", o.set_args(named), None, false);
        assert!(r.is_ok(), "the person could not name the paths: {r:?}");
    }
    o
}

impl Org {
    fn set_steps(&self, steps: &[&str]) {
        std::fs::write(&self.steps, json!(steps).to_string()).unwrap();
    }

    /// A named folder of the test, as the settings spell it.
    fn path(&self, name: &str) -> String {
        self.root.join(name).display().to_string()
    }

    fn set_args(&self, named: &[&str]) -> Value {
        let value: Vec<String> = named.iter().map(|n| self.path(n)).collect();
        json!({"action": "set", "key": "secretary_read_paths", "value": value.join(","), "project": null})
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

    /// A request as an agent's MCP tool call (`tool`) or the person's `makiba`.
    fn request(&self, key: &str, verb: &str, args: Value, tool: bool) -> Result<Value, String> {
        self.door
            .as_ref()
            .unwrap()
            .handle(Some(key), verb, args, None, tool)
            .map_err(|e| format!("{e:?}"))
    }

    fn call(&self, key: &str, verb: &str, args: Value) -> Result<Value, String> {
        self.request(key, verb, args, true)
    }

    /// The person's `config set secretary_read_paths` of `named`: its answer.
    fn set(&self, named: &[&str]) -> Value {
        let r = self.request(&self.person, "config", self.set_args(named), false);
        r.unwrap_or_else(|e| panic!("config set {named:?}: {e}"))
    }

    fn db(&self) -> Connection {
        let c = Connection::open_with_flags(
            self.dir.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        c.busy_timeout(Duration::from_secs(5)).unwrap();
        c
    }

    /// A write beside the daemon's, as a row another writer left.
    fn write(&self, sql: &str, p: impl rusqlite::Params) {
        let c = Connection::open(self.dir.join("state.db")).unwrap();
        c.busy_timeout(Duration::from_secs(5)).unwrap();
        c.execute(sql, p).unwrap();
    }

    fn one<T: rusqlite::types::FromSql>(&self, sql: &str, p: impl rusqlite::Params) -> Option<T> {
        self.db()
            .query_row(sql, p, |r| r.get(0))
            .optional()
            .unwrap()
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

    fn launches(&self, name: &str) -> usize {
        let specs = self.base.specs.lock().unwrap();
        specs.iter().filter(|s| s.name == name).count()
    }

    fn live(&self, name: &str) -> Vec<Terminal> {
        let all = self.base.list().unwrap();
        all.into_iter()
            .filter(|t| t.name == name && t.alive)
            .collect()
    }

    /// The token of the newest launch of `name`, from its MCP configuration.
    fn token(&self, name: &str) -> String {
        let specs = self.base.specs.lock().unwrap();
        let spec = specs.iter().rev().find(|s| s.name == name).unwrap();
        let i = spec.argv.iter().position(|a| a == "--mcp-config").unwrap();
        let config: Value = serde_json::from_str(&spec.argv[i + 1]).unwrap();
        config["mcpServers"]["makiba"]["headers"]["Authorization"]
            .as_str()
            .unwrap()
            .strip_prefix("Bearer ")
            .unwrap()
            .to_string()
    }

    fn stage(&self, spawn: &str) -> Option<String> {
        self.one("SELECT stage FROM run_launch WHERE spawn_id = ?1", [spawn])
    }

    fn newest_secretary(&self) -> Option<String> {
        self.one(
            "SELECT spawn_id FROM run_launch WHERE role = 'secretary' ORDER BY id DESC LIMIT 1",
            [],
        )
    }

    /// A secretary that runs, other than `not`: its launch verified, its terminal live and idle.
    fn running_secretary_other_than(&self, not: Option<&str>) -> String {
        self.until("a verified, idle secretary", |o| {
            let Some(spawn) = o.newest_secretary() else {
                return false;
            };
            Some(spawn.as_str()) != not
                && o.stage(&spawn).as_deref() == Some("verified")
                && o.live("secretary").iter().any(|t| {
                    t.tags.get("makiba.spawn") == Some(&spawn)
                        && t.status.as_ref().map(|s| s.state) == Some(State::Idle)
                })
        });
        self.newest_secretary().unwrap()
    }

    fn running_secretary(&self) -> String {
        self.running_secretary_other_than(None)
    }

    /// The settings file of the secretary launch `spawn`, once it is written.
    fn settings(&self, spawn: &str) -> Option<Value> {
        let path = self.dir.join(format!("settings/secretary-{spawn}.json"));
        let text = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// What the Bash sandbox of the secretary launch `spawn` may read: its `allowRead`.
    fn bash_reads(&self, spawn: &str) -> Vec<String> {
        let settings = self
            .settings(spawn)
            .unwrap_or_else(|| panic!("no settings of the secretary launch {spawn}"));
        settings["sandbox"]["filesystem"]["allowRead"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(String::from))
            .collect()
    }

    fn brief(&self, spawn: &str) -> String {
        self.one("SELECT brief FROM run_launch WHERE spawn_id = ?1", [spawn])
            .unwrap_or_default()
    }

    /// The person is typing to the secretary, as its conversation shows.
    fn person_types(&self) {
        let folder = self.dir.join("secretary");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(".fake-person-input"), TYPING).unwrap();
    }

    fn renewals(&self) -> i64 {
        self.one("SELECT count(*) FROM commands WHERE verb = 'renew'", [])
            .unwrap()
    }
}

/// The answer says the change reaches Read, Grep and Glob at once.
fn file_tools_at_once(answer: &Value) {
    let applies = answer["applies"].as_str().unwrap_or_default();
    assert!(
        applies.starts_with("at once to the secretary's Read, Grep and Glob;"),
        "the answer does not say the file tools take it at once: {answer}"
    );
}

/// Cases 1 and 2. An addition reaches Bash at the next launch, as the answer says, and starts
/// none; a revocation renews the secretary at once, as the answer says, and the new launch's Bash
/// reads the kept path and not the revoked one, with the records part in its brief.
#[test]
fn an_addition_and_a_revocation_reach_bash_where_the_answer_says() {
    let mut o = org(true, &["a"]);
    o.start();
    let first = o.running_secretary();
    let (a, b) = (o.path("a"), o.path("b"));
    assert!(o.bash_reads(&first).contains(&a), "launched without a");

    let added = o.set(&["a", "b"]);
    file_tools_at_once(&added);
    assert!(
        added["applies"]
            .as_str()
            .unwrap()
            .contains("to its Bash at the secretary's next launch"),
        "an addition's answer does not name the next launch for Bash: {added}"
    );
    assert_eq!(added["revoked"], json!([]), "{added}");
    assert_eq!(o.renewals(), 0, "an addition renewed the secretary");
    assert!(
        !o.bash_reads(&first).contains(&b),
        "the running secretary's Bash reads the added path before its next launch"
    );

    // A message the secretary got before the revocation, for the records part.
    let sent = o
        .call(
            &o.person,
            "send",
            json!({"to": "secretary", "text": "Read before the revocation."}),
        )
        .unwrap();
    let id = sent["id"].as_i64().unwrap();
    let token = o.token("secretary");
    o.until("the message delivered to the secretary", |o| {
        let _ = o.call(&token, "inbox", json!({}));
        o.one::<String>(
            "SELECT d.status FROM event_deliveries d JOIN messages m ON m.event_id = d.source_event_id
             WHERE m.id = ?1 AND d.recipient = 'secretary'",
            [id],
        )
        .as_deref()
            == Some("delivered")
    });

    let revoked = o.set(&["b"]);
    file_tools_at_once(&revoked);
    assert!(
        revoked["applies"]
            .as_str()
            .unwrap()
            .contains("to its Bash when the secretary is renewed, which this change began"),
        "a revocation's answer does not name the renewal: {revoked}"
    );
    assert_eq!(revoked["revoked"], json!([a]), "{revoked}");
    let second = o.running_secretary_other_than(Some(&first));
    assert!(
        !o.live("secretary")
            .iter()
            .any(|t| t.tags.get("makiba.spawn") == Some(&first)),
        "the secretary launched with the revoked path still runs"
    );
    let reads = o.bash_reads(&second);
    assert!(
        reads.contains(&b),
        "the next launch's Bash does not read the added path: {reads:?}"
    );
    assert!(
        !reads.contains(&a),
        "the renewed secretary's Bash reads the revoked path: {reads:?}"
    );
    let brief = o.brief(&second);
    assert!(brief.contains(RECORDS), "no records part: {brief}");
    assert!(
        brief.contains(&format!("- #{id} ")),
        "the records part lacks the delivered message #{id}: {brief}"
    );
}

/// 3. A renewal the secretary asked for, waiting while the person types: a revocation makes it
///    go on, with its handover, and the new launch's Bash lacks the revoked path.
#[test]
fn a_revocation_hurries_a_renewal_the_secretary_asked_for() {
    let mut o = org(true, &["a"]);
    o.start();
    let first = o.running_secretary();
    o.person_types();
    let token = o.token("secretary");
    let r = o.call(&token, "renew", json!({"handover": "Handover three."}));
    assert!(r.is_ok(), "renew: {r:?}");
    o.until("the renewal waiting for the person", |o| {
        o.one::<i64>(
            "SELECT count(*) FROM commands WHERE verb = 'renew' AND status = 'accepted'",
            [],
        ) == Some(1)
    });
    let revoked = o.set(&[]);
    assert_eq!(revoked["revoked"], json!([o.path("a")]), "{revoked}");
    let second = o.running_secretary_other_than(Some(&first));
    assert!(
        o.brief(&second).contains("Handover three."),
        "the hurried renewal lost its handover: {}",
        o.brief(&second)
    );
    assert!(
        !o.bash_reads(&second).contains(&o.path("a")),
        "the renewed secretary's Bash reads the revoked path"
    );
}

/// 4. A renewal whose `old` was recorded, which the person's typing sends back to waiting: after
///    a revocation it ends the secretary without waiting.
#[test]
fn a_revocation_hurries_a_renewal_sent_back_to_waiting() {
    let mut o = org(true, &["a"]);
    o.start();
    let first = o.running_secretary();
    o.person_types();
    let result = json!({"ok": true, "result": {"renewal": "accepted", "old": first}});
    o.write(
        "INSERT INTO commands (actor, verb, args_json, status, result_json)
         VALUES ('secretary', 'renew', ?1, 'accepted', ?2)",
        [
            json!({"handover": "Handover four."}).to_string(),
            result.to_string(),
        ],
    );
    o.until("the renewal sent back to waiting", |o| {
        o.one::<i64>(
            "SELECT count(*) FROM commands WHERE verb = 'renew' AND status = 'accepted'
               AND json_extract(result_json, '$.result.old') IS NULL",
            [],
        ) == Some(1)
    });
    o.set(&[]);
    let second = o.running_secretary_other_than(Some(&first));
    assert!(o.brief(&second).contains("Handover four."));
    assert!(
        !o.bash_reads(&second).contains(&o.path("a")),
        "the renewed secretary's Bash reads the revoked path"
    );
}

/// 5. With no secretary running, a revocation's renewal finishes and launches none.
#[test]
fn with_no_secretary_running_a_revocation_launches_none() {
    let mut o = org(false, &["a"]);
    o.start();
    let revoked = o.set(&[]);
    assert_eq!(revoked["revoked"], json!([o.path("a")]), "{revoked}");
    o.until("the revocation's renewal finished", |o| {
        o.one::<String>(
            "SELECT status FROM commands WHERE verb = 'renew' AND actor = 'makibad'
               AND json_extract(args_json, '$.reason') = 'read_paths_revoked'",
            [],
        )
        .as_deref()
            == Some("done")
    });
    assert_eq!(
        o.one::<String>(
            "SELECT json_extract(result_json, '$.result.secretary') FROM commands
             WHERE verb = 'renew' AND actor = 'makibad'",
            [],
        )
        .as_deref(),
        Some("none running")
    );
    assert_eq!(o.launches("secretary"), 0, "a secretary was launched");
}

/// 6. A revocation's renewal cut between the end of the old secretary and the new launch (a
///    restart): it goes on to its launch, never finishing as "none running".
#[test]
fn an_interrupted_revocation_renewal_goes_on_to_its_launch() {
    let mut o = org(false, &[]);
    let result =
        json!({"ok": true, "result": {"renewal": "accepted", "old": "gone", "ended": true}});
    o.write(
        "INSERT INTO commands (actor, verb, args_json, status, result_json)
         VALUES ('makibad', 'renew', ?1, 'accepted', ?2)",
        [
            json!({"reason": "read_paths_revoked", "now": true}).to_string(),
            result.to_string(),
        ],
    );
    o.start();
    let spawn = o.running_secretary();
    assert_eq!(
        o.one::<String>(
            "SELECT json_extract(result_json, '$.result.new') FROM commands WHERE verb = 'renew'",
            [],
        )
        .as_deref(),
        Some(spawn.as_str())
    );
}

/// 7. A revocation while a renewal's new launch was already prepared with the old paths: once
///    that launch is verified it is renewed again, and the launch after it lacks the revoked path.
#[test]
fn a_revocation_over_a_replacement_prepared_with_the_old_paths_renews_it_again() {
    let mut o = org(true, &["a"]);
    o.start();
    let first = o.running_secretary();
    o.set_steps(SLOW);
    let token = o.token("secretary");
    let r = o.call(&token, "renew", json!({"handover": "Handover seven."}));
    assert!(r.is_ok(), "renew: {r:?}");
    o.until("the replacement launched", |o| o.launches("secretary") == 2);
    o.set_steps(RUNS);
    let second = o.newest_secretary().unwrap();
    assert_ne!(second, first);
    assert_ne!(
        o.stage(&second).as_deref(),
        Some("verified"),
        "the replacement was verified before the revocation"
    );
    assert!(
        o.bash_reads(&second).contains(&o.path("a")),
        "the replacement was not prepared with the old paths"
    );
    let revoked = o.set(&[]);
    assert_eq!(revoked["revoked"], json!([o.path("a")]), "{revoked}");
    o.until("a third secretary launch", |o| {
        o.newest_secretary()
            .is_some_and(|s| s != first && s != second)
    });
    let third = o.running_secretary_other_than(Some(&second));
    assert_ne!(third, first);
    assert!(
        !o.live("secretary")
            .iter()
            .any(|t| t.tags.get("makiba.spawn") == Some(&second)),
        "the replacement prepared with the revoked path still runs"
    );
    assert!(
        !o.bash_reads(&third).contains(&o.path("a")),
        "the secretary after the revocation's renewal reads the revoked path"
    );
}
