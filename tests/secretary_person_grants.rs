//! Issue 1085: what the person's own Claude Code settings open for writing is not opened to the
//! secretary's commands. The secretary keeps the person's settings (M6-2), and Claude Code adds the
//! write grants of every settings source to its sandbox: `sandbox.filesystem.allowWrite`,
//! `permissions.additionalDirectories` and `Edit(...)` allow rules. So the settings a secretary is
//! launched with deny writing each of them that is disjoint from the secretary's own folders, and
//! say no to the two switches that undo the sandbox's file rules. The launch names the
//! configuration folder `makibad` read.
//!
//! The daemon runs in this process on a stand-in base that keeps every launch spec, with the `fake`
//! agent and decoy settings in a scratch configuration folder. This pins the written settings;
//! what Claude Code does with them is the probe's to show.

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
use std::path::{Path, PathBuf};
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
    spec: LaunchSpec,
    settings: Value,
    /// The settings of the worker launched beside it.
    worker: String,
}

impl Launched {
    fn list(&self, name: &str) -> Vec<String> {
        self.settings["sandbox"]["filesystem"][name]
            .as_array()
            .unwrap_or_else(|| panic!("no {name}: {}", self.settings))
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    }

    fn denies(&self, path: &Path) -> bool {
        self.list("denyWrite").contains(&path.display().to_string())
    }
}

