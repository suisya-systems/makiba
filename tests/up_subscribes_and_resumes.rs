//! Issue 668 (follow-up of Issue 661): `makiba up` runs through what it does after the base's
//! start against a stand-in core: the resume of a suspended run, makibad's start and its
//! subscription to the base, and makibad's launch of the run's resume, which the core sees and
//! which is verified. A second case records why makibad exited at once in #661's test: a core that
//! refuses `events.subscribe` (#661's stand-ins answered only `hello` and `terminal.list`) ends
//! makibad on its first subscription, and `up` says so; makibad.log names the refusal.
//!
//! The core is a stand-in on the test transport (Issue 945), its endpoint file at the place of
//! the base's socket of session `makiba` under a temporary
//! `XDG_RUNTIME_DIR` (as tests/up_approval_key_sessions.rs places it), with the shapes of
//! tests/core_restart_resumes.rs: a launched terminal reports `working` 200 ms later, which
//! verifies its launch. It runs no program. `claude` and the base's client are stand-in scripts.
//! The ledger is written before `up` runs, as `makiba down` leaves it; afterwards it is only read.
//! Every wait is a poll with a bound.

mod common;

use common::makibad;
use makiba::base::version::PINNED;
use makiba::db::writer::{RunUpsert, StateWriter};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::cell::Cell;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);
/// makibad writes its heartbeat every 10 s (`daemon::HEARTBEAT`).
const BEAT_WAIT: Duration = Duration::from_secs(30);
const TASK: &str = "t1";
const FIRST_SPAWN: &str = "spawn-t1";
const CONVERSATION: &str = "c-1";
/// What #661's stand-in answered to every method but `hello` and `terminal.list`.
const REFUSAL: &str = "not in this stand-in";

fn in_range() -> String {
    let (a, b, c) = makiba::agents::version::LOWEST;
    format!("{a}.{b}.{c} (Claude Code)")
}

fn script(path: &Path, body: &str) {
    common::exe::write(path, format!("#!/bin/sh\n{body}\n"));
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

// ---------------------------------------------------------------------------------------------
// The stand-in core.

#[derive(Default)]
struct World {
    /// Every terminal as the base reports it.
    terms: Vec<Value>,
    next: u64,
    seq: u64,
    /// The subscribers' connections.
    conns: Vec<TcpStream>,
    /// `events.subscribe` is answered with #661's error.
    refuse_subscribe: bool,
    /// How many `events.subscribe` were asked.
    subscribes: usize,
    /// The params of every `terminal.run`.
    runs: Vec<Value>,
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
}

/// What the core does with one request other than `events.subscribe`.
fn handle(shared: &Arc<Mutex<World>>, method: &str, p: &Value) -> Result<Value, Value> {
    let mut w = shared.lock().unwrap();
    let id = p["terminal"].as_str().unwrap_or_default().to_string();
    match method {
        "hello" => Ok(json!({"version": PINNED, "generation": 1})),
        "terminal.run" => {
            w.runs.push(p.clone());
            w.next += 1;
            let address = format!("t{}", w.next);
            let pid = 100_000 + w.next;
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
            // The program starts and reports `working`, as an agent does: what verifies a launch.
            let (later, addr) = (Arc::clone(shared), address.clone());
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                let mut w = later.lock().unwrap();
                let status = json!({"state": "working"});
                let Some(t) = w.find(&addr) else { return };
                if t["state"] != "live" {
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
            let Some(t) = w.find(&id) else {
                return Err(not_found(&id));
            };
            t["state"] = json!("finished");
            t["reason"] = json!("killed");
            t["status"] = Value::Null;
            t["foreground"] = Value::Null;
            t["finished_ms"] = json!(now_ms());
            let t = t.clone();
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
        _ => Err(json!({"code": -32601, "message": REFUSAL})),
    }
}

/// One connection: requests answered one per line; a subscription is kept for notices.
fn serve(shared: &Arc<Mutex<World>>, stream: TcpStream) {
    let mut writer = stream.try_clone().unwrap();
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { return };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(r) = serde_json::from_str::<Value>(&line) else {
            return;
        };
        let method = r["method"].as_str().unwrap_or_default().to_string();
        if method == "events.subscribe" {
            let mut w = shared.lock().unwrap();
            w.subscribes += 1;
            if w.refuse_subscribe {
                let reply = json!({"jsonrpc": "2.0", "id": r["id"],
                    "error": {"code": -32601, "message": REFUSAL}});
                let _ = writeln!(writer, "{reply}");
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

/// Listen on `socket`; a heartbeat every second to every subscriber.
fn start_core(socket: &Path, refuse_subscribe: bool) -> Arc<Mutex<World>> {
    let listener = common::stand_in::listen(socket);
    let world = Arc::new(Mutex::new(World {
        refuse_subscribe,
        ..Default::default()
    }));
    let shared = Arc::clone(&world);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let shared = Arc::clone(&shared);
            std::thread::spawn(move || serve(&shared, stream));
        }
    });
    let beat = Arc::clone(&world);
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let Ok(mut w) = beat.lock() else { return };
            let msg = json!({"jsonrpc": "2.0", "method": "heartbeat", "params": {}});
            w.conns.retain_mut(|c| writeln!(c, "{msg}").is_ok());
        }
    });
    world
}

