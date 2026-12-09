//! Issue 889: the merge tool, as the secretary's `tools/list` shows it, says that makibad's own
//! request for a head happens once (any recorded merge request naming the head counts, Issue 844),
//! and again only after a request that could not be run (Issue 1805: unavailable with no pending
//! entry, or not known with the pull request open), and that every other outcome is the
//! secretary's to act on, as skills/pull-request/SKILL.md says. The test runs the real binary,
//! `makiba daemon` on the stand-in base, in a scratch folder that is also its `HOME` and its XDG
//! folders, with the person's socket off (`MAKIBA_DOOR=none`), and reads the description over the
//! MCP server with the secretary's token.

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

/// The port makibad's standard error (in `log`) says its agents' door listens on (Issue 1174: the
/// test passes `MAKIBA_PORT=0`, so no other process can take a port the test chose); panics with
/// that text if makibad ends first. The cap only stops a hang.
fn door_port(log: &Path, child: &mut Child) -> u16 {
    const SAID: &str = "makibad: the agents' door listens on 127.0.0.1:";
    let until = Instant::now() + Duration::from_secs(60);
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

/// The daemon in `root`, and the port its agents' door listens on.
fn start(root: &Path) -> (Daemon, u16) {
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
    let log = root.join("makibad.stderr");
    let mut c = makibad::daemon(root);
    c.with(|c| {
        c.env("HOME", root.join("home"))
            .env("MAKIBA_STATE_DIR", root.join("state"))
            .env("XDG_STATE_HOME", root.join("xdg-state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("MAKIBA_PORT", "0")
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
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let mut d = Daemon(child);
    let port = door_port(&log, &mut d.0);
    (d, port)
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
fn the_merge_tool_says_makibads_own_request_is_once_per_head_and_the_rest_is_the_secretarys() {
    let tmp = tempfile::tempdir().unwrap();
    let (_d, port) = start(tmp.path());
    let r = tools_list(port);
    let merge = r["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("no tool list: {r}"))
        .iter()
        .find(|t| t["name"] == "merge")
        .unwrap_or_else(|| panic!("the secretary has no merge tool: {r}"));
    let description = merge["description"].as_str().unwrap();
    for part in [
        "makibad asks for a head once; once a merge request that names the head is recorded, yours or its own, it asks again only after a request that could not be run",
        "When its notice says the gate allowed its request, do not call merge for that head",
        "When a merge request at a head (yours or makibad's) ends unavailable with no pending entry, or its merge act ends not known with the pull request open, makibad asks again for that head itself, by the same method, at most 3 times",
        "do not call merge for that head meanwhile",
        "Every other outcome is yours to act on, as the same answer to your own request would be",
        "unavailable naming a pending entry (the person's, as pending is)",
        "any outcome of the person's merge approve",
    ] {
        assert!(
            description.contains(part),
            "the merge tool's description lacks {part:?}: {description}"
        );
    }
    // Issue 1805: no sentence is left that says nothing is asked again.
    for gone in [
        "Nothing is retried",
        "nothing asks again for that head unless you do",
        "makibad does not ask for that head again",
    ] {
        assert!(
            !description.contains(gone),
            "the merge tool's description still says {gone:?}: {description}"
        );
    }
}
