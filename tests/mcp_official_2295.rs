//! Issue 2295: makiba's MCP servers checked with the official MCP clients, the MCP Inspector CLI
//! and the MCP Conformance suite, both pinned in tests/mcp-official/package.json
//! (docs/mcp-official-clients.md).
//!
//! The door is started in this process on 127.0.0.1 with the stand-in base, and one key is made
//! for each role. For each role the Inspector lists the tools (they must be the role's tools,
//! `door::tools_of`), makes one allowed call (`inbox`) and one refused call. The Inspector
//! refuses by itself a tool the server did not list, so the same call is also sent straight to
//! the door, which must refuse it and record the refusal in its ledger. The
//! channel (`makiba channel`, MCP on standard input and output) is driven by the Inspector too:
//! it lists no tools and refuses a call. The Conformance suite runs against the door at the
//! protocol versions both sides know, through a forwarder that adds the secretary's key, since
//! the suite sends no Authorization header and the door refuses `initialize` without one.
//!
//! The test needs Node and the pinned tools: `MAKIBA_MCP_TOOLS` names the folder where
//! `npm ci` ran (tests/mcp-official). Those tests are `#[ignore]`, so the Rust shards leave them
//! out; the CI job `mcp-official` runs them with `--run-ignored all`. Without the variable they
//! fail: they never pass by checking nothing. One test needs no Node and runs everywhere: it holds
//! what the others take for granted.

mod common;

use makiba::base::stub::Stub;
use makiba::channel::Hub;
use makiba::daemon::door::{self, has_tool, issue_key, tools_of};
use makiba::db::writer::StateWriter;
use makiba::spec::{Role, Verb};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
/// The folder of tests/mcp-official after `npm ci`.
const TOOLS_ENV: &str = "MAKIBA_MCP_TOOLS";
/// The allowed call of every role: a read of the caller's own messages, which changes nothing.
const ALLOWED: &str = "inbox";
/// The protocol versions both the door (door.rs PROTOCOLS) and the Conformance suite know.
/// 2024-11-05, which the door also answers, is not one of the suite's versions.
const SPEC_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26"];
/// The Conformance scenarios that apply to a server whose only capability is `tools` with tools
/// of its own (`conformance list --server` of 0.1.16). The suite's other scenarios need the tools,
/// resources and prompts of its reference server, or capabilities the door does not claim
/// (docs/mcp-official-clients.md).
const SCENARIOS: &[&str] = &["server-initialize", "ping", "tools-list"];

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    addr: SocketAddr,
    keys: Vec<(Role, String, String)>,
    _door: door::Running,
}

fn tools_dir() -> PathBuf {
    let dir = std::env::var_os(TOOLS_ENV).unwrap_or_else(|| {
        panic!("{TOOLS_ENV} is not set: it names tests/mcp-official after npm ci (docs/mcp-official-clients.md)")
    });
    PathBuf::from(dir)
}

fn bin(name: &str) -> PathBuf {
    let p = tools_dir().join("node_modules/.bin").join(name);
    assert!(
        p.exists(),
        "{} is missing: run npm ci in tests/mcp-official",
        p.display()
    );
    p
}

fn start() -> Org {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    let mut keys = Vec::new();
    for role in Role::ALL.iter().copied() {
        let agent = format!("{}-2295", role.as_str());
        let key = issue_key(&w, role, &agent, None, None).unwrap();
        keys.push((role, agent, key));
    }
    drop(w);
    let cfg = door::Config {
        socket: None,
        port: 0,
        person_key: tmp.path().join("person.key"),
        agent: "fake".into(),
    };
    let hub_db = db.clone();
    let hub = Hub::new(move |token| door::agent_of(&hub_db, token));
    let running = door::start(&cfg, &db, Arc::new(Stub::new()), hub).unwrap();
    Org {
        addr: running.addr,
        _tmp: tmp,
        db,
        keys,
        _door: running,
    }
}

impl Org {
    fn url(&self) -> String {
        format!("http://{}{}", self.addr, door::MCP_PATH)
    }

    fn key(&self, role: Role) -> &str {
        &self.keys.iter().find(|(r, _, _)| *r == role).unwrap().2
    }

