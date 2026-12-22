//! Issue 2096: the answer of `config set secretary_read_paths` names each path the secretary's
//! next launch leaves out of what its Bash may read (`left_out`), with why: `pattern`, `mount`,
//! `home`, `deny` with the `denyRead` entry it would reopen, as that list spells it, or `private`.
//! The deny list is the launch's own: the role's, the private places, makiba's runtime denies and
//! the targets the launch closes.
//!
//! `makibad` runs in this process (`MAKIBA_DOOR=none`) on a recording wrapper of the stand-in
//! base, which denies one folder of its own, with the `fake` agent and `HOME` a folder of the
//! test's own. The state folder is reached through a link, and so is the person key's folder. The
//! person names the paths through the door before the secretary's launch is prepared. No network
//! and no socket of the base.

mod common;

use common::makibad;
use makiba::agents::read_scope;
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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Recording {
    stub: Stub,
    launched: Mutex<Vec<LaunchSpec>>,
    /// The folder the base says no role may reach.
    denied: Mutex<Vec<PathBuf>>,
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
        BaseDenies {
            resolved: self.0.denied.lock().unwrap().clone(),
            ..self.0.stub.worker_denies()
        }
    }
}

/// Stops the daemon when the test ends, passed or failed.
struct Stop(Arc<AtomicBool>);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// A named path, why the launch leaves it out, and the `denyRead` entry of a `deny`.
type Left = (String, String, Option<String>);

/// The person's `config set secretary_read_paths` of `named`: the records of `left_out`.
fn set(door: &Door, person: &str, named: &[String]) -> Vec<Left> {
    let answer = door
        .handle(
            Some(person),
            "config",
            json!({"action": "set", "key": "secretary_read_paths", "value": named.join(","), "project": null}),
            None,
            false,
        )
        .unwrap_or_else(|e| panic!("config set {named:?}: {e:?}"));
    let records = answer["left_out"]
        .as_array()
        .unwrap_or_else(|| panic!("the answer lists no left_out: {answer}"));
    records
        .iter()
        .map(|r| {
            assert!(
                r["reason"].as_str().is_some_and(|w| !w.is_empty()),
                "a record without a reason: {r}"
            );
            let text = |k: &str| r[k].as_str().map(String::from);
            (
                text("path").unwrap_or_else(|| panic!("a record without a path: {r}")),
                text("why").unwrap_or_else(|| panic!("a record without a why: {r}")),
                text("entry"),
            )
        })
        .collect()
}

/// The strings of the settings' sandbox list `key`, as spelled.
fn list(settings: &Value, key: &str) -> Vec<String> {
    settings
        .pointer(&format!("/sandbox/filesystem/{key}"))
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("no {key} in {settings}"))
        .iter()
        .filter_map(Value::as_str)
        .map(String::from)
        .collect()
}

fn link(at: &Path, target: &Path) {
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(target, at).unwrap();
}

