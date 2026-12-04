//! Issue 1057: the secretary's file tools (Edit, Write, MultiEdit, NotebookEdit) write only its
//! own folder, its memory folder and its launch's temporary folder. Claude Code's file tools are
//! not held by the sandbox, so the settings `makibad` writes for a secretary launch carry a
//! `PreToolUse` hook on them; this test runs that hook as the settings name it (`sh -c`, the
//! share folder's `makiba` a link to the test binary), with the payload Claude Code would give it
//! for a Write, and reads its exit: 2 refuses the call, 0 lets it run.
//!
//! The hook runs in an environment unlike `makibad`'s: `CLAUDE_CONFIG_DIR` and `HOME` name
//! another, empty folder, as a base's environment may. The memory folder it lets through is the
//! one `makibad` chose, not one derived again there.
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

    /// The launch's own temporary folder, as the settings' `env` names it.
    fn tmp(&self) -> PathBuf {
        PathBuf::from(
            self.settings["env"]["TMPDIR"]
                .as_str()
                .unwrap_or_else(|| panic!("the settings name no TMPDIR: {}", self.text)),
        )
    }

    /// The commands of the settings' `PreToolUse` groups whose matcher matches both `Write` and
    /// `Edit`.
    fn file_tool_commands(&self) -> Vec<String> {
        self.settings["hooks"]["PreToolUse"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|g| {
                g["matcher"].as_str().is_some_and(|m| {
                    let re = regex::Regex::new(m).unwrap();
                    re.is_match("Write") && re.is_match("Edit")
                })
            })
            .flat_map(|g| g["hooks"].as_array().cloned().unwrap_or_default())
            .filter_map(|h| h["command"].as_str().map(String::from))
            .collect()
    }

    /// Run every file-tool hook command for a Write of `path`: the first exit other than 0, with
    /// its standard error, or 0 when all let it through.
    fn write(&self, path: &Path) -> (i32, String) {
        let commands = self.file_tool_commands();
        assert!(
            !commands.is_empty(),
            "the secretary's settings have no PreToolUse hook on the file tools: {}",
            self.text
        );
        let payload = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Write",
            "tool_input": {"file_path": path.display().to_string(), "content": "x"},
            "cwd": self.secretary.display().to_string(),
        })
        .to_string();
        let elsewhere = self.root.join("elsewhere");
        for command in commands {
            let mut child = Command::new("sh")
                .arg("-c")
                .arg(&command)
                .current_dir(&self.secretary)
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("HOME", &elsewhere)
                .env("CLAUDE_CONFIG_DIR", elsewhere.join(".claude"))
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
            "elsewhere",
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
fn the_secretarys_file_tools_do_not_write_beside_its_own_folders() {
    let org = org();
    let config = org.config();
    let memory = org.memory();
    let tmp = org.tmp();
    let shared_tmp = tmp.parent().unwrap().to_path_buf();
    let refused = [
        // The Issue's case: the folder beside the memory folder.
        memory.parent().unwrap().join("beside.md"),
        config.join("projects/-elsewhere/memory/x.md"),
        config.join("settings.json"),
        shared_tmp.join("other.txt"),
        memory.join("../climbed.md"),
        org.secretary.join(".mcp.json"),
        org.root.join("outside.md"),
    ];
    for path in refused {
        let (code, err) = org.write(&path);
        assert_eq!(
            code,
            2,
            "a Write of {} was not refused ({err}); settings: {}",
            path.display(),
            org.text
        );
    }
}

#[test]
fn the_secretarys_file_tools_write_its_memory_folder_its_own_folder_and_its_tmp() {
    let org = org();
    for path in [
        org.memory().join("note.md"),
        org.secretary.join("notes.md"),
        org.tmp().join("x.txt"),
    ] {
        let (code, err) = org.write(&path);
        assert_eq!(
            code,
            0,
            "a Write of {} was refused: {err}; settings: {}",
            path.display(),
            org.text
        );
    }
}