/// `makibad`, with `config` as its own `CLAUDE_CONFIG_DIR` (`None`: unset) and `<root>/home` as its
/// `HOME`, launches a secretary and a worker. With `prepared`, the secretary's launch already
/// stands at `settings_ready` with that settings text, as a `makibad` that stopped there left it.
fn launch(root: &Path, config: Option<&str>, prepared: Option<&Value>) -> Launched {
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
        match config {
            Some(c) => std::env::set_var("CLAUDE_CONFIG_DIR", c),
            None => std::env::remove_var("CLAUDE_CONFIG_DIR"),
        }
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
            .find(|s| s.tags.get("makiba.spawn").map(String::as_str) == Some(spawn))
            .cloned()
    };
    let spec = loop {
        if let (Some(s), Some(_)) = (of(&spawn), of("spawn-t1")) {
            break Some(s);
        }
        if Instant::now() > until {
            break None;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    stop.store(true, Ordering::SeqCst);
    let _ = daemon.join();
    let spec = spec.expect("the secretary and the worker were not launched");
    let read = |name: String| std::fs::read_to_string(state.join("settings").join(name)).unwrap();
    Launched {
        spec,
        settings: serde_json::from_str(&read(format!("secretary-{spawn}.json"))).unwrap(),
        worker: read("t1.json".to_string()),
    }
}

/// The person's decoy settings, with one write grant.
fn grant(config: &Path, path: &Path) {
    let text = json!({"sandbox": {"filesystem": {"allowWrite": [path]}}}).to_string();
    std::fs::write(config.join("settings.json"), text).unwrap();
}

/// Every kind of write grant the person's settings hold is denied to the secretary, when it is
/// disjoint from the secretary's own folders, and nothing of the secretary's own is.
fn the_persons_grants_are_denied() -> Value {
    let root = scratch();
    let at = |p: &str| root.join(p).display().to_string();
    for f in ["opened", "added", "edited", "linked"] {
        std::fs::create_dir_all(root.join(f)).unwrap();
    }
    std::os::unix::fs::symlink(root.join("linked"), root.join("link")).unwrap();
    let decoy = json!({
        "sandbox": {
            "allowNestedUserNamespaces": true,
            "filesystem": {
                "disabled": true,
                "allowWrite": [
                    at("opened"), 7, at("not-made"), at("link"), "~/homed", format!("/{}", at("doubled")),
                    // Not disjoint from the secretary's folders, or needed by every command.
                    at("secretary"), at("secretary/inside"), root.display().to_string(), "/",
                    "/dev", "/dev/null",
                ],
            },
        },
        "permissions": {
            "additionalDirectories": [at("added"), "../beside", null],
            "allow": [
                format!("Edit(/{}/**)", at("edited")),
                format!("Edit(/{}/*/deep)", at("globbed")),
                "Edit(~/homed-by-rule/**)",
                "Edit", "Edit(**)", "Bash(ls:*)", {},
                format!("Read(/{}/**)", at("only-read")),
            ],
        },
    });
    std::fs::write(root.join("claude/settings.json"), decoy.to_string()).unwrap();
    let got = launch(&root, Some(&at("claude")), None);

    for p in [
        "opened",
        "not-made",
        "linked",
        "home/homed",
        "doubled",
        "added",
        "beside",
        "edited",
        "globbed",
        "home/homed-by-rule",
    ] {
        assert!(
            got.denies(&root.join(p)),
            "the person's grant of {p} is not in denyWrite: {:?}",
            got.list("denyWrite")
        );
        assert!(
            !got.worker.contains(&format!("{}\"", at(p))),
            "the worker's settings name {p}: {}",
            got.worker
        );
    }
    assert!(!got.denies(&root.join("only-read")), "a read is no grant");

    // The secretary's own folders: its folder, its launch's temporary one and its memory's.
    let own = got.list("allowWrite");
    assert!(own.contains(&at("secretary")), "{own:?}");
    for granted in ["opened", "added", "edited"] {
        assert!(!own.contains(&at(granted)), "{own:?}");
    }
    let dev = "/dev/null".to_string();
    for mine in own.iter().chain([&dev]) {
        for denied in got.list("denyWrite") {
            assert!(
                !Path::new(mine).starts_with(&denied),
                "denyWrite {denied} takes {mine} from the secretary"
            );
        }
    }
    assert_eq!(
        got.settings["sandbox"]["filesystem"]["disabled"],
        json!(false)
    );
    assert_eq!(
        got.settings["sandbox"]["allowNestedUserNamespaces"],
        json!(false)
    );
    got.settings
}

/// The launch reads the configuration folder `makibad` read, wherever each of them runs.
fn the_secretary_reads_the_folder_makibad_read() {
    // A relative folder: the secretary's working folder is not makibad's.
    let root = scratch();
    grant(&root.join("claude"), &root.join("opened"));
    std::env::set_current_dir(&root).unwrap();
    let got = launch(&root, Some("claude"), None);
    let home = root.join("home").display().to_string();
    assert_eq!(
        got.spec.env.get("CLAUDE_CONFIG_DIR"),
        Some(&root.join("claude").display().to_string())
    );
    assert_eq!(got.spec.env.get("HOME"), Some(&home));
    assert!(got.denies(&root.join("opened")), "{}", got.settings);

    // None, and an empty one: the default under HOME, and the base's own does not reach it.
    for config in [None, Some("")] {
        let root = scratch();
        grant(&root.join("home/.claude"), &root.join("opened"));
        let got = launch(&root, config, None);
        assert_eq!(got.spec.env.get("CLAUDE_CONFIG_DIR"), None, "{config:?}");
        assert!(
            got.spec.unset.iter().any(|v| v == "CLAUDE_CONFIG_DIR"),
            "{config:?}: {:?}",
            got.spec.unset
        );
        assert!(
            got.denies(&root.join("opened")),
            "{config:?}: {}",
            got.settings
        );
    }
}

/// A `makibad` that takes up a launch another one prepared denies the grants of its own
/// configuration folder, the one the launch is given.
fn a_launch_prepared_before_a_restart_is_denied_the_grants_of_now(prepared: &Value) {
    let root = scratch();
    grant(&root.join("claude"), &root.join("opened-since"));
    let config = root.join("claude").display().to_string();
    let got = launch(&root, Some(&config), Some(prepared));
    assert!(got.denies(&root.join("opened-since")), "{}", got.settings);
    assert_eq!(got.spec.env.get("CLAUDE_CONFIG_DIR"), Some(&config));
}

/// Settings Claude Code cannot read open nothing, and the launch is made.
fn settings_that_cannot_be_read_do_not_stop_the_launch() {
    for text in ["{ not json", "[]", r#"{"sandbox": 1, "permissions": []}"#] {
        let root = scratch();
        std::fs::write(root.join("claude/settings.json"), text).unwrap();
        let config = root.join("claude").display().to_string();
        let got = launch(&root, Some(&config), None);
        assert_eq!(
            got.settings["sandbox"]["filesystem"]["disabled"],
            json!(false),
            "{text}"
        );
    }
}

// One test: each part changes this process's environment.
#[test]
fn what_the_person_opens_for_writing_is_not_opened_to_the_secretary() {
    let prepared = the_persons_grants_are_denied();
    the_secretary_reads_the_folder_makibad_read();
    a_launch_prepared_before_a_restart_is_denied_the_grants_of_now(&prepared);
    settings_that_cannot_be_read_do_not_stop_the_launch();
}
