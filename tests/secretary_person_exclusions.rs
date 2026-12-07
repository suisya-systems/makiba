//! Issue 1461: a command that the person's own `sandbox.excludedCommands` takes out of the sandbox
//! is asked about before the secretary runs it. The secretary keeps the person's settings (M6-2),
//! so the settings it is launched with hold one ask rule, `Bash(<entry>)`, for each entry; a
//! worker does not load the person's settings, and its own hold none.
//!
//! The daemon runs in this process on a stand-in base that keeps every launch spec, with the `fake`
//! agent and decoy settings in a scratch configuration folder. This pins the written settings; that
//! Claude Code prompts on them is the probe's to show.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, EventStream, LaunchSpec, Terminal, TerminalRef,
};
use makiba::daemon::launch::add_launch;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The stand-in, keeping every launch spec.
#[derive(Default)]
struct Recording {
    stub: Stub,
    launched: Mutex<Vec<LaunchSpec>>,
}

#[derive(Clone)]
struct Shared(Arc<Recording>);

impl Base for Shared {
    fn name(&self) -> &'static str {
        self.0.stub.name()
    }
    fn hello(&self) -> Result<BaseInfo, BaseError> {
        self.0.stub.hello()
    }
    fn launch(&self, spec: &LaunchSpec) -> Result<TerminalRef, BaseError> {
        self.0.launched.lock().unwrap().push(spec.clone());
        self.0.stub.launch(spec)
    }
    fn list(&self) -> Result<Vec<Terminal>, BaseError> {
        self.0.stub.list()
    }
    fn get(&self, t: &TerminalRef) -> Result<Terminal, BaseError> {
        self.0.stub.get(t)
    }
    fn read(&self, t: &TerminalRef, lines: usize) -> Result<Vec<String>, BaseError> {
        self.0.stub.read(t, lines)
    }
    fn keys(&self, t: &TerminalRef, keys: &[&str]) -> Result<(), BaseError> {
        self.0.stub.keys(t, keys)
    }
    fn send(&self, t: &TerminalRef, text: &str, only_if_idle: bool) -> Result<(), BaseError> {
        self.0.stub.send(t, text, only_if_idle)
    }
    fn end(&self, t: &TerminalRef) -> Result<(), BaseError> {
        self.0.stub.end(t)
    }
    fn events(&self) -> Result<EventStream, BaseError> {
        self.0.stub.events()
    }
    fn start(&self) -> Result<(), BaseError> {
        self.0.stub.start()
    }
    fn worker_denies(&self) -> BaseDenies {
        self.0.stub.worker_denies()
    }
}

/// A hang watchdog, never the condition waited for.
const WAIT: Duration = Duration::from_secs(30);

/// A scratch root with the folders of one organization.
fn scratch() -> PathBuf {
    let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    for f in [
        "state/settings",
        "tmp",
        "secretary",
        "claude",
        "home/.claude",
        "knowledge",
    ] {
        std::fs::create_dir_all(root.join(f)).unwrap();
    }
    root
}

/// What one secretary launch was given.
struct Launched {
    settings: Value,
    /// The settings of the worker launched beside it.
    worker: String,
}

