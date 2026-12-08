//! Issue 1653: the dialog step reads the base's live list, which shows a core restart's shells
//! before the reconnect's Resync lets the restart be judged. A launch at `launched` whose program
//! was replaced is left alone until the monitor has recorded its gone, so across a restart it is
//! resumed; with no restart it fails as before, and so it does when the gone could only be
//! recorded as lost.
//!
//! A stand-in core listens on the test transport and answers makiba's real base, as
//! tests/replaced_not_killed.rs does. While it is down it answers every request but closes each
//! subscription, so makibad's passes see the list and no Resync arrives. No test waits for a time
//! to pass: a launch whose program was killed, the last one the dialog step looks at, is the mark
//! that the step has seen that list. makibad runs in this process with no secretary.

mod common;

use common::makibad;
use makiba::base::version::PINNED;
use makiba::base::{Base, LaunchSpec, connect_as};
use makiba::db::writer::{RunUpsert, StateWriter};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A hang watchdog, not what a test waits for.
const WAIT: Duration = Duration::from_secs(60);
const SHELL: &str = "/usr/bin/zsh";

/// The environment is the process's: one test at a time holds it.
static ENV: Mutex<()> = Mutex::new(());

fn first_spawn(task: &str) -> String {
    format!("spawn-{task}")
}

// ---------------------------------------------------------------------------------------------
// The stand-in core.

#[derive(Default)]
struct World {
    /// Every terminal as the base reports it, finished ones until removed.
    terms: Vec<Value>,
    next: u64,
    pid: i64,
    seq: u64,
    /// The subscribers' connections.
    conns: Vec<TcpStream>,
    /// A subscription is closed at once; every other request is answered.
    down: bool,
    /// A terminal launched now reports no status, so its launch stays at `launched`.
    silent: bool,
}

impl World {
    fn find(&mut self, address: &str) -> Option<&mut Value> {
        self.terms.iter_mut().find(|t| t["address"] == address)
    }

    /// An `event` notice with the next `seq`, to every subscriber.
    fn emit(&mut self, kind: &str, address: &str, data: Value) {
        self.seq += 1;
        let msg = json!({"jsonrpc": "2.0", "method": "event",
            "params": {"seq": self.seq, "type": kind, "terminal": address, "data": data}});
        self.conns.retain_mut(|c| writeln!(c, "{msg}").is_ok());
    }

    fn new_pid(&mut self) -> i64 {
        self.pid += 1;
        100_000 + self.pid
    }

    /// The terminal at `address` now runs the machine's shell, as the base leaves a kept
    /// terminal whose program was lost: still `live`, its labels unchanged.
    fn replace(&mut self, address: &str) {
        let pid = self.new_pid();
        let t = self.find(address).expect("a terminal to replace");
        t["argv"] = json!([SHELL]);
        t["foreground"] = json!({"argv": [SHELL], "cwd": t["cwd"], "name": "zsh", "pid": pid});
        t["pid"] = json!(pid);
        t["status"] = Value::Null;
        t["status_ms"] = Value::Null;
        t["title"] = json!("user@host:folder");
    }

    /// The program at `address` was killed by a signal: `finished`, with no exit code, its argv
    /// still the one launched. No notice is sent here.
    fn killed(&mut self, address: &str) -> Option<Value> {
        let t = self.find(address)?;
        t["state"] = json!("finished");
        t["reason"] = json!("killed");
        t["status"] = Value::Null;
        t["foreground"] = Value::Null;
        t["finished_ms"] = json!(now_ms());
        Some(t.clone())
    }

