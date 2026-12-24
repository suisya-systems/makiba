//! Issue 2775: on macOS the shell commands of a worker and of the curator can use no local port, and
//! a worker is told so by its rules.
//!
//! - The launch step writes the sandbox's setting for local ports as an explicit `false`, whatever
//!   the prepared file said, so that a launch an older makibad prepared is held too. The secretary
//!   keeps the person's own settings, and elsewhere than on macOS nothing changes.
//! - The step writes the worker's rules again, so that such a launch reads what they say now.
//! - The rules say what to do with a declared test that needs a port.
//!
//! macOS is handed in as in tests/agent_shell_2724.rs, so every test runs on Linux. No test opens a
//! port or runs `claude`: that the sandbox obeys the setting is not shown here.

mod common;

use makiba::agents::agent_shell::{AgentShell, NAME, PREFIX};
use makiba::agents::{Role as AgentRole, SandboxTrial, rules_for, rules_path};
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::daemon::launch::{Launch, add_launch};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

const LINUX: &str = include_str!("../roles/worker/rules.md");
const KEY: &str = "allowLocalBinding";

/// A program that succeeds whatever it is given: a sandbox starts here.
#[cfg(target_os = "macos")]
const TRUE: &str = "/usr/bin/true";
#[cfg(not(target_os = "macos"))]
const TRUE: &str = "/bin/true";

/// This process's home and share folder, set once. The guard keeps the tests that launch apart:
/// the rules file in the share folder is one for all of them.
fn process() -> MutexGuard<'static, ()> {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    static ONE: Mutex<()> = Mutex::new(());
    let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        // SAFETY: every test that launches calls this first, under the lock, before a thread.
        unsafe {
            std::env::set_var("HOME", root.join("home"));
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
            std::env::set_var("MAKIBA_PERSON_KEY", root.join("config/person.key"));
            std::env::remove_var("CLAUDE_CONFIG_DIR");
            std::env::remove_var(PREFIX);
        }
        root
    });
    one
}

/// What one pass of the launch step made of a launch.
struct Launched {
    terminals: usize,
    /// The launch's stage and why it failed.
    reason: String,
    /// The settings file, its own folder written as `<root>`.
    settings: Value,
}

/// Launch `role` from the prepared settings `prepared`, on macOS or elsewhere.
fn launch(role: Role, prepared: &Value, macos: bool) -> Launched {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    for d in ["state/settings", "share", "bin", "managed", "work"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let own = root.join("bin/makiba");
    common::exe::write(&own, "#!/bin/sh\nexit 0\n");
    let w = StateWriter::open(&root.join("state/state.db")).unwrap();
    let work = root.join("work");
    let (spawn, name) = match role {
        Role::Worker => {
            w.upsert_run(&RunUpsert {
                task_id: "t1",
                project_slug: "p",
                status: Some("queued"),
                ..Default::default()
            })
            .unwrap();
            w.conn()
                .execute(
                    "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree)
                     VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 's-t1', 'claude_code',
                             'b', ?1)",
                    [&*work.to_string_lossy()],
                )
                .unwrap();
            ("s-t1".to_string(), "t1".to_string())
        }
        _ => {
            let spawn = add_launch(&w, role, &work, "b", None, "claude_code").unwrap();
            let role = if role == Role::Secretary {
                "secretary"
            } else {
                "curator"
            };
            let name = format!("{role}-{spawn}");
            (spawn, name)
        }
    };
    w.conn()
        .execute(
            "UPDATE run_launch SET stage = 'settings_ready' WHERE spawn_id = ?1",
            [&spawn],
        )
        .unwrap();
    let file = root.join("state/settings").join(format!("{name}.json"));
    std::fs::write(&file, prepared.to_string()).unwrap();

    let shell = AgentShell::of(
        root.join("share").join(NAME),
        Some(own),
        root.join("managed"),
    );
    let base = Stub::new();
    Launch::new(&root.join("state"), "127.0.0.1:1".into())
        .with_agent_shell(macos.then_some(shell))
        .with_sandbox(SandboxTrial::of(Path::new(TRUE)))
        .pass(&w, &base)
        .unwrap();
    let text = std::fs::read_to_string(&file)
        .unwrap()
        .replace(&*root.to_string_lossy(), "<root>")
        .replace(&spawn, "<spawn>");
    Launched {
        terminals: base.list().unwrap().len(),
        reason: w
            .conn()
            .query_row(
                "SELECT stage || ': ' || COALESCE(failed_reason, '') FROM run_launch
                 WHERE spawn_id = ?1",
                [&spawn],
                |r| r.get(0),
            )
            .unwrap(),
        settings: serde_json::from_str(&text).unwrap(),
    }
}

