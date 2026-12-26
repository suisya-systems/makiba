//! Shared test helpers (M0-3). `base()` returns the stand-in by default. With
//! `MAKIBA_TEST_REAL_BASE=1` it starts the real base in a place of its own and stops only that,
//! when the returned value is dropped.
#![allow(dead_code)]

pub mod exe;
pub mod issue_authors;
pub mod local;
pub mod makibad;
pub mod stand_in;

use makiba::base::stub::Stub;
use makiba::base::version::checked_hello;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, Detail, EventStream, LaunchSpec, Terminal, TerminalRef,
};
use makiba::base::{BlockKind, State, Status};
use std::collections::BTreeMap;
use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// The variables that say where the configuration of the person's codex is (Issue 2656).
pub const CODEX_PLACES: [&str; 2] = ["CODEX_HOME", "MAKIBA_CODEX_SYSTEM_DIR"];

/// Issue 2656: makibad asks a codex that has a configuration for its tool servers, which most
/// stand-in codexes cannot answer. So no test sees the codex of the machine it runs on, unless it
/// makes a home of its own and removes `CODEX_PLACES`.
extern "C" fn apart_from_the_machines_codex() {
    for v in CODEX_PLACES {
        // SAFETY: the system calls this before `main`, while the process has one thread.
        unsafe { std::env::set_var(v, "/nonexistent/makiba-test-codex") };
    }
}

/// What the system calls when a test binary starts. The macOS name is from documentation.
#[used]
#[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
#[cfg_attr(not(target_os = "macos"), unsafe(link_section = ".init_array"))]
static AT_START: extern "C" fn() = apart_from_the_machines_codex;

/// The line the fixture's terminal prints.
pub const LINE: &str = "makiba-fixture-line";

pub fn real_wanted() -> bool {
    std::env::var("MAKIBA_TEST_REAL_BASE").as_deref() == Ok("1")
}

/// Where a real base lives for one test run. Nothing here is a person's own place.
#[derive(Debug, Clone)]
pub struct Place {
    pub session: String,
    pub root: PathBuf,
    pub config_home: PathBuf,
    pub state_home: PathBuf,
    pub runtime_dir: PathBuf,
}

impl Place {
    pub fn folders(&self) -> Vec<&Path> {
        vec![
            &self.root,
            &self.config_home,
            &self.state_home,
            &self.runtime_dir,
        ]
    }
}

/// The base a test uses, with its place (`None` for the stand-in).
pub struct Fixture {
    base: Box<dyn Base>,
    pub place: Option<Place>,
}

impl Deref for Fixture {
    type Target = dyn Base;
    fn deref(&self) -> &(dyn Base + 'static) {
        &*self.base
    }
}

pub fn base() -> Fixture {
    if real_wanted() {
        let real = Real::start();
        let place = Some(real.place.clone());
        Fixture {
            base: Box::new(real),
            place,
        }
    } else {
        Fixture {
            base: Box::new(Stub::scripted(&[LINE])),
            place: None,
        }
    }
}

/// A base that runs the argv it is given (the stand-in does not): the real base when wanted,
/// otherwise `local::Local`. For tests that need a program to behave, such as the test agent.
pub fn running_base() -> Fixture {
    if real_wanted() {
        return base();
    }
    Fixture {
        base: Box::new(local::Local::new()),
        place: None,
    }
}

/// Read the `status` object of `hc get --json`, wherever it sits.
fn find_status(v: &serde_json::Value) -> Option<Status> {
    let status = find_status_value(v)?;
    let state = match status.get("state")?.as_str()? {
        "idle" => State::Idle,
        "working" => State::Working,
        "blocked" => State::Blocked,
        "done" => State::Done,
        "error" => State::Error,
        _ => return None,
    };
    let kind = match status.get("kind").and_then(|k| k.as_str()) {
        Some("permission") => Some(BlockKind::Permission),
        Some("question") => Some(BlockKind::Question),
        Some("auth") => Some(BlockKind::Auth),
        _ => None,
    };
    let msg = status.get("msg").and_then(|m| m.as_str()).map(String::from);
    Some(Status { state, kind, msg })
}