    fn drop_connections(&mut self) {
        for c in self.conns.drain(..) {
            let _ = c.shutdown(Shutdown::Both);
        }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn not_found(id: &str) -> Value {
    json!({"code": -32000, "message": format!("no terminal {id}"), "data": {"kind": "not_found"}})
}

struct Core {
    _dir: tempfile::TempDir,
    socket: PathBuf,
    world: Arc<Mutex<World>>,
}

/// What the core does with one request other than `events.subscribe`.
fn handle(shared: &Arc<Mutex<World>>, method: &str, p: &Value) -> Result<Value, Value> {
    let mut w = shared.lock().unwrap();
    let id = p["terminal"].as_str().unwrap_or_default().to_string();
    match method {
        "hello" => Ok(json!({"version": PINNED, "generation": 1})),
        "terminal.run" => {
            w.next += 1;
            let address = format!("t{}", w.next);
            let pid = w.new_pid();
            let argv = p["argv"].clone();
            let cwd = p["cwd"].clone();
            let name0 = argv[0]
                .as_str()
                .and_then(|a| Path::new(a).file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let t = json!({
                "address": address, "argv": argv, "cwd": cwd, "labels": p["labels"],
                "name": p["name"], "state": "live", "reason": null, "status": null,
                "status_ms": null, "exit_code": null, "signal": null, "finished_ms": null,
                "keep": p["keep"], "reported": false, "pid": pid, "turn": 0, "title": "",
                "created_ms": now_ms(), "screen": "exact", "cols": 200, "rows": 120,
                "foreground": {"argv": argv, "cwd": cwd, "name": name0, "pid": pid},
            });
            w.terms.push(t.clone());
            w.emit("created", &address, t.clone());
            // The program starts and reports `working`, as an agent does (what verifies a launch).
            if w.silent {
                return Ok(t);
            }
            let (later, addr) = (Arc::clone(shared), address.clone());
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                let mut w = later.lock().unwrap();
                let status = json!({"state": "working"});
                let Some(t) = w.find(&addr) else { return };
                if t["state"] != "live" || t["argv"] == json!([SHELL]) {
                    return;
                }
                t["status"] = status.clone();
                t["status_ms"] = json!(now_ms());
                t["reported"] = json!(true);
                w.emit("status", &addr, json!({"status": status}));
            });
            Ok(t)
        }
        "terminal.list" => Ok(json!({"terminals": w.terms, "hidden_finished": 0, "machines": []})),
        "terminal.get" => w.find(&id).cloned().ok_or_else(|| not_found(&id)),
        "terminal.read" => match w.find(&id) {
            Some(_) => Ok(json!({"text": ""})),
            None => Err(not_found(&id)),
        },
        "terminal.keys" | "terminal.send" => match w.find(&id) {
            Some(_) => Ok(json!({})),
            None => Err(not_found(&id)),
        },
        "terminal.kill" => {
            let t = w.killed(&id).ok_or_else(|| not_found(&id))?;
            w.emit("finished", &id, json!({"exit_code": null}));
            Ok(t)
        }
        "terminal.rm" => {
            let Some(i) = w.terms.iter().position(|t| t["address"] == id.as_str()) else {
                return Err(not_found(&id));
            };
            w.terms.remove(i);
            w.emit("removed", &id, json!({}));
            Ok(json!({}))
        }
        other => Err(json!({"code": -32601, "message": format!("no method {other}")})),
    }
}

impl Core {
    fn start() -> Core {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("core.sock");
        let listener = common::stand_in::listen(&socket);
        let world = Arc::new(Mutex::new(World::default()));
        let shared = Arc::clone(&world);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let shared = Arc::clone(&shared);
                std::thread::spawn(move || serve(&shared, stream));
            }
        });
        // A heartbeat every second to every subscriber.
        let beat = Arc::clone(&world);
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let Ok(mut w) = beat.lock() else { return };
                let msg = json!({"jsonrpc": "2.0", "method": "heartbeat", "params": {}});
                w.conns.retain_mut(|c| writeln!(c, "{msg}").is_ok());
            }
        });
        Core {
            _dir: dir,
            socket,
            world,
        }
    }

    fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }

    /// The core goes down and, under one lock, the programs at `replaced` give way to the shell
    /// and those at `killed` are killed. No notice is sent.
    fn outage(&self, replaced: &[String], killed: &[String]) {
        let mut w = self.world();
        w.down = true;
        w.drop_connections();
        for address in replaced {
            w.replace(address);
        }
        for address in killed {
            w.killed(address).expect("a terminal to kill");
        }
        w.seq = 0;
    }

    /// Subscriptions are answered again.
    fn restore(&self) {
        self.world().down = false;
    }

    fn address_of(&self, spawn: &str) -> String {
        let w = self.world();
        let t = w
            .terms
            .iter()
            .find(|t| t["labels"]["makiba.spawn"] == spawn)
            .unwrap_or_else(|| panic!("no terminal of {spawn} in the core"));
        t["address"].as_str().unwrap().to_string()
    }
}