// ---------------------------------------------------------------------------------------------
// The organization.

struct Setup {
    root: tempfile::TempDir,
    core: Arc<Mutex<World>>,
    /// `up` said makibad exited at once: it reaped its child, so no makibad of this setup runs.
    exited: Cell<bool>,
}

impl Setup {
    /// A stand-in core on the base's socket, and a ledger holding run `t1` suspended as
    /// `makiba down` leaves it, its verified launch `spawn-t1` with conversation `c-1`.
    fn new(refuse_subscribe: bool) -> Setup {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        script(&bin.join("claude"), &format!("echo '{}'", in_range()));
        script(&bin.join("hc"), "exit 0");
        // The base's socket folder under `XDG_RUNTIME_DIR` (`base::session_socket`).
        let sockets = root.path().join("run/herdr-core");
        fs::create_dir_all(&sockets).unwrap();
        let core = start_core(&sockets.join("makiba.sock"), refuse_subscribe);
        let s = Setup {
            root,
            core,
            exited: Cell::new(false),
        };
        s.suspended_run();
        s
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.path().join(p)
    }

    fn state(&self) -> PathBuf {
        self.path("state/makiba")
    }

    fn log(&self) -> String {
        fs::read_to_string(self.state().join("makibad.log")).unwrap_or_default()
    }