/// The key's value in `settings`, and `settings` without it and without the shell's own entry. A
/// `network` the key was alone in goes with it.
fn apart(mut settings: Value) -> (Option<Value>, Value) {
    settings["env"].as_object_mut().unwrap().remove(PREFIX);
    let sandbox = settings["sandbox"].as_object_mut().unwrap();
    let mut value = None;
    if let Some(network) = sandbox.get_mut("network").and_then(Value::as_object_mut) {
        value = network.remove(KEY);
        if network.is_empty() {
            sandbox.remove("network");
        }
    }
    (value, settings)
}

#[test]
fn on_macos_a_worker_and_the_curator_start_with_no_local_port_and_nothing_else_differs() {
    let _one = process();
    // As an older makibad left them: no sandbox entry; one that lists hosts; one that opens the
    // ports.
    let none = json!({"env": {"KEPT": "yes"}});
    let hosts = json!({"env": {"KEPT": "yes"}, "sandbox": {"enabled": true,
        "network": {"strictAllowlist": true, "allowedDomains": ["example.com"]}}});
    let mut open = hosts.clone();
    open["sandbox"]["network"][KEY] = json!(true);
    for role in [Role::Worker, Role::Curator, Role::Secretary] {
        for prepared in [&none, &hosts, &open] {
            let was = prepared["sandbox"]["network"].get(KEY).cloned();
            let (mac, other) = (launch(role, prepared, true), launch(role, prepared, false));
            for l in [&mac, &other] {
                assert_eq!(l.terminals, 1, "{role:?} {prepared}: {}", l.reason);
            }
            let ((mac, mac_rest), (other, other_rest)) =
                (apart(mac.settings), apart(other.settings));
            let want = if role == Role::Secretary {
                was.clone()
            } else {
                Some(json!(false))
            };
            assert_eq!(mac, want, "{role:?} on macOS, from {prepared}");
            assert_eq!(other, was, "{role:?} elsewhere, from {prepared}");
            assert_eq!(mac_rest, other_rest, "{role:?}, from {prepared}");
            assert_eq!(mac_rest["env"]["KEPT"], "yes");
        }
    }
}

#[test]
fn settings_that_cannot_say_it_start_no_terminal() {
    let _one = process();
    let odd = json!({"env": {}, "sandbox": {"network": "a text"}});
    for role in [Role::Worker, Role::Curator] {
        let l = launch(role, &odd, true);
        assert_eq!(l.terminals, 0, "{role:?}");
        assert!(l.reason.starts_with("failed: "), "{}", l.reason);
        for said in ["local ports", ".json", "network is not an object"] {
            assert!(l.reason.contains(said), "no {said:?}: {}", l.reason);
        }
    }
    // The secretary's is the person's own matter, and elsewhere the step is not taken.
    assert_eq!(launch(Role::Secretary, &odd, true).terminals, 1);
    assert_eq!(launch(Role::Worker, &odd, false).terminals, 1);
}

#[test]
fn a_worker_an_older_makibad_prepared_reads_the_rules_as_they_are_now() {
    let _one = process();
    let file = rules_path(AgentRole::Worker);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let prepared = json!({"env": {}});

    std::fs::write(&file, "the old rules\n").unwrap();
    let l = launch(Role::Worker, &prepared, false);
    assert_eq!(l.terminals, 1, "{}", l.reason);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "the old rules\n");

    let l = launch(Role::Worker, &prepared, true);
    assert_eq!(l.terminals, 1, "{}", l.reason);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        rules_for(AgentRole::Worker, true).unwrap()
    );
}

#[test]
fn the_rules_on_macos_say_what_to_do_with_a_test_that_needs_a_port() {
    let mac = rules_for(AgentRole::Worker, true).unwrap();
    let line = mac
        .lines()
        .find(|l| l.starts_with("- On macOS: "))
        .expect("no line for macOS");
    for said in [
        // What does not work, so that it is not tried.
        "Use no local port and no Unix socket in a command, and do not try whether one works",
        "neither listen on 127.0.0.1 or any other address nor connect to another program there",
        // The test is written all the same.
        "never one that skips itself or takes another branch because of the sandbox",
        "Run its cases that need none",
        // What is said of the cases not run, and what takes the place of the two runs.
        "says that you saw it neither fail nor pass, and why",
        "takes the place of the two runs of **Test first**, step 1",
        "ask the secretary for what CI's log says of those cases at the test commit",
        "Go on only when they failed at the test's own assertion",
        "Your done report names them again as not run here",
        // When to stop.
        "before the test commit where no CI judges it",
        "when a push is refused for a case that only wants a port",
    ] {
        assert!(line.contains(said), "the rules lack {said:?}: {line}");
    }

    assert_eq!(rules_for(AgentRole::Worker, false).unwrap(), LINUX);
    assert!(!LINUX.contains("local port"));
    for role in [AgentRole::Secretary, AgentRole::Curator] {
        assert_eq!(rules_for(role, true), rules_for(role, false));
    }
}
