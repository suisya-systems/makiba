//! Issue 2032: the secretary's Bash reads are held by its sandbox. The settings `makibad` writes
//! for the secretary's launch deny the home folder, `/mnt` and the private places (`denyRead`,
//! every entry the role denied kept) and reopen (`allowRead`) only the secretary's places: its
//! folder, temporary folder, memory folder and the attachments, makiba's share, workers, docs and
//! knowledge folders, the repositories folder, the GitHub CLI's configuration, Claude Code's shell
//! snapshots and this conversation's folder, the build tools, and the paths the person named.
//! A named path that holds or lies in a denied place, lies under `/mnt` or holds a character the
//! sandbox reads as a pattern is not reopened. The hook `secretary-boundary` still lets the file
//! tools read the secretary's places: the broad deny of home is not one of its own denies.
//!
//! What CI cannot show, Claude Code's sandbox applying the lists to Bash, is the mechanism probe
//! P-1995 measured for workers (`read_scope::FLOOR`).
//!
//! `makibad` runs in this process (`MAKIBA_DOOR=none`) on a recording wrapper of the stand-in
//! base with the `fake` agent, with `HOME` a folder of the test's own. The person names the paths
//! through the door before the secretary's launch is prepared.

mod common;

use common::makibad;
use makiba::agents::read_scope::MOUNT_ROOT;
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

/// The variable of the secretary's settings that holds the file tools' read scope.
const SCOPE_VAR: &str = "MAKIBA_SECRETARY_READS";

/// The characters Claude Code's sandbox reads as a pattern in a path entry.
const WILD: [char; 4] = ['*', '?', '[', ']'];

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

/// The organization: its scratch root, the test's home folder, the secretary's folder and the
/// settings of its launch.
struct Org {
    root: PathBuf,
    home: PathBuf,
    secretary: PathBuf,
    settings: Value,
    text: String,
    _knowledge: makibad::Knowledge,
}

/// A file at `path`, with its folders.
fn file(path: &Path) -> PathBuf {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "x\n").unwrap();
    path.to_path_buf()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// Claude Code's project folder name for a path: every character that is not an ASCII letter or
/// digit becomes `-`.
fn slug(p: &Path) -> String {
    p.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Two paths under this system's mount root (macOS: Issue 2617), the second by a pattern.
const MOUNTED: [&str; 2] = if cfg!(target_os = "macos") {
    ["/Volumes/x", "/Volume*/x"]
} else {
    ["/mnt/x", "/mn*/x"]
};

/// The paths the person names, each relative to `home` unless absolute.
const NAMED: [&str; 9] = [
    "notes",
    ".config",
    ".ssh/k",
    ".aws/c",
    ".docker/d",
    MOUNTED[0],
    ".ss[h]/k",
    ".a?s",
    MOUNTED[1],
];

impl Org {
    /// A `denyRead` spelling as a path, `~` in the test's home.
    fn spelled(&self, entry: &str) -> PathBuf {
        match entry.strip_prefix("~/") {
            Some(rest) => self.home.join(rest),
            None if entry == "~" => self.home.clone(),
            None => PathBuf::from(entry),
        }
    }

    /// A named path of `NAMED` as written.
    fn named(&self, n: &str) -> PathBuf {
        if n.starts_with('/') {
            PathBuf::from(n)
        } else {
            self.home.join(n)
        }
    }

    fn deny(&self) -> Vec<String> {
        strings(&self.settings["sandbox"]["filesystem"]["denyRead"])
    }

    /// The settings' `allowRead`, which must not be empty.
    fn allow(&self) -> Vec<PathBuf> {
        let allow: Vec<PathBuf> = strings(&self.settings["sandbox"]["filesystem"]["allowRead"])
            .iter()
            .map(PathBuf::from)
            .collect();
        assert!(
            !allow.is_empty(),
            "the secretary's settings reopen nothing (no allowRead): {}",
            self.text
        );
        allow
    }

    /// The file tools' scope the settings name.
    fn scope(&self) -> Value {
        let raw = self.settings["env"][SCOPE_VAR]
            .as_str()
            .unwrap_or_else(|| panic!("the settings name no {SCOPE_VAR}: {}", self.text));
        serde_json::from_str(raw).unwrap()
    }

    /// Run every `secretary-boundary` command the settings give the Read tool on a Read of
    /// `path`, with the settings' `env` but `TMPDIR`: the first exit other than 0, with its
    /// standard error, or 0 when all let it through.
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
            "repos/p",
            "home",
        ] {
            std::fs::create_dir_all(root.join(f)).unwrap();
        }
        for d in [".cargo/bin", ".claude/shell-snapshots"] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        for f in [
            ".config/gh/hosts.yml",
            ".ssh/k",
            ".aws/c",
            ".docker/d",
            "private/f",
            "notes/n",
        ] {
            file(&home.join(f));
        }
        file(&root.join("repos/p/README"));
        file(&root.join("workers/seen.txt"));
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
            w.conn()
                .execute(
                    "INSERT INTO projects (slug, display_name, status) VALUES ('p', 'p', 'active')",
                    [],
                )
                .unwrap();
            let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
            let value: Vec<String> = NAMED
                .iter()
                .map(|n| {
                    if n.starts_with('/') {
                        n.to_string()
                    } else {
                        home.join(n).display().to_string()
                    }
                })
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
        let path = state.join(format!("settings/secretary-{spawn}.json"));
        let text =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        Org {
            settings: serde_json::from_str(&text).unwrap(),
            text,
            root,
            home,
            secretary,
            _knowledge: knowledge,
        }
    })
}

