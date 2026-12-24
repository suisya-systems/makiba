//! On macOS every shell command of an agent starts without a connection to `launchd` (Issue 2724):
//! with one, a command could have `launchd` run a job it already holds, outside the sandbox
//! (Issue 2712).
//!
//! Claude Code starts Bash calls, hooks and connectors as `<program> '<command>'` when
//! `CLAUDE_CODE_SHELL_PREFIX` names a program (its documentation, env-vars). The settings of the
//! three roles name `<share>/makiba-agent-shell`, a link to this binary, which `main` knows by the
//! name it was started by: only a bare path is documented, so there is no verb. It gives the
//! connection up and becomes the shell with that command; what the command starts inherits that.
//! Where it cannot be given up, the command does not run.
//!
//! Known limits:
//! - Managed settings outrank makiba's. A prefix in the managed files refuses the launch; managed
//!   settings that come another way (a profile, a server) are not seen.
//! - An agent that runs already is not ended when the person puts a program of their own at the
//!   link's path.
//! - What was seen refused is `launchctl kickstart` and a plain lookup, on one Intel Mac
//!   (`lines::MAC_RUN`). That no other way to `launchd` is left is not known.

use serde_json::Value;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// The name this binary is started by as the agents' shell.
pub const NAME: &str = "makiba-agent-shell";
/// The variable by which Claude Code is given the program its shell commands start through.
pub const PREFIX: &str = "CLAUDE_CODE_SHELL_PREFIX";
/// What a shell says of a command it found and could not run.
const NOT_RUN: u8 = 126;
/// Where Claude Code reads managed settings on macOS (its documentation, settings).
const MANAGED: &str = "/Library/Application Support/ClaudeCode";

/// The path of the link the settings name, `<share>/makiba-agent-shell`.
pub fn link() -> PathBuf {
    crate::cli::share_dir().join(NAME)
}

/// Whether `argv0`, the name a process was started by, is this program's.
pub fn called(argv0: Option<&OsStr>) -> bool {
    argv0.is_some_and(|a| Path::new(a).file_name() == Some(OsStr::new(NAME)))
}

/// The program: become the shell with the one command in `args`, or say why it was not run.
pub fn main(args: &[OsString]) -> ExitCode {
    let why = match command(args, give_up) {
        Err(why) => why,
        Ok(command) => match shell(|v| std::env::var_os(v), super::can_run) {
            None => "no bash or zsh was found".into(),
            Some(shell) => {
                // Returns only when the shell could not be started.
                let e = std::process::Command::new(&shell)
                    .arg("-c")
                    .arg(command)
                    .exec();
                format!("{} could not be started: {e}", shell.display())
            }
        },
    };
    eprintln!("makiba: the command was not run: {why}");
    ExitCode::from(NOT_RUN)
}

/// The command to run, once `give_up` has given the connection up; or why none is run.
pub fn command(
    args: &[OsString],
    give_up: impl FnOnce() -> Result<(), String>,
) -> Result<&OsStr, String> {
    let [command] = args else {
        return Err(format!(
            "{NAME} takes one argument, the command, and was given {}",
            args.len()
        ));
    };
    give_up().map_err(|why| format!("the connection to launchd could not be given up ({why})"))?;
    Ok(command)
}