#[test]
fn config_set_names_each_path_the_next_launch_leaves_out() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let home = root.join("home");
    for f in [
        "state-real",
        "config-real",
        "tmp",
        "share",
        "knowledge",
        "secretary",
        "claude",
        "workers",
        "docs",
        "repos",
        "home/.claude/shell-snapshots",
        "plain",
        "pat[1]",
        "base-place",
    ] {
        std::fs::create_dir_all(root.join(f)).unwrap();
    }
    let state = root.join("state");
    link(&state, &root.join("state-real"));
    link(&root.join("config"), &root.join("config-real"));
    // A tool entry linked to a credential file, which the launch closes.
    let outside = root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let closed = outside.join("credentials.toml");
    std::fs::write(&closed, "x\n").unwrap();
    link(&home.join(".cache/pnpm"), &closed);
    // The entry point the settings' hook commands name, as `makiba up` links it.
    link(
        &root.join("share/makiba"),
        Path::new(env!("CARGO_BIN_EXE_makiba")),
    );
    let _knowledge = makibad::use_knowledge(&root.join("knowledge"));
    // SAFETY: the one test of this process, before its daemon thread starts.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::remove_var("GH_CONFIG_DIR");
        std::env::remove_var("XDG_CONFIG_HOME");
        std::env::remove_var("MAKIBA_MERGE_APPROVAL_MODE");
        for var in [
            "MAKIBA_GATE_KEY",
            "MAKIBA_APPROVAL_KEY",
            "MAKIBA_OPERATOR_KEY",
        ] {
            std::env::remove_var(var);
        }
        std::env::set_var("MAKIBA_DOOR", "none");
        std::env::set_var(
            "MAKIBA_FAKE_AGENT",
            json!(["true", root.join("record")]).to_string(),
        );
        std::env::set_var("MAKIBA_VERIFY_TIMEOUT_MS", "600000");
        std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        std::env::set_var("MAKIBA_PERSON_KEY", root.join("config/person.key"));
        std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
        std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        std::env::set_var("TMPDIR", root.join("tmp"));
        std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude"));
    }

    let base = Shared::default();
    base.0.denied.lock().unwrap().push(root.join("base-place"));
    let database = state.join("state.db");
    let writer = StateWriter::open(&database).unwrap();
    let person = issue_key(&writer, Role::Person, "person", None, None).unwrap();
    let door = Door::new(
        StateWriter::open(&database).unwrap(),
        Arc::new(base.clone()),
        "fake".into(),
    );

    let shown = |p: &Path| p.display().to_string();
    let at = |rel: &str| shown(&root.join(rel));
    let left = |path: String, why: &str, entry: Option<String>| (path, why.to_string(), entry);
    let deny = |path: String, entry: &str| left(path, "deny", Some(entry.to_string()));
    let state_db = at("state/state.db");
    let person_key = at("config/person.key");
    let base_place = at("base-place");
    let expected: Vec<Left> = vec![
        left(at("pat[1]"), "pattern", None),
        left(format!("{}/data", read_scope::MOUNT_ROOT), "mount", None),
        left(shown(&home), "home", None),
        // The role's own deny, as the role's settings spell it.
        deny(at("home/.config/makiba/base"), "~/.config/makiba/base"),
        // A private place.
        deny(at("home/.aws"), "~/.aws"),
        // Runtime denies, as the launch spells them.
        deny(state_db.clone(), &state_db),
        deny(person_key.clone(), &person_key),
        deny(base_place.clone(), &base_place),
        // It holds the closed target.
        deny(shown(&outside), &shown(&closed)),
        // In a place no read list reaches, and in no deny entry.
        left(at("home/.gnupg"), "private", None),
    ];
    let plain = at("plain");
    let mut named: Vec<String> = expected.iter().map(|l| l.0.clone()).collect();
    named.push(plain.clone());
    assert_eq!(set(&door, &person, &named), expected);

    // The secretary's next launch: none of those paths is read, the plain one is.
    let secretary = root.join("secretary");
    let spawn = add_launch(
        &writer,
        Role::Secretary,
        &secretary,
        "the brief",
        None,
        "fake",
    )
    .unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let _stop = Stop(Arc::clone(&stop));
    {
        let (dir, base) = (state.clone(), base.clone());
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
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let settings: Value = serde_json::from_str(&text).unwrap();
    let allow = list(&settings, "allowRead");
    let denied = list(&settings, "denyRead");
    let resolved = |p: &str| shown(&read_scope::expand(p, &home, Path::new("/")));
    for (path, _, entry) in &expected {
        assert!(
            !allow.contains(&resolved(path)),
            "{path} was left out and is in allowRead: {text}"
        );
        if let Some(entry) = entry {
            assert!(
                denied.contains(entry),
                "the answer's entry {entry} is not in denyRead: {text}"
            );
        }
    }
    assert!(
        allow.contains(&plain),
        "the plain folder is not in allowRead: {text}"
    );

    // Each specific `denyRead` entry of that launch, named, is left out: the answer's list holds
    // what the launch's does.
    let every: Vec<String> = denied
        .iter()
        .map(|d| shown(&read_scope::unresolved(d, &home, Path::new("/"))))
        .filter(|d| *d != shown(&home) && d != read_scope::MOUNT_ROOT)
        .collect();
    assert!(every.len() > 10, "few denyRead entries: {denied:?}");
    let answered = set(&door, &person, &every);
    assert_eq!(
        answered.iter().map(|l| &l.0).collect::<Vec<_>>(),
        every.iter().collect::<Vec<_>>()
    );
    for (path, why, _) in &answered {
        assert_eq!(why, "deny", "{path}");
    }

    assert_eq!(set(&door, &person, &[plain]), Vec::<Left>::new());
}
