//! Issue 2117: a path the person names for the secretary (`secretary_read_paths`) that holds a
//! character the sandbox reads as a pattern in a read list (`{`, `}` or `\`, as named or resolved
//! through a link) is left out of the secretary's `allowRead`, as one holding `* ? [ ]` was
//! already: `read_scope::plain` is the one owner of those characters. A plain named path is kept.
//!
//! `makibad` runs in this process (`MAKIBA_DOOR=none`) on a recording wrapper of the stand-in
//! base with the `fake` agent, with `HOME` a folder of the test's own; the person names the paths
//! through the door before the secretary's launch is prepared (as
//! tests/secretary_named_credentials_2101.rs).

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, EventStream, LaunchSpec, Terminal, TerminalRef,
};
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::launch::add_launch;
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

/// Named paths under the test's home that hold a pattern character, each a folder that exists.
const PATTERN: [&str; 3] = ["work/a{b", "work/c}d", "work/e\\f"];

/// A named link to `LINK_TARGET`, whose resolved path holds `{`.
const LINK: &str = "work/g";
const LINK_TARGET: &str = "work/h{i";

/// A plain named path that exists: kept.
const PLAIN: &str = "work/plain";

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

/// The secretary's launch: the test's home folder and the settings of its launch.
struct Org {
    home: PathBuf,
    settings: Value,
    text: String,
    _knowledge: makibad::Knowledge,
}

impl Org {
    /// The settings' `allowRead`, which must not be empty.
    fn allow(&self) -> Vec<PathBuf> {
        let allow: Vec<PathBuf> = self.settings["sandbox"]["filesystem"]["allowRead"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(PathBuf::from)
            .collect();
        assert!(
            !allow.is_empty(),
            "the secretary's settings reopen nothing (no allowRead): {}",
            self.text
        );
        allow
    }
}

fn org() -> &'static Org {
    static ORG: OnceLock<Org> = OnceLock::new();
    ORG.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let state = root.join("state");
        let home = root.join("home");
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
            "home",
        ] {
            std::fs::create_dir_all(root.join(f)).unwrap();
        }
        std::fs::create_dir_all(home.join(".claude/shell-snapshots")).unwrap();
        for d in PATTERN.iter().chain(&[LINK_TARGET, PLAIN]) {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        std::os::unix::fs::symlink(home.join(LINK_TARGET), home.join(LINK)).unwrap();
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_makiba"), root.join("share/makiba"))
            .unwrap();
        let knowledge = makibad::use_knowledge(&root.join("knowledge"));
        // SAFETY: set once, by the first test to get here, before this process starts its
        // daemon thread; every other test waits on this initialisation.
        unsafe {
            std::env::set_var("HOME", &home);
            std::env::remove_var("GH_CONFIG_DIR");
            std::env::remove_var("XDG_CONFIG_HOME");
            std::env::remove_var("MAKIBA_MERGE_APPROVAL_MODE");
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
            let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
            let value: Vec<String> = PATTERN
                .iter()
                .chain(&[LINK, PLAIN])
                .map(|n| home.join(n).display().to_string())
                .collect();
            let door = Door::new(
                StateWriter::open(&state.join("state.db")).unwrap(),
                Arc::new(Stub::new()),
                "fake".into(),
            );
            let answer = door.handle(
                Some(&person),
                "config",
                json!({"action": "set", "key": "secretary_read_paths", "value": value.join(","), "project": null}),
                None,
                false,
            );
            assert!(
                answer.is_ok(),
                "the person could not name the paths: {answer:?}"
            );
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
        let path: &Path = &state.join(format!("settings/secretary-{spawn}.json"));
        let text =
            std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        Org {
            settings: serde_json::from_str(&text).unwrap(),
            text,
            home,
            _knowledge: knowledge,
        }
    })
}

/// 1. No named path holding `{`, `}` or `\`, as named or resolved through a link, is in the
///    secretary's `allowRead`, and no entry of it holds one of those characters.
#[test]
fn a_named_path_holding_a_pattern_character_is_not_in_allow_read() {
    let org = org();
    let allow = org.allow();
    for n in PATTERN.iter().chain(&[LINK, LINK_TARGET]) {
        let p = org.home.join(n);
        assert!(
            !allow.contains(&p),
            "allowRead reopens the named path {}: {}",
            p.display(),
            org.text
        );
    }
    for a in &allow {
        assert!(
            !a.to_string_lossy().contains(['{', '}', '\\']),
            "allowRead {} holds a character the sandbox reads as a pattern: {}",
            a.display(),
            org.text
        );
    }
}

/// 2. A plain named path is kept: the launch did take the named paths.
#[test]
fn a_plain_named_path_is_kept() {
    let org = org();
    let p = org.home.join(PLAIN);
    assert!(
        org.allow().contains(&p),
        "allowRead lacks the named path {}: {}",
        p.display(),
        org.text
    );
}