/// One connection: requests answered one per line; a subscription is kept for notices.
fn serve(shared: &Arc<Mutex<World>>, stream: TcpStream) {
    let mut writer = stream.try_clone().unwrap();
    let reader = BufReader::new(stream);
    for line in reader.lines() {
        let Ok(line) = line else { return };
        if line.trim().is_empty() {
            continue;
        }
        let r: Value = serde_json::from_str(&line).unwrap();
        let method = r["method"].as_str().unwrap_or_default().to_string();
        if method == "events.subscribe" {
            let mut w = shared.lock().unwrap();
            if w.down {
                return;
            }
            let reply = json!({"jsonrpc": "2.0", "id": r["id"],
                "result": {"seq": w.seq, "terminals": w.terms}});
            if writeln!(writer, "{reply}").is_err() {
                return;
            }
            // A subscriber that stops reading is dropped, never waited for under the lock.
            let conn = writer.try_clone().unwrap();
            conn.set_write_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            w.conns.push(conn);
            continue;
        }
        let reply = match handle(shared, &method, &r["params"]) {
            Ok(result) => json!({"jsonrpc": "2.0", "id": r["id"], "result": result}),
            Err(error) => json!({"jsonrpc": "2.0", "id": r["id"], "error": error}),
        };
        if writeln!(writer, "{reply}").is_err() {
            return;
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The organization.

type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

struct Org {
    root: PathBuf,
    dir: PathBuf,
    org: String,
    core: Core,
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
    }
}

/// An organization on a fresh core, without a secretary and with no worker yet.
fn org() -> Org {
    let env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let dir = root.join("state");
    std::fs::create_dir_all(&dir).unwrap();
    drop(StateWriter::open(&dir.join("state.db")).unwrap());
    let held_knowledge = makibad::use_knowledge(&root.join("knowledge"));
    // SAFETY: the lock above is held for the whole test; no daemon of an earlier test is running.
    unsafe {
        std::env::set_var(
            "MAKIBA_FAKE_AGENT",
            // The program and its record file: the stand-in runs no argv, so neither is used.
            json!(["makiba-test-agent", root.join("agent.record")]).to_string(),
        );
        std::env::set_var("MAKIBA_LAUNCH_AGENT", "fake");
        std::env::remove_var("MAKIBA_SECRETARY");
        std::env::remove_var("MAKIBA_WRITE_RETRY_MS");
        // Longer than `WAIT`: verification fails no launch here.
        std::env::set_var("MAKIBA_VERIFY_TIMEOUT_MS", "600000");
        std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        std::env::set_var("MAKIBA_PERSON_KEY", root.join("config/person.key"));
        std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
        std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        std::env::set_var("MAKIBA_CURATOR_TIMEOUT_MS", "600000");
        std::env::remove_var("MAKIBA_SECRETARY_REMOTE_CONTROL");
    }
    let org = dir.to_string_lossy().into_owned();
    Org {
        root,
        dir,
        org,
        core: Core::start(),
        daemon: None,
        _tmp: tmp,
        _knowledge: held_knowledge,
        _env: env,
    }
}

impl Org {
    fn base(&self) -> Box<dyn Base> {
        connect_as(&self.core.socket, Duration::from_secs(5), &self.org)
    }

    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, socket, org, flag) = (
            self.dir.clone(),
            self.core.socket.clone(),
            self.org.clone(),
            Arc::clone(&stop),
        );
        let daemon = std::thread::spawn(move || {
            makibad::run_until(
                &dir,
                &|| connect_as(&socket, Duration::from_secs(5), &org),
                flag,
            )
        });
        self.daemon = Some((stop, daemon));
        self.until("the first resync", |o| o.resyncs() >= 1);
    }

    fn resyncs(&self) -> i64 {
        self.count(
            "SELECT count(*) FROM events WHERE kind = 'base_resynced'",
            [],
        )
    }

    /// The `restart` of the latest `base_resynced`.
    fn last_restart(&self) -> Option<i64> {
        self.one(
            "SELECT json_extract(payload_json, '$.restart') FROM events
             WHERE kind = 'base_resynced' ORDER BY id DESC LIMIT 1",
            [],
        )
        .flatten()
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

    fn one<T: rusqlite::types::FromSql>(&self, sql: &str, p: impl rusqlite::Params) -> Option<T> {
        self.db()
            .query_row(sql, p, |r| r.get(0))
            .optional()
            .unwrap()
    }

    fn count(&self, sql: &str, p: impl rusqlite::Params) -> i64 {
        self.one(sql, p).unwrap_or(0)
    }

    fn until(&self, what: &str, f: impl Fn(&Org) -> bool) {
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            if f(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("timed out waiting for: {what}");
    }

    fn status(&self, task: &str) -> Option<String> {
        self.one("SELECT status FROM runs WHERE task_id = ?1", [task])
    }

    /// The run's launches, oldest first: (spawn id, stage).
    fn launches(&self, task: &str) -> Vec<(String, String)> {
        let c = self.db();
        let mut q = c
            .prepare(
                "SELECT l.spawn_id, l.stage FROM run_launch l JOIN runs r ON r.id = l.run_id
                 WHERE r.task_id = ?1 ORDER BY l.id",
            )
            .unwrap();
        q.query_map([task], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    /// Run `task` at work with its launch `spawn-<task>` at `stage`, and its worker terminal
    /// launched on the core by makiba's own base (so makiba's launch labels it). `verified`: the
    /// run is in use and the terminal reports `working`. `launched`: the run is queued and the
    /// terminal reports nothing. Before makibad starts.
    fn worker(&self, task: &str, stage: &str) {
        let spawn = first_spawn(task);
        let verified = stage == "verified";
        let w = StateWriter::open(&self.dir.join("state.db")).unwrap();
        w.ensure_project("p", None, None).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some(if verified { "in_use" } else { "queued" }),
            ..Default::default()
        })
        .unwrap();
        let workplace = self.root.join("workers").join(task);
        std::fs::create_dir_all(&workplace).unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage,
                                         verified_at)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, 'document', 'fake',
                         'the brief', ?3, ?4,
                         iif(?4 = 'verified', strftime('%Y-%m-%dT%H:%M:%fZ','now'), NULL))",
                rusqlite::params![task, spawn, workplace.to_string_lossy(), stage],
            )
            .unwrap();
        drop(w);
        self.core.world().silent = !verified;
        self.base()
            .launch(&LaunchSpec {
                argv: vec!["makiba-test-agent".into(), "--worker".into()],
                cwd: workplace,
                name: format!("w-{task}"),
                tags: BTreeMap::from([
                    ("makiba.role".to_string(), "worker".to_string()),
                    ("makiba.task_id".to_string(), task.to_string()),
                    ("makiba.spawn".to_string(), spawn.clone()),
                ]),
                env: BTreeMap::new(),
                unset: vec![],
            })
            .unwrap();
        self.core.world().silent = false;
        if verified {
            self.until("the worker reports working", |o| {
                o.core.world().terms.iter().any(|t| {
                    t["labels"]["makiba.spawn"] == spawn && t["status"]["state"] == "working"
                })
            });
        }
    }

    fn address(&self, task: &str) -> String {
        self.core.address_of(&first_spawn(task))
    }

    /// Why the first launch of `task` failed.
    fn failed_reason(&self, task: &str) -> Option<String> {
        self.one::<Option<String>>(
            "SELECT failed_reason FROM run_launch WHERE spawn_id = ?1",
            [first_spawn(task)],
        )
        .flatten()
    }

    /// The run failed and was never relaunched.
    fn failed_not_relaunched(&self, task: &str) {
        self.until("the run failed", |o| {
            o.status(task).as_deref() == Some("failed")
        });
        let launches = self.launches(task);
        assert_eq!(launches.len(), 1, "{task} was relaunched: {launches:?}");
    }
}

