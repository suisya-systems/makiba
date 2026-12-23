//! The base: the only code that talks to herdr-core (spec section 6). This holds the `Base` trait
//! (spec section 6.1), its types, the error type and the version check. `stub` is the in-process
//! stand-in the tests use; the real implementation is `herdr.rs`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub mod app;
pub mod compat;
mod herdr;
pub mod process;
pub mod settings_names;
pub mod socket_len;
pub mod stub;
pub mod upgrade;
pub mod uses;
pub mod version;

/// The base's own terminal variables (spec section 6.4).
pub const TERMINAL_VARS: &[&str] = &[
    "HC_SESSION",
    "HC_SOCKET",
    "HC_SCOPE",
    "HC_TERMINAL_ID",
    "HC_TERMINAL_SOCKET",
];

/// The real base, reached at `socket`; every call has `timeout` as its read and write timeout.
pub fn connect(socket: &Path, timeout: Duration) -> Box<dyn Base> {
    Box::new(herdr::Herdr::new(socket.to_path_buf(), timeout))
}

/// As `connect`, acting for the organization `org`: `launch` tags every terminal with it and
/// `list` returns only the terminals that carry it.
pub fn connect_as(socket: &Path, timeout: Duration, org: &str) -> Box<dyn Base> {
    Box::new(herdr::Herdr::new(socket.to_path_buf(), timeout).for_organization(org))
}

/// What the person runs to attach to the terminal named `name` of the base's place `session`
/// (`makiba status`, Issue 43).
pub fn attach_command(session: &str, name: &str) -> String {
    let (session, name) = (crate::shell::word(session), crate::shell::word(name));
    format!("HC_SESSION={session} hc attach {name}")
}

/// The labels herdr-app places a terminal by (Issue 196), in the form measured to work
/// (probes.md P12): one space per organization `org` (`makiba.org`), one tab per terminal `name`.
pub fn app_labels(org: &str, name: &str) -> BTreeMap<String, String> {
    let id = |text: &str| crate::daemon::door::sha256_hex(text)[..32].to_string();
    BTreeMap::from([
        ("herdr.space".to_string(), format!("sp{}", id(org))),
        (
            "herdr.tab".to_string(),
            format!("tb{}", id(&format!("{org}\n{name}"))),
        ),
        ("where".to_string(), format!("makiba / {name}")),
    ])
}

pub use app::app_register_command;

/// What `makiba up` says when the core that `Base::start` started for `session` runs `found`, not
/// the pinned release (Issue 382): the versions, the file and pid of the process serving the
/// socket, and the way out, naming makiba by `exe`.
pub fn started_other_version(session: &str, found: &str, exe: &str) -> String {
    let server = herdr::server_process(&session_socket(session));
    herdr::started_other_version(session, found, exe, server)
}

/// What the core of a session carries of the environment `Base::start` gives the core (Issue 1236).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreEnvironment {
    /// Every variable, with the value `start` gives it.
    Carried,
    /// The process `pid` serves the socket, and `gaps` say what it lacks or holds otherwise.
    Lacks { pid: u32, gaps: Vec<String> },
    /// As `Lacks` by what the system shows of the process, and the core gave no answer that counts
    /// to what its programs get: `why` (Issue 2737).
    Unanswered {
        pid: u32,
        gaps: Vec<String>,
        why: String,
    },
    /// The process `pid` serves the socket, and its environment cannot be read.
    Unreadable { pid: u32, error: String },
    /// The process `pid` serves the socket, and the system showed nothing of its environment
    /// (`process::environment`, Issue 2529). No read on Linux answers so.
    Withheld { pid: u32 },
    /// No process serving the socket could be named.
    NoPid,
}

