//! Issue 2101: a path the person names for the secretary (`secretary_read_paths`) is checked as
//! every other read list is (`read_scope::crossing`), and also for the folders `.ssh`, `.aws` and
//! `.docker` as a part. A named path whose spelling or resolved path has a credential-named part,
//! or that lies in a place no read list reaches (such as `~/.gnupg`), is left out of the
//! secretary's `allowRead` and of its file tools' places, and makibad prints a line naming why.
//! A named path without one is kept as before, even where nothing is there yet.
//!
//! `makibad` runs in this process (`MAKIBA_DOOR=none`) on a recording wrapper of the stand-in
//! base with the `fake` agent, with `HOME` a folder of the test's own; the person names the paths
//! through the door before the secretary's launch is prepared. The printed lines are read from a
//! run of this test binary in a child process (`--nocapture`), where makibad's standard error is
//! the process's own.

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
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

/// The variable that marks the run of this binary in a child process.
const CHILD: &str = "SECRETARY_NAMED_CREDENTIALS_CHILD";

/// The paths the person names, under the test's home, with the part each is refused for (`None`
/// for a path that is kept).
const NAMED: [(&str, Option<&str>); 8] = [
    ("work/.ssh/keys", Some(".ssh")),
    ("work/.aws", Some(".aws")),
    ("work/credentials.d", Some("credentials.d")),
    ("work/.npmrc", Some(".npmrc")),
    // A link to `work/.docker/cfg`: refused for its resolved path.
    ("work/link", Some(".docker")),
    (".gnupg/pub", Some("~/.gnupg")),
    ("work/notes", None),
    // Nothing is there: kept, as before.
    ("work/later", None),
];

/// Names a part of a path in a read list must not have (the names `read_scope` refuses).
const CREDENTIAL_NAMES: [&str; 10] = [
    ".ssh",
    ".aws",
    ".docker",
    ".netrc",
    "_netrc",
    ".npmrc",
    ".pypirc",
    ".bunfig.toml",
    ".git-credentials",
    ".pgpass",
];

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

impl Org {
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

/// The test's home folder of `root`.
fn home_of(root: &Path) -> PathBuf {
    root.join("home")
}

fn org() -> &'static Org {
    static ORG: OnceLock<Org> = OnceLock::new();
    ORG.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let state = root.join("state");
        let home = home_of(&root);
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
        for f in [
            "work/.ssh/keys/id",
            "work/.aws/c",
            "work/credentials.d/c",
            "work/.npmrc",
            "work/.docker/cfg/c",
            "work/notes/n",
            ".gnupg/pub/k",
        ] {
            file(&home.join(f));
        }
        std::os::unix::fs::symlink(home.join("work/.docker/cfg"), home.join("work/link")).unwrap();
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
            let value: Vec<String> = NAMED
                .iter()
                .map(|(n, _)| home.join(n).display().to_string())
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

/// 1. No named path with a credential-named part (as named, or resolved through a link), nor one
///    in `~/.gnupg`, is in the secretary's `allowRead`, and no entry of it has such a part below
///    home.
#[test]
fn a_named_path_with_a_credential_part_is_not_in_allow_read() {
    let org = org();
    let allow = org.allow();
    let refused = NAMED
        .iter()
        .filter(|(_, part)| part.is_some())
        .map(|(n, _)| org.home.join(n))
        .chain([org.home.join("work/.docker/cfg")]);
    for p in refused {
        assert!(
            !allow.iter().any(|a| a.starts_with(&p)),
            "allowRead reopens the named path {}: {}",
            p.display(),
            org.text
        );
    }
    for a in &allow {
        let below = a.strip_prefix(&org.home).unwrap_or(a);
        for c in below.components() {
            let n = c.as_os_str().to_string_lossy();
            assert!(
                !CREDENTIAL_NAMES.contains(&n.as_ref())
                    && !n.starts_with(".yarnrc")
                    && !n.starts_with("credentials"),
                "allowRead {} has the credential-named part {n}: {}",
                a.display(),
                org.text
            );
        }
        assert!(
            !a.starts_with(org.home.join(".gnupg")),
            "allowRead {} lies in ~/.gnupg: {}",
            a.display(),
            org.text
        );
    }
}

/// 2. A named path without such a part is kept, also where nothing is there yet.
#[test]
fn a_named_path_without_one_is_kept_as_before() {
    let org = org();
    let allow = org.allow();
    for (n, _) in NAMED.iter().filter(|(_, part)| part.is_none()) {
        let p = org.home.join(n);
        assert!(
            allow.contains(&p),
            "allowRead lacks the named path {}: {}",
            p.display(),
            org.text
        );
    }
}

/// 3. The secretary's file tools refuse a file under a refused named path too, under S-24, and
///    still read one under a kept named path.
#[test]
fn the_file_tools_refuse_it_too() {
    let org = org();
    for f in [
        "work/.ssh/keys/id",
        "work/credentials.d/c",
        "work/link/c",
        ".gnupg/pub/k",
    ] {
        let f = org.home.join(f);
        let (code, err) = org.read(&f);
        assert!(
            code == 2 && err.contains("S-24"),
            "a Read of {} was not refused under S-24: exit {code}, {err}",
            f.display()
        );
    }
    let f = org.home.join("work/notes/n");
    let (code, err) = org.read(&f);
    assert_eq!(code, 0, "a Read of {} was refused: {err}", f.display());
}

/// The secretary's launch, prepared in a child run of this binary: outside the child, nothing.
#[test]
fn launch_in_child() {
    if std::env::var_os(CHILD).is_some() {
        let _ = org().allow();
    }
}

/// 4. makibad prints a line for each refused named path that names the part (or the place) it is
///    refused for, and none for a kept one.
#[test]
fn the_launch_prints_a_line_naming_each_part() {
    if std::env::var_os(CHILD).is_some() {
        return;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "launch_in_child",
            "--exact",
            "--test-threads=1",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "the child run failed:\n{stdout}\n{stderr}"
    );
    let lines: Vec<&str> = stderr
        .lines()
        .filter(|l| l.starts_with("makibad: read scope: "))
        .collect();
    let named = |n: &str| format!("/home/{n} left out:");
    for (n, part) in NAMED {
        let line = lines.iter().find(|l| l.contains(&named(n)));
        match part {
            Some(part) => {
                let line = line.unwrap_or_else(|| {
                    panic!("no line says the named path ~/{n} was left out:\n{stderr}")
                });
                assert!(
                    line.contains(part),
                    "the line for ~/{n} does not name {part}: {line}"
                );
            }
            None => assert!(
                line.is_none(),
                "the kept path ~/{n} was said to be left out: {}",
                line.unwrap()
            ),
        }
    }
}
