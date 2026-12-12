//! Issue 2011 (slice A): the secretary's Read, Grep and Glob read only its own folders (its
//! folder, memory folder, temporary folder and the copies of the person's attachments), makiba's
//! workers, docs and knowledge folders, the clones of the registered projects that are active, the
//! folder of its own conversation, and the paths the person named in the setting
//! `secretary_read_paths`, which only the person can set. A read anywhere else is refused under
//! S-24. The secretary's Bash reads are not judged here (they are Issue 2032).
//!
//! `makibad` runs in this process (`daemon::run_until`, `MAKIBA_DOOR=none`) on a recording wrapper
//! of the stand-in base, with the `fake` agent, and prepares a secretary launch. The test runs the
//! hook commands of that launch's settings as Claude Code would (`sh -c`, the share folder's
//! `makiba` a link to the test binary, the settings' `env` given, `HOME` and `CLAUDE_CONFIG_DIR`
//! another, empty folder), with the payload of a Read, Grep or Glob, and reads its exit: 2 refuses
//! the call, 0 lets it run. The projects are written into state.db after the launch, and the
//! person's setting through the door, in this process, while `makibad` runs.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, EventStream, LaunchSpec, Terminal, TerminalRef,
};
use makiba::daemon::door::{Door, Response, issue_key};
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

/// The variable of the secretary's settings that holds its read scope.
const SCOPE_VAR: &str = "MAKIBA_SECRETARY_READS";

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

/// The organization: its scratch root, the secretary's folder, its settings, and the door with
/// the person's and a secretary's keys.
struct Org {
    root: PathBuf,
    secretary: PathBuf,
    settings: Value,
    text: String,
    door: Door,
    person: String,
    secretary_key: String,
    _knowledge: makibad::Knowledge,
}

/// A file at `path`, with its folders.
fn file(path: &Path) -> PathBuf {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "x\n").unwrap();
    path.to_path_buf()
}

impl Org {
    /// Claude Code's project folder name for a path: every character that is not an ASCII
    /// letter or digit becomes `-`.
    fn slug(p: &Path) -> String {
        p.to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect()
    }

    /// `<state>/memory/<slug>`, the memory folder makibad chose (Issue 1056).
    fn memory(&self) -> PathBuf {
        self.root
            .join("state")
            .join("memory")
            .join(Self::slug(&self.secretary))
    }

    /// The value the settings' `env` gives `var`.
    fn env(&self, var: &str) -> PathBuf {
        PathBuf::from(
            self.settings["env"][var]
                .as_str()
                .unwrap_or_else(|| panic!("the settings name no {var}: {}", self.text)),
        )
    }

    /// Where Claude Code keeps this conversation: its transcript, and the folder beside it.
    fn transcript(&self) -> PathBuf {
        self.root
            .join("claude/projects/-secretary/conversation.jsonl")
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

    /// Run every hook command of `tool` on `input`, with the settings' `env` but `without`: the
    /// first exit other than 0, with its standard error, or 0 when all let it through.
    fn run_without(&self, tool: &str, input: Value, without: Option<&str>) -> (i32, String) {
        let commands = self.commands(tool);
        assert!(
            commands
                .iter()
                .any(|c| c.ends_with(" hook secretary-boundary")),
            "the secretary's settings give {tool} no secretary-boundary hook: {}",
            self.text
        );
        let payload = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": tool,
            "tool_input": input,
            "cwd": self.secretary.display().to_string(),
            "transcript_path": self.transcript().display().to_string(),
        })
        .to_string();
        let elsewhere = self.root.join("elsewhere");
        for command in commands {
            let mut c = Command::new("sh");
            c.arg("-c")
                .arg(&command)
                .current_dir(&self.secretary)
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default());
            for (k, v) in self.settings["env"].as_object().into_iter().flatten() {
                if Some(k.as_str()) != without
                    && let Some(v) = v.as_str()
                {
                    c.env(k, v);
                }
            }
            let mut child = c
                .env("HOME", &elsewhere)
                .env("CLAUDE_CONFIG_DIR", elsewhere.join(".claude"))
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