/// `makibad`, with `<root>/claude` as its own `CLAUDE_CONFIG_DIR`, holding the person's settings
/// `person`, and `<root>/home` as its `HOME`, launches a secretary and a worker. With `prepared`, the
/// secretary's launch already stands at `settings_ready` with that settings text, as a `makibad`
/// that stopped there left it.
fn launch(person: &Value, prepared: Option<&Value>) -> Launched {
    let root = scratch();
    std::fs::write(root.join("claude/settings.json"), person.to_string()).unwrap();
    let state = root.join("state");
    let _knowledge = makibad::use_knowledge(&root.join("knowledge"));
    // SAFETY: the only test of this binary, and no daemon of it runs while the environment changes.
    unsafe {
        std::env::set_var("MAKIBA_DOOR", "none");
        std::env::set_var(
            "MAKIBA_FAKE_AGENT",
            json!(["true", root.join("record")]).to_string(),
        );
        std::env::set_var("MAKIBA_VERIFY_TIMEOUT_MS", "600000");
        std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        std::env::set_var("MAKIBA_PERSON_KEY", root.join("person.key"));
        std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
        std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        std::env::set_var("TMPDIR", root.join("tmp"));
        std::env::set_var("HOME", root.join("home"));
        std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude"));
    }
    let spawn = {
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        w.ensure_project("p", None, None).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            status: Some("queued"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree)
                 VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 'spawn-t1', 'document',
                         'fake', 'the brief', ?1)",
                [root.join("docs/t1").to_string_lossy()],
            )
            .unwrap();
        let spawn = add_launch(
            &w,
            Role::Secretary,
            &root.join("secretary"),
            "the brief",
            None,
            "fake",
        )
        .unwrap();
        if let Some(p) = prepared {
            let file = state.join(format!("settings/secretary-{spawn}.json"));
            std::fs::write(file, p.to_string()).unwrap();
            w.conn()
                .execute(
                    "UPDATE run_launch SET stage = 'settings_ready' WHERE spawn_id = ?1",
                    [&spawn],
                )
                .unwrap();
        }
        spawn
    };
    let base = Shared(Arc::new(Recording::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let daemon = {
        let (dir, base, stop) = (state.clone(), base.clone(), Arc::clone(&stop));
        std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(base.clone()), stop))
    };
    let until = Instant::now() + WAIT;
    let of = |spawn: &str| {
        let all = base.0.launched.lock().unwrap();
        all.iter()
            .any(|s| s.tags.get("makiba.spawn").map(String::as_str) == Some(spawn))
    };
    let both = loop {
        if of(&spawn) && of("spawn-t1") {
            break true;
        }
        if Instant::now() > until {
            break false;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    stop.store(true, Ordering::SeqCst);
    let _ = daemon.join();
    assert!(both, "the secretary and the worker were not launched");
    let read = |name: String| std::fs::read_to_string(state.join("settings").join(name)).unwrap();
    Launched {
        settings: serde_json::from_str(&read(format!("secretary-{spawn}.json"))).unwrap(),
        worker: read("t1.json".to_string()),
    }
}

/// The rules of the list `name` of `settings`, none when there is no such list.
fn rules(settings: &Value, name: &str) -> Vec<String> {
    let list = settings["permissions"][name].as_array();
    let text = |v: &Value| v.as_str().unwrap().to_string();
    list.into_iter().flatten().map(text).collect()
}

// One test: each launch changes this process's environment.
#[test]
fn the_secretary_is_asked_about_each_command_the_person_excludes() {
    let person = json!({"sandbox": {"excludedCommands": [
        "*",
        "decoy-wide *",
        "decoy-prefix:*",
        "decoy-exact --now",
        "decoy-wide *",
        "",
        "  ",
        7,
        r"decoy-marks (a\b) *",
    ]}});
    let want = [
        "Bash(*)",
        "Bash(decoy-wide *)",
        "Bash(decoy-prefix:*)",
        "Bash(decoy-exact --now)",
        // A rule Claude Code cannot read is skipped, so these three marks are escaped.
        r"Bash(decoy-marks \(a\\b\) *)",
    ];

    let got = launch(&person, None);
    assert_eq!(rules(&got.settings, "ask"), want, "one ask rule per entry");
    let denied = rules(&got.settings, "deny");
    for rule in want {
        assert!(!denied.contains(&rule.to_string()), "{rule} is denied");
    }

    // A worker's settings hold none.
    let worker: Value = serde_json::from_str(&got.worker).unwrap();
    assert_eq!(rules(&worker, "ask"), [""; 0], "the worker's ask rules");
    assert!(!got.worker.contains("decoy-"), "{}", got.worker);

    // A launch prepared before a restart of makibad, taken up again: none is there twice.
    let again = launch(&person, Some(&got.settings));
    assert_eq!(rules(&again.settings, "ask"), want, "taken up again");

    // With nothing excluded, nothing is asked about.
    for person in [
        json!({}),
        json!({"sandbox": {"excludedCommands": []}}),
        json!({"sandbox": {"excludedCommands": "decoy-text"}}),
    ] {
        let got = launch(&person, None);
        assert_eq!(rules(&got.settings, "ask"), [""; 0], "{person}");
    }
}
