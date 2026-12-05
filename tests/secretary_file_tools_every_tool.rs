//! Issue 1084 (a follow-up of Issue 1057): the hook `secretary-boundary` holds every file tool
//! of the secretary, not only Write. This test runs the hook as the settings `makibad` writes for
//! a secretary launch name it (`sh -c`, the share folder's `makiba` a link to the test binary),
//! with the payload Claude Code would give it for each of Edit, Write, MultiEdit (`file_path`)
//! and NotebookEdit (`notebook_path`), and reads its exit: 2 refuses the call, 0 lets it run.
//!
//! Beyond the cases of `secretary_file_tools_boundary.rs`, it refuses:
//! - a symbolic link inside each of the secretary's own folders (its folder, its memory folder,
//!   its temporary folder) that leads out of them, as a file and as a folder;
//! - `~/.claude/plans`, both under the hook's own `HOME` and under `makibad`'s Claude config
//!   folder: unlike `worker-boundary`, the secretary's hook has no plans folder;
//! - a memory folder derived from the hook's own environment: Claude Code's default
//!   `<config>/projects/<slug>/memory` under the hook's `CLAUDE_CONFIG_DIR` and under
//!   `makibad`'s, and the folder a `MAKIBA_SECRETARY_MEMORY` of the hook's environment names
//!   (the hook's command sets its own, the folder `makibad` chose).
//!
//! The hook runs in an environment unlike `makibad`'s: `CLAUDE_CONFIG_DIR` and `HOME` name
//! another folder, as a base's environment may.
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
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// A hang watchdog only: the test waits on the launch the base records.
const WAIT: Duration = Duration::from_secs(30);

/// The file tools the hook holds, as Claude Code names them.
const TOOLS: [&str; 4] = ["Edit", "Write", "MultiEdit", "NotebookEdit"];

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

impl Org {
    /// `makibad`'s Claude config folder.
    fn config(&self) -> PathBuf {
        self.root.join("claude")
    }

    /// The hook's own `HOME`, unlike `makibad`'s; its `CLAUDE_CONFIG_DIR` is `<it>/.claude`.
    fn elsewhere(&self) -> PathBuf {
        self.root.join("elsewhere")
    }

    /// A folder the hook's environment names as `MAKIBA_SECRETARY_MEMORY`.
    fn decoy_memory(&self) -> PathBuf {
        self.elsewhere().join("memory")
    }

    /// The folder every escaping link leads to.
    fn outside(&self) -> PathBuf {
        self.root.join("outside")
    }

    /// `<state>/memory/<slug>`, outside `<config>/projects` (Issue 1056).
    fn memory(&self) -> PathBuf {
        self.root
            .join("state")
            .join("memory")
            .join(slug(&self.secretary))
    }

    /// The launch's own temporary folder, as the settings' `env` names it.
    fn tmp(&self) -> PathBuf {
        PathBuf::from(
            self.settings["env"]["TMPDIR"]
                .as_str()
                .unwrap_or_else(|| panic!("the settings name no TMPDIR: {}", self.text)),
        )
    }

    /// The commands of the settings' `PreToolUse` groups whose matcher matches `tool`.
    fn commands(&self, tool: &str) -> Vec<String> {
        self.settings["hooks"]["PreToolUse"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|g| {
                g["matcher"]
                    .as_str()
                    .is_some_and(|m| regex::Regex::new(m).unwrap().is_match(tool))
            })
            .flat_map(|g| g["hooks"].as_array().cloned().unwrap_or_default())
            .filter_map(|h| h["command"].as_str().map(String::from))
            .collect()
    }

