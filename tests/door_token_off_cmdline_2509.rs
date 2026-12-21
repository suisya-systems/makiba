//! Issue 2509: a door token never appears on a process's command line. The `claude_code` agent
//! is given its MCP configuration as a file only its owner reads, and its channel server takes
//! the token from the environment that configuration sets, so neither `claude` nor
//! `makiba channel` carries the token as an argument; every agent's settings deny the folder of
//! those files.

use makiba::agents::claude_code::ClaudeCode;
use makiba::agents::{Agent, AgentLaunch, DoorAccess, Role};
use serde_json::{Value, json};
#[cfg(target_os = "linux")]
use std::io::{BufRead, BufReader, Read, Write};
#[cfg(target_os = "linux")]
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

const TOKEN: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";

fn launch<'a>(role: Role, settings: &'a Path, door: &'a DoorAccess) -> AgentLaunch<'a> {
    AgentLaunch {
        role,
        brief: Some("do the task"),
        rules_file: Path::new("/r/rules.md"),
        settings_file: settings,
        model: None,
        resume: None,
        door,
    }
}

fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[test]
fn no_argument_of_any_role_holds_the_token() {
    let door = DoorAccess {
        address: "127.0.0.1:47317".into(),
        token: TOKEN.into(),
    };
    let settings = Path::new("/x/state/settings/t1.json");
    let agent = ClaudeCode::new(Path::new("claude"), Path::new("/bin/makiba"), true);
    for role in [Role::Worker, Role::Curator, Role::Secretary] {
        let l = launch(role, settings, &door);
        for argv in [agent.argv(&l), agent.argv_with_session(&l, Some("s-1"))] {
            assert!(
                !argv.iter().any(|a| a.contains(TOKEN)),
                "{role:?}: a token in {argv:?}"
            );
            let i = argv.iter().position(|a| a == "--mcp-config").unwrap();
            assert_eq!(
                Path::new(&argv[i + 1]),
                makiba::agents::door_config_path(settings),
                "{role:?}"
            );
        }
    }
    assert_eq!(
        makiba::agents::door_config_path(settings),
        PathBuf::from("/x/state/doors/t1.mcp.json")
    );
}

#[test]
fn the_door_file_is_its_owners_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let doors = tmp.path().join("doors");
    std::fs::create_dir(&doors).unwrap();
    // not an executable: a folder left open to others, which the write must close
    std::fs::set_permissions(&doors, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = doors.join("t1.mcp.json");
    std::fs::write(&path, "old").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

    makiba::agents::write_door_config(&path, "{\"new\":1}").unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"new\":1}");
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(&doors), 0o700);
    // Nothing but the file is left in the folder.
    let names: Vec<_> = std::fs::read_dir(&doors)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from("t1.mcp.json")]);

    // A folder not there yet is made 0700.
    let fresh = tmp.path().join("state").join("doors").join("w.mcp.json");
    makiba::agents::write_door_config(&fresh, "x").unwrap();
    assert_eq!(mode(&fresh), 0o600);
    assert_eq!(mode(fresh.parent().unwrap()), 0o700);
}

#[test]
fn a_launch_denies_every_role_the_doors_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let settings = tmp.path().join("t1.json");
    std::fs::write(
        &settings,
        json!({"permissions": {"deny": ["Read(~/.ssh/**)"]},
               "sandbox": {"filesystem": {"denyRead": ["/mnt"]}}})
        .to_string(),
    )
    .unwrap();
    let doors = Path::new("/x/state/doors");
    makiba::agents::deny_door_files(&settings, doors).unwrap();
    makiba::agents::deny_door_files(&settings, doors).unwrap();
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(
        v["permissions"]["deny"],
        json!([
            "Read(~/.ssh/**)",
            "Read(//x/state/doors/**)",
            "Edit(//x/state/doors/**)"
        ])
    );
    let fs = &v["sandbox"]["filesystem"];
    assert_eq!(fs["denyRead"], json!(["/mnt", "/x/state/doors"]));
    assert_eq!(fs["denyWrite"], json!(["/x/state/doors"]));
}

/// The command line of process `pid`, its arguments joined by spaces.
#[cfg(target_os = "linux")]
fn cmdline(pid: u32) -> String {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .unwrap()
        .split(|b| *b == 0)
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(target_os = "linux")]
#[test]
fn a_channel_server_started_as_makibad_starts_it_has_no_token_on_its_command_line() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let door = DoorAccess {
        address: addr.clone(),
        token: TOKEN.into(),
    };
    let tmp = tempfile::tempdir().unwrap();
    let settings = tmp.path().join("settings").join("t1.json");
    let agent = ClaudeCode::new(
        Path::new("claude"),
        Path::new(env!("CARGO_BIN_EXE_makiba")),
        false,
    );
    // What makibad writes before the launch, and what Claude Code reads from the path it is given.
    let l = launch(Role::Worker, &settings, &door);
    let path = makiba::agents::door_config_path(&settings);
    makiba::agents::write_door_config(&path, &agent.mcp_config(&l)).unwrap();
    let config: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        config["mcpServers"]["makiba"]["headers"]["Authorization"],
        format!("Bearer {TOKEN}")
    );
    let entry = &config["mcpServers"]["makiba-channel"];

    // The channel server, started as Claude Code starts a stdio server: its command, its
    // arguments and its environment from the configuration.
    let mut cmd = Command::new(entry["command"].as_str().unwrap());
    cmd.args(
        entry["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap()),
    );
    for (k, v) in entry["env"].as_object().into_iter().flatten() {
        cmd.env(k, v.as_str().unwrap());
    }
    let mut child = cmd
        .env_remove("RUST_BACKTRACE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    struct Killed(std::process::Child);
    impl Drop for Killed {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let pid = child.id();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let _child = Killed(child);
    assert!(!cmdline(pid).contains(TOKEN), "{}", cmdline(pid));

    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2025-06-18"}})
    )
    .unwrap();
    let mut first = String::new();
    BufReader::new(stdout).read_line(&mut first).unwrap();
    assert!(first.contains("claude/channel"), "{first}");
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
    )
    .unwrap();

    // The channel server asks the door with the token it was given.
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
    // Still running, still no token among its arguments.
    assert!(!cmdline(pid).contains(TOKEN), "{}", cmdline(pid));
    let _ = conn.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
}