/// What `makiba up` says of a core of `session`, served by `pid`, whose environment has `gaps`
/// against the one `Base::start` gives the core (Issue 1236): the cause and the way out, naming
/// makiba by `exe`. Here, since it names the base's own client.
pub fn lacks_environment(session: &str, pid: u32, gaps: &[String], exe: &str) -> String {
    let run = crate::shell::word(exe);
    format!(
        "the core of session {session} (pid {pid}) does not carry the environment `makiba up` \
         gives the core: {}. Its terminals would not find makiba's base configuration or the \
         person's keys (Issue 1229). It was started with another environment: by another client \
         (herdr-app's connect starts a core when none listens at its socket), by a `makiba up` \
         before Issue 1229, or before the key paths or the configuration folder changed. Stop it \
         with `{run} down --stop-base`, keep herdr-app or whatever started it from starting one \
         again meanwhile, then run `{run} up` again.",
        gaps.join("; ")
    )
}

/// The sentence added to `lacks_environment` where the core was asked what its programs get and
/// gave no answer that counts, `why` (Issue 2737): the gaps are the process's own, then.
pub fn programs_not_told(why: &str) -> String {
    format!(
        "That is what the system shows of the core's process, which for a core that macOS's \
         launchd started can be launchd's own; asked what its programs get, the core gave no \
         answer that counts ({why})."
    )
}

pub use herdr::EmptyStop;

/// Stop the core of `session` when the process `pid` serves its socket and holds no terminal,
/// read and stopped on one connection (Issue 1259, `herdr::stop_if_empty`).
pub fn stop_if_empty(session: &str, pid: u32, timeout: Duration) -> EmptyStop {
    herdr::stop_if_empty(&session_socket(session), pid, timeout)
}

/// Whether the process `pid` still serves `session`'s socket (Issue 1259, `herdr::serves`).
pub fn still_serves(session: &str, pid: u32, timeout: Duration) -> bool {
    herdr::serves(&session_socket(session), pid, timeout)
}

/// What `makiba up` prints once it stopped the core of `session`, served by `pid`, that lacked
/// the environment `Base::start` gives the core and held no terminal (Issue 1259).
pub fn stopped_empty_core(session: &str, pid: u32) -> String {
    format!(
        "base: the core of session {session} (pid {pid}) did not carry the environment `makiba \
         up` gives the core and held no terminal when read; `up` stopped it and starts the base \
         again (Issue 1259)"
    )
}

/// The notice to the secretary once the core `up` started in place of that one carries the
/// environment (Issue 1259). Here, since it names the base's own client.
pub fn replaced_empty_core(session: &str, pid: u32, gaps: &[String]) -> String {
    format!(
        "makiba up: the core of session {session} (pid {pid}) lacked the environment makiba up \
         gives the core ({}) and held no terminal when read, so makiba up stopped it and started \
         the base again, now with that environment (Issue 1259). No answer is needed. It had \
         been started with another environment: by another client (herdr-app's connect starts \
         a core when none listens at the base's socket, as after makiba down --stop-base), or by \
         an earlier makiba up.",
        gaps.join("; ")
    )
}

/// The sentence added to the refusal of a core with `lacks_environment` when `up` read it as
/// holding no terminal and it did not stop: `why` (Issue 1259).
pub fn empty_core_not_stopped(why: &str) -> String {
    format!("It held no terminal when read, so `up` asked it to stop, and it did not: {why}.")
}

/// The sentence added to the refusal of a core with `lacks_environment` found after `up` stopped
/// the core `stopped` before it (Issue 1259).
pub fn started_in_place_of(stopped: u32) -> String {
    format!(
        "`up` had stopped the core before it (pid {stopped}), which held no terminal when read; \
         this one was started in its place by another client."
    )
}

/// What `makiba up` prints of a core of `session`, served by `pid`, whose environment the system
/// showed nothing of (Issue 2529): the check was skipped.
pub fn environment_withheld(session: &str, pid: u32) -> String {
    format!(
        "base: the environment of the core of session {session} (pid {pid}) was not checked: this \
         system showed nothing of it"
    )
}

