//! Issue 1631 (G2): a design is not asked of the person by default. What the secretary reads no
//! longer steers a task to `design_first` or to the owner's mark: the conveyor, delegate and
//! escalation skills, and the descriptions of the `dispatch`, `range` and `pending` tools. The
//! descriptions are read as the secretary's `tools/list` shows them: the real binary,
//! `makiba daemon` on the stand-in base, in a scratch folder that is also its `HOME` and its XDG
//! folders, with the person's socket off (`MAKIBA_DOOR=none`).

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

/// The skill at `rel`, with every run of whitespace collapsed to one space, so that line wrapping
/// does not matter.
fn skill(rel: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    let text =
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()));
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn assert_says(name: &str, text: &str, says: &[&str], no_longer: &[&str]) {
    for part in says {
        assert!(text.contains(part), "{name} does not say {part:?}: {text}");
    }
    for part in no_longer {
        assert!(!text.contains(part), "{name} still says {part:?}");
    }
}

#[test]
fn the_conveyor_skill_does_not_steer_a_range_to_design_first() {
    assert_says(
        "skills/conveyor/SKILL.md",
        &skill("skills/conveyor/SKILL.md"),
        &[
            "A design is not asked of the person by default (Issue 1631)",
            "each task reports its design blocked before its test commit",
            "`makibad` approves it itself where its review and the project's trust list allow",
            "Propose with `design_first` true only when the person asked to see the designs themselves",
            "a trust boundary alone is no reason",
            "A brief head does not say that every design, or its words and look, stop for the person, unless the person asked for that",
        ],
        &[
            "stop after the design and ask",
            "and is proposed with `design_first` true",
        ],
    );
}

#[test]
fn the_delegate_skill_marks_design_first_only_when_the_person_asked() {
    assert_says(
        "skills/delegate/SKILL.md",
        &skill("skills/delegate/SKILL.md"),
        &[
            "`true` only when the person asked to see this task's design themselves",
            "A design is not asked of the person by default (Issue 1631)",
            "a trust boundary alone is no reason",
            "`makibad` approves it itself where its review and the project's trust list allow",
            // The answer in the person's own shell is only a `design_first` task's.
            "With `design_first`, `makibad` refuses the task's test commit",
            "When the worker of such a task reports its design blocked",
        ],
        &["a task on a trust boundary (git, the sandbox, keys, the push line"],
    );
}

#[test]
fn the_escalation_skill_marks_the_owners_decision_only_by_word_or_rule() {
    assert_says(
        "skills/escalation/SKILL.md",
        &skill("skills/escalation/SKILL.md"),
        &[
            "Add `owner` `true` only where the person has said that the decision is theirs, or a rule requires it (Issue 1631)",
        ],
        &["(screen words, reversing a recorded rule)"],
    );
}

/// The daemon, stopped when dropped.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The port makibad's standard error (in `log`) says its agents' door listens on; panics with that
/// text if makibad ends first. The cap only stops a hang.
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
fn the_tool_descriptions_do_not_steer_to_design_first_or_the_owners_mark() {
    let tmp = tempfile::tempdir().unwrap();
    let (_d, port) = start(tmp.path());
    let r = tools_list(port);
    let tools = r["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("no tool list: {r}"));
    let description = |name: &str| {
        tools
            .iter()
            .find(|t| t["name"] == name)
            .and_then(|t| t["description"].as_str())
            .unwrap_or_else(|| panic!("the secretary has no {name} tool: {r}"))
    };
    assert_says(
        "the dispatch tool",
        description("dispatch"),
        &[
            "design_first: true only when the person asked to see the task's design themselves (a trust boundary alone is no reason)",
        ],
        &["a trust boundary: git"],
    );
    assert_says(
        "the range tool",
        description("range"),
        &[
            "design_first: true only when the person asked to see the designs themselves (a trust boundary alone is no reason)",
        ],
        &["true when the Issues touch a trust boundary"],
    );
    assert_says(
        "the pending tool",
        description("pending"),
        &[
            "Set owner true only where the person has said the decision is theirs, or a rule requires it",
        ],
        &["screen words, reversing a recorded rule"],
    );
}
