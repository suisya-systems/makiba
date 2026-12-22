//! Issue 2604: a door token is in no environment and no argument of a session's processes. macOS
//! shows both of any process to the user's other processes. The channel server is given the path of
//! the launch's door file and reads the token there; a session launched earlier, whose program
//! starts the server again in one of the two older ways, still gets its messages.
//!
//! The server is started from the configuration the agent module writes, as Claude Code starts a
//! stdio server, and what the system shows of it is read as makibad reads it (`base::process`), on
//! Linux and on macOS.

use makiba::agents::claude_code::ClaudeCode;
use makiba::agents::{Agent, AgentLaunch, DoorAccess, Role};
use makiba::base::process;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const TOKEN: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";
const VARIABLE: &str = "MAKIBA_DOOR_TOKEN";
/// A variable the server is started with, which must be seen, or the reading shows nothing.
const SEEN: &str = "MAKIBA_TEST_SEEN";

/// The configuration of a launch of `role`, as makibad writes it to the launch's door file.
fn config(role: Role, settings: &Path, address: &str) -> String {
    let agent = ClaudeCode::new(
        Path::new("claude"),
        Path::new(env!("CARGO_BIN_EXE_makiba")),
        false,
    );
    agent.mcp_config(&AgentLaunch {
        role,
        brief: None,
        rules_file: Path::new("/r/rules.md"),
        settings_file: settings,
        model: None,
        resume: None,
        door: &DoorAccess {
            address: address.into(),
            token: TOKEN.into(),
        },
    })
}

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn makiba(args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_makiba"));
    cmd.args(args).env_remove(VARIABLE);
    cmd
}

/// Start `cmd` as a session's channel server; it must ask the door behind `listener` with `TOKEN`.
fn asks_with_the_token(mut cmd: Command, listener: &TcpListener) -> Server {
    let mut server = Server(
        cmd.env(SEEN, "seen")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let stdin = server.0.stdin.as_mut().unwrap();
    for message in [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2025-06-18"}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    ] {
        writeln!(stdin, "{message}").unwrap();
    }
    let mut first = String::new();
    BufReader::new(server.0.stdout.as_mut().unwrap())
        .read_line(&mut first)
        .unwrap();
    assert!(first.contains("claude/channel"), "{first}");

    listener.set_nonblocking(true).unwrap();
    let until = Instant::now() + Duration::from_secs(20);
    let mut conn = loop {
        match listener.accept() {
            Ok((c, _)) => break c,
            Err(_) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => panic!("the channel server never asked the door: {e}"),
        }
    };
    conn.set_nonblocking(false).unwrap();
    conn.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") && conn.read(&mut byte).unwrap() == 1 {
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    assert!(
        head.lines()
            .any(|l| l == format!("Authorization: Bearer {TOKEN}")),
        "{head}"
    );
    server
}

fn door() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    (listener, address)
}

#[test]
fn the_configuration_starts_no_role_s_channel_server_with_the_token() {
    for role in [Role::Worker, Role::Curator, Role::Secretary] {
        let text = config(role, Path::new("/x/state/settings/t1.json"), "127.0.0.1:1");
        let v: Value = serde_json::from_str(&text).unwrap();
        let entry = &v["mcpServers"]["makiba-channel"];
        assert_eq!(entry["args"][0], "channel", "{role:?}: {entry}");
        assert!(!entry.to_string().contains(TOKEN), "{role:?}: {entry}");
    }
}

#[test]
fn a_running_channel_server_shows_the_token_nowhere_and_asks_with_it() {
    let (listener, address) = door();
    let tmp = tempfile::tempdir().unwrap();
    let settings = tmp.path().join("settings").join("t1.json");
    let file = makiba::agents::door_config_path(&settings);
    makiba::agents::write_door_config(&file, &config(Role::Worker, &settings, &address)).unwrap();
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let entry = &v["mcpServers"]["makiba-channel"];

    let args = entry["args"].as_array().unwrap();
    let mut cmd = makiba(&args.iter().map(|a| a.as_str().unwrap()).collect::<Vec<_>>());
    for (k, v) in entry["env"].as_object().into_iter().flatten() {
        cmd.env(k, v.as_str().unwrap());
    }
    let server = asks_with_the_token(cmd, &listener);

    let holds = |bytes: &[u8]| String::from_utf8_lossy(bytes).contains(TOKEN);
    let pid = server.0.id();
    let cmdline = process::cmdline(pid).unwrap();
    assert!(String::from_utf8_lossy(&cmdline).contains("channel"));
    assert!(!holds(&cmdline), "an argument holds the token");
    let environment: Vec<_> = process::environment(pid).unwrap().into_iter().collect();
    assert!(
        environment.iter().any(|(k, _)| k == SEEN.as_bytes()),
        "the reading shows nothing of the environment"
    );
    assert!(
        !environment.iter().any(|(k, v)| holds(k) || holds(v)),
        "a variable holds the token"
    );
}

/// The program of a session launched before the change holds the older configuration in memory, and
/// may start the server again from it.
#[test]
fn a_server_started_in_an_older_way_still_asks_with_its_token() {
    let (listener, address) = door();
    let mut by_variable = makiba(&["channel", "--door", &address]);
    by_variable.env(VARIABLE, TOKEN);
    drop(asks_with_the_token(by_variable, &listener));
    let (listener, address) = door();
    let by_argument = makiba(&["channel", "--door", &address, "--token", TOKEN]);
    drop(asks_with_the_token(by_argument, &listener));
}

/// The door file named is the only place then: nothing else is taken in its stead, and what the
/// file holds is not said.
#[test]
fn a_door_file_without_a_token_ends_the_server() {
    let tmp = tempfile::tempdir().unwrap();
    let other = tmp.path().join("other.mcp.json");
    std::fs::write(&other, r#"{"mcpServers": {"private-name": {}}}"#).unwrap();
    for file in [tmp.path().join("gone.mcp.json"), other] {
        let file = file.to_str().unwrap();
        let out = makiba(&["channel", "--door", "127.0.0.1:1", "--door-file", file])
            .env(VARIABLE, TOKEN)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(out.status.code(), Some(2), "{said}");
        assert!(said.contains(file), "{said}");
        assert!(!said.contains("private-name"), "{said}");
        assert!(!said.contains(TOKEN), "{said}");
    }
}