fn find_status_value(v: &serde_json::Value) -> Option<&serde_json::Value> {
    match v {
        serde_json::Value::Object(m) => m
            .get("status")
            .filter(|s| s.get("state").is_some())
            .or_else(|| m.values().find_map(find_status_value)),
        _ => None,
    }
}

/// The folders a person's own base would use, as the base reads them when no place is given.
pub fn persons_folders() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let pick =
        |var: &str, fallback: PathBuf| std::env::var_os(var).map(PathBuf::from).unwrap_or(fallback);
    vec![
        pick("XDG_CONFIG_HOME", home.join(".config")).join("herdr-core"),
        pick("XDG_STATE_HOME", home.join(".local/state")).join("herdr-core"),
        pick("XDG_RUNTIME_DIR", PathBuf::from("/tmp")).join("herdr-core"),
    ]
}

/// A cheap fingerprint of folders: every path, its size and its modification time.
pub fn snapshot(folders: &[PathBuf]) -> Vec<String> {
    fn walk(p: &Path, out: &mut Vec<String>) {
        let Ok(meta) = fs::symlink_metadata(p) else {
            out.push(format!("{} absent", p.display()));
            return;
        };
        out.push(format!(
            "{} {} {:?}",
            p.display(),
            meta.len(),
            meta.modified().ok()
        ));
        if meta.is_dir() {
            let mut kids: Vec<_> = fs::read_dir(p)
                .map(|d| d.flatten().map(|e| e.path()).collect())
                .unwrap_or_default();
            kids.sort();
            for k in kids {
                walk(&k, out);
            }
        }
    }
    let mut out = Vec::new();
    for f in folders {
        walk(f, &mut out);
    }
    out
}

pub fn unsupported(what: &str) -> BaseError {
    BaseError::Other(Detail {
        kind: "unsupported".into(),
        message: format!("{what} is not part of the test fixture's real base (M1 builds it)"),
        hint: None,
    })
}

/// The folder a real base's short place is made under (Issue 2550). hc refuses a socket path over
/// `sun_path`, and its count was 16 bytes more than the path the tests build (seen on Linux:
/// `<tmp>/m/0/run/herdr-core/<session>.sock` counted 113 bytes at a 56-byte tmp and a 16-byte
/// session). On macOS the temporary folder is a long path under `/var/folders` and the session
/// holds a longer pid, so over 103 bytes even in a short root; `/tmp` is short there. That `/tmp`
/// fits rests on that arithmetic and was not measured on a Mac (the 115 bytes of the first macOS
/// run, Issue 2530, fit it). `/tmp` is shared, so the folder is `/tmp/mk<uid>`, made 0700, and
/// `make_short_root` makes its `m` under it: two users of one machine do not meet. Elsewhere the
/// temporary folder is the parent, and the folder is `mk<uid>` under it as well, so that a shared
/// `/tmp` on Linux does not make two users meet either. Where a launch's folder in a state folder
/// there is over Claude Code's limit (Issue 2663), as in makibad's local acceptance check, `/tmp`
/// is the parent on Linux too, unless the folder cannot be made there (a worker's sandbox).
pub fn short_tmp() -> PathBuf {
    let shared = Path::new("/tmp");
    if cfg!(target_os = "macos") {
        return own_short_folder(shared).unwrap_or_else(|e| panic!("{e}"));
    }
    let own = own_short_folder(&std::env::temp_dir()).unwrap_or_else(|e| panic!("{e}"));
    let real = own.canonicalize().expect("resolve the short folder");
    // The root `make_short_root` makes, its number of up to two digits, as the state folder.
    if makiba::agents::claude_code::own_tmp_limit().fits(&real.join("m/00/tmp/1")) {
        return own;
    }
    own_short_folder(shared).unwrap_or(own)
}

