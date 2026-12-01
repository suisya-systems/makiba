//! Issue 546: the verb `note` writes the run's Issue, `Issue: <owner/name>#<n>`, after `Task:`,
//! so the curator can count recurrence per Issue (docs/design/lessons.md, section 8, build
//! Issue 3). A run with no Issue, or whose project has no GitHub URL, gets no such line.
//!
//! It runs the real binary, `makiba daemon` on the stand-in base with `MAKIBA_DOOR=none`, and
//! calls the tool over the MCP port with the secretary's token. Everything the test writes to
//! `state.db` is written before `makibad` starts.

mod common;

use common::makibad;
use makiba::db::writer::{RunUpsert, StateWriter};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const SECRETARY_KEY: &str = "5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5";

const NOTE: &str = "## Facts\nThe port was taken.\n\n## Judgment\nPick a free port.\n\n## Grounds\nThe test failed twice.\n\n## Where it applies\nTests that start makibad.\n";

fn sha256(text: &str) -> String {
    let mut child = Command::new("sha256sum")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap()[..64].to_string()
}

/// The port makibad's standard error (in `log`) says its agents' door listens on (Issue 1174: the
/// test passes `MAKIBA_PORT=0`, so no other process can take a port the test chose); panics with
/// that text if makibad ends first. The cap only stops a hang.
fn door_port(log: &std::path::Path, child: &mut std::process::Child) -> u16 {
    const SAID: &str = "makibad: the agents' door listens on 127.0.0.1:";
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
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
            std::time::Instant::now() < until,
            "watchdog: makibad never named its port: {text}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// A `makibad` that is killed when the test ends, so a failed test leaves nothing running.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// One tool call on the port with a bearer token: whether it is a tool error, and the JSON of its
/// text.
fn call(addr: &str, token: &str, tool: &str, args: Value) -> (bool, Value) {
    let body = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call",
        "params": {"name": tool, "arguments": args}})
    .to_string();
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    write!(
        s,
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut all = String::new();
    s.read_to_string(&mut all).unwrap();
    let body = all.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    let r: Value = serde_json::from_str(body).unwrap_or_else(|e| panic!("not JSON: {all:?}: {e}"));
    let result = &r["result"];
    let text = result["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("no tool result: {r}"));
    (
        result["isError"] == json!(true),
        serde_json::from_str(text).unwrap(),
    )
}

#[test]
fn a_note_names_the_runs_issue_after_its_task_and_only_when_it_has_one() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for d in ["home", "state", "config", "data", "run", "xdg-state"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let knowledge = root.join("knowledge");
    std::fs::create_dir_all(&knowledge).unwrap();
    let db = root.join("state/state.db");
    let w = StateWriter::open(&db).unwrap();
    // t1: an Issue of a project with a GitHub URL. t2: no Issue. t3: an Issue of a project with
    // no URL, so no owner/name is known.
    w.ensure_project("p", None, Some("https://github.com/Owner/repo-name.git"))
        .unwrap();
    w.ensure_project("q", None, None).unwrap();
    for (task, project, refs) in [
        ("t1", "p", Some(&["p#546"][..])),
        ("t2", "p", None),
        ("t3", "q", Some(&["q#7"][..])),
    ] {
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: project,
            status: Some("queued"),
            issue_refs: refs,
            ..Default::default()
        })
        .unwrap();
    }
    w.conn()
        .execute(
            "INSERT INTO agents (agent_id, role, run_id, key_sha256) VALUES ('secretary', 'secretary', NULL, ?1)",
            [sha256(SECRETARY_KEY)],
        )
        .unwrap();
    drop(w);

    let log = root.join("makibad.stderr");
    let mut _daemon = Daemon(
        makibad::daemon(root)
            .env("HOME", root.join("home"))
            .env("MAKIBA_STATE_DIR", root.join("state"))
            .env("XDG_STATE_HOME", root.join("xdg-state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("MAKIBA_KNOWLEDGE_DIR", &knowledge)
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_STUB_SUBSCRIBE_DELAY_MS", "0")
            .env_remove("MAKIBA_PERSON_KEY")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap(),
    );
    let port = door_port(&log, &mut _daemon.0);
    let addr = format!("127.0.0.1:{port}");
    let saved = |task: &str| -> String {
        let (is_error, answer) = call(
            &addr,
            SECRETARY_KEY,
            "note",
            json!({"task": task, "topic": format!("note-of-{task}"), "text": NOTE, "idem": task}),
        );
        assert!(!is_error, "{answer}");
        let file = answer["file"].as_str().unwrap_or_default();
        std::fs::read_to_string(knowledge.join(file)).unwrap()
    };

    // With an Issue: the Issue line right after the task line, then a blank line and the text.
    assert_eq!(
        saved("t1"),
        format!("Task: t1\nIssue: owner/repo-name#546\n\n{NOTE}")
    );
    // No Issue: the task line, a blank line and the text, as before.
    assert_eq!(saved("t2"), format!("Task: t2\n\n{NOTE}"));
    // An Issue whose project has no GitHub URL: no Issue line.
    assert_eq!(saved("t3"), format!("Task: t3\n\n{NOTE}"));
}