/// 1. The home folder, `/mnt` and the private places are denied, and every entry the role's
///    settings denied still is.
#[test]
fn the_secretarys_sandbox_denies_home_mnt_and_the_private_places() {
    let org = org();
    let deny = org.deny();
    let home = org.home.display().to_string();
    for broad in [home.as_str(), MOUNT_ROOT, "~/.ssh", "~/.aws", "~/.docker"] {
        assert!(
            deny.iter().any(|d| d == broad),
            "denyRead does not name {broad}: {}",
            org.text
        );
    }
    let role: Value = serde_json::from_str(
        &std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("roles/secretary/settings.json"),
        )
        .unwrap(),
    )
    .unwrap();
    for entry in strings(&role["sandbox"]["filesystem"]["denyRead"]) {
        assert!(deny.contains(&entry), "denyRead lost {entry}: {}", org.text);
    }
    let _ = org.allow();
}

/// 2. Each of the secretary's places is reopened, the clone's folder among them (so `cat`,
///    `grep -rn` and `sed -n` of a clone's file read), and the path the person named.
#[test]
fn each_place_of_the_secretary_is_reopened() {
    let org = org();
    let allow = org.allow();
    let state = org.root.join("state");
    let tmp_dirs: Vec<PathBuf> = std::fs::read_dir(state.join("tmp"))
        .map(|r| r.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    assert!(
        tmp_dirs.iter().any(|t| allow.contains(t)),
        "allowRead lacks the launch's temporary folder (one of {tmp_dirs:?}): {}",
        org.text
    );
    let want = [
        org.secretary.clone(),
        state.join("memory").join(slug(&org.secretary)),
        state.join("attachments"),
        org.root.join("share"),
        org.root.join("workers"),
        org.root.join("docs"),
        org.root.join("knowledge"),
        org.root.join("repos"),
        org.home.join(".config/gh"),
        org.home.join(".claude/shell-snapshots"),
        org.root.join("claude/projects").join(slug(&org.secretary)),
        org.home.join(".cargo/bin"),
        org.home.join("notes"),
    ];
    for w in &want {
        assert!(
            allow.contains(w),
            "allowRead lacks {}: {}",
            w.display(),
            org.text
        );
    }
}

/// 3. No entry reopens a broad deny, lies under `/mnt`, meets another deny, or covers a folder of
///    the person's that no one named.
#[test]
fn no_entry_reopens_a_deny_or_the_persons_other_folders() {
    let org = org();
    let allow = org.allow();
    let deny = org.deny();
    let home = org.home.display().to_string();
    for a in &allow {
        assert!(a.is_absolute(), "allowRead {} is not absolute", a.display());
        assert!(
            !org.home.starts_with(a) && !Path::new(MOUNT_ROOT).starts_with(a),
            "allowRead {} reopens a broad deny: {}",
            a.display(),
            org.text
        );
        assert!(
            !a.starts_with(MOUNT_ROOT),
            "allowRead {} lies under {MOUNT_ROOT}",
            a.display()
        );
        assert!(
            !org.home.join("private/f").starts_with(a),
            "allowRead {} reopens a folder of the person's: {}",
            a.display(),
            org.text
        );
        for d in deny.iter().filter(|d| **d != home && *d != MOUNT_ROOT) {
            let d = org.spelled(d);
            assert!(
                !a.starts_with(&d) && !d.starts_with(a),
                "allowRead {} meets denyRead {}: {}",
                a.display(),
                d.display(),
                org.text
            );
        }
    }
}

/// 4. A named path that holds a denied place, lies in a private place, lies under `/mnt` or holds
///    a pattern character is not reopened, and no entry holds a pattern character.
#[test]
fn a_named_path_that_would_reopen_a_deny_is_left_out() {
    let org = org();
    let allow = org.allow();
    for n in NAMED.iter().filter(|n| **n != "notes") {
        let p = org.named(n);
        assert!(
            !allow.contains(&p),
            "allowRead reopens the named path {}: {}",
            p.display(),
            org.text
        );
    }
    for a in &allow {
        assert!(
            !a.to_string_lossy().contains(WILD),
            "allowRead {} holds a pattern character: {}",
            a.display(),
            org.text
        );
    }
}

/// 5. The file tools' scope keeps its specific denies but not the broad deny of home, and the
///    hook still lets a Read of a clone's file and of the workers folder through, while it refuses
///    a folder of the person's.
#[test]
fn the_file_tools_still_read_the_secretarys_places() {
    let org = org();
    let _ = org.allow();
    let scope = org.scope();
    let deny: Vec<PathBuf> = strings(&scope["deny"]).iter().map(PathBuf::from).collect();
    assert!(
        !deny.contains(&org.home),
        "the file tools' scope denies the home folder: {}",
        org.text
    );
    for d in [
        PathBuf::from(MOUNT_ROOT),
        org.home.join(".ssh"),
        org.home.join(".aws"),
        org.home.join(".docker"),
        org.root.join("person.key"),
        org.root.join("state/state.db"),
    ] {
        assert!(
            deny.contains(&d),
            "the file tools' scope lacks the deny {}: {}",
            d.display(),
            org.text
        );
    }
    for f in [
        org.root.join("repos/p/README"),
        org.root.join("workers/seen.txt"),
    ] {
        let (code, err) = org.read(&f);
        assert_eq!(code, 0, "a Read of {} was refused: {err}", f.display());
    }
    let (code, err) = org.read(&org.home.join("private/f"));
    assert!(
        code == 2 && err.contains("S-24"),
        "a Read of the person's folder was not refused under S-24: exit {code}, {err}"
    );
}