    /// Run every hook command the settings give `tool`, with `tool`'s payload for `path`: the
    /// first exit other than 0, with its standard error, or 0 when all let it through. A tool
    /// with no `secretary-boundary` command fails the test.
    fn call(&self, tool: &str, path: &Path) -> (i32, String) {
        let commands = self.commands(tool);
        assert!(
            commands
                .iter()
                .any(|c| c.ends_with(" hook secretary-boundary")),
            "the secretary's settings give {tool} no secretary-boundary hook: {}",
            self.text
        );
        let p = path.display().to_string();
        let input = match tool {
            "Write" => json!({"file_path": p, "content": "x"}),
            "Edit" => json!({"file_path": p, "old_string": "a", "new_string": "b"}),
            "MultiEdit" => json!({
                "file_path": p,
                "edits": [{"old_string": "a", "new_string": "b"}],
            }),
            "NotebookEdit" => json!({"notebook_path": p, "new_source": "x"}),
            other => panic!("no payload for {other}"),
        };
        let payload = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": tool,
            "tool_input": input,
            "cwd": self.secretary.display().to_string(),
        })
        .to_string();
        let elsewhere = self.elsewhere();
        for command in commands {
            let mut child = Command::new("sh")
                .arg("-c")
                .arg(&command)
                .current_dir(&self.secretary)
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("HOME", &elsewhere)
                .env("CLAUDE_CONFIG_DIR", elsewhere.join(".claude"))
                .env("MAKIBA_SECRETARY_MEMORY", self.decoy_memory())
                .env("MAKIBA_SHARE_DIR", self.root.join("share"))
                .env("CLAUDE_PROJECT_DIR", &self.secretary)
                .env("TMPDIR", self.tmp())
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
            "elsewhere/.claude",
            "elsewhere/memory",
            "outside",
        ] {
            std::fs::create_dir_all(root.join(f)).unwrap();
        }
        // The entry point the settings' hook commands name, as `makiba up` links it.
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_makiba"), root.join("share/makiba"))
            .unwrap();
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
        let org = Org {
            settings: serde_json::from_str(&text).unwrap(),
            text,
            root,
            secretary,
            _knowledge: knowledge,
        };
        // Links out of each of the secretary's own folders: one to a file, one to a folder.
        for dir in [org.secretary.clone(), org.memory(), org.tmp()] {
            std::fs::create_dir_all(&dir).unwrap();
            std::os::unix::fs::symlink(org.outside().join("target.md"), dir.join("escape.md"))
                .unwrap();
            std::os::unix::fs::symlink(org.outside(), dir.join("escape")).unwrap();
        }
        org
    })
}

/// Every path of `paths` gets `want` from the hook, for every file tool.
fn judge_every_tool(paths: &[PathBuf], want: i32) {
    let org = org();
    for tool in TOOLS {
        for path in paths {
            let (code, err) = org.call(tool, path);
            assert_eq!(
                code,
                want,
                "{tool} of {}: exit {code}, wanted {want} ({err}); settings: {}",
                path.display(),
                org.text
            );
        }
    }
}

#[test]
fn every_file_tool_is_refused_beside_the_secretarys_own_folders() {
    let org = org();
    let mut refused = vec![
        // The cases of Issue 1057's test, now for every tool.
        org.memory().parent().unwrap().join("beside.md"),
        org.config().join("settings.json"),
        org.tmp().parent().unwrap().join("other.txt"),
        org.memory().join("../climbed.md"),
        org.secretary.join(".mcp.json"),
        org.secretary.join(".claude/settings.json"),
        org.root.join("outside.md"),
        // `~/.claude/plans`, under the hook's HOME and under makibad's config folder.
        org.elsewhere().join(".claude/plans/plan.md"),
        org.config().join("plans/plan.md"),
        // A memory folder derived from the hook's environment, or from Claude Code's default.
        org.elsewhere()
            .join(".claude/projects")
            .join(slug(&org.secretary))
            .join("memory/x.md"),
        org.config()
            .join("projects")
            .join(slug(&org.secretary))
            .join("memory/x.md"),
        org.decoy_memory().join("x.md"),
    ];
    // Links out of each of the secretary's own folders.
    for dir in [org.secretary.clone(), org.memory(), org.tmp()] {
        refused.push(dir.join("escape.md"));
        refused.push(dir.join("escape/x.md"));
    }
    judge_every_tool(&refused, 2);
}

#[test]
fn every_file_tool_writes_the_secretarys_own_folders() {
    let org = org();
    judge_every_tool(
        &[
            org.memory().join("note.md"),
            org.secretary.join("notes.md"),
            org.secretary.join("nested/deeper/notes.ipynb"),
            org.tmp().join("x.txt"),
        ],
        0,
    );
}