    fn agent(&self, role: Role) -> &str {
        &self.keys.iter().find(|(r, _, _)| *r == role).unwrap().1
    }

    /// The Inspector CLI against the door with `role`'s key.
    fn inspector(&self, role: Role, args: &[&str]) -> Output {
        let header = format!("Authorization: Bearer {}", self.key(role));
        let mut c = Command::new(bin("mcp-inspector"));
        c.arg("--cli")
            .arg(self.url())
            .args([
                "--transport",
                "http",
                "--header",
                &header,
                "--format",
                "json",
            ])
            .args(args);
        c.output().unwrap()
    }

    /// Rows of `commands` for `actor` and `verb` the door recorded as refused (`denied`).
    fn denied(&self, actor: &str, verb: &str) -> i64 {
        let c = Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        c.query_row(
            "SELECT COUNT(*) FROM commands WHERE actor = ?1 AND verb = ?2
               AND status = 'rejected' AND error_kind = 'denied'",
            [actor, verb],
            |r| r.get(0),
        )
        .unwrap()
    }
}

fn shown(o: &Output) -> String {
    format!(
        "exit {:?}\nstdout:\n{}\nstderr:\n{}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// The `result` of the Inspector's `--format json` output (`{"result": ...}`).
fn result(o: &Output) -> Value {
    let v: Value = serde_json::from_slice(&o.stdout)
        .unwrap_or_else(|e| panic!("the Inspector's output is not JSON ({e}):\n{}", shown(o)));
    v.get("result")
        .cloned()
        .unwrap_or_else(|| panic!("the Inspector's output has no result:\n{}", shown(o)))
}

fn tool_names(o: &Output) -> BTreeSet<String> {
    assert_eq!(o.status.code(), Some(0), "tools/list failed:\n{}", shown(o));
    result(o)["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("tools/list gave no tools array:\n{}", shown(o)))
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

/// A verb `role` may not call as a tool: one with a tool the role lacks, or, for the person,
/// who may use every verb, one that has no tool at all.
fn refused_verb(role: Role) -> Verb {
    let mine = tools_of(role);
    Verb::ALL
        .iter()
        .copied()
        .find(|v| has_tool(*v) && !mine.contains(v))
        .or_else(|| Verb::ALL.iter().copied().find(|v| !has_tool(*v)))
        .unwrap()
}

#[test]
#[ignore = "needs Node and the pinned tools of tests/mcp-official; run by the CI job mcp-official"]
fn the_inspector_lists_each_roles_tools_and_makes_an_allowed_and_a_refused_call() {
    let org = start();
    for role in Role::ALL.iter().copied() {
        let want: BTreeSet<String> = tools_of(role)
            .iter()
            .map(|v| v.as_str().to_string())
            .collect();
        let listed = org.inspector(role, &["--method", "tools/list"]);
        assert_eq!(
            tool_names(&listed),
            want,
            "{} is listed other tools",
            role.as_str()
        );

        assert!(
            want.contains(ALLOWED),
            "{} has no {ALLOWED} tool",
            role.as_str()
        );
        let allowed = org.inspector(role, &["--method", "tools/call", "--tool-name", ALLOWED]);
        assert_eq!(
            allowed.status.code(),
            Some(0),
            "{}'s {ALLOWED} call failed:\n{}",
            role.as_str(),
            shown(&allowed)
        );
        assert_ne!(
            result(&allowed)["isError"],
            Value::Bool(true),
            "{}",
            shown(&allowed)
        );

        let verb = refused_verb(role).as_str();
        let before = org.denied(org.agent(role), verb);
        let refused = org.inspector(
            role,
            &[
                "--method",
                "tools/call",
                "--tool-name",
                verb,
                "--tool-args-json",
                "{}",
            ],
        );
        // The Inspector calls only a tool the server listed: for one the role is not listed it
        // answers tool_not_found itself and exits 5 (measured with inspector 2.19.0), and the
        // call does not reach the door.
        assert_eq!(
            refused.status.code(),
            Some(5),
            "{}'s {verb} call was not refused:\n{}",
            role.as_str(),
            shown(&refused)
        );
        assert!(
            String::from_utf8_lossy(&refused.stderr).contains("\"tool_not_found\""),
            "{}'s {verb} call was refused for another reason:\n{}",
            role.as_str(),
            shown(&refused)
        );
        // The same call sent past the client: the door refuses it and records the refusal.
        let call = format!(
            r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"{verb}","arguments":{{}}}}}}"#
        );
        let r = post(org.addr, Some(org.key(role)), &call);
        assert_eq!(r["result"]["isError"], Value::Bool(true), "{r}");
        assert_eq!(
            org.denied(org.agent(role), verb),
            before + 1,
            "the door recorded no refusal of {}'s {verb} call: {r}",
            role.as_str()
        );
    }
}