// ---------------------------------------------------------------------------------------------
// The tests.

// ---------------------------------------------------------------------------------------------
// The tests.

const ENDED: &str = "the terminal ended at startup";

/// A core restart that finds `t1` at `launched`: the dialog step leaves it while no Resync can
/// arrive, and the Resync that does resumes it. `t3`, killed, still fails.
#[test]
fn a_launched_run_across_a_core_restart_is_resumed() {
    let mut o = org();
    o.worker("t1", "launched");
    o.worker("t2", "verified");
    o.worker("t3", "launched");
    o.start();
    let (t1, t2, t3) = (o.address("t1"), o.address("t2"), o.address("t3"));
    let before = o.resyncs();
    o.core.outage(&[t1, t2], &[t3]);
    o.until("the dialog step has failed t3", |o| {
        o.failed_reason("t3").as_deref() == Some(ENDED)
    });
    assert_eq!(
        o.resyncs(),
        before,
        "a Resync arrived while the core was down"
    );
    assert_eq!(
        o.launches("t1"),
        [(first_spawn("t1"), "launched".to_string())],
        "failed before the restart was judged: {:?}",
        o.failed_reason("t1")
    );
    assert_eq!(o.status("t1").as_deref(), Some("queued"));
    o.core.restore();
    o.until("the resync after the reconnect", |o| o.resyncs() > before);
    assert_eq!(o.last_restart(), Some(1), "no restart judged");
    o.until("t1 resumed with a new verified launch", |o| {
        let launches = o.launches("t1");
        launches.len() == 2
            && launches[1].1 == "verified"
            && o.status("t1").as_deref() == Some("in_use")
    });
    assert_eq!(o.failed_reason("t1").as_deref(), Some("the core restarted"));
    o.failed_not_relaunched("t3");
}

