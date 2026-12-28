//! Starting `makibad` in a test (Issue 312). Every test that starts `makibad`, in its own process
//! or as the `makiba` binary, does it through this module, so that `MAKIBA_KNOWLEDGE_DIR` names a
//! temporary folder of the test's own and never falls back to the person's `~/makiba-knowledge`
//! (whose `raw/` notes would launch the curator and could be written to).
//!
//! - In process: `run`, `run_with` and `run_until` stand for `makiba::daemon::*`. The first call
//!   in a test process sets the variable, once, to a folder of that process; a test that needs a
//!   folder of its own (with notes) holds `use_knowledge` while its daemon runs, under the lock
//!   that serializes its environment. A start with the variable unset, or set by anything but this
//!   module, panics with `MISSING` before the daemon starts.
//! - The binary: `daemon(root)` and `up(root)` give a `Makibad`, a command that already sets the
//!   variable to `<root>/knowledge`. Every way it runs (`spawn`, `output`, `status`) first checks
//!   that the command itself sets the variable (an inherited value may be the person's own) and
//!   panics with `MISSING` otherwise, so an `env_clear` or `env_remove` is caught.
//!
//! - The binary does not inherit `MAKIBA_MERGE_APPROVAL_MODE` from the test's process, which on a
//!   machine that runs `makibad` holds the person's mode (Issue 637): `Makibad` removes it, and a
//!   test that wants a mode sets it on the command (`env`, `envs`, `with`), which wins.
//!
//! - Both keep the launches' short temporary folders (Issue 2663) in a folder of the test process's
//!   own, `short_tmp_root`, not in the real `mk-<uid>` of the system's shared temporary folder,
//!   which a worker's sandbox may not make. A test that names a short root itself wins.
//!
//! The check lives here, in the tests; `makibad` resolves the folder as before.
//!
//! No start through this module uses the share folder of the makiba installed on the machine
//! (Issue 2759), where `makibad` would write its rules and repoint the links agents' hooks and
//! commands start through. Installed is `.local/share/makiba` under this user's home by the
//! password database. Where the database does not answer (macOS, in an agent's command), the home
//! is `HOME` as it was at the first use. A start that would resolve there, from the test's
//! environment (in process) or from the command's (the binary), has `MAKIBA_SHARE_DIR` taken away,
//! then `XDG_DATA_HOME`, and gets a folder of the test process's own if it still leads there.
//! A folder the test names that is another one stays. A makiba installed elsewhere, by
//! `MAKIBA_SHARE_DIR` or `XDG_DATA_HOME`, is not recognized.

use makiba::base::Base;
use makiba::daemon::delivery::Delivery;
use std::ffi::{CStr, OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// The variable `makibad` reads the knowledge folder from.
pub const KNOWLEDGE_ENV: &str = makiba::daemon::curator::KNOWLEDGE_ENV;

/// The failure of a start without the variable.
pub const MISSING: &str = "a test that starts makibad sets MAKIBA_KNOWLEDGE_DIR to a temporary \
folder of its own: start makibad through tests/common/makibad.rs (daemon, up, run, run_with, \
run_until; use_knowledge for a folder of the test's own)";

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
/// The merge approval mode's variable, which the binary does not inherit (Issue 637).
const MODE_ENV: &str = makiba::daemon::gate::MODE_ENV;

/// This process's knowledge folder, made and set once.
static PROCESS: OnceLock<PathBuf> = OnceLock::new();
/// The folder a `use_knowledge` holds, if any.
static ACTIVE: Mutex<Option<PathBuf>> = Mutex::new(None);

/// The knowledge folder of this test process: `<target tmp>/makiba-knowledge-<pid>`, empty at
/// first, and set as `MAKIBA_KNOWLEDGE_DIR` the first time it is asked for.
pub fn process_knowledge() -> &'static Path {
    PROCESS.get_or_init(|| {
        let base = option_env!("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let dir = base.join(format!("makiba-knowledge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("make the test process's knowledge folder");
        // SAFETY: once per process, before any daemon of this module runs in it.
        unsafe {
            std::env::set_var(KNOWLEDGE_ENV, &dir);
            std::env::set_var(SHORT_TMP_ENV, short_tmp_root());
        }
        dir
    })
}

/// The variable `makibad` reads the short root from (Issue 2663).
const SHORT_TMP_ENV: &str = makiba::agents::read_scope::SHORT_TMP_VAR;

/// This process's short root, once asked for.
static SHORT_ROOT: OnceLock<PathBuf> = OnceLock::new();

/// This process's short root, `<tmp>/t<pid>`, which `makibad` makes when a launch needs it and this
/// process removes when it exits (one that is killed leaves it). `<tmp>` is the temporary folder
/// where a launch's folder there fits Claude Code's limit, and `/tmp` only where it does not, as
/// under macOS's default `/var/folders`.
fn short_tmp_root() -> &'static Path {
    SHORT_ROOT.get_or_init(|| {
        let name = format!("t{}", std::process::id());
        let tmp = std::env::temp_dir();
        let own = tmp.canonicalize().unwrap_or(tmp).join(&name);
        let limit = makiba::agents::claude_code::own_tmp_limit();
        // SAFETY: the handler is a plain function, and touches only `SHORT_ROOT` and the disk.
        unsafe { libc::atexit(remove_short_root) };
        if limit.fits(&own.join("XXXXXX")) {
            own
        } else {
            Path::new("/tmp").join(name)
        }
    })
}

