//! Issue 1056: the secretary's memory folder lies outside `<config>/projects`. Claude Code's
//! sandbox denies writing `<config>/projects` itself, and that deny wins over a nested
//! `allowWrite` for Bash, so a memory folder under it can be written by the Write tool only. The
//! settings `makibad` writes for a secretary launch name, as `autoMemoryDirectory`, a folder that
//! is not at or under `<config>/projects`; `sandbox.filesystem.allowWrite` and the
//! `secretary-boundary` hook's command name that same folder; it is made; no deny of the settings
//! is at or above it; and the files of the folder Claude Code kept the memory in before
//! (`<config>/projects/<slug>/memory`) are copied into it once, the old folder left in place.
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

/// A hang watchdog only: the test waits on the launch the base records.
const WAIT: Duration = Duration::from_secs(30);

/// A memory file the secretary kept at the old place before its folder moved.
const OLD_FILE: &str = "MEMORY.md";
const OLD_TEXT: &str = "- [A fact](a-fact.md) — kept across renewals\n";
const OLD_NESTED: &str = "a-fact.md";
const OLD_NESTED_TEXT: &str = "---\nname: a-fact\n---\nThe fact.\n";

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

/// Claude Code's project folder name for a path: every character that is not an ASCII letter or
/// digit becomes `-`.
fn slug(p: &Path) -> String {
    p.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// A settings path as the sandbox reads it: `~/` is the home folder; an existing path resolved.
fn resolved(entry: &str) -> PathBuf {
    let p = match entry.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME").unwrap()).join(rest),
        None => PathBuf::from(entry),
    };
    std::fs::canonicalize(&p).unwrap_or(p)
}

impl Org {
    fn config(&self) -> PathBuf {
        self.root.join("claude")
    }

    /// The folder Claude Code keeps a project's memory in by default, where the secretary's
    /// memory was before Issue 1056.
    fn old_memory(&self) -> PathBuf {
        old_memory(&self.root, &self.secretary)
    }

    /// The memory folder the settings name as `autoMemoryDirectory`.
    fn memory(&self) -> PathBuf {
        resolved(
            self.settings["autoMemoryDirectory"]
                .as_str()
                .unwrap_or_else(|| {
                    panic!("the settings name no autoMemoryDirectory: {}", self.text)
                }),
        )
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

    /// The command of the `secretary-boundary` hook.
    fn boundary_command(&self) -> String {
        self.settings["hooks"]["PreToolUse"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|g| g["hooks"].as_array().into_iter().flatten())
            .filter_map(|h| h["command"].as_str())
            .find(|c| c.ends_with(" hook secretary-boundary"))
            .unwrap_or_else(|| panic!("no secretary-boundary hook: {}", self.text))
            .to_string()
    }
}

fn old_memory(root: &Path, secretary: &Path) -> PathBuf {
    root.join("claude")
        .join("projects")
        .join(slug(secretary))
        .join("memory")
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
        let secretary = root.join("secretary");
        // The memory the secretary kept at the old place, before makibad starts.
        let old = old_memory(&root, &secretary);
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join(OLD_FILE), OLD_TEXT).unwrap();
        std::fs::write(old.join(OLD_NESTED), OLD_NESTED_TEXT).unwrap();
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
fn the_secretarys_memory_folder_is_outside_the_projects_folder() {
    let org = org();
    let memory = org.memory();
    let projects = resolved(&org.config().join("projects").display().to_string());
    assert!(
        !memory.starts_with(&projects),
        "autoMemoryDirectory {} lies under {}, whose deny Claude Code's sandbox keeps for Bash: {}",
        memory.display(),
        projects.display(),
        org.text
    );
}

#[test]
fn allow_write_and_the_boundary_hook_name_the_same_memory_folder() {
    let org = org();
    let memory = org.memory();
    assert!(
        memory.is_dir(),
        "the memory folder {} was not made",
        memory.display()
    );
    let allow = org.list(&["sandbox", "filesystem", "allowWrite"]);
    assert!(
        allow.contains(&memory),
        "allowWrite does not hold the memory folder {}: {}",
        memory.display(),
        org.text
    );
    let command = org.boundary_command();
    let named = command
        .strip_prefix("MAKIBA_SECRETARY_MEMORY='")
        .and_then(|rest| rest.split_once('\''))
        .map(|(dir, _)| resolved(dir))
        .unwrap_or_else(|| panic!("the hook's command names no memory folder: {command}"));
    assert_eq!(
        named, memory,
        "the secretary-boundary hook names another memory folder: {command}"
    );
}

#[test]
fn no_deny_of_the_settings_is_at_or_above_the_memory_folder() {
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

#[test]
fn the_memory_kept_at_the_old_place_is_copied_and_left_there() {
    let org = org();
    let memory = org.memory();
    let old = org.old_memory();
    for (name, text) in [(OLD_FILE, OLD_TEXT), (OLD_NESTED, OLD_NESTED_TEXT)] {
        assert_eq!(
            std::fs::read_to_string(memory.join(name)).ok().as_deref(),
            Some(text),
            "{} was not copied into the memory folder {}",
            name,
            memory.display()
        );
        assert_eq!(
            std::fs::read_to_string(old.join(name)).ok().as_deref(),
            Some(text),
            "{} is no longer at the old place {}",
            name,
            old.display()
        );
    }
}