/// Guard: one program replaced while another still runs is no restart. Once the Resync has
/// recorded its gone, the launch at `launched` fails as before.
#[test]
fn a_launched_run_with_no_restart_still_fails() {
    let mut o = org();
    o.worker("t1", "launched");
    o.worker("t2", "verified");
    o.start();
    let t1 = o.address("t1");
    let before = o.resyncs();
    o.core.outage(&[t1], &[]);
    o.core.restore();
    o.until("the resync after the reconnect", |o| o.resyncs() > before);
    assert_eq!(o.last_restart(), Some(0), "one loss read as a restart");
    o.until("the launch failed", |o| o.failed_reason("t1").is_some());
    assert_eq!(o.failed_reason("t1").as_deref(), Some(ENDED));
    o.failed_not_relaunched("t1");
}

/// Guard: the program is replaced while makibad is subscribed and the database refuses its
/// `terminal_gone`, which is recorded only as lost. The launch is not left waiting for it.
#[test]
fn a_launched_run_whose_gone_was_lost_still_fails() {
    let mut o = org();
    // The monitor drops a refused write at once.
    // SAFETY: `org` holds the environment lock for the whole test.
    unsafe { std::env::set_var("MAKIBA_WRITE_RETRY_MS", "0") };
    o.worker("t1", "launched");
    o.worker("t2", "verified");
    Connection::open(o.dir.join("state.db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER test_refuse_gone BEFORE INSERT ON events
             WHEN NEW.kind = 'terminal_gone'
             BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;",
        )
        .unwrap();
    o.start();
    let t1 = o.address("t1");
    {
        let mut w = o.core.world();
        w.replace(&t1);
        w.emit("restarted", &t1, json!({}));
    }
    o.until("the launch failed", |o| o.failed_reason("t1").is_some());
    assert_eq!(o.failed_reason("t1").as_deref(), Some(ENDED));
    o.failed_not_relaunched("t1");
}
