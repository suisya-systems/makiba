//! Issue 791: the suite tool, as the secretary's `tools/list` shows it, says what its refusal says
//! since Issue 749: a refused asker is queued, does not ask again, and is sent the notice "the
//! full-suite grant is yours" when its turn comes. The test runs the real binary, `makiba daemon`
//! on the stand-in base, in a scratch folder that is also its `HOME` and its XDG folders, with the
//! person's socket off (`MAKIBA_DOOR=none`), and reads the description over the MCP server with
//! the secretary's token.

mod common;

use common::makibad;
use makiba::db::writer::StateWriter;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

const SECRETARY_KEY: &str = "5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5";

/// The daemon, stopped when dropped.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn start(root: &Path, port: u16) -> Daemon {
    for d in ["home", "state", "config", "data", "run", "xdg-state"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    // not an executable: the run folder, kept to its owner
    std::fs::set_permissions(root.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
    let w = StateWriter::open(&root.join("state/state.db")).unwrap();
    w.conn()
        .execute(
            "INSERT INTO agents (agent_id, role, key_sha256) VALUES ('secretary', 'secretary', ?1)",
            [makiba::daemon::door::sha256_hex(SECRETARY_KEY)],
        )
        .unwrap();
    drop(w);
    let mut c = makibad::daemon(root);
    c.with(|c| {
        c.env("HOME", root.join("home"))
            .env("MAKIBA_STATE_DIR", root.join("state"))
            .env("XDG_STATE_HOME", root.join("xdg-state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("MAKIBA_PORT", port.to_string())
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_STUB_SUBSCRIBE_DELAY_MS", "0")
            // Only the agents' entrance is read: the person's socket stays off.
            .env("MAKIBA_DOOR", "none");
        for v in [
            "MAKIBA_PERSON_KEY",
            "MAKIBA_SHARE_DIR",
            "MAKIBA_WORKERS_DIR",
            "MAKIBA_DOCS_DIR",
        ] {
            c.env_remove(v);
        }
    });
    let child = c
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let d = Daemon(child);
    // The condition is the port accepting; the cap only stops a hang.
    let until = Instant::now() + Duration::from_secs(15);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(
            Instant::now() < until,
            "the door did not open on port {port}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    d
}

/// The secretary's `tools/list`, as Claude Code asks for it.
fn tools_list(port: u16) -> Value {
    let body = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/list", "params": {}}).to_string();
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    write!(
        s,
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nAuthorization: Bearer {SECRETARY_KEY}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut all = String::new();
    s.read_to_string(&mut all).unwrap();
    let body = all.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    serde_json::from_str(body).unwrap_or_else(|e| panic!("not JSON: {all:?}: {e}"))
}

#[test]
fn the_suite_tool_says_a_refused_asker_is_queued_and_does_not_ask_again() {
    let tmp = tempfile::tempdir().unwrap();
    let port = free_port();
    let _d = start(tmp.path(), port);
    let r = tools_list(port);
    let suite = r["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("no tool list: {r}"))
        .iter()
        .find(|t| t["name"] == "suite")
        .unwrap_or_else(|| panic!("the secretary has no suite tool: {r}"));
    let description = suite["description"].as_str().unwrap();
    for words in [
        "queues you",
        "do not ask again",
        "the full-suite grant is yours",
    ] {
        assert!(
            description.contains(words),
            "the suite tool's description lacks {words:?}: {description}"
        );
    }
}