/// What makiba says before it uses the pid of a process that serves a socket, where the system
/// tells it by a weaker sign than who opened the socket (Issue 2529); `None` where it does not.
pub fn socket_process_told(by: process::ToldBy) -> Option<&'static str> {
    match by {
        process::ToldBy::LastUser => Some(
            "base: this system tells which process serves a socket by the last user of the \
             socket, not by its opener; makiba tells the core and the base's other sockets by that",
        ),
        process::ToldBy::Opener | process::ToldBy::Nobody => None,
    }
}

/// The environment of the core listening at `session`'s socket against the one `Base::start`
/// gives the core. The process is the one the kernel names (`process::peer_pid`); where it names
/// none (a test endpoint), the one the core names (`server.status`). Where that process does not
/// show the environment, the core is asked what its programs get (`or_as_programs_get`).
pub fn core_environment_of(session: &str, timeout: Duration) -> CoreEnvironment {
    let socket = session_socket(session);
    let pid = socket_server_pid(&socket)
        .or_else(|| server_status(&socket, timeout).ok().and_then(|s| s.pid));
    let Some(pid) = pid else {
        return CoreEnvironment::NoPid;
    };
    or_as_programs_get(judge_environment(pid, process::environment(pid)), |pid| {
        herdr::programs_environment(&socket, pid, timeout)
    })
}

/// `own`, judged from the core's process, or what the core's programs get where that process lacks
/// the environment or shows nothing of it (Issue 2737): `ask` asks the core `pid` for it. The
/// process of a core that macOS's launchd started shows launchd's environment; its programs get
/// the one the core was handed. The same on every system, whoever started the core. With no answer
/// that counts, `own` stands.
pub fn or_as_programs_get(
    own: CoreEnvironment,
    ask: impl FnOnce(u32) -> Result<process::Variables, String>,
) -> CoreEnvironment {
    let (CoreEnvironment::Lacks { pid, .. } | CoreEnvironment::Withheld { pid }) = own else {
        return own;
    };
    match (ask(pid), own) {
        (Ok(found), _) => judge_environment(pid, Ok(found)),
        (Err(why), CoreEnvironment::Lacks { pid, gaps }) => {
            CoreEnvironment::Unanswered { pid, gaps, why }
        }
        (Err(_), own) => own,
    }
}

/// What the read `found` of the environment of the core's process `pid` says of it.
pub fn judge_environment(pid: u32, found: std::io::Result<process::Variables>) -> CoreEnvironment {
    match found {
        Err(e) if e.kind() == std::io::ErrorKind::Unsupported => CoreEnvironment::Withheld { pid },
        Err(e) => CoreEnvironment::Unreadable {
            pid,
            error: e.to_string(),
        },
        Ok(found) => {
            let gaps = herdr::environment_gaps(&found);
            if gaps.is_empty() {
                CoreEnvironment::Carried
            } else {
                CoreEnvironment::Lacks { pid, gaps }
            }
        }
    }
}

/// Whether the base's program, as `Base::start` would run it, is there (`makiba doctor`).
pub fn program_found() -> bool {
    herdr::hc_file().is_some_and(|p| p.is_file())
}

/// The real base of `session`, which `Base::start` can start (`makiba up`).
pub fn connect_session_for_start(session: &str, timeout: Duration) -> Box<dyn Base> {
    let socket = session_socket(session);
    Box::new(herdr::Herdr::new(socket, timeout).for_session(session))
}

/// As `connect_as`, for the real base of `session`.
pub fn connect_session_as(session: &str, timeout: Duration, org: &str) -> Box<dyn Base> {
    connect_as(&session_socket(session), timeout, org)
}

/// What a role must not reach on the real base (spec section 6.2): its commands, its socket folder
/// and its folders, with the configuration folder `makiba up` gives it (`cli::base_config_home`). The real base's `Base::worker_denies` returns the same; the hook
/// `makiba hook deny-base` and the role settings are checked against it.
pub fn worker_denies() -> BaseDenies {
    denies_in(&socket_place(), &crate::cli::base_config_home())
}

pub use herdr::SocketPlace;

