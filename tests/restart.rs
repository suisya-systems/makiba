//! Issue 1228: `makiba restart`, authorised by the person key, has the running `makibad`
//! re-execute the file at the path it was started from, from an environment `makiba down` and
//! `makiba up` refuse (herdr-core's `exec` hands its program `HC_SCOPE` and `HC_SESSION`), and
//! keeps the runs and their terminals. Without the person key, or with an agent's or the
//! operator's key, it is refused and nothing restarts.
//!
//! `makiba up --no-secretary` is run from a copy of `makiba` in a temporary folder (so the file
//! can be replaced without touching the test's own binary), against a stand-in core on the test
//! transport outside `makibad` (the shapes of tests/up_subscribes_and_resumes.rs, copied here),
//! so the base and its terminals outlive `makibad`'s exec. The ledger holds run `t1` suspended as
//! `makiba down` leaves it; `up` resumes it and `makibad` launches its resume, which the core
//! verifies. The door is on, on the test transport. Every wait is a poll of a record with a bound.

mod common;

use common::makibad;
use makiba::base::version::PINNED;
use makiba::db::writer::{RunUpsert, StateWriter};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const WAIT: Duration = Duration::from_secs(60);
const TASK: &str = "t1";
const FIRST_SPAWN: &str = "spawn-t1";
const CONVERSATION: &str = "c-1";
const REFUSAL: &str = "not in this stand-in";
/// The variables herdr-core's `exec` hands the program it runs.
const EXEC_ENV: [(&str, &str); 2] = [("HC_SCOPE", "machine"), ("HC_SESSION", "makiba")];
/// How the screen's model shows the fault: a row of the organization's band of that kind.
const SHOWN: &str = r#""kind":"binary_replaced""#;
/// The exit code of `denied` (spec section 3).
const DENIED: i32 = 4;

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
}

impl Setup {
    /// A stand-in core, a copy of `makiba` at `<root>/bin/makiba`, and run `t1` suspended.
    fn new() -> Setup {
        makiba::transport::allow_test_endpoints();
        let root = common::exe::private_folder("restart-");
        let bin = root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        script(&bin.join("claude"), &format!("echo '{}'", in_range()));
        script(&bin.join("hc"), "exit 0");
        common::exe::copy(Path::new(MAKIBA), &bin.join("makiba"));
        let sockets = root.path().join("run/herdr-core");
        fs::create_dir_all(&sockets).unwrap();
        // not an executable: the run folder, kept to its owner
        let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        fs::set_permissions(root.path().join("run"), private).unwrap();
        let core = start_core(&sockets.join("makiba.sock"), false);
        let s = Setup { root, core };
        s.suspended_run();
        s
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.path().join(p)
    }

    /// `<root>/bin/makiba`, the file `makibad` is started from.
    fn exe(&self) -> PathBuf {
        self.path("bin/makiba")
    }

    fn state(&self) -> PathBuf {
        self.path("state/makiba")
    }

    fn door_path(&self) -> PathBuf {
        self.path("run/makiba/door.sock")
    }

