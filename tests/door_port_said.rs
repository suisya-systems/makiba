//! Issue 1174: a test that hands makibad a port it chose and dropped can lose that port to another
//! process before makibad binds it ("Address already in use"). With `MAKIBA_PORT=0` the system
//! chooses the port at makibad's own bind; makibad says in its log which port its agents' door
//! listens on, so a test reads the port from makibad instead of choosing it. The case runs the
//! real binary, `makiba daemon` on the stand-in base with `MAKIBA_DOOR=none` (no Unix socket, so
//! it runs in a sandbox), in a scratch folder that is also its `HOME` and its XDG folders.

mod common;

use common::makibad;
use makiba::db::writer::StateWriter;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

const WORKER_KEY: &str = "0d1a0d1a0d1a0d1a0d1a0d1a0d1a0d1a0d1a0d1a0d1a0d1a0d1a0d1a0d1a0d1a";
/// What makibad writes once its agents' door is bound, before the port.
const SAID: &str = "makibad: the agents' door listens on 127.0.0.1:";
/// A hang watchdog for makibad's start, never the condition waited for.
const WATCHDOG: Duration = Duration::from_secs(60);

/// A `makibad` killed when the test ends, so a failed test leaves nothing running.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The port makibad's standard error (in `log`) says its agents' door listens on; panics with
/// that text if makibad ends first.
fn door_port(log: &Path, child: &mut Child) -> u16 {
    let until = Instant::now() + WATCHDOG;
    loop {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        if let Some(port) = text
            .lines()
            .find_map(|l| l.strip_prefix(SAID))
            .and_then(|p| p.trim().parse().ok())
        {
            return port;
        }
        if let Some(st) = child.try_wait().unwrap() {
            panic!("makibad ended ({st}) without naming its port: {text}");
        }
        assert!(
            Instant::now() < until,
            "watchdog: makibad never named its port: {text}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `tools/list` on `port` with the worker's bearer token: the names of the tools listed.
fn tool_names(port: u16) -> Vec<String> {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string();
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    write!(
        s,
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nAuthorization: Bearer {WORKER_KEY}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut all = String::new();
    s.read_to_string(&mut all).unwrap();
    let body = all.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    let r: Value = serde_json::from_str(body).unwrap_or_else(|e| panic!("not JSON: {all:?}: {e}"));
    r["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("no tools: {r}"))
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_string))
        .collect()
}

#[test]
fn makibad_on_port_zero_names_the_port_its_agents_door_listens_on() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for d in ["home", "state", "config", "data", "run", "xdg-state"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let db = root.join("state/state.db");
    let w = StateWriter::open(&db).unwrap();
    w.conn()
        .execute(
            "INSERT INTO agents (agent_id, role, key_sha256) VALUES ('w-t1', 'worker', ?1)",
            [makiba::daemon::door::sha256_hex(WORKER_KEY)],
        )
        .unwrap();
    drop(w);

    let log = root.join("makibad.stderr");
    let mut c = makibad::daemon(root);
    c.with(|c| {
        c.env("HOME", root.join("home"))
            .env("MAKIBA_STATE_DIR", root.join("state"))
            .env("XDG_STATE_HOME", root.join("xdg-state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_STUB_SUBSCRIBE_DELAY_MS", "0")
            .env_remove("MAKIBA_PERSON_KEY");
    });
    let mut daemon = Daemon(
        c.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap(),
    );

    let port = door_port(&log, &mut daemon.0);
    assert_ne!(port, 0, "makibad named port 0");
    // The port it names is makibad's own door: it lists the worker's tools.
    let tools = tool_names(port);
    assert!(tools.iter().any(|t| t == "report"), "{tools:?}");
}