/// `<parent>/mk<uid>`, made where it is missing: a folder of this user, not a link, that others
/// cannot write, or why there is none.
fn own_short_folder(parent: &Path) -> Result<PathBuf, String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let own = parent.join(format!("mk{uid}"));
    // not an executable: a folder only its user may enter
    match fs::DirBuilder::new().mode(0o700).create(&own) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("cannot make {}: {e}", own.display())),
    }
    let meta =
        fs::symlink_metadata(&own).map_err(|e| format!("cannot read {}: {e}", own.display()))?;
    if meta.is_dir() && meta.uid() == uid && meta.mode() & 0o022 == 0 {
        Ok(own)
    } else {
        Err(format!(
            "{} is not a folder of this user that others cannot write",
            own.display()
        ))
    }
}

/// The number of the next real base this test process starts: each `Real::start` gets a session
/// and a place of its own, so tests that run at once never share a base (#477).
static NEXT_PLACE: AtomicU64 = AtomicU64::new(0);

/// The real base for tests: `hc` run in a place of its own. A test helper only; the real
/// implementation is `src/base/herdr.rs`, built in M1. Flags follow scripts/probes/lib.sh.
pub struct Real {
    hc: PathBuf,
    pub place: Place,
    terminals: Mutex<Vec<String>>,
}

impl Real {
    pub fn start() -> Real {
        let hc = std::env::var_os("HC_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("hc"));
        let pid = std::process::id();
        let n = NEXT_PLACE.fetch_add(1, Ordering::Relaxed);
        let root = makiba::base::socket_len::make_short_root(&short_tmp())
            .expect("make the place's short root");
        let place = Place {
            session: format!("makiba-test-{pid}-{n}"),
            config_home: root.join("config"),
            state_home: root.join("state"),
            runtime_dir: root.join("run"),
            root,
        };
        for d in [&place.config_home, &place.state_home, &place.runtime_dir] {
            fs::create_dir_all(d.join("herdr-core")).expect("make the place's folders");
        }
        fs::write(
            place.config_home.join("herdr-core/config.toml"),
            "notes = false\n",
        )
        .expect("write the place's config");
        let real = Real {
            hc,
            place,
            terminals: Mutex::new(Vec::new()),
        };
        // Refuse a base that is not the pinned one before anything is started.
        real.hello().expect("the real base is the pinned release");
        real
    }

    fn command(&self) -> Command {
        let mut c = Command::new(&self.hc);
        for v in [
            "HC_SOCKET",
            "HC_SCOPE",
            "HC_TERMINAL_ID",
            "HC_TERMINAL_SOCKET",
        ] {
            c.env_remove(v);
        }
        c.env("HC_SESSION", &self.place.session)
            .env("XDG_CONFIG_HOME", &self.place.config_home)
            .env("XDG_STATE_HOME", &self.place.state_home)
            .env("XDG_RUNTIME_DIR", &self.place.runtime_dir);
        c
    }

    fn run(&self, args: &[&str]) -> Result<Output, BaseError> {
        self.command().args(args).output().map_err(|e| {
            BaseError::Unavailable(Detail {
                kind: "spawn".into(),
                message: format!("cannot run {}: {e}", self.hc.display()),
                hint: Some("set HC_BIN".into()),
            })
        })
    }

    fn fail(kind: &str, out: &Output) -> BaseError {
        BaseError::Other(Detail {
            kind: kind.into(),
            message: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            hint: None,
        })
    }
}

impl Drop for Real {
    /// Stops only this place's base: the session is ours, so `server stop` reaches nothing else,
    /// and the root it removes is this base's own, not another test's.
    fn drop(&mut self) {
        assert!(self.place.session.starts_with("makiba-test-"));
        for t in self.terminals.lock().unwrap().iter() {
            let _ = self.run(&["kill", t]);
            let _ = self.run(&["rm", t]);
        }
        let _ = self.run(&["server", "stop"]);
        let _ = fs::remove_dir_all(&self.place.root);
    }
}

impl Base for Real {
    fn name(&self) -> &'static str {
        "herdr-core"
    }