/// The place of the base's sockets for these values of `XDG_RUNTIME_DIR`, `XDG_STATE_HOME` and
/// `HOME` (Issue 1926): an empty value counts as not set, as the base reads it.
pub fn socket_place_of(
    runtime: Option<&std::ffi::OsStr>,
    state_home: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> SocketPlace {
    let runtime = runtime.filter(|v| !v.is_empty()).map(PathBuf::from);
    SocketPlace::of(
        runtime.as_deref(),
        state_home_of(state_home, home).as_deref(),
    )
}

/// The base's state home: `XDG_STATE_HOME`, else `$HOME/.local/state`; `None` when neither is set.
fn state_home_of(
    state_home: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    state_home
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            home.filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".local/state"))
        })
}

/// The place of the base's sockets for this process's environment.
pub fn socket_place() -> SocketPlace {
    let var = std::env::var_os;
    socket_place_of(
        var("XDG_RUNTIME_DIR").as_deref(),
        var("XDG_STATE_HOME").as_deref(),
        var("HOME").as_deref(),
    )
}

/// The socket of `session` at `place`.
pub fn session_socket_in(place: &SocketPlace, session: &str) -> PathBuf {
    place.socket(session)
}

/// What a role must not reach on the real base whose sockets are at `place`, with the
/// configuration folder `config_home` (`worker_denies`).
pub fn denies_in(place: &SocketPlace, config_home: &Path) -> BaseDenies {
    herdr::denies(place, config_home)
}

/// The folder the base keeps the files attached to the terminals of `session` in, one folder per
/// terminal id (Issue 1440): `${XDG_STATE_HOME:-$HOME/.local/state}/herdr-core/<session>/files`.
/// `None` when `session` is not one plain path part, or no home is known, so a session name never
/// reaches beside its own folder.
pub fn attachments_root(session: &str) -> Option<PathBuf> {
    if !is_plain_name(session) {
        return None;
    }
    let home = state_home_of(
        std::env::var_os("XDG_STATE_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )?;
    Some(herdr::attachments_root(&home, session))
}

/// One path part that names neither the folder itself nor its parent: no `/`, not `.` or `..`,
/// not empty, and not starting with `.`.
pub fn is_plain_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && !name.contains('/') && !name.contains('\0')
}

/// The sockets at the base's socket place (`socket_place`), each as its name (`<name>.sock`) and
/// its path: every organization's base on this machine, a stopped one's left socket included,
/// and the sockets the base keeps there for itself (its holders'). A name is no proof of a
/// session: what answers at the socket is (Issue 672). No folder: none.
pub fn sessions() -> Result<Vec<(String, PathBuf)>, String> {
    sockets_in(&socket_place())
}

/// The sockets at `place` (`sessions`), sorted by folder, then by name. In the runtime layout the
/// sockets of the folder; in the state layout (Issue 1926) those of the folder and of each folder
/// in it, where a session's socket and its holders' are.
pub fn sockets_in(place: &SocketPlace) -> Result<Vec<(String, PathBuf)>, String> {
    let folder = place.folder();
    let in_dir = |dir: &Path| -> Result<Vec<(String, PathBuf)>, String> {
        Ok(sessions_in(dir)?
            .into_iter()
            .map(|n| {
                let path = dir.join(format!("{n}.sock"));
                (n, path)
            })
            .collect())
    };
    let mut out = in_dir(folder)?;
    if let SocketPlace::State(_) = place {
        let entries = match std::fs::read_dir(folder) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(format!("cannot read {}: {e}", folder.display())),
        };
        // A folder reached through a link counts as a folder (its sockets answer as well); an
        // entry that cannot be read keeps the listing from being whole, so it is an error. A link
        // to nothing holds no socket.
        let mut dirs: Vec<PathBuf> = Vec::new();
        for entry in entries {
            let path = entry
                .map_err(|e| format!("cannot read {}: {e}", folder.display()))?
                .path();
            match std::fs::metadata(&path) {
                Ok(m) if m.is_dir() => dirs.push(path),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
            }
        }
        dirs.sort();
        for dir in dirs {
            out.extend(in_dir(&dir)?);
        }
    }
    Ok(out)
}