#[test]
#[ignore = "needs Node and the pinned tools of tests/mcp-official; run by the CI job mcp-official"]
fn the_inspector_reaches_the_channel_which_lists_no_tools_and_refuses_a_call() {
    let org = start();
    // The channel is started by the Inspector as a command; a script holds its arguments, so
    // that the Inspector's own options cannot take them.
    let dir = common::exe::private_folder("mcp-official-");
    let script = dir.path().join("channel.sh");
    common::exe::write(
        &script,
        format!(
            "#!/bin/sh\nexec '{MAKIBA}' channel --door '{}' --token '{}'\n",
            org.addr,
            org.key(Role::Secretary)
        ),
    );
    let run = |args: &[&str]| {
        Command::new(bin("mcp-inspector"))
            .arg("--cli")
            .arg(&script)
            .args(["--format", "json"])
            .args(args)
            .output()
            .unwrap()
    };
    let listed = run(&["--method", "tools/list"]);
    assert!(tool_names(&listed).is_empty(), "{}", shown(&listed));
    let refused = run(&[
        "--method",
        "tools/call",
        "--tool-name",
        ALLOWED,
        "--tool-args-json",
        "{}",
    ]);
    // The channel lists no tool, so the Inspector refuses the call by itself (tool_not_found).
    assert_eq!(refused.status.code(), Some(5), "{}", shown(&refused));
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("\"tool_not_found\""),
        "{}",
        shown(&refused)
    );
    // The same call sent past the client: the channel answers it with -32601.
    let mut child = Command::new(MAKIBA)
        .args(["channel", "--door", &org.addr.to_string(), "--token"])
        .arg(org.key(Role::Secretary))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let lines = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"inbox","arguments":{}}}"#,
    ];
    let mut stdin = child.stdin.take().unwrap();
    for l in lines {
        writeln!(stdin, "{l}").unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let answers: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let call = answers.iter().find(|a| a["id"] == 2).unwrap();
    assert_eq!(call["error"]["code"], -32601, "{answers:?}");
}

/// A forwarder in front of the door that adds `Authorization: Bearer <key>` to each request.
/// The door answers one request per connection (`Connection: close`), so each connection is
/// one request in and one answer out.
fn forwarder(door: SocketAddr, key: String) -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let key = key.clone();
            std::thread::spawn(move || {
                let _ = forward(s, door, &key);
            });
        }
    });
    addr
}

