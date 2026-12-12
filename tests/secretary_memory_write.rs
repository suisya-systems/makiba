//! Issue 930: the secretary can write its own memory folder, and only that one. The settings
//! `makibad` writes for a secretary launch name `<state>/memory/<slug of its working folder>`
//! (Issue 1056) in `sandbox.filesystem.allowWrite` and as `autoMemoryDirectory`; nothing else
//! under Claude Code's configuration folder is writable (its siblings, the transcript folder
//! above it, `projects` and the configuration folder itself), and no deny shadows the folder.
//!
//! `makibad` runs in this process (`daemon::run_until`, `MAKIBA_DOOR=none`) on a recording
//! wrapper of the stand-in base, with the `fake` agent and `CLAUDE_CONFIG_DIR` set to a scratch
//! folder `claude/`. The test waits on the launch the base records.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, EventStream, LaunchSpec, Terminal, TerminalRef,
};
use makiba::daemon::launch::add_launch;
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

#[derive(Default)]
struct Recording {
    stub: Stub,
    launched: Mutex<Vec<LaunchSpec>>,
}

#[derive(Clone, Default)]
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

/// The organization: its scratch root, the secretary's working folder and its settings.
struct Org {
    root: PathBuf,
    secretary: PathBuf,
    settings: Value,
    text: String,
    _knowledge: makibad::Knowledge,
}

impl Org {
    fn config(&self) -> PathBuf {
        self.root.join("claude")
    }

    /// Claude Code's project folder name for a path: every character that is not an ASCII
    /// letter or digit becomes `-`.
    fn slug(p: &Path) -> String {
        p.to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect()
    }

    /// `<state>/memory/<slug>`, outside `<config>/projects` (Issue 1056).
    fn memory(&self) -> PathBuf {
        self.root
            .join("state")
            .join("memory")
            .join(Self::slug(&self.secretary))
    }

    fn list(&self, at: &[&str]) -> Vec<PathBuf> {
        let mut v = &self.settings;
        for k in at {
            v = &v[*k];
        }
        v.as_array()
            .map(|a| a.iter().filter_map(|e| e.as_str()).map(resolved).collect())
            .unwrap_or_default()
    }
}

/// A settings path as the sandbox reads it: `~/` is the home folder; an existing path resolved.
fn resolved(entry: &str) -> PathBuf {
    let p = match entry.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME").unwrap()).join(rest),
        None => PathBuf::from(entry),
    };
    std::fs::canonicalize(&p).unwrap_or(p)
}

/// Whether `entry` of the list `list` is the home folder denied to reading as a whole while an
/// `allowRead` entry of `settings` holds the memory folder `memory` (Issue 2032): the sandbox's
/// `allowRead` takes precedence over that broad deny, and writes are not denied there.
fn reopened_home(settings: &Value, list: &[&str], entry: &Path, memory: &Path) -> bool {
    let home = makiba::agents::read_scope::home()
        .map(|h| resolved(&h.to_string_lossy()))
        .expect("a home folder");
    list.last() == Some(&"denyRead")
        && entry == home
        && settings["sandbox"]["filesystem"]["allowRead"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|a| memory.starts_with(resolved(a)))
}

fn org() -> &'static Org {
    static ORG: OnceLock<Org> = OnceLock::new();
    ORG.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let state = root.join("state");
        for f in [
            "state",
            "tmp",
            "share",
            "knowledge",
            "secretary",
            "claude",
            "workers",
            "docs",
            "repos",
        ] {
            std::fs::create_dir_all(root.join(f)).unwrap();
        }
        let knowledge = makibad::use_knowledge(&root.join("knowledge"));
        // SAFETY: set once, by the first test to get here, before this process starts its
        // daemon thread; every other test waits on this initialisation.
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
            std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude"));
        }
        let secretary = root.join("secretary");
        let spawn = {
            let w = StateWriter::open(&state.join("state.db")).unwrap();
            add_launch(&w, Role::Secretary, &secretary, "the brief", None, "fake").unwrap()
        };
        let base = Shared::default();
        {
            let (dir, base) = (state.clone(), base.clone());
            let stop = Arc::new(AtomicBool::new(false));
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(base.clone()), stop));
        }
        let until = Instant::now() + WAIT;
        while !base
            .0
            .launched
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.name == "secretary")
        {
            assert!(
                Instant::now() < until,
                "the secretary was not launched within {WAIT:?}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        let path = state.join(format!("settings/secretary-{spawn}.json"));
        let text =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        Org {
            settings: serde_json::from_str(&text).unwrap(),
            text,
            root,
            secretary,
            _knowledge: knowledge,
        }
    })
}

#[test]
fn the_secretarys_settings_allow_writing_its_own_memory_folder() {
    let org = org();
    let memory = org.memory();
    let allow = org.list(&["sandbox", "filesystem", "allowWrite"]);
    assert!(
        allow.contains(&memory),
        "allowWrite does not hold the secretary's memory folder {}: {}",
        memory.display(),
        org.text
    );
    assert_eq!(
        org.settings["autoMemoryDirectory"].as_str().map(resolved),
        Some(memory.clone()),
        "autoMemoryDirectory is not the secretary's memory folder: {}",
        org.text
    );
    assert!(
        memory.is_dir(),
        "the memory folder {} was not made",
        memory.display()
    );
}

#[test]
fn nothing_else_under_the_configuration_folder_is_writable() {
    let org = org();
    let config = org.config();
    let memory = org.memory();
    let slug_folder = memory.parent().unwrap().to_path_buf();
    let siblings = [
        config.join("projects/-elsewhere/memory"),
        config.join("projects/-elsewhere"),
        slug_folder.join("a-session.jsonl"),
        slug_folder.clone(),
        config.join("projects"),
        config.join("settings.json"),
        config.clone(),
    ];
    for entry in org.list(&["sandbox", "filesystem", "allowWrite"]) {
        if entry.starts_with(&config) || config.starts_with(&entry) {
            assert_eq!(
                entry,
                memory,
                "allowWrite {} reaches Claude Code's configuration folder beyond the memory folder: {}",
                entry.display(),
                org.text
            );
        }
        for s in &siblings {
            assert!(
                !s.starts_with(&entry),
                "allowWrite {} reaches {}: {}",
                entry.display(),
                s.display(),
                org.text
            );
        }
    }
}

#[test]
fn no_deny_shadows_the_memory_folder() {
    let org = org();
    let memory = org.memory();
    for list in [
        &["sandbox", "filesystem", "denyWrite"][..],
        &["sandbox", "filesystem", "denyRead"][..],
    ] {
        for entry in org.list(list) {
            assert!(
                !memory.starts_with(&entry) || reopened_home(&org.settings, list, &entry, &memory),
                "{list:?} entry {} is at or above the memory folder: {}",
                entry.display(),
                org.text
            );
        }
    }
    for rule in org.settings["permissions"]["deny"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r.as_str())
    {
        let Some(inner) = rule.strip_prefix("Edit(").and_then(|r| r.strip_suffix(')')) else {
            continue;
        };
        let path = inner.trim_end_matches("/**");
        let path = path
            .strip_prefix('/')
            .filter(|p| p.starts_with('/'))
            .unwrap_or(path);
        assert!(
            !memory.starts_with(resolved(path)),
            "the deny rule {rule} covers the memory folder: {}",
            org.text
        );
    }
}