    fn run(&self, tool: &str, input: Value) -> (i32, String) {
        self.run_without(tool, input, None)
    }

    fn read(&self, path: &Path) -> (i32, String) {
        self.run("Read", json!({"file_path": path.display().to_string()}))
    }

    fn grep(&self, folder: &Path) -> (i32, String) {
        self.run(
            "Grep",
            json!({"pattern": "x", "path": folder.display().to_string()}),
        )
    }

    /// `config set secretary_read_paths <value>` with `key`.
    fn name_paths(&self, key: &str, value: &str) -> Response {
        self.door.handle(
            Some(key),
            "config",
            json!({"action": "set", "key": "secretary_read_paths", "value": value, "project": null}),
            None,
            false,
        )
    }
}

/// Assert that `got` refuses (exit 2 naming S-24), for `what`.
fn refused(org: &Org, what: &str, got: (i32, String)) {
    assert!(
        got.0 == 2 && got.1.contains("S-24"),
        "{what} was not refused under S-24: exit {}, {}; settings: {}",
        got.0,
        got.1,
        org.text
    );
}

/// Assert that `got` lets the read run, for `what`.
fn let_through(org: &Org, what: &str, got: (i32, String)) {
    assert_eq!(
        got.0, 0,
        "{what} was refused: {}; settings: {}",
        got.1, org.text
    );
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
            "outside",
            "named",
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
        // The projects, written after makibad started: `p` is active, `q` archived.
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        w.conn()
            .execute_batch(
                "INSERT INTO projects (slug, display_name, status) VALUES ('p', 'p', 'active');
                 INSERT INTO projects (slug, display_name, status) VALUES ('q', 'q', 'archived');",
            )
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary_key = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        drop(w);
        Org {
            settings: serde_json::from_str(&text).unwrap(),
            text,
            door: Door::new(
                StateWriter::open(&state.join("state.db")).unwrap(),
                Arc::new(Stub::new()),
                "fake".into(),
            ),
            person,
            secretary_key,
            root,
            secretary,
            _knowledge: knowledge,
        }
    })
}

/// 1. A read of the person's own folder, or of a clone of a project that is not active, is
///    refused, by each reading tool.
#[test]
fn a_read_outside_every_place_is_refused() {
    let org = org();
    let outside = org.root.join("outside");
    let f = file(&outside.join("f"));
    refused(org, "a Read outside", org.read(&f));
    refused(org, "a Grep outside", org.grep(&outside));
    refused(
        org,
        "a Glob outside",
        org.run(
            "Glob",
            json!({"pattern": format!("{}/**", outside.display())}),
        ),
    );
    let q = file(&org.root.join("repos/q/f"));
    refused(org, "a Read of an archived project's clone", org.read(&q));
    // A climb out of the secretary's own folder.
    refused(
        org,
        "a Read that climbs out",
        org.read(&org.secretary.join("../outside/f")),
    );
}

/// 2. Each place the secretary owns is read, by Read and by Grep.
#[test]
fn each_place_the_secretary_owns_is_read() {
    let org = org();
    let transcript = org.transcript();
    let conversation = transcript.with_extension("");
    let places = [
        ("the active project's clone", org.root.join("repos/p")),
        ("its own folder", org.secretary.clone()),
        ("its memory folder", org.memory()),
        ("its temporary folder", org.env("TMPDIR")),
        ("the attachments", org.env("MAKIBA_ATTACHMENTS")),
        ("the knowledge folder", org.root.join("knowledge")),
        ("the workers folder", org.root.join("workers")),
        ("the docs folder", org.root.join("docs")),
        (
            "the conversation's folder",
            conversation.join("tool-results"),
        ),
    ];
    for (what, folder) in places {
        let f = file(&folder.join("seen.txt"));
        let_through(org, &format!("a Read in {what}"), org.read(&f));
        let_through(org, &format!("a Grep of {what}"), org.grep(&folder));
    }
}