fn forward(mut client: TcpStream, door: SocketAddr, key: &str) -> std::io::Result<()> {
    client.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        let n = client.read(&mut chunk)?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    let mut body = buf[end + 4..].to_vec();
    let len = head
        .lines()
        .find_map(|l| {
            let (name, value) = l.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0);
    while body.len() < len {
        let n = client.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    let kept: Vec<&str> = head
        .lines()
        .filter(|l| {
            !l.split_once(':').is_some_and(|(n, _)| {
                n.trim().eq_ignore_ascii_case("authorization")
                    || n.trim().eq_ignore_ascii_case("connection")
            })
        })
        .collect();
    let mut up = TcpStream::connect(door)?;
    write!(
        up,
        "{}\r\nAuthorization: Bearer {key}\r\nConnection: close\r\n\r\n",
        kept.join("\r\n")
    )?;
    up.write_all(&body)?;
    let mut answer = Vec::new();
    up.read_to_end(&mut answer)?;
    client.write_all(&answer)?;
    client.flush()
}

/// One JSON-RPC message posted to `addr`'s MCP path, with `key` as Bearer when given; the body
/// of the answer.
fn post(addr: SocketAddr, key: Option<&str>, msg: &str) -> Value {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let auth = key.map_or(String::new(), |k| format!("Authorization: Bearer {k}\r\n"));
    write!(
        s,
        "POST {} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n{auth}Content-Length: {}\r\nConnection: close\r\n\r\n{msg}",
        door::MCP_PATH,
        msg.len()
    )
    .unwrap();
    let mut answer = String::new();
    s.read_to_string(&mut answer).unwrap();
    let body = answer.split_once("\r\n\r\n").unwrap().1;
    serde_json::from_str(body).unwrap_or_else(|e| panic!("not JSON ({e}): {answer}"))
}

/// What the Node checks above take for granted, checked without Node so that every run of the
/// suite holds it: each role has the allowed tool, the allowed call answers without isError, the
/// refused call is refused and recorded by the door, and the forwarder of the Conformance run
/// makes a request without a key reach the door as the secretary.
#[test]
fn the_official_checks_premises_hold_without_node() {
    let org = start();
    let initialize = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#;
    for role in Role::ALL.iter().copied() {
        assert!(
            tools_of(role).iter().any(|v| v.as_str() == ALLOWED),
            "{}",
            role.as_str()
        );
        let call = format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"{ALLOWED}","arguments":{{}}}}}}"#
        );
        let a = post(org.addr, Some(org.key(role)), &call);
        assert_eq!(
            a["result"]["isError"],
            Value::Bool(false),
            "{}: {a}",
            role.as_str()
        );
        let verb = refused_verb(role).as_str();
        let call = format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"{verb}","arguments":{{}}}}}}"#
        );
        let r = post(org.addr, Some(org.key(role)), &call);
        assert_eq!(
            r["result"]["isError"],
            Value::Bool(true),
            "{}: {r}",
            role.as_str()
        );
        assert_eq!(
            org.denied(org.agent(role), verb),
            1,
            "{} {verb}",
            role.as_str()
        );
    }
    let bare = post(org.addr, None, initialize);
    assert_eq!(bare["error"]["code"], -32001, "{bare}");
    let front = forwarder(org.addr, org.key(Role::Secretary).to_string());
    let through = post(front, None, initialize);
    assert_eq!(
        through["result"]["protocolVersion"], "2025-06-18",
        "{through}"
    );
    let listed = post(
        front,
        Some("not a key"),
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/list"}"#,
    );
    let names: BTreeSet<String> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    let want: BTreeSet<String> = tools_of(Role::Secretary)
        .iter()
        .map(|v| v.as_str().to_string())
        .collect();
    assert_eq!(names, want);
}

#[test]
#[ignore = "needs Node and the pinned tools of tests/mcp-official; run by the CI job mcp-official"]
fn the_conformance_suite_passes_at_the_versions_and_scenarios_the_door_claims() {
    let org = start();
    let front = forwarder(org.addr, org.key(Role::Secretary).to_string());
    let url = format!("http://{front}{}", door::MCP_PATH);
    // The suite writes its results under results/ of its working folder.
    let work = tempfile::tempdir().unwrap();
    let mut failed = Vec::new();
    for version in SPEC_VERSIONS {
        for scenario in SCENARIOS {
            let o = Command::new(bin("conformance"))
                .current_dir(work.path())
                .args(["server", "--url", &url, "--scenario", scenario])
                .args(["--spec-version", version])
                .output()
                .unwrap();
            // A scenario that does not apply to the version is skipped with exit 0, so a pass
            // needs the suite's own count of checks run: "Passed: n/n, 0 failed" with n > 0.
            let out = String::from_utf8_lossy(&o.stdout);
            let ran = out.lines().any(|l| {
                l.trim()
                    .strip_prefix("Passed: ")
                    .and_then(|r| r.split_once(", 0 failed"))
                    .and_then(|(n, _)| n.split_once('/'))
                    .is_some_and(|(a, b)| a == b && a.parse::<u32>().is_ok_and(|n| n > 0))
            });
            if !o.status.success() || !ran {
                failed.push(format!("{scenario} at {version}:\n{}", shown(&o)));
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n\n"));
}