/// The socket of `session` at the base's socket place (`socket_place`).
pub fn session_socket(session: &str) -> PathBuf {
    session_socket_in(&socket_place(), session)
}

/// The process serving the Unix socket `socket`, by its pid, as the system tells it
/// (`process::TOLD_BY`: on macOS the socket's last user; nothing is sent). `None` when nothing listens, or it cannot be read.
pub fn socket_server_pid(socket: &Path) -> Option<u32> {
    herdr::server_process(socket).map(|(pid, _)| pid)
}

/// A core's account of itself (`server.status`, Issue 672): its pid and its holders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerStatus {
    pub pid: Option<u32>,
    pub holders: Vec<Holder>,
}

/// A process that runs a core's terminals: the current one takes new terminals, the others run
/// theirs to the end. `terminals`: the live ones it runs, when the core says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    pub pid: u32,
    pub current: bool,
    pub terminals: Option<u64>,
}

/// `server.status` of the core listening at `socket`.
pub fn server_status(socket: &Path, timeout: Duration) -> Result<ServerStatus, BaseError> {
    herdr::Herdr::new(socket.to_path_buf(), timeout).server_status()
}

/// The sockets (`<name>.sock`) in `dir`, by name, sorted.
fn sessions_in(dir: &Path) -> Result<Vec<String>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", dir.display())),
    };
    let mut out: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            e.file_name()
                .to_str()
                .and_then(|n| n.strip_suffix(".sock"))
                .filter(|s| !s.is_empty())
                .map(String::from)
        })
        .collect();
    out.sort();
    Ok(out)
}

/// The real base of `session`, at its socket (`session_socket`).
pub fn connect_session(session: &str, timeout: Duration) -> Box<dyn Base> {
    connect(&session_socket(session), timeout)
}

/// The base's own account of an error (spec section 6.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detail {
    pub kind: String,
    pub message: String,
    pub hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaseError {
    NotFound(Detail),
    Blocked(Detail),
    StatusMismatch(Detail),
    Finished(Detail),
    Unavailable(Detail),
    UnsupportedVersion { found: String, supported: String },
    Other(Detail),
}

impl fmt::Display for BaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BaseError::UnsupportedVersion { found, supported } => write!(
                f,
                "herdr-core version {found:?} is not supported; makiba supports {supported}"
            ),
            BaseError::NotFound(d)
            | BaseError::Blocked(d)
            | BaseError::StatusMismatch(d)
            | BaseError::Finished(d)
            | BaseError::Unavailable(d)
            | BaseError::Other(d) => write!(f, "{}: {}", d.kind, d.message),
        }
    }
}

impl std::error::Error for BaseError {}

/// What `Base::hello()` returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseInfo {
    pub name: String,
    pub version: String,
}

/// How a terminal is launched. `env` carries no key: the agent's token is in `argv` (spec section 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub name: String,
    pub tags: BTreeMap<String, String>,
    pub env: BTreeMap<String, String>,
    pub unset: Vec<String>,
}

/// The base's own handle for a terminal.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TerminalRef(pub String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terminal {
    pub id: TerminalRef,
    pub name: String,
    pub tags: BTreeMap<String, String>,
    /// `None` while the program has not reported.
    pub status: Option<Status>,
    pub turn: Option<u64>,
    /// The program makiba launched runs. A kept terminal whose program the base replaced with
    /// the machine's shell is not alive, though the base lists it as live (#560).
    pub alive: bool,
    /// The base keeps the terminal and runs another program in place of the one launched. Never
    /// true for a terminal that finished (killed or exited), which is not alive either (#632).
    pub replaced: bool,
    pub exit_code: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub state: State,
    pub kind: Option<BlockKind>,
    pub msg: Option<String>,
}

/// As in OSC 7501.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    Working,
    Blocked,
    Done,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    Permission,
    Question,
    Auth,
}

