//! Issue 2107: the secretary's launch closes the targets of tool entries refused by a credential
//! name, as a worker's and the curator's launch do (Issue 2100). A `TOOLS` entry such as
//! `~/.cache/node` linked to a credential-named file has its resolved target written as a
//! `denyRead` entry of the secretary's settings, given to `allowed` before `allowRead` is decided,
//! and given to the hook `secretary-boundary` too, which then refuses it: under the plans folder
//! as well as outside home, there inside a path the person named for the secretary to read.
//!
//! `makibad` runs in this process (`MAKIBA_DOOR=none`) on a recording wrapper of the stand-in
//! base with the `fake` agent, with `HOME` a folder of the test's own; the person names the folder
//! outside home through the door before the secretary's launch is prepared. No network and no
//! socket of the base.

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
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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

/// The organization: its scratch root, the test's home folder, the secretary's folder, the
/// settings of its launch, the targets that must be closed and a file that must stay readable.
struct Org {
    root: PathBuf,
    home: PathBuf,
    secretary: PathBuf,
    settings: Value,
    text: String,
    closed: Vec<PathBuf>,
    readable: PathBuf,
    _knowledge: makibad::Knowledge,
}

/// A file at `path`, with its folders.
fn file(path: &Path) -> PathBuf {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "x\n").unwrap();
    path.to_path_buf()
}

/// A link at `home/at` to the absolute path `target`.
fn link(home: &Path, target: &Path, at: &str) {
    let at = home.join(at);
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(target, at).unwrap();
}

impl Org {
    /// The entries of the settings' list `key`, expanded in the test's home.
    fn list(&self, key: &str) -> Vec<PathBuf> {
        self.settings
            .pointer(&format!("/sandbox/filesystem/{key}"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|s| read_scope::expand(s, &self.home, Path::new("/")))
            .collect()
    }

    /// Run every `secretary-boundary` command the settings give the Read tool on a Read of
    /// `path`, with the settings' `env` but `TMPDIR` (the test's folders lie in a temporary
    /// folder): the first exit other than 0, with its standard error, or 0 when all let it
    /// through.
    fn read(&self, path: &Path) -> (i32, String) {
        let commands: Vec<String> = self.settings["hooks"]["PreToolUse"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|g| {
                g["matcher"]
                    .as_str()
                    .is_some_and(|m| regex::Regex::new(m).unwrap().is_match("Read"))
            })
            .flat_map(|g| g["hooks"].as_array().cloned().unwrap_or_default())
            .filter_map(|h| h["command"].as_str().map(String::from))
            .filter(|c| c.ends_with(" hook secretary-boundary"))
            .collect();
        assert!(
            !commands.is_empty(),
            "the secretary's settings give Read no secretary-boundary hook: {}",
            self.text
        );
        let payload = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Read",
            "tool_input": {"file_path": path.display().to_string()},
            "cwd": self.secretary.display().to_string(),
        })
        .to_string();
        for command in commands {
            let mut c = Command::new("sh");
            c.arg("-c")
                .arg(&command)
                .current_dir(&self.secretary)
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default());
            for (k, v) in self.settings["env"].as_object().into_iter().flatten() {
                if k != "TMPDIR"
                    && let Some(v) = v.as_str()
                {
                    c.env(k, v);
                }
            }
            let mut child = c
                .env("HOME", &self.home)
                .env("MAKIBA_SHARE_DIR", self.root.join("share"))
                .env("CLAUDE_PROJECT_DIR", &self.secretary)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(payload.as_bytes())
                .unwrap();
            let out = child.wait_with_output().unwrap();
            let code = out.status.code().unwrap_or(-1);
            if code != 0 {
                return (code, String::from_utf8_lossy(&out.stderr).into_owned());
            }
        }
        (0, String::new())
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
        // A tool entry linked to a credential file under the plans folder.
        let plans = file(&home.join(".claude/plans/credentials.toml"));
        link(&home, &plans, ".cache/node");
        // A tool entry linked to a credential file outside home, inside a folder the person
        // names for the secretary to read.
        let outside = root.join("outside");
        let target = file(&outside.join("credentials.toml"));
        let readable = file(&outside.join("notes"));
        link(&home, &target, ".cache/pnpm");
        // The entry point the settings' hook commands name, as `makiba up` links it.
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
            let door = Door::new(
                StateWriter::open(&state.join("state.db")).unwrap(),
                Arc::new(Stub::new()),
                "fake".into(),
            );
            let answer = door.handle(
                Some(&person),
                "config",
                json!({"action": "set", "key": "secretary_read_paths", "value": outside.display().to_string(), "project": null}),
                None,
                false,
            );
            assert!(
                answer.is_ok(),
                "the person could not name the path: {answer:?}"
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
        let path = state.join(format!("settings/secretary-{spawn}.json"));
        let text =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        Org {
            settings: serde_json::from_str(&text).unwrap(),
            text,
            closed: vec![plans, target],
            readable,
            root,
            home,
            secretary,
            _knowledge: knowledge,
        }
    })
}

/// 1. Each target is under a specific `denyRead` entry of the secretary's settings (neither the
///    home folder nor `/mnt`, the broad ones) and under no `allowRead` entry.
#[test]
fn each_target_is_in_deny_read_and_not_in_allow_read() {
    let org = org();
    let allow = org.list("allowRead");
    let deny = org.list("denyRead");
    assert!(
        !allow.is_empty(),
        "the secretary's settings reopen nothing (no allowRead): {}",
        org.text
    );
    for target in &org.closed {
        assert!(
            deny.iter()
                .any(|d| target.starts_with(d) && *d != org.home && d != Path::new("/mnt")),
            "no specific denyRead entry holds {}: {}",
            target.display(),
            org.text
        );
        assert!(
            !allow.iter().any(|a| target.starts_with(a)),
            "{} is under an allowRead entry: {}",
            target.display(),
            org.text
        );
    }
}

/// 2. The hook `secretary-boundary` refuses a Read of each target, under S-24, and still lets the
///    secretary read another file of the folder the person named.
#[test]
fn secretary_boundary_refuses_each_target() {
    let org = org();
    for target in &org.closed {
        let (code, err) = org.read(target);
        assert!(
            code == 2 && err.contains("S-24"),
            "a Read of {} was not refused under S-24: exit {code}, {err}",
            target.display()
        );
    }
    let (code, err) = org.read(&org.readable);
    assert_eq!(
        code,
        0,
        "a Read of {} was refused: {err}",
        org.readable.display()
    );
}