/// Whether the connection is given up, by what the system answered: to the change of the bootstrap
/// port, to the change of the registered ports, and to the question which bootstrap port is there
/// now, with that port. 0 is success, and as a port none.
pub fn given_up(set: i32, registered: i32, asked: i32, port: u32) -> Result<(), String> {
    for (what, answer) in [
        ("task_set_special_port", set),
        ("mach_ports_register", registered),
        ("task_get_special_port", asked),
    ] {
        if answer != 0 {
            return Err(format!("{what} answered {answer}"));
        }
    }
    if port != 0 {
        return Err("a bootstrap port is still there".into());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn give_up() -> Result<(), String> {
    // libSystem's, by its headers mach/mach_init.h, mach/task.h and mach/mach_interface.h.
    unsafe extern "C" {
        static mach_task_self_: u32;
        fn task_set_special_port(task: u32, which: i32, port: u32) -> i32;
        fn task_get_special_port(task: u32, which: i32, port: *mut u32) -> i32;
        fn mach_ports_register(task: u32, ports: *const u32, count: u32) -> i32;
    }
    const TASK_BOOTSTRAP_PORT: i32 = 4;
    let mut port = 0;
    // SAFETY: the calls act on this process alone; no ports are passed with a count of 0, and
    // `port` is written by the last call, which it outlives.
    let (set, registered, asked) = unsafe {
        let me = mach_task_self_;
        (
            task_set_special_port(me, TASK_BOOTSTRAP_PORT, 0),
            mach_ports_register(me, std::ptr::null(), 0),
            task_get_special_port(me, TASK_BOOTSTRAP_PORT, &mut port),
        )
    };
    given_up(set, registered, asked, port)
}

/// Nothing is asked of another system, whose settings never name this program.
#[cfg(not(target_os = "macos"))]
fn give_up() -> Result<(), String> {
    Err("this system is not macOS".into())
}

/// The shell a command is written for. A hook's is `sh`; Claude Code gives a hook
/// `CLAUDE_PROJECT_DIR`, and a Bash call was seen without it. The Bash tool's is, by its
/// documentation, `CLAUDE_CODE_SHELL`, else `SHELL` when it is a bash or a zsh, else a zsh, then a
/// bash. `var` reads a variable and `runs` says whether a file can be executed.
pub fn shell(
    var: impl Fn(&str) -> Option<OsString>,
    runs: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if var("CLAUDE_PROJECT_DIR").is_some_and(|v| !v.is_empty()) {
        return Some("/bin/sh".into());
    }
    ["CLAUDE_CODE_SHELL", "SHELL"]
        .into_iter()
        .filter_map(var)
        .map(PathBuf::from)
        .chain(["/bin/zsh".into(), "/bin/bash".into()])
        .find(|p| {
            let known = p.file_name().is_some_and(|n| n == "bash" || n == "zsh");
            known && p.is_absolute() && runs(p)
        })
}

/// Why `link` is not a link to `own` that can be executed. Another program there would run the
/// agents' commands with their connection kept, so that it can be executed is not enough.
pub fn leads_to(link: &Path, own: &Path) -> Result<(), String> {
    let at = link.display();
    let meta = std::fs::symlink_metadata(link).map_err(|e| format!("{at}: {e}"))?;
    if !meta.file_type().is_symlink() {
        return Err(format!(
            "what is at {at} is not a link makibad made; makibad leaves it alone. The person moves \
             it away: makibad then links its own program there"
        ));
    }
    match std::fs::read_link(link) {
        Ok(to) if to == own => {}
        Ok(to) => return Err(format!("{at} leads to {}", to.display())),
        Err(e) => return Err(format!("{at}: {e}")),
    }
    if !super::can_run(link) {
        return Err(format!(
            "{at} leads to {}, which cannot be executed",
            own.display()
        ));
    }
    Ok(())
}

/// Have the settings file at `path` name `link` as the program every shell command starts through.
/// Written twice, it changes nothing.
pub fn set(path: &Path, link: &Path) -> io::Result<()> {
    super::set_env(path, PREFIX, &link.display().to_string())
}

/// The most bytes of a settings file that are read.
const MOST_SETTINGS: u64 = 4 << 20;

/// The settings a file of Claude Code's holds; `None` where there is none. An unreadable one is an
/// error, and so is one that is not a file or is too large: a project's is under the control of who
/// writes the project, and makibad neither waits for a pipe nor reads a device without end.
pub(super) fn settings(path: &Path) -> io::Result<Option<Value>> {
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path);
    let file = match opened {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a file"));
    }
    let mut bytes = Vec::new();
    file.take(MOST_SETTINGS + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MOST_SETTINGS {
        return Err(io::Error::other("too large for settings"));
    }
    let text = String::from_utf8_lossy(&bytes);
    serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map(Some)
        .map_err(io::Error::other)
}

/// Where a prefix of the person's own is found, which makiba's settings outrank: `env`, the
/// variable's value in the environment, and the settings `files`. A file that cannot be read sets
/// none. The value itself is not told.
pub fn passed_over(env: Option<&OsStr>, files: &[PathBuf]) -> Vec<String> {
    set_at(PREFIX, env, files)
}

/// `passed_over`, for the variable `var`.
pub fn set_at(var: &str, env: Option<&OsStr>, files: &[PathBuf]) -> Vec<String> {
    let mut places = Vec::new();
    if env.is_some_and(|v| !v.is_empty()) {
        places.push("the environment".to_string());
    }
    for file in files {
        let found = settings(file).ok().flatten().unwrap_or_default();
        if found["env"][var].as_str().is_some_and(|v| !v.is_empty()) {
            places.push(file.display().to_string());
        }
    }
    places
}

/// The files of managed settings in the folder `managed`, whether or not the first one is there.
pub(super) fn managed_files(managed: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = vec![managed.join("managed-settings.json")];
    let dir = managed.join("managed-settings.d");
    match std::fs::read_dir(&dir) {
        Ok(entries) => {
            for entry in entries {
                let path = entry.map_err(|e| format!("{}: {e}", dir.display()))?.path();
                if path.extension().is_some_and(|e| e == "json") {
                    files.push(path);
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    }
    Ok(files)
}

/// What a launch needs before its terminal starts, where agents' commands give the connection up.
#[derive(Clone, Debug)]
pub struct AgentShell {
    link: PathBuf,
    own: Option<PathBuf>,
    managed: PathBuf,
}

impl AgentShell {
    /// This system's; `None` where agents' commands start as they are.
    pub fn here() -> Option<AgentShell> {
        cfg!(target_os = "macos").then(|| {
            let own = crate::daemon::exe::started_path().map(Path::to_path_buf);
            AgentShell::of(link(), own, MANAGED.into())
        })
    }

    /// The program at `own`, reached through `link`, with the managed settings in the folder
    /// `managed`.
    pub fn of(link: PathBuf, own: Option<PathBuf>, managed: PathBuf) -> AgentShell {
        AgentShell { link, own, managed }
    }

    pub fn link(&self) -> &Path {
        &self.link
    }

    /// `makibad`'s own program, which the link leads to when it is right.
    pub fn own(&self) -> Option<&Path> {
        self.own.as_deref()
    }

    /// Make the link lead to makibad's own program and the settings file at `path` name it, or say
    /// why the launch cannot go on.
    pub fn ready(&self, path: &Path) -> Result<(), String> {
        self.managed()?;
        let own = self
            .own
            .as_deref()
            .ok_or("makibad cannot tell the path of its own program")?;
        super::link_program(own, &self.link)
            .map_err(|e| format!("{}: {e}", self.link.display()))?;
        leads_to(&self.link, own)?;
        set(path, &self.link).map_err(|e| format!("the settings file {}: {e}", path.display()))
    }

    /// Refuse when managed settings name a prefix, an empty one too, or cannot be read: they
    /// outrank makiba's, and the agent would keep its connection.
    fn managed(&self) -> Result<(), String> {
        for file in managed_files(&self.managed)? {
            let at = file.display();
            let found = settings(&file).map_err(|e| {
                format!("whether the managed settings {at} set {PREFIX} cannot be told: {e}")
            })?;
            if found.is_some_and(|s| s["env"].get(PREFIX).is_some()) {
                return Err(format!(
                    "the managed settings {at} set {PREFIX}, which outranks makiba's: the agent's \
                     commands would keep their connection to launchd. Who manages them takes it out"
                ));
            }
        }
        Ok(())
    }
}