extern "C" fn remove_short_root() {
    if let Some(root) = SHORT_ROOT.get() {
        let _ = std::fs::remove_dir_all(root);
    }
}

/// The variables `makibad` resolves the share folder from, besides `HOME`.
const SHARE_ENV: &str = "MAKIBA_SHARE_DIR";
const DATA_ENV: &str = "XDG_DATA_HOME";

/// The home of this user by the password database, not by `HOME`.
fn passwd_home() -> Option<PathBuf> {
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: `passwd` is plain data, filled by the call.
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found = std::ptr::null_mut();
    // SAFETY: the buffer outlives the reading of `pw_dir`, and its length is given.
    let rc = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut pw,
            buf.as_mut_ptr(),
            buf.len(),
            &mut found,
        )
    };
    if rc != 0 || found.is_null() || pw.pw_dir.is_null() {
        return None;
    }
    // SAFETY: a found entry has its home folder, a string in `buf`.
    let dir = unsafe { CStr::from_ptr(pw.pw_dir) };
    (!dir.to_bytes().is_empty()).then(|| OsStr::from_bytes(dir.to_bytes()).into())
}

/// The share folder of the installed makiba, asked once.
fn installed_share() -> &'static Path {
    static INSTALLED: OnceLock<PathBuf> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        passwd_home()
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .unwrap_or_default()
            .join(".local/share/makiba")
    })
}