    fn hello(&self) -> Result<BaseInfo, BaseError> {
        checked_hello(|| {
            let out = self.run(&["--version"])?;
            let text = String::from_utf8_lossy(&out.stdout).to_string();
            let version = text
                .split_whitespace()
                .find(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit()))
                .unwrap_or("")
                .to_string();
            Ok(BaseInfo {
                name: "herdr-core".into(),
                version,
            })
        })
    }

    fn launch(&self, spec: &LaunchSpec) -> Result<TerminalRef, BaseError> {
        let cwd = spec.cwd.to_string_lossy().to_string();
        let mut args: Vec<String> = ["run", "--bg", "--no-parent", "--name"]
            .map(String::from)
            .into();
        args.extend([spec.name.clone(), "--cwd".into(), cwd, "--".into()]);
        if !spec.unset.is_empty() || !spec.env.is_empty() {
            args.push("env".into());
            args.extend(
                spec.unset
                    .iter()
                    .flat_map(|v| ["-u".to_string(), v.clone()]),
            );
            args.extend(spec.env.iter().map(|(k, v)| format!("{k}={v}")));
        }
        args.extend(spec.argv.iter().cloned());
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = self.run(&refs)?;
        if !out.status.success() {
            return Err(Self::fail("launch", &out));
        }
        self.terminals.lock().unwrap().push(spec.name.clone());
        Ok(TerminalRef(spec.name.clone()))
    }

    fn list(&self) -> Result<Vec<Terminal>, BaseError> {
        Err(unsupported("list"))
    }

    fn get(&self, t: &TerminalRef) -> Result<Terminal, BaseError> {
        let out = self.run(&["get", "--json", &t.0])?;
        if !out.status.success() {
            return Err(BaseError::NotFound(Detail {
                kind: "terminal".into(),
                message: String::from_utf8_lossy(&out.stderr).trim().to_string(),
                hint: None,
            }));
        }
        Ok(Terminal {
            id: t.clone(),
            name: t.0.clone(),
            tags: BTreeMap::new(),
            status: serde_json::from_slice(&out.stdout)
                .ok()
                .and_then(|v| find_status(&v)),
            turn: None,
            alive: true,
            replaced: false,
            exit_code: None,
        })
    }

    fn read(&self, t: &TerminalRef, lines: usize) -> Result<Vec<String>, BaseError> {
        let n = lines.to_string();
        let out = self.run(&["read", "--lines", &n, &t.0])?;
        if !out.status.success() {
            return Err(Self::fail("read", &out));
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(String::from)
            .collect())
    }

    fn keys(&self, t: &TerminalRef, keys: &[&str]) -> Result<(), BaseError> {
        let mut args = vec!["keys", t.0.as_str()];
        args.extend(keys);
        let out = self.run(&args)?;
        if out.status.success() {
            Ok(())
        } else {
            Err(Self::fail("keys", &out))
        }
    }

    fn send(&self, t: &TerminalRef, text: &str, _only_if_idle: bool) -> Result<(), BaseError> {
        let out = self.run(&["send", &t.0, text])?;
        if out.status.success() {
            Ok(())
        } else {
            Err(Self::fail("send", &out))
        }
    }

    fn end(&self, t: &TerminalRef) -> Result<(), BaseError> {
        let _ = self.run(&["kill", &t.0])?;
        let out = self.run(&["rm", &t.0])?;
        if !out.status.success() {
            return Err(Self::fail("end", &out));
        }
        self.terminals.lock().unwrap().retain(|n| n != &t.0);
        Ok(())
    }

    fn events(&self) -> Result<EventStream, BaseError> {
        Err(unsupported("events"))
    }

    fn start(&self) -> Result<(), BaseError> {
        Ok(()) // the first `hc run` starts the place's core
    }

    fn worker_denies(&self) -> BaseDenies {
        BaseDenies::default()
    }
}