    fn key_file(&self) -> PathBuf {
        self.path("config/person.key")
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

    /// The environment of a login shell of this root: nothing inherited.
    fn env(&self, c: &mut Command) {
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
            .env("MAKIBA_PORT", "0")
            .env(
                "MAKIBA_FAKE_AGENT",
                json!(["makiba-test-agent", self.path("agent.record")]).to_string(),
            )
            .env("MAKIBA_VERIFY_TIMEOUT_MS", "60000")
            .env("MAKIBA_CURATOR_TIMEOUT_MS", "600000")
            .env("MAKIBA_SHARE_DIR", self.path("share"))
            .env("MAKIBA_PERSON_KEY", self.key_file())
            .env("MAKIBA_DOCS_DIR", self.path("docs"))
            .env("MAKIBA_WORKERS_DIR", self.path("workers"))
            .env("MAKIBA_REPOS_DIR", self.path("repos"))
            .env(common::stand_in::ENV.0, common::stand_in::ENV.1);
    }

    /// `makiba up --no-secretary` run from `<root>/bin/makiba`, with `extra` set on top.
    fn up_from_copy(&self, extra: &[(&str, &str)]) -> Output {
        let mut c = makibad::up(self.root.path());
        c.arg("--no-secretary");
        let exe = self.exe();
        c.with(|c| {
            let mut from = Command::new(&exe);
            from.args(c.get_args());
            std::mem::swap(c, &mut from);
        });
        c.with(|c| {
            self.env(c);
            for (k, v) in extra {
                c.env(k, v);
            }
        });
        c.stdin(Stdio::null());
        c.output().unwrap()
    }

    /// `makiba <args>` (the test's own binary) in this root's login shell, with `extra` on top.
    fn cli(&self, args: &[&str], extra: &[(&str, &str)]) -> Output {
        let mut c = Command::new(MAKIBA);
        c.args(args);
        self.env(&mut c);
        for (k, v) in extra {
            c.env(k, v);
        }
        c.stdin(Stdio::null()).output().unwrap()
    }

    /// `makiba down` in this root's shell with `extra`; it starts nothing, so it needs no helper.
    fn down(&self, extra: &[(&str, &str)]) -> Output {
        self.cli(&["down"], extra)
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

    fn count(&self, sql: &str) -> i64 {
        self.one(sql, []).unwrap_or(0)
    }

    fn lock_pid(&self) -> Option<i64> {
        fs::read_to_string(self.state().join("makibad.lock"))
            .ok()
            .and_then(|s| s.trim().parse().ok())
    }

    fn started(&self) -> i64 {
        self.count("SELECT count(*) FROM events WHERE kind = 'dispatcher_started'")
    }

    /// Whether an anomaly `binary_replaced` is open (raised and not cleared).
    fn replaced_open(&self) -> bool {
        self.count(
            "SELECT count(*) FROM events WHERE kind = 'anomaly_raised'
               AND json_extract(payload_json, '$.rule') = 'binary_replaced'",
        ) > self.count(
            "SELECT count(*) FROM events WHERE kind = 'anomaly_cleared'
               AND json_extract(payload_json, '$.rule') = 'binary_replaced'",
        )
    }

    /// The run's launches, oldest first: (spawn id, stage).
    fn launches(&self) -> Vec<(String, String)> {
        let c = self.db();
        let mut q = c
            .prepare(
                "SELECT l.spawn_id, l.stage FROM run_launch l
                 JOIN runs r ON r.id = l.run_id WHERE r.task_id = ?1 ORDER BY l.id",
            )
            .unwrap();
        q.query_map([TASK], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    fn until(&self, what: &str, f: impl Fn(&Setup) -> bool) {
        let until = Instant::now() + WAIT;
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

    /// `up`, then wait until `t1`'s resume is verified and in use: the organization at work.
    fn at_work(&self) -> i64 {
        let out = self.up_from_copy(&[]);
        assert!(
            out.status.success(),
            "up failed: {}\nmakibad.log:\n{}",
            said(&out),
            self.log()
        );
        self.until("a second launch of t1, verified, in use", |s| {
            let l = s.launches();
            l.len() == 2
                && l[1].1 == "verified"
                && s.one::<String>("SELECT status FROM runs WHERE task_id = ?1", [TASK])
                    .as_deref()
                    == Some("in_use")
        });
        self.lock_pid().expect("makibad.lock names a pid")
    }

    /// Another build at `<root>/bin/makiba` (the original bytes and more, still runnable), and
    /// the wait until makibad says so. Returns its SHA-256.
    fn replace_binary(&self) -> String {
        let mut bytes = fs::read(MAKIBA).unwrap();
        bytes.extend_from_slice(b"\nreplaced for restart\n");
        common::exe::write(&self.exe(), &bytes);
        self.until("binary_replaced open", |s| s.replaced_open());
        Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// The door's answer to a raw request carrying `key`, or `None` while it cannot be had.
    fn ask_raw(&self, key: &str, verb: &str) -> Option<Value> {
        let req = json!({"v": 1, "verb": verb, "args": {}, "key": key});
        let mut s = makiba::transport::connect(&self.door_path()).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(30))).ok()?;
        writeln!(s, "{req}").ok()?;
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).ok()?;
        serde_json::from_str(&line).ok()
    }

    fn person_key(&self) -> String {
        fs::read_to_string(self.key_file())
            .unwrap()
            .trim()
            .to_string()
    }

    /// An agent row of `role` named `agent_id` holding `key`, written beside the running makibad.
    fn add_agent(&self, agent_id: &str, role: &str, key: &str) {
        let c = Connection::open(self.state().join("state.db")).unwrap();
        c.busy_timeout(Duration::from_secs(10)).unwrap();
        let sum: String = Sha256::digest(key.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        c.execute(
            "INSERT INTO agents (agent_id, role, key_sha256) VALUES (?1, ?2, ?3)",
            rusqlite::params![agent_id, role, sum],
        )
        .unwrap();
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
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

fn alive(pid: i64) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

// ---------------------------------------------------------------------------------------------
// The tests.

#[test]
fn restart_from_a_base_exec_runs_the_installed_binary_and_keeps_the_runs() {
    let s = Setup::new();
    let pid = s.at_work();
    let started = s.started();
    let terminals_before: Vec<Value> = s.core.lock().unwrap().terms.clone();
    let runs_before = s.core.lock().unwrap().runs.len();
    let worker_keys = || {
        s.count(
            "SELECT count(*) FROM agents a JOIN runs r ON r.id = a.run_id
             WHERE r.task_id = 't1' AND a.role = 'worker' AND a.revoked_at IS NULL",
        )
    };
    let keys_before = worker_keys();
    assert!(keys_before >= 1, "t1 has no live worker key");
    let new = s.replace_binary();

    let model = s.cli(&["screen", "model"], &EXEC_ENV);
    assert!(
        String::from_utf8_lossy(&model.stdout).contains(SHOWN),
        "the screen does not show the replaced binary before the restart: {}",
        said(&model)
    );

    // From herdr-core's exec: the base's variables are set; the person key is readable.
    let out = s.cli(&["restart"], &EXEC_ENV);
    let ctx = || format!("{}\nmakibad.log:\n{}", said(&out), s.log());
    assert!(out.status.success(), "restart failed: {}", ctx());
    assert!(
        String::from_utf8_lossy(&out.stdout)
            .contains(&format!("makibad: restarted onto {}", s.exe().display())),
        "{}",
        ctx()
    );

    // The same process, now the installed file.
    assert_eq!(s.lock_pid(), Some(pid), "{}", ctx());
    assert!(alive(pid), "{}", ctx());
    assert!(
        s.started() > started,
        "no new dispatcher_started: {}",
        ctx()
    );
    assert!(!s.replaced_open(), "binary_replaced still open: {}", ctx());
    let build = (0..300)
        .find_map(|_| {
            let b = s.ask_raw(&s.person_key(), "status")?["build"]
                .as_str()
                .map(String::from);
            if b.is_none() {
                std::thread::sleep(Duration::from_millis(200));
            }
            b
        })
        .expect("the door answers with its build");
    assert_eq!(
        build,
        new,
        "the running build is not the installed file: {}",
        ctx()
    );

    // The runs and their terminals are kept: no terminal launched, killed or removed.
    {
        let w = s.core.lock().unwrap();
        assert_eq!(
            w.runs.len(),
            runs_before,
            "a terminal was launched: {:?}",
            w.runs
        );
        assert_eq!(
            w.terms,
            terminals_before,
            "the terminals changed: {}",
            ctx()
        );
    }
    assert_eq!(
        s.one::<String>("SELECT status FROM runs WHERE task_id = ?1", [TASK])
            .as_deref(),
        Some("in_use"),
        "{}",
        ctx()
    );
    let launches = s.launches();
    assert_eq!(launches.len(), 2, "{launches:?}");
    assert_eq!(launches[1].1, "verified", "{launches:?}");
    assert_eq!(
        worker_keys(),
        keys_before,
        "a worker key was revoked: {}",
        ctx()
    );

    // The screen reads afterwards, and no longer shows the fault.
    let model = s.cli(&["screen", "model"], &EXEC_ENV);
    assert!(model.status.success(), "screen model: {}", said(&model));
    let m: Value = serde_json::from_slice(&model.stdout).expect("screen model prints JSON");
    assert!(m.get("model").is_some(), "{m}");
    assert!(
        !String::from_utf8_lossy(&model.stdout).contains(SHOWN),
        "the screen still shows the replaced binary: {m}"
    );

    // `down` and `up` keep their refusal in that environment; makibad still runs.
    let down = s.down(&EXEC_ENV);
    assert_eq!(down.status.code(), Some(DENIED), "down: {}", said(&down));
    assert!(said(&down).contains("HC_"), "down: {}", said(&down));
    let up = s.up_from_copy(&EXEC_ENV);
    assert_eq!(up.status.code(), Some(DENIED), "up: {}", said(&up));
    assert!(said(&up).contains("HC_"), "up: {}", said(&up));
    assert!(alive(pid) && s.lock_pid() == Some(pid), "{}", s.log());
}

#[test]
fn restart_without_the_person_key_or_with_an_agents_key_is_refused() {
    let s = Setup::new();
    let pid = s.at_work();
    s.replace_binary();
    let started = s.started();

    // No person key to read: nothing restarts.
    let missing = s.path("config/no-such.key");
    let missing = missing.to_string_lossy();
    let out = s.cli(
        &["restart"],
        &[EXEC_ENV[0], EXEC_ENV[1], ("MAKIBA_PERSON_KEY", &missing)],
    );
    assert_eq!(out.status.code(), Some(DENIED), "restart: {}", said(&out));

    // The secretary's key, and the operator's (the person's role, refused at the door).
    s.add_agent("secretary", "secretary", "a-secretary-key");
    s.add_agent("operator", "person", "an-operator-key");
    for key in ["a-secretary-key", "an-operator-key"] {
        let a = s
            .ask_raw(key, "restart")
            .expect("the door answers a restart");
        assert_eq!(a["ok"], json!(false), "{key}: {a}");
        assert_eq!(a["error"]["kind"], json!("denied"), "{key}: {a}");
    }

    // Nothing restarted: the same makibad, no new start, the fault still shown, no request kept.
    let status = s.cli(&["status", "--json"], &[]);
    assert!(status.status.success(), "status: {}", said(&status));
    assert_eq!(s.started(), started, "makibad started again: {}", s.log());
    assert!(
        s.replaced_open(),
        "binary_replaced was cleared: {}",
        s.log()
    );
    assert_eq!(s.lock_pid(), Some(pid));
    assert!(alive(pid));
    assert_eq!(
        s.count(
            "SELECT count(*) FROM commands WHERE verb = 'restart'
               AND status IN ('accepted', 'done')"
        ),
        0,
        "a refused restart was accepted"
    );
}
