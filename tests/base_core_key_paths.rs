//! Issue 1229: `makiba up` starts the base's core with `XDG_CONFIG_HOME` set to makiba's own
//! folder `${XDG_CONFIG_HOME:-~/.config}/makiba/base`, and every program of the core (its
//! terminals, herdr-app's exec on the machine `makiba`) inherits it. The person's command run
//! there must still find the person's keys: the core is also given `MAKIBA_PERSON_KEY`,
//! `MAKIBA_APPROVAL_KEY`, `MAKIBA_OPERATOR_KEY` and `MAKIBA_GATE_KEY`, absolute, as `makiba up`
//! resolves them.
//!
//! `hc` is a stand-in that records the environment `server start` is given; the built `makiba`
//! then runs in that environment against a door served over the test transport (a sandbox
//! refuses Unix sockets). One test: it changes the process's environment and folder in turn.

mod common;

use makiba::transport;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// A hang watchdog for the door's request, never the condition waited for.
const WATCHDOG: Duration = Duration::from_secs(60);

const KEY_VARS: [&str; 4] = [
    "MAKIBA_PERSON_KEY",
    "MAKIBA_APPROVAL_KEY",
    "MAKIBA_OPERATOR_KEY",
    "MAKIBA_GATE_KEY",
];

/// The environment the stand-in `hc` recorded at its `server start` (`env -0`).
fn recorded(rec: &Path) -> BTreeMap<String, String> {
    let bytes = fs::read(rec).unwrap_or_else(|e| panic!("{}: {e}", rec.display()));
    bytes
        .split(|b| *b == 0)
        .filter(|e| !e.is_empty())
        .filter_map(|e| {
            let e = String::from_utf8_lossy(e);
            e.split_once('=')
                .map(|(k, v)| (k.to_string(), v.to_string()))
        })
        .collect()
}

/// Run `hc server start` through the real base's start, and read what it was given.
fn start_core(session: &str, rec: &Path) -> BTreeMap<String, String> {
    let _ = fs::remove_file(rec);
    makiba::base::connect_session_for_start(session, Duration::from_secs(5))
        .start()
        .expect("the base's start runs the stand-in hc");
    recorded(rec)
}