/// This process's share folder, `<target tmp>/makiba-share-<pid>`.
fn own_share() -> PathBuf {
    let base = option_env!("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join(format!("makiba-share-{}", std::process::id()))
}

/// Give a start whose variables `var` reads another share folder where it would use the installed
/// one: the variables to change, each with its new value or `None` to take it away. A relative
/// folder is read from `from`, the folder the start runs in, or else from this process's.
fn apart(
    var: impl Fn(&str) -> Option<OsString>,
    from: Option<&Path>,
) -> Vec<(&'static str, Option<OsString>)> {
    let read = |name: &str| var(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let (mut share, mut data, home) = (read(SHARE_ENV), read(DATA_ENV), read("HOME"));
    // As `makiba::cli::share_dir` resolves it.
    let installed = |share: &Option<PathBuf>, data: &Option<PathBuf>| {
        let dir = share.clone().unwrap_or_else(|| {
            data.clone()
                .or_else(|| home.as_ref().map(|h| h.join(".local/share")))
                .unwrap_or_else(|| PathBuf::from("."))
                .join("makiba")
        });
        let dir = from.map(|f| f.join(&dir)).unwrap_or(dir);
        let dir = std::path::absolute(&dir).unwrap_or(dir);
        // Links are followed as far as the folder exists: it may not be made yet.
        let real = |p: &Path| {
            p.ancestors()
                .find_map(|a| Some(a.canonicalize().ok()?.join(p.strip_prefix(a).ok()?)))
                .unwrap_or_else(|| p.to_path_buf())
        };
        real(&dir) == real(installed_share())
    };
    let own = own_share();
    let mut changes = Vec::new();
    // The own folder counts too, so that a `HOME` the test sets after a start is followed.
    if share.as_ref() == Some(&own) || installed(&share, &data) {
        if share.take().is_some() {
            changes.push((SHARE_ENV, None));
        }
        if data.is_some() && installed(&share, &data) {
            data = None;
            changes.push((DATA_ENV, None));
        }
        if installed(&share, &data) {
            std::fs::create_dir_all(&own).expect("make the test process's share folder");
            changes.retain(|(name, _)| *name != SHARE_ENV);
            changes.push((SHARE_ENV, Some(own.into_os_string())));
        }
    }
    changes
}

/// `apart`, for this process's environment, where a daemon in process reads it.
fn keep_process_apart() {
    static LOCK: Mutex<()> = Mutex::new(());
    let _held = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    for (name, value) in apart(|name| std::env::var_os(name), None) {
        if std::env::var_os(name) == value {
            continue;
        }
        // SAFETY: as in `use_knowledge`: the caller holds its environment lock.
        unsafe {
            match value {
                Some(v) => std::env::set_var(name, v),
                None => std::env::remove_var(name),
            }
        }
    }
}

/// Holds `MAKIBA_KNOWLEDGE_DIR` on a folder of the test's own until dropped, then puts back the
/// process's folder. One at a time: hold the lock that serializes the test's environment.
#[must_use = "the folder is the knowledge folder only while this is held"]
pub struct Knowledge {
    path: PathBuf,
}

impl Knowledge {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Make `path` and hold `MAKIBA_KNOWLEDGE_DIR` on it while the returned value lives.
pub fn use_knowledge(path: &Path) -> Knowledge {
    let process = process_knowledge();
    let mut active = ACTIVE.lock().unwrap_or_else(PoisonError::into_inner);
    assert!(
        active.is_none(),
        "use_knowledge: another folder is held; hold the test's environment lock"
    );
    std::fs::create_dir_all(path).expect("make the test's knowledge folder");
    assert_ne!(path, process);
    // SAFETY: the caller holds its environment lock, so no other test of the process sets it.
    unsafe { std::env::set_var(KNOWLEDGE_ENV, path) };
    *active = Some(path.to_path_buf());
    Knowledge {
        path: path.to_path_buf(),
    }
}

impl Drop for Knowledge {
    fn drop(&mut self) {
        let mut active = ACTIVE.lock().unwrap_or_else(PoisonError::into_inner);
        if active.as_deref() == Some(self.path.as_path()) {
            *active = None;
            // SAFETY: as in `use_knowledge`.
            unsafe { std::env::set_var(KNOWLEDGE_ENV, process_knowledge()) };
        }
    }
}

/// Panic with `MISSING` unless `MAKIBA_KNOWLEDGE_DIR` is the folder this module set: the held
/// one, or else the process's. Then keep the share folder apart from the installed one.
pub fn check_env() {
    let process = process_knowledge();
    let want = ACTIVE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .unwrap_or_else(|| process.to_path_buf());
    match std::env::var_os(KNOWLEDGE_ENV) {
        Some(v) if !v.is_empty() && Path::new(&v) == want => {}
        _ => panic!("{MISSING}"),
    }
    keep_process_apart();
}

/// `makiba::daemon::run` with the knowledge folder checked first.
pub fn run(dir: &Path, connect: &dyn Fn() -> Box<dyn Base>) -> Result<(), String> {
    check_env();
    makiba::daemon::run(dir, connect)
}

/// `makiba::daemon::run_with` with the knowledge folder checked first.
pub fn run_with(
    dir: &Path,
    connect: &dyn Fn() -> Box<dyn Base>,
    delivery: Delivery,
) -> Result<(), String> {
    check_env();
    makiba::daemon::run_with(dir, connect, delivery)
}

/// `makiba::daemon::main`, which reads its folder and its door from the environment, with the
/// knowledge folder checked first: for a test program run again as `makibad` (Issue 2954).
pub fn main() -> std::process::ExitCode {
    check_env();
    makiba::daemon::main()
}

/// `makiba::daemon::run_until` with the knowledge folder checked first.
pub fn run_until(
    dir: &Path,
    connect: &dyn Fn() -> Box<dyn Base>,
    stop: Arc<AtomicBool>,
) -> Result<(), String> {
    check_env();
    makiba::daemon::run_until(dir, connect, stop)
}

/// `<root>/knowledge`, made: the knowledge folder `daemon(root)` and `up(root)` give.
pub fn knowledge(root: &Path) -> PathBuf {
    let k = root.join("knowledge");
    std::fs::create_dir_all(&k).expect("make the test's knowledge folder");
    k
}

/// `makiba daemon` with `MAKIBA_KNOWLEDGE_DIR=<root>/knowledge`.
pub fn daemon(root: &Path) -> Makibad {
    Makibad::new(root, "daemon")
}

/// `makiba up` (which starts `makiba daemon` with its environment) with
/// `MAKIBA_KNOWLEDGE_DIR=<root>/knowledge`.
pub fn up(root: &Path) -> Makibad {
    Makibad::new(root, "up")
}

/// A command that starts `makibad`. It runs only through `spawn`, `output` or `status`, each of
/// which checks the knowledge variable first.
pub struct Makibad(Command, /* its environment was cleared */ bool);

/// Put on a command while `with` runs, to see that the closure cleared its environment.
const NOT_CLEARED: &str = "MAKIBA_TEST_NOT_CLEARED";

impl Makibad {
    fn new(root: &Path, verb: &str) -> Makibad {
        let mut c = Command::new(MAKIBA);
        c.arg(verb)
            .env(KNOWLEDGE_ENV, knowledge(root))
            .env_remove(MODE_ENV);
        Makibad(c, false)
    }

    pub fn arg<S: AsRef<OsStr>>(&mut self, a: S) -> &mut Self {
        self.0.arg(a);
        self
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.0.args(args);
        self
    }

    pub fn env<K: AsRef<OsStr>, V: AsRef<OsStr>>(&mut self, k: K, v: V) -> &mut Self {
        self.0.env(k, v);
        self
    }

    pub fn envs<I, K, V>(&mut self, vars: I) -> &mut Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        self.0.envs(vars);
        self
    }

    pub fn env_remove<K: AsRef<OsStr>>(&mut self, k: K) -> &mut Self {
        self.0.env_remove(k);
        self
    }

    /// Clears everything, the knowledge variable too: set it again before the command runs.
    pub fn env_clear(&mut self) -> &mut Self {
        self.0.env_clear();
        self.1 = true;
        self
    }

    pub fn current_dir<P: AsRef<Path>>(&mut self, dir: P) -> &mut Self {
        self.0.current_dir(dir);
        self
    }

    pub fn stdin<T: Into<Stdio>>(&mut self, cfg: T) -> &mut Self {
        self.0.stdin(cfg);
        self
    }

    pub fn stdout<T: Into<Stdio>>(&mut self, cfg: T) -> &mut Self {
        self.0.stdout(cfg);
        self
    }

    pub fn stderr<T: Into<Stdio>>(&mut self, cfg: T) -> &mut Self {
        self.0.stderr(cfg);
        self
    }

    /// For a test's own helper that sets up a `Command` (environment, folders); not for running it.
    pub fn with(&mut self, f: impl FnOnce(&mut Command)) -> &mut Self {
        self.0.env(NOT_CLEARED, "1");
        f(&mut self.0);
        self.1 |= !self.0.get_envs().any(|(k, _)| k == NOT_CLEARED);
        self.0.env_remove(NOT_CLEARED);
        self
    }

    /// Panic with `MISSING` unless the command itself sets the knowledge variable.
    pub fn check(&self) {
        let set = self
            .0
            .get_envs()
            .any(|(k, v)| k == KNOWLEDGE_ENV && v.is_some_and(|v| !v.is_empty()));
        if !set {
            panic!("{MISSING}");
        }
    }

    /// `check`, then the share folder kept apart from the installed one, then the process's short
    /// root where the test named none: here, so that an `env_clear` does not lose it.
    fn ready(&mut self) -> &mut Command {
        self.check();
        let changes = apart(
            |name| match self.0.get_envs().find(|(k, _)| *k == name) {
                Some((_, v)) => v.map(OsStr::to_os_string),
                None if self.1 => None,
                None => std::env::var_os(name),
            },
            self.0.get_current_dir(),
        );
        for (name, value) in changes {
            match value {
                Some(v) => self.0.env(name, v),
                None => self.0.env_remove(name),
            };
        }
        if !self.0.get_envs().any(|(k, _)| k == SHORT_TMP_ENV) {
            self.0.env(SHORT_TMP_ENV, short_tmp_root());
        }
        &mut self.0
    }

    pub fn spawn(&mut self) -> std::io::Result<Child> {
        self.ready().spawn()
    }

    pub fn output(&mut self) -> std::io::Result<Output> {
        self.ready().output()
    }

    pub fn status(&mut self) -> std::io::Result<ExitStatus> {
        self.ready().status()
    }
}