/// What happened to one terminal. Each carries the terminal as it is after the change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalEvent {
    Created(Terminal),
    StatusChanged(Terminal),
    Exited(Terminal),
    Removed(TerminalRef),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaseEvent {
    Event(TerminalEvent),
    /// A fresh `list`, yielded first and whenever the stream cannot be sure it saw everything.
    Resync(Vec<Terminal>),
}

/// Never ends while the process runs: the implementation reconnects by itself and yields a Resync.
pub type EventStream = Box<dyn Iterator<Item = BaseEvent> + Send>;

/// What a role must not reach: commands, paths resolved in this process and folders (spec
/// section 6.2).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BaseDenies {
    /// Command names, matched as a command word or as the last component of its path.
    pub commands: Vec<String>,
    /// Paths resolved in this process: the socket folder, and the base's configuration folder
    /// where `makiba up` puts it. A static role file cannot name them; the per-task settings
    /// written at launch do (M4-2).
    pub resolved: Vec<PathBuf>,
    /// In the `~/` form Claude Code's permission rules and sandbox paths both read as the home.
    pub folders: Vec<PathBuf>,
}

/// The one interface to the base (spec section 6.1). Used from several threads, so methods take
/// `&self`. `stub::Stub` shows what each method means.
pub trait Base: Send + Sync {
    /// `"herdr-core"` or `"stub"`.
    fn name(&self) -> &'static str;
    /// The version, refused unless supported: `Unavailable`, `UnsupportedVersion`.
    fn hello(&self) -> Result<BaseInfo, BaseError>;
    fn launch(&self, spec: &LaunchSpec) -> Result<TerminalRef, BaseError>;
    /// Only terminals tagged with this organization.
    fn list(&self) -> Result<Vec<Terminal>, BaseError>;
    /// Every live terminal of the base's session, whatever its organization's tag (this
    /// organization's, another's, none), on a connection with or without an organization: the
    /// inventory `makiba base upgrade` reads before it stops the core (docs/design/base-upgrade.md
    /// S2). Complete or refused. A base that cannot list its session refuses.
    fn list_session(&self) -> Result<Vec<Terminal>, BaseError> {
        Err(BaseError::Other(Detail {
            kind: "list_session".into(),
            message: format!("the base {} cannot list its session", self.name()),
            hint: None,
        }))
    }
    fn get(&self, t: &TerminalRef) -> Result<Terminal, BaseError>;
    fn read(&self, t: &TerminalRef, lines: usize) -> Result<Vec<String>, BaseError>;
    fn keys(&self, t: &TerminalRef, keys: &[&str]) -> Result<(), BaseError>;
    fn send(&self, t: &TerminalRef, text: &str, only_if_idle: bool) -> Result<(), BaseError>;
    /// Kill and remove.
    fn end(&self, t: &TerminalRef) -> Result<(), BaseError>;
    /// Its own connection (spec section 6.5).
    fn events(&self) -> Result<EventStream, BaseError>;
    /// Makiba up: start the base's own place if needed.
    fn start(&self) -> Result<(), BaseError>;
    /// `makiba down --stop-base`: stop the base's own place. A base that cannot be stopped refuses.
    fn stop(&self) -> Result<(), BaseError> {
        Err(BaseError::Other(Detail {
            kind: "stop".into(),
            message: format!("the base {} cannot be stopped by makiba", self.name()),
            hint: None,
        }))
    }
    fn worker_denies(&self) -> BaseDenies;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue 590: every `<session>.sock` in the socket folder is a session; nothing else is, and
    /// no folder is no session.
    #[test]
    fn the_sessions_are_the_sockets_of_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["makiba.sock", "other.sock", "notes.txt", ".sock"] {
            std::fs::write(dir.path().join(f), "").unwrap();
        }
        assert_eq!(
            sessions_in(dir.path()).unwrap(),
            vec!["makiba".to_string(), "other".to_string()]
        );
        assert_eq!(
            sessions_in(&dir.path().join("absent")).unwrap(),
            Vec::<String>::new()
        );
    }
}