/// 3. A path the person named is read; the secretary cannot name one, a key under a named folder
///    stays closed, and a set that leaves the path out closes it again.
#[test]
fn a_path_the_person_named_is_read_and_the_secretary_cannot_name_one() {
    let org = org();
    let named = org.root.join("named");
    let f = file(&named.join("f"));
    let state = org.root.join("state");
    let plain = file(&state.join("plain.txt"));
    let both = format!("{},{}", named.display(), state.display());
    let mine = org.name_paths(&org.secretary_key, &named.display().to_string());
    assert!(mine.is_err(), "the secretary named a path itself: {mine:?}");
    refused(org, "a Read the secretary named itself", org.read(&f));

    let set = org.name_paths(&org.person, &both);
    assert!(set.is_ok(), "the person's set was refused: {set:?}");
    let_through(org, "a Read of a named folder", org.read(&f));
    let_through(org, "a Read in a second named folder", org.read(&plain));
    refused(
        org,
        "a Read of state.db under a named folder",
        org.read(&state.join("state.db")),
    );
    refused(
        org,
        "a Grep of a named folder that holds state.db",
        org.grep(&state),
    );

    for bad in [
        "named".to_string(),
        format!("{}/../outside", named.display()),
    ] {
        let r = org.name_paths(&org.person, &bad);
        assert!(r.is_err(), "the value {bad:?} was taken: {r:?}");
    }
    let_through(org, "a Read after a refused set", org.read(&f));

    let cleared = org.name_paths(&org.person, "");
    assert!(
        cleared.is_ok(),
        "the person's clearing set was refused: {cleared:?}"
    );
    refused(org, "a Read of a path no longer named", org.read(&f));
}

/// 4. Without its scope, the hook lets no read through, not even of the secretary's own folder.
#[test]
fn without_its_scope_every_read_is_refused() {
    let org = org();
    let f = file(&org.secretary.join("notes.md"));
    refused(
        org,
        "a Read without the scope",
        org.run_without(
            "Read",
            json!({"file_path": f.display().to_string()}),
            Some(SCOPE_VAR),
        ),
    );
}

/// 5. The secretary's settings give Read, Grep and Glob the hook, and its launch names its scope:
///    the state.db, the repositories folder, makiba's folders and every denied place.
#[test]
fn the_secretarys_settings_hold_the_reading_tools_and_its_launch_names_its_scope() {
    let org = org();
    let role: Value = serde_json::from_str(
        &std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("roles/secretary/settings.json"),
        )
        .unwrap(),
    )
    .unwrap();
    for tool in ["Read", "Grep", "Glob"] {
        let held = role["hooks"]["PreToolUse"]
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
            .any(|c| c.ends_with(" hook secretary-boundary"));
        assert!(
            held,
            "roles/secretary/settings.json gives {tool} no secretary-boundary hook"
        );
    }
    let raw = org.settings["env"][SCOPE_VAR]
        .as_str()
        .unwrap_or_else(|| panic!("the settings name no {SCOPE_VAR}: {}", org.text));
    let scope: Value = serde_json::from_str(raw).unwrap();
    let path = |p: &Path| Value::String(p.display().to_string());
    assert_eq!(
        scope["state_db"],
        path(&org.root.join("state/state.db")),
        "{raw}"
    );
    assert_eq!(scope["repos"], path(&org.root.join("repos")), "{raw}");
    let places = scope["places"].as_array().cloned().unwrap_or_default();
    for p in ["workers", "docs", "knowledge"] {
        assert!(
            places.contains(&path(&org.root.join(p))),
            "{p} missing: {raw}"
        );
    }
    let deny = scope["deny"].as_array().cloned().unwrap_or_default();
    for d in [org.root.join("person.key"), org.root.join("state/state.db")] {
        assert!(
            deny.contains(&path(&d)),
            "{} missing from deny: {raw}",
            d.display()
        );
    }
}