    fn suspended_run(&self) {
        fs::create_dir_all(self.state()).unwrap();
        let workplace = self.path("workers").join(TASK);
        fs::create_dir_all(&workplace).unwrap();
        let w = StateWriter::open(&self.state().join("state.db")).unwrap();
        w.ensure_project("p", None, None).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: TASK,
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree,
                                         conversation_id, stage, verified_at)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, 'document', 'fake',
                         'the brief', ?3, ?4, 'verified', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                rusqlite::params![TASK, FIRST_SPAWN, workplace.to_string_lossy(), CONVERSATION],
            )
            .unwrap();
        let suspended = makiba::down::suspend(&w).unwrap();
        assert_eq!(suspended, vec![TASK.to_string()]);
    }

    /// `makiba up --no-secretary` from a login shell of this root, on the real base.
    fn up(&self) -> Output {
        let mut c = makibad::up(self.root.path());
        c.arg("--no-secretary");
        c.env_clear()
            .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(self.root.path()))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_RUNTIME_DIR", self.path("run"))
            .env("HC_BIN", self.path("bin/hc"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            // The test agent: the stand-in runs no argv, so neither the program nor its record
            // file is used.
            .env(
                "MAKIBA_FAKE_AGENT",
                json!(["makiba-test-agent", self.path("agent.record")]).to_string(),
            )
            .env("MAKIBA_VERIFY_TIMEOUT_MS", "60000")
            .env("MAKIBA_CURATOR_TIMEOUT_MS", "600000")
            .env("MAKIBA_SHARE_DIR", self.path("share"))
            .env("MAKIBA_PERSON_KEY", self.path("config/person.key"))
            .env("MAKIBA_DOCS_DIR", self.path("docs"))
            .env("MAKIBA_WORKERS_DIR", self.path("workers"))
            .env("MAKIBA_REPOS_DIR", self.path("repos"))
            .env(common::stand_in::ENV.0, common::stand_in::ENV.1);
        let out = c.output().unwrap();
        if said(&out).contains("makibad exited at once") {
            self.exited.set(true);
        }
        out
    }

    fn db(&self) -> Connection {
        let c = Connection::open_with_flags(
            self.state().join("state.db"),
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

    /// The pid in makibad.lock.
    fn lock_pid(&self) -> Option<i64> {
        fs::read_to_string(self.state().join("makibad.lock"))
            .ok()
            .and_then(|s| s.trim().parse().ok())
    }

    /// The run's launches, oldest first: (spawn id, stage, conversation id).
    fn launches(&self) -> Vec<(String, String, Option<String>)> {
        let c = self.db();
        let mut q = c
            .prepare(
                "SELECT l.spawn_id, l.stage, l.conversation_id FROM run_launch l
                 JOIN runs r ON r.id = l.run_id WHERE r.task_id = ?1 ORDER BY l.id",
            )
            .unwrap();
        q.query_map([TASK], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    fn until(&self, what: &str, bound: Duration, f: impl Fn(&Setup) -> bool) {
        let until = Instant::now() + bound;
        while Instant::now() < until {
            if f(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!(
            "timed out waiting for: {what}\nmakibad.log:\n{}",
            self.log()
        );
    }
}

impl Drop for Setup {
    /// A `makibad` that an `up` started is ended here. The pid left by one that `up` saw exit
    /// (and reaped) is not signalled.
    fn drop(&mut self) {
        if self.exited.get() {
            return;
        }
        let Some(pid) = self.lock_pid() else { return };
        let pid = pid as i32;
        unsafe { libc::kill(pid, libc::SIGTERM) };
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until && unsafe { libc::kill(pid, 0) } == 0 {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn has_line(out: &Output, line: &str) -> bool {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|l| l == line)
}

// ---------------------------------------------------------------------------------------------
// The tests.

#[test]
fn up_subscribes_makibad_and_its_launch_resumes_the_suspended_run() {
    let s = Setup::new(false);
    let out = s.up();
    let said = said(&out);
    let ctx = || format!("{said}\nmakibad.log:\n{}", s.log());
    assert!(out.status.success(), "up failed: {}", ctx());
    for line in [
        "resumed: t1",
        "makibad: started",
        "secretary: not started (--no-secretary) (see makiba status)",
    ] {
        assert!(has_line(&out, line), "no line {line:?}: {}", ctx());
    }

    // makibad is subscribed to the core.
    let pid = s.lock_pid().expect("makibad.lock names a pid");
    let row: (i64, i64, Option<String>) = s
        .db()
        .query_row(
            "SELECT pid, subscribed, base_version FROM dispatcher WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(row, (pid, 1, Some(PINNED.to_string())), "{}", ctx());
    assert_eq!(
        s.count(
            "SELECT count(*) FROM events WHERE kind = 'dispatcher_started'",
            []
        ),
        1,
        "{}",
        ctx()
    );
    assert!(
        s.core.lock().unwrap().subscribes >= 1,
        "the core was not subscribed to: {}",
        ctx()
    );
    assert_eq!(
        s.one::<String>("SELECT status FROM org_sessions WHERE id = 1", [])
            .as_deref(),
        Some("ACTIVE"),
        "{}",
        ctx()
    );

    // makibad's launch of the resume reaches the core and is verified.
    s.until("a second launch of t1, verified, resuming c-1", WAIT, |s| {
        let l = s.launches();
        l.len() == 2
            && l[1].0 != FIRST_SPAWN
            && l[1].1 == "verified"
            && l[1].2.as_deref() == Some(CONVERSATION)
    });
    let launches = s.launches();
    assert_eq!(launches.len(), 2, "{launches:?}");
    let spawn = launches[1].0.clone();
    s.until("run t1 in use", WAIT, |s| {
        s.one::<String>("SELECT status FROM runs WHERE task_id = ?1", [TASK])
            .as_deref()
            == Some("in_use")
    });
    {
        let w = s.core.lock().unwrap();
        let run = w
            .runs
            .iter()
            .find(|p| p["labels"]["makiba.spawn"] == spawn.as_str())
            .unwrap_or_else(|| panic!("no terminal.run of {spawn}: {:?}", w.runs));
        assert_eq!(run["labels"]["makiba.task_id"], TASK, "{run}");
        let resume = format!("steps:{CONVERSATION}");
        assert!(
            run["argv"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == resume.as_str())),
            "the launch does not resume {CONVERSATION}: {run}"
        );
    }
    assert_eq!(
        s.count(
            "SELECT count(*) FROM events WHERE kind = 'worker_spawn_failed'
               AND json_extract(payload_json, '$.task_id') = ?1",
            [TASK]
        ),
        0,
        "a launch of t1 was failed: {}",
        s.log()
    );

    // The watch goes on (G7): the same makibad still writes its heartbeat.
    let beat: String = s
        .one("SELECT heartbeat_at FROM dispatcher WHERE id = 1", [])
        .expect("a heartbeat");
    s.until("a later heartbeat of the same makibad", BEAT_WAIT, |s| {
        let row: Option<(i64, String)> = s
            .db()
            .query_row(
                "SELECT pid, heartbeat_at FROM dispatcher WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .unwrap();
        row.is_some_and(|(p, at)| p == pid && at > beat)
    });
}

#[test]
fn a_core_that_refuses_the_subscription_stops_makibad_at_once_and_says_why() {
    let s = Setup::new(true);
    let out = s.up();
    let said = said(&out);
    let log = s.log();
    assert!(!out.status.success(), "up succeeded: {said}");
    let exited = format!(
        "makibad exited at once (exit status: 1); see {}",
        s.state().join("makibad.log").display()
    );
    assert!(said.contains(&exited), "no {exited:?}: {said}");
    assert!(
        log.contains("makibad: cannot subscribe to the base: "),
        "makibad.log:\n{log}"
    );
    assert!(log.contains(REFUSAL), "makibad.log:\n{log}");
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("makibad: started"),
        "{said}"
    );
}