/// The built `makiba` with exactly the core's environment, the door at `door`, the actor `actor`
/// and the working folder `cwd`.
fn makiba_in(
    env: &BTreeMap<String, String>,
    door: &Path,
    actor: &str,
    cwd: &Path,
    args: &[&str],
) -> Output {
    Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(args)
        .env_clear()
        .envs(env.iter().filter(|(k, _)| {
            !matches!(
                k.as_str(),
                "MAKIBA_ACTOR" | "MAKIBA_DOOR" | "MAKIBA_TEST_TRANSPORT"
            )
        }))
        .env("MAKIBA_ACTOR", actor)
        .env("MAKIBA_DOOR", door)
        .env(transport::ENV, "tcp")
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn set(var: &str, value: impl AsRef<std::ffi::OsStr>) {
    // SAFETY: this test binary holds one test, and no other thread reads the environment while
    // it is changed (the door's thread reads none).
    unsafe { std::env::set_var(var, value) };
}

fn unset(var: &str) {
    // SAFETY: as in `set`.
    unsafe { std::env::remove_var(var) };
}

fn private_file(path: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

/// The request line `makiba send` wrote to the door, within the watchdog.
fn request(rx: &mpsc::Receiver<String>, out: &Output) -> Value {
    let line = rx.recv_timeout(WATCHDOG).unwrap_or_else(|_| {
        panic!(
            "no request reached the door; makiba said {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    serde_json::from_str(&line).unwrap()
}

fn same_file(a: &str, b: &Path) -> bool {
    Path::new(a).is_absolute() && fs::canonicalize(a).ok() == fs::canonicalize(b).ok()
}

#[test]
fn the_person_command_in_the_cores_environment_finds_the_persons_keys() {
    let t = common::exe::private_folder("core-key-paths");
    let t = t.path();
    let home = t.join("home");
    let cfg = t.join("cfg");
    fs::create_dir_all(&home).unwrap();
    let rec = t.join("hc.env");
    common::exe::write(
        &t.join("hc"),
        format!(
            "#!/bin/sh\n[ \"$1 $2\" = 'server start' ] || exit 0\nenv -0 > '{}'\n",
            rec.display()
        ),
    );
    set("HOME", &home);
    set("XDG_CONFIG_HOME", &cfg);
    set("HC_BIN", t.join("hc"));
    for v in KEY_VARS {
        unset(v);
    }
    let session = format!("makiba-test-{}", std::process::id());

    // The door: each request line goes to the test; the answer is a refusal of no consequence.
    transport::allow_test_endpoints();
    let door = t.join("door.sock");
    let listener = transport::listen(&door).unwrap();
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        listener.serve(move |s| {
            let mut reader = BufReader::new(s);
            let mut line = String::new();
            if reader.read_line(&mut line).is_ok() {
                let _ = tx.send(line);
                let _ = writeln!(
                    reader.get_mut(),
                    r#"{{"v":1,"ok":false,"error":{{"kind":"denied","message":"test door"}}}}"#
                );
            }
        })
    });

    // Case 1: the keys at their default places beside the person's XDG_CONFIG_HOME.
    let person_key = "person-key-of-the-test-0123456789";
    private_file(&cfg.join("makiba/person.key"), person_key);
    let env = start_core(&session, &rec);
    let base_config = cfg.join("makiba/base");
    assert_eq!(
        env.get("XDG_CONFIG_HOME").map(String::as_str),
        Some(base_config.to_str().unwrap()),
        "the core runs with the base's configuration folder (the condition of Issue 1229)"
    );
    for (var, file) in [
        ("MAKIBA_PERSON_KEY", "person.key"),
        ("MAKIBA_APPROVAL_KEY", "approval.key"),
        ("MAKIBA_OPERATOR_KEY", "operator.key"),
        ("MAKIBA_GATE_KEY", "gate.key"),
    ] {
        let want = cfg.join("makiba").join(file);
        assert_eq!(
            env.get(var).map(String::as_str),
            Some(want.to_str().unwrap()),
            "{var} given to the core"
        );
    }

    let out = makiba_in(
        &env,
        &door,
        "person",
        &home,
        &["send", "secretary", "hello"],
    );
    let req = request(&rx, &out);
    assert_eq!(
        req.get("key").and_then(Value::as_str),
        Some(person_key),
        "a send in the core's environment carries the person key: {req}"
    );

    let out = makiba_in(&env, &door, "person", &home, &["approval-key"]);
    let said = String::from_utf8_lossy(&out.stderr);
    let approval = cfg.join("makiba/approval.key");
    assert!(
        !out.status.success()
            && said.contains(&format!("no approval key at {}", approval.display())),
        "approval-key looks at the person's approval key: {said}"
    );

    let out = makiba_in(
        &env,
        &door,
        "operator",
        &home,
        &["send", "secretary", "hello"],
    );
    let said = String::from_utf8_lossy(&out.stderr);
    let operator = cfg.join("makiba/operator.key");
    assert!(
        !out.status.success()
            && said.contains(&format!("no operator key at {}", operator.display())),
        "the operator's send looks at the person's operator key: {said}"
    );

    // Case 2: a relative person key and the other three moved on their own. The core gets the
    // person key made absolute from `up`'s folder, the others as they are; a send from another
    // folder still carries the key.
    std::env::set_current_dir(t).unwrap();
    let moved = "person-key-moved-9876543210";
    private_file(&t.join("keys/person.key"), moved);
    set("MAKIBA_PERSON_KEY", "keys/person.key");
    let other: Vec<(&str, PathBuf)> = vec![
        ("MAKIBA_APPROVAL_KEY", t.join("other/a.key")),
        ("MAKIBA_OPERATOR_KEY", t.join("other/o.key")),
        ("MAKIBA_GATE_KEY", t.join("other/g.key")),
    ];
    for (var, path) in &other {
        set(var, path);
    }
    let env = start_core(&session, &rec);
    let given = env.get("MAKIBA_PERSON_KEY").cloned().unwrap_or_default();
    assert!(
        same_file(&given, &t.join("keys/person.key")),
        "MAKIBA_PERSON_KEY given to the core is the relative key made absolute: {given:?}"
    );
    for (var, path) in &other {
        assert_eq!(
            env.get(*var).map(String::as_str),
            Some(path.to_str().unwrap()),
            "{var} given to the core as the person set it"
        );
    }
    let out = makiba_in(
        &env,
        &door,
        "person",
        &home,
        &["send", "secretary", "hello"],
    );
    let req = request(&rx, &out);
    assert_eq!(
        req.get("key").and_then(Value::as_str),
        Some(moved),
        "a send from another folder carries the moved person key: {req}"
    );
}
