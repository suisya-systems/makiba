//! `makiba up` (spec section 12): start the base cleanly. It runs locally, before `makibad`
//! exists, from the person's login shell: it refuses inside an agent, checks the Claude Code
//! version and the git version, creates the person key, starts the base's own place and `makibad`, which it asks to
//! launch the secretary unless `--no-secretary` (Issue 43): `makibad` holds the base and decides
//! whether one already runs. A `makibad` already running is asked by a `commands` row (actor
//! `person`, verb `up`, `accepted`) that its secretary pass takes up (Issue 46).
//!
//! After `makiba down` or a stop of the base (Issue 41) it brings the work back before `makibad`
//! starts: a base that was not running had its programs stopped, so the runs at work are suspended
//! first (`down::suspend`); then every `suspended` run gets a new launch (`resume`) that the
//! daemon's passes take on.
//!
//! A core that answers with another version than the pinned one stops `up` at once, before the
//! ledger is opened and before the base is started, naming what to run (Issue 418): `up` never stops a core.
//! A core of another version that the base's own start started (an older server found first,
//! Issue 382) stops `up` too, before a run is resumed or `makibad` started; the message names the
//! server's file and its version, and the core is left running. So does a core, found
//! running or started meanwhile by another client, that does not carry the environment the base's
//! start gives the core (Issue 1236): by what its process shows, or else by what the core's
//! programs get, since a core that macOS's launchd started does not show it (Issue 2737). Where
//! the system shows nothing and the core does not answer, `up` says so and goes on (Issue 2529).

use crate::agents::version;
use crate::base::{self, BaseError};
use crate::daemon::{self, launch, person_key};
use crate::db::writer::{StateWriter, write_event};
use crate::spec::ErrorKind;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

const USAGE: &str = "usage: makiba up [--no-secretary]\n";

/// What `up` says when it started `makibad` itself. The `makiba upgrade` of an older release reads
/// this line of a newer one's `up`, so it keeps its words.
pub(crate) const STARTED: &str = "makibad: started";

/// The variable that shows `up` runs inside an agent or in a terminal of the base, if any.
pub(crate) fn agent_variable() -> Option<String> {
    agent_variables().next()
}

fn agent_variables() -> impl Iterator<Item = String> {
    std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .filter(|k| k.starts_with("CLAUDE") || base::TERMINAL_VARS.contains(&k.as_str()))
}

/// The one of `agent_variables` a person also exports by hand (Issue 2738).
const HAND_SET: &str = "CLAUDE_CODE_OAUTH_TOKEN";

/// The words of a verb that refuses for `agent_variable`: `as_inside`, unless `HAND_SET` is the
/// only sign, so that the shell may well be the person's own. Never a variable's value.
pub(crate) fn agent_refusal(command: &str, as_inside: String) -> String {
    if agent_variables().any(|k| k != HAND_SET) {
        return as_inside;
    }
    format!(
        "{HAND_SET} is set in this shell, and `{command}` does not run with it: unset it (`unset \
         {HAND_SET}`), or open a new terminal without it, and run `{command}` again"
    )
}

/// Claude Code's own variable, if any: this program was started by an agent, wherever it runs.
pub(crate) fn claude_variable() -> Option<String> {
    std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .find(|k| k.starts_with("CLAUDE"))
}

type Failure = (ErrorKind, String);

fn unavailable<E: std::fmt::Display>(what: &str) -> impl Fn(E) -> Failure + '_ {
    move |e| (ErrorKind::Unavailable, format!("{what}: {e}"))
}

/// How long `up` waits in all for the ledger's write lock when another process (a running
/// `makibad`, a `makiba` command) holds it, longer than one connection's 5 s busy timeout (Issue 288).
const LEDGER_WAIT: Duration = Duration::from_secs(30);

/// The test seam (Issue 608, spec section 2): with it naming a file, `up` appends to it one JSON
/// line, `{"waited_ms": N}`, each time a try for the ledger's write lock is refused busy and is
/// tried again, N being how long that wait for the lock has lasted so far. A test that holds the
/// lock reads it to know `up` met the lock and waited.
pub const LEDGER_BUSY_MARK_ENV: &str = "MAKIBA_LEDGER_BUSY_MARK";

/// The test seam's line, if the variable names a file; one that cannot be written is said in the
/// log, and the wait goes on.
fn mark_busy(waited: Duration) {
    let Some(path) = std::env::var_os(LEDGER_BUSY_MARK_ENV).filter(|v| !v.is_empty()) else {
        return;
    };
    let line = format!(
        "{}\n",
        serde_json::json!({ "waited_ms": waited.as_millis() as u64 })
    );
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()));
    if let Err(e) = written {
        eprintln!(
            "makiba up: cannot mark a busy ledger in {}: {e}",
            Path::new(&path).display()
        );
    }
}

/// Run `f` on `state.db` in `dir` inside one write transaction, committed when `f` succeeds. The
/// write lock is waited for up to `LEDGER_WAIT`, each try's busy timeout cut to what is left of
/// it; when the wait runs out the ledger is said to be busy, not an internal error.
fn with_ledger<T>(
    dir: &Path,
    f: impl FnMut(&StateWriter) -> Result<T, Failure>,
) -> Result<T, Failure> {
    with_ledger_for(dir, LEDGER_WAIT, f)
}

/// `with_ledger`, waiting `wait` in all for the write lock. Opening the ledger may itself wait up
/// to one connection's busy timeout (5 s) before this wait is applied.
fn with_ledger_for<T>(
    dir: &Path,
    wait: Duration,
    mut f: impl FnMut(&StateWriter) -> Result<T, Failure>,
) -> Result<T, Failure> {
    crate::move_org::hold_shared(dir)?;
    let path = dir.join("state.db");
    let start = Instant::now();
    let until = start + wait;
    loop {
        let locked = StateWriter::open(&path).and_then(|w| {
            let left = until.saturating_duration_since(Instant::now());
            w.conn()
                .busy_timeout(left.min(Duration::from_secs(5)))
                .map_err(crate::db::Error::from)?;
            w.begin()?;
            Ok(w)
        });
        let w = match locked {
            Ok(w) => w,
            Err(e) if crate::db::is_busy(&e) && Instant::now() < until => {
                mark_busy(start.elapsed());
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            Err(e) if crate::db::is_busy(&e) => {
                return Err((
                    ErrorKind::Unavailable,
                    format!(
                        "the ledger {} is busy: another makiba process has held its write lock for {} s; \
                         wait a moment and run `makiba up` again (`makiba status` shows what runs)",
                        path.display(),
                        wait.as_secs()
                    ),
                ));
            }
            Err(e) => {
                return Err((ErrorKind::Internal, format!("cannot open state.db: {e}")));
            }
        };
        let out = f(&w);
        match &out {
            Ok(_) => w
                .commit()
                .map_err(|e| (ErrorKind::Internal, format!("cannot write state.db: {e}")))?,
            Err(_) => {
                let _ = w.rollback();
            }
        }
        return out;
    }
}

/// `claude --version` must be at or above the lowest supported version and not refused by name;
/// a version newer than the newest checked one is said so in one line and accepted.
pub(crate) fn check_claude() -> Result<(), Failure> {
    let out = Command::new("claude")
        .arg("--version")
        .output()
        .map_err(unavailable("cannot run `claude --version`"))?;
    if !out.status.success() {
        return Err((
            ErrorKind::Unavailable,
            format!("`claude --version` failed: {}", out.status),
        ));
    }
    let note = version::check(&String::from_utf8_lossy(&out.stdout)).map_err(|e| {
        (
            ErrorKind::Unavailable,
            format!("{e}; no secretary or worker is started"),
        )
    })?;
    if let Some(line) = note {
        println!("claude: {line}");
    }
    Ok(())
}

/// `git --version` must be at or above `run_repo::GIT_LOWEST` (Issue 241: `update` merges with
/// `git merge-tree --write-tree`).
pub(crate) fn check_git() -> Result<(), Failure> {
    // Issue 2531: on macOS without the Command Line Tools /usr/bin/git only opens Apple's
    // installer (unmeasured): it is not run. Denied is not recorded as a failure.
    if crate::prereq::git_shim_without_tools() {
        return Err((
            ErrorKind::Denied,
            "git is only the stub of Apple's Command Line Tools: run xcode-select --install, then \
             run makiba up again; nothing was started"
                .into(),
        ));
    }
    let out = Command::new("git")
        .arg("--version")
        .output()
        .map_err(unavailable("cannot run `git --version`"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let (a, b) = daemon::run_repo::GIT_LOWEST;
    match daemon::run_repo::git_new_enough(&text) {
        Some(true) => Ok(()),
        found => Err((
            ErrorKind::Unavailable,
            format!(
                "{} git {a}.{b} or newer is needed (makibad merges with git merge-tree --write-tree); no secretary or worker is started",
                if found.is_none() {
                    format!("cannot read a git version from {:?};", text.trim())
                } else {
                    format!("{} is too old:", text.trim())
                }
            ),
        )),
    }
}

/// Issue 2616: on macOS an agent whose sandbox cannot start goes on, so nothing is started there
/// where none starts.
pub(crate) fn check_sandbox() -> Result<(), Failure> {
    sandbox_judged(
        crate::agents::SandboxTrial::here().as_ref(),
        &daemon::state_dir(),
    )
}

/// The refusal when `trial` starts no sandbox, in the conversation language of the organization in
/// `dir`, else this environment's. `denied`: the person acts on it at once, so no failure is
/// recorded.
pub fn sandbox_judged(
    trial: Option<&crate::agents::SandboxTrial>,
    dir: &Path,
) -> Result<(), (ErrorKind, String)> {
    let Some(trial) = trial.filter(|t| t.refused().is_some()) else {
        return Ok(());
    };
    let lang = read_only(dir)
        .and_then(|c| daemon::language::conversation_language(&c).ok())
        .unwrap_or_else(daemon::language::environment_language);
    let words = crate::words::Words::doctor(lang.as_deref().unwrap_or("en"));
    let said = [
        words.get("seatbelt"),
        words.fill("seatbelt.fix", &[("x", trial.line())]),
        words.get("seatbelt_up"),
    ];
    Err((ErrorKind::Denied, said.join("\n")))
}

/// Issue 1919: `makibad` needs a place for its door (`$MAKIBA_DOOR`, else under
/// `$XDG_RUNTIME_DIR`; an empty value counts as unset). Without one, `makiba <verb>` is refused
/// here, before the base is started or stopped: a start that only `makibad` then refuses leaves
/// the base running where a later shell with the variable set does not look.
pub(crate) fn check_door_place(verb: &str) -> Result<(), Failure> {
    let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    if set("XDG_RUNTIME_DIR") || set("MAKIBA_DOOR") {
        return check_socket_lengths();
    }
    Err((
        ErrorKind::Denied,
        format!(
            "neither XDG_RUNTIME_DIR nor MAKIBA_DOOR is set, so makibad would have no place for \
             its door; the base and makibad were not started. Add these two lines to your \
             shell's login profile, then open a new login shell and run makiba {verb} again \
             from there: {} and {}",
            crate::prereq::EXPORT_LINE,
            crate::prereq::MKDIR_LINE
        ),
    ))
}

/// Issue 974: the door's socket and the base's session socket fit `sun_path` on this system
/// (`socket_len::SUN_PATH_MAX`), else the verb is refused before anything is started. Not asked on
/// the test transport (the places hold endpoint files) or for the stand-in base.
fn check_socket_lengths() -> Result<(), Failure> {
    if crate::transport::test_endpoints_on() {
        return Ok(());
    }
    let door = if crate::cli::door_off() {
        None
    } else {
        crate::cli::door_path()
    };
    let session = std::env::var("MAKIBA_BASE_SESSION").unwrap_or_else(|_| "makiba".into());
    let base_socket = (std::env::var("MAKIBA_BASE").as_deref() != Ok("stub"))
        .then(|| base::session_socket(&session));
    let door_from_env = std::env::var_os("MAKIBA_DOOR").is_some_and(|v| !v.is_empty());
    match base::socket_len::own_sockets_problem_from(
        door.as_deref(),
        base_socket.as_deref(),
        door_from_env,
    ) {
        None => Ok(()),
        Some(m) => Err((ErrorKind::Denied, m)),
    }
}

/// Whether a `makibad` holds the lock of the state folder `dir`.
pub(crate) fn daemon_running(dir: &Path) -> Result<bool, Failure> {
    let path = dir.join("makibad.lock");
    let file: File = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(unavailable("cannot open the lock file"))?;
    match file.try_lock() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => Err((ErrorKind::Internal, format!("cannot lock: {e}"))),
    }
}

/// The test seam (Issue 1061, spec section 2): how long, in whole seconds, `up` waits for the
/// `makibad` it started to be subscribed to the base. Nothing in makiba sets it.
pub const SUBSCRIBE_SECS_ENV: &str = "MAKIBA_UP_SUBSCRIBE_SECS";

/// The bound `up` waits for makibad's subscription: `SUBSCRIBE_SECS_ENV` when it is a whole
/// number from 1 to 20 (the seam only shortens it), else 20.
fn subscribe_bound() -> u64 {
    std::env::var(SUBSCRIBE_SECS_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|s| (1..=20).contains(s))
        .unwrap_or(20)
}

/// Start `makiba daemon` detached, with the variables of section 6.4 removed, and wait until it
/// has subscribed to the base. With `secretary` it launches the secretary unless one runs.
fn start_daemon(dir: &Path, secretary: bool) -> Result<(), Failure> {
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe().map_err(unavailable("cannot find makiba"))?;
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("makibad.log"))
        .map_err(unavailable("cannot open makibad.log"))?;
    // Where the lines written after this start begin: an earlier makibad's lines are not this
    // one's cause. (A second `up` racing this one appends to the same log; its lines may show.)
    let start = log.metadata().map(|m| m.len()).unwrap_or(0);
    let mut cmd = Command::new(exe);
    cmd.arg("daemon");
    if secretary {
        cmd.env(daemon::secretary::SECRETARY_ENV, "1");
    } else {
        cmd.env_remove(daemon::secretary::SECRETARY_ENV);
    }
    cmd.stdin(Stdio::null())
        .stdout(log.try_clone().map_err(unavailable("makibad.log"))?)
        .stderr(log)
        .process_group(0);
    for v in launch::unset() {
        cmd.env_remove(v);
    }
    let mut child = cmd.spawn().map_err(unavailable("cannot start makibad"))?;
    // Ready = the dispatcher row names this child and says it is subscribed (its lock is taken
    // earlier, before the base has answered).
    let pid = child.id();
    let ready = || -> bool {
        rusqlite::Connection::open_with_flags(
            dir.join("state.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .and_then(|c| {
            c.query_row(
                "SELECT subscribed FROM dispatcher WHERE id = 1 AND pid = ?1",
                [pid],
                |r| r.get::<_, i64>(0),
            )
        })
        .is_ok_and(|s| s == 1)
    };
    let secs = subscribe_bound();
    let until = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < until {
        if let Some(status) = child.try_wait().map_err(unavailable("makibad"))? {
            return Err((
                ErrorKind::Unavailable,
                format!(
                    "makibad exited at once ({status}); see {}{}",
                    dir.join("makibad.log").display(),
                    log_tail(&dir.join("makibad.log"), start)
                ),
            ));
        }
        if ready() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err((
        ErrorKind::Unavailable,
        format!(
            "makibad is not subscribed to the base after {secs} s; see {}{}",
            dir.join("makibad.log").display(),
            log_tail(&dir.join("makibad.log"), start)
        ),
    ))
}

/// How many of the log's last lines `up` prints when makibad exits at once (Issue 716) or is not
/// subscribed in time (Issue 768).
const TAIL_LINES: usize = 5;
/// The most characters of one such line that `up` prints.
const TAIL_LINE_CHARS: usize = 500;

/// The last lines written to `log` after byte `start`, bounded by `TAIL_LINES` and
/// `TAIL_LINE_CHARS`, as text to append to the notice of its failure; empty when it wrote none.
pub(crate) fn log_tail(log: &Path, start: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let mut bytes = Vec::new();
    let read = File::open(log).and_then(|mut f| {
        f.seek(SeekFrom::Start(start))?;
        f.read_to_end(&mut bytes)
    });
    if read.is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let mut out = String::new();
    for line in &lines[lines.len().saturating_sub(TAIL_LINES)..] {
        out.push_str("\n  ");
        match line.char_indices().nth(TAIL_LINE_CHARS) {
            Some((cut, _)) => {
                out.push_str(&line[..cut]);
                out.push_str(" ...");
            }
            None => out.push_str(line),
        }
    }
    if out.is_empty() {
        out
    } else {
        format!("; its last lines:{out}")
    }
}

/// A core newer than the pin is said (both versions) when its schema has what makiba uses, and
/// refused naming what is missing when it does not (the check is in `Base::hello`).
fn newer_core(answer: &Result<base::BaseInfo, BaseError>) -> Result<(), Failure> {
    match answer {
        Ok(info) if base::version::is_newer_same_line(&info.version) => {
            println!("warning: {}", base::version::warning(&info.version));
        }
        Err(BaseError::Other(d)) if d.kind == base::version::SCHEMA_KIND => {
            return Err((ErrorKind::Unavailable, d.message.clone()));
        }
        _ => {}
    }
    Ok(())
}

/// The refusal of a core of session `session` that runs `found`, not the pinned release
/// (docs/design/base-upgrade.md section 4). An older core names `base upgrade` by the path of
/// this binary, so that the right build is named even when `PATH` finds another.
fn other_version(session: &str, found: &str) -> Failure {
    use std::cmp::Ordering;
    let pinned = base::version::PINNED;
    let head = format!("the base of session {session} runs {found}");
    let text = match base::version::compare_with_pinned(found) {
        Some(Ordering::Less) => {
            let exe = std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| "makiba".into());
            let run = crate::shell::word(&exe);
            format!(
                "{head}, this makiba pins {pinned}. To take {pinned}: `{run} base upgrade` (it asks \
                 before ending the base's terminals)"
            )
        }
        Some(Ordering::Greater) => format!(
            "{head}, this makiba pins {pinned}: this makiba is older than the base. Run the makiba \
             that pins {found} by its path"
        ),
        _ => format!("{head}, which this makiba cannot compare with {pinned}"),
    };
    (ErrorKind::Unavailable, text)
}

/// After the base's start: the version of the core that answers, when it is not the pinned one
/// (Issue 382). While nothing listens yet it asks again every 100 ms for up to 5 s; anything
/// else (the pinned version, still nothing, another error) is `None`, and `up` goes on as before.
fn started_version(the_base: &dyn base::Base) -> Option<String> {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        match the_base.hello() {
            Err(BaseError::UnsupportedVersion { found, .. }) => return Some(found),
            Err(BaseError::Unavailable(d)) if d.kind == "connect" && Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(100));
            }
            _ => return None,
        }
    }
}

/// The refusal of a core of session `session` that the base's own start started and that runs
/// `found`, not the pinned release (Issue 382). The text is the base's
/// (`base::started_other_version`); the way out is named by the path of this binary. It says
/// what `up` left undone, which `base upgrade` (whose last step is `run`) passes on in its own
/// failure.
fn started_other_version(session: &str, found: &str) -> Failure {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "makiba".into());
    (
        ErrorKind::Unavailable,
        format!(
            "{}. `up` stopped there: no run was resumed and makibad was not started",
            base::started_other_version(session, found, &exe)
        ),
    )
}

/// The core of session `session` against the environment the base's start gives the core
/// (Issue 1236). A core that lacks it and holds no terminal when read is stopped, the base is
/// started again and the new core judged once more, with a notice to the secretary when it
/// carries the environment (Issue 1259); any other core that lacks it is refused, and never
/// stopped. The line for `up` to print, if any (`judged`).
fn core_environment(
    session: &str,
    the_base: &dyn base::Base,
    dir: &Path,
) -> Result<Option<String>, Failure> {
    let timeout = Duration::from_secs(10);
    let found = base::core_environment_of(session, timeout);
    let (base::CoreEnvironment::Lacks { pid, gaps }
    | base::CoreEnvironment::Unanswered { pid, gaps, .. }) = &found
    else {
        return judged(session, found, None);
    };
    let (pid, gaps) = (*pid, gaps.clone());
    match base::stop_if_empty(session, pid, timeout) {
        base::EmptyStop::Stopped => {}
        base::EmptyStop::MayHold => return judged(session, found, None),
        base::EmptyStop::Failed(e) => {
            return judged(session, found, Some(base::empty_core_not_stopped(&e)));
        }
    }
    // Until `pid` no longer serves the socket: nothing listens there, or another process does.
    // The cap is a hang watchdog only.
    let until = Instant::now() + Duration::from_secs(10);
    while base::still_serves(session, pid, Duration::from_secs(1)) {
        if Instant::now() >= until {
            let why = base::empty_core_not_stopped("it still served after 10 s");
            return judged(session, found, Some(why));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    println!("{}", base::stopped_empty_core(session, pid));
    the_base.start().map_err(|e| {
        (
            ErrorKind::Unavailable,
            format!("cannot start the base: {e}"),
        )
    })?;
    if let Some(found) = started_version(the_base) {
        return Err(started_other_version(session, &found));
    }
    // The replacement may be a newer release of the line: warned, or refused when its schema lacks
    // what makiba uses.
    newer_core(&the_base.hello())?;
    match base::core_environment_of(session, timeout) {
        base::CoreEnvironment::Carried => {
            let body = base::replaced_empty_core(session, pid, &gaps);
            if let Err((_, e)) = with_ledger(dir, |w| {
                daemon::door::up_notice(w, &body).map_err(|e| (ErrorKind::Internal, e.to_string()))
            }) {
                keep_notice(dir, "base", NOTICE, std::slice::from_ref(&body), &e);
            }
            Ok(None)
        }
        again => judged(session, again, Some(base::started_in_place_of(pid))),
    }
}

/// What `up` does with the core's environment as found: goes on when it is carried; goes on and
/// prints the line given, that it was not checked, when no process is named or the system showed
/// nothing of it (Issue 2529); and refuses it otherwise (Issue 1236), saying so where the core did
/// not tell what its programs get (Issue 2737). `more` is said after the refusal of a core that
/// lacks it (Issue 1259).
pub fn judged(
    session: &str,
    found: base::CoreEnvironment,
    more: Option<String>,
) -> Result<Option<String>, (ErrorKind, String)> {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "makiba".into());
    let stopped = "`up` stopped there: no run was resumed and makibad was not started";
    let lacks = |pid: u32, gaps: &[String], more: Option<String>| {
        let more = more.map(|m| format!("{m} ")).unwrap_or_default();
        let text = base::lacks_environment(session, pid, gaps, &exe);
        Err((ErrorKind::Unavailable, format!("{text} {more}{stopped}")))
    };
    match found {
        base::CoreEnvironment::Carried => Ok(None),
        base::CoreEnvironment::NoPid => Ok(Some(format!(
            "base: the environment of the core of session {session} was not checked: no process \
             serving {} could be read",
            base::session_socket(session).display()
        ))),
        base::CoreEnvironment::Withheld { pid } => {
            Ok(Some(base::environment_withheld(session, pid)))
        }
        base::CoreEnvironment::Lacks { pid, gaps } => lacks(pid, &gaps, more),
        base::CoreEnvironment::Unanswered { pid, gaps, why } => {
            let told = [Some(base::programs_not_told(&why)), more];
            let told: Vec<String> = told.into_iter().flatten().collect();
            lacks(pid, &gaps, Some(told.join(" ")))
        }
        base::CoreEnvironment::Unreadable { pid, error } => {
            let run = crate::shell::word(&exe);
            Err((
                ErrorKind::Unavailable,
                format!(
                    "the environment of the core of session {session} (pid {pid}) cannot be read \
                     ({error}), so `up` cannot tell whether it carries what `makiba up` gives the \
                     core (Issue 1236). Stop it with `{run} down --stop-base`, then run `{run} up` \
                     again. {stopped}"
                ),
            ))
        }
    }
}

/// Issue 2432: refused before anything is made when the state folder's path is not UTF-8 (the
/// refusal is `denied`: the person acts on it at once, so no record is kept for a next `up`).
pub(crate) fn check_state_folder() -> Result<(), Failure> {
    match daemon::state_dir_refusal(&daemon::state_dir()) {
        Some(why) => Err((ErrorKind::Denied, why)),
        None => Ok(()),
    }
}

/// Everything `up` does but take the session lock, which `main` takes shared and
/// `base upgrade` (which calls this at its last step) holds exclusively.
pub(crate) fn run(secretary: bool) -> Result<(), Failure> {
    if let Some(v) = agent_variable() {
        return Err((
            ErrorKind::Denied,
            agent_refusal(
                "makiba up",
                format!(
                    "{v} is set: this shell is inside an agent or a terminal of the base, and what \
                     starts the base hands its environment to every terminal. Run `makiba up` from \
                     a login shell"
                ),
            ),
        ));
    }
    check_state_folder()?;
    check_claude()?;
    check_git()?;
    check_sandbox()?;
    check_door_place("up")?;
    // Issue 1459: said, not refused: Claude Code's settings may name the programs' paths.
    if let Some(line) = crate::agents::sandbox_missing() {
        println!("{line}");
    }
    let session = std::env::var("MAKIBA_BASE_SESSION").unwrap_or_else(|_| "makiba".into());
    let the_base = base::connect_session_for_start(&session, Duration::from_secs(10));
    // With the stand-in (`MAKIBA_BASE=stub`, the switch makibad reads) the base makibad uses is not
    // the one probed here, and the stand-in never stops: no probe.
    let probe = (std::env::var("MAKIBA_BASE").as_deref() != Ok("stub")).then(|| the_base.hello());
    // A core of another version is refused before anything is started or the ledger is opened.
    if let Some(Err(BaseError::UnsupportedVersion { found, .. })) = &probe {
        return Err(other_version(&session, found));
    }
    if let Some(answer) = &probe {
        newer_core(answer)?;
    }
    // Nothing listening at the base's socket: the base is stopped, and its programs with it.
    let stopped = matches!(&probe, Some(Err(BaseError::Unavailable(d))) if d.kind == "connect");
    let dir = daemon::state_dir();
    std::fs::create_dir_all(&dir).map_err(unavailable("cannot create the state folder"))?;
    // Issue 2614: for the first `up`, whose state folder is made here, and `base upgrade`'s start.
    crate::move_org::hold_shared(&dir)?;
    // Issue 563: a stalled makibad may hold the ledger's write lock, so it is named before any
    // ledger write, and `up` writes and starts nothing.
    refuse_stalled(&dir)?;
    // The key file is written under the ledger's lock; a try that waited finds it there and keeps it.
    with_ledger(&dir, |w| {
        person_key::ensure(w, &crate::cli::person_key_path()).map_err(|e| (ErrorKind::Internal, e))
    })?;
    // Issue 695: the failures of earlier `up`s kept beside the ledger become their notice and
    // entry now that it can be written. One that is not taken stays for the next `up`.
    // Those of the approval key step wait for that step's own transaction (`write_key_step`).
    match with_ledger(&dir, |w| {
        take_records(w, &dir, false).map_err(|e| (ErrorKind::Internal, e))
    }) {
        Ok(taken) => remove_kept(&taken),
        Err((_, e)) => say_not_taken(&e),
    }
    // Issue 590: outside the ledger's lock, so ssh-keygen never lengthens a hold of it. Every agent
    // runs in a terminal of a base on this machine, of this organization or of another that may
    // share the key's place. With the stand-in (`MAKIBA_BASE=stub`) nothing was probed and no
    // base is read.
    let scan_base = || match &probe {
        None => BaseScan::not_read(),
        Some(_) => base_agents_that_may_read(&dir),
    };
    // Issue 2529: once, before the first use of the pid of a socket's process: the key step tells
    // the base's own sockets by it, and the check of the core's environment finds the core by it.
    if probe.is_some()
        && let Some(line) = base::socket_process_told(base::process::TOLD_BY)
    {
        println!("{line}");
    }
    let (needs_person, pass) = approval_key(&dir, &scan_base);
    // Issue 664: what needs the person reaches the secretary as a notice and the person as a
    // pending entry, written here, before makibad starts or beside a running one. A failed write
    // does not stop `up`, as nothing in the key step does. Issue 949: the entry carries the case
    // a pass lets past, when the step gives one.
    // Issue 696: a clean step withdraws the entry an earlier `up` left open for it, with one
    // notice; with none open and no record of it kept, no writer is opened for it.
    if !needs_person.is_empty()
        || key_record_waits(&dir)
        || read_only(&dir)
            .is_some_and(|c| daemon::door::up_entry_open(&c, "approval_key").unwrap_or(false))
    {
        match with_ledger(&dir, |w| {
            write_key_step(w, &dir, &needs_person, pass.as_ref())
        }) {
            Ok(taken) => remove_kept(&taken),
            Err((_, e)) if !needs_person.is_empty() => {
                keep_notice(&dir, "approval key", "approval_key", &needs_person, &e);
            }
            Err((_, e)) => eprintln!(
                "approval key: its open pending entry was not withdrawn: {e}; tell the secretary \
                 the key is made or kept with no warning"
            ),
        }
    }
    let internal = |e: crate::db::Error| (ErrorKind::Internal, e.to_string());
    // Suspended before the base is back: a makibad still running would otherwise see the stopped
    // workers' terminals missing on its reconnect and fail their runs first.
    // A stopped core left a shell in place of a kept secretary terminal: its launch is failed, so
    // `makibad` ends that terminal and launches a new secretary.
    if stopped {
        with_ledger(&dir, |w| {
            crate::down::suspend(w).map_err(internal)?;
            w.conn()
                .execute(
                    "UPDATE run_launch SET stage = 'failed', failed_reason = 'the base was stopped'
                     WHERE role = 'secretary' AND stage != 'failed'",
                    [],
                )
                .map_err(|e| internal(e.into()))
        })?;
    }
    the_base.start().map_err(|e| {
        (
            ErrorKind::Unavailable,
            format!("cannot start the base: {e}"),
        )
    })?;
    // The core the base's start started may be an older server found first (Issue 382):
    // refused before a run is resumed or `makibad` started. Not stopped: `up` stops only a core that
    // lacks makiba's environment and holds no terminal (Issue 1259).
    if probe.is_some()
        && let Some(found) = started_version(&*the_base)
    {
        return Err(started_other_version(&session, &found));
    }
    if probe.is_some() && stopped {
        newer_core(&the_base.hello())?;
    }
    // Issue 1236: the core that listens now, found running or started by another client meanwhile,
    // must carry the environment the base's start gives the core, which its terminals inherit.
    // Issue 1259: one that lacks it and holds no terminal is stopped and the base started again.
    if probe.is_some()
        && let Some(line) = core_environment(&session, &*the_base, &dir)?
    {
        println!("{line}");
    }
    // Printed only: the app's machine list is the person's (Issue 196). The line is for the app's
    // Windows beside a WSL base, so only there (Issue 1913).
    if base::app::on_wsl() {
        println!(
            "app: to see this organization in the app, run on the app's machine: {}",
            base::app_register_command(&session)
        );
    }
    let resumed = with_ledger(&dir, |w| resume(w).map_err(internal))?;
    if !resumed.is_empty() {
        println!("resumed: {}", resumed.join(" "));
    }
    let stall_seen = if daemon_running(&dir)? {
        let stall = stalled(&dir);
        match stall {
            Some((pid, age)) => println!("{}", stall_line(pid, age)),
            None => println!("makibad: already running"),
        }
        // Issue 1034: makibad takes approval-key.log in only at its start, so a line written while
        // it keeps running is taken in here, by the same take-in; one not taken stays for later.
        // No writer is opened when there is no file, nor beside a stalled makibad.
        let log = dir.join(daemon::approval_key_log::LOG);
        if stall.is_none() && std::fs::symlink_metadata(&log).is_ok() {
            match with_ledger(&dir, |w| {
                daemon::approval_key_log::take_in(w, &dir).map_err(|e| (ErrorKind::Internal, e))
            }) {
                Ok(0) => {}
                Ok(n) => {
                    println!("makiba up: {n} line(s) of approval-key.log taken into the ledger")
                }
                Err((_, e)) => eprintln!(
                    "makiba up: approval-key.log was not taken into the ledger: {e}; it stays \
                     for the next makiba up or makibad start"
                ),
            }
        }
        if secretary {
            // The running makibad's secretary pass takes the row up (Issue 46): it launches one
            // unless one runs, as at its start.
            with_ledger(&dir, |w| {
                w.conn()
                    .execute(
                        "INSERT INTO commands (actor, verb, args_json, status)
                         VALUES ('person', 'up', '{\"secretary\":true}', 'accepted')",
                        [],
                    )
                    .map_err(|e| internal(e.into()))
            })?;
            println!(
                "secretary: asked of the running makibad, launched unless one runs (see makiba status)"
            );
        } else {
            println!("secretary: not asked (--no-secretary)");
        }
        stall.is_some()
    } else {
        if let Some(u) = unrecorded(&dir) {
            println!(
                "makibad: the previous makibad (pid {}) stopped without recording it; its last \
                 heartbeat was {}. How it stopped is not recorded: a kill, the machine stopping, \
                 or a crash (see makibad.log and the system journal)",
                u.pid,
                u.heartbeat_at.as_deref().unwrap_or("unknown")
            );
        }
        start_daemon(&dir, secretary)?;
        println!("{STARTED}");
        println!(
            "secretary: {} (see makiba status)",
            if secretary {
                "launching unless one runs"
            } else {
                "not started (--no-secretary)"
            }
        );
        false
    };
    // Issue 815: an `up` that ran to its end withdraws the entry an earlier failing `up` left
    // open (subject `up`), with one notice, as a clean key step does for its own (Issue 696);
    // here at the end, so that an `up` that fails after its key step leaves it open. Not beside
    // a stalled makibad, whose line this `up` printed. With none open, no writer is opened.
    if !stall_seen
        && read_only(&dir).is_some_and(|c| daemon::door::up_entry_open(&c, "up").unwrap_or(false))
        && let Err((_, e)) = with_ledger(&dir, |w| {
            daemon::door::up_clean(w, "up").map_err(|e| (ErrorKind::Internal, e.to_string()))
        })
    {
        eprintln!(
            "makiba up: its open pending entry was not withdrawn: {e}; tell the secretary makiba \
             up ran to its end"
        );
    }
    Ok(())
}

/// The approval key (Issue 590, docs/design/acceptance-approval.md section 3): kept private when
/// it exists, made when it is absent and nothing that could read it runs, its line printed. `up`
/// goes on whatever happens here: without the key no approval can be signed. `on_base`: the
/// agents running on a base of this machine that may read it (`base_agents_that_may_read`),
/// scanned by `scan_base`, which may be called again. Returns the lines printed that leave the
/// person something to do (Issue 664), in order, and the case a pass of the person lets past
/// (Issue 949), when the scan refuses a key that is absent.
fn approval_key(
    dir: &Path,
    scan_base: &dyn Fn() -> BaseScan,
) -> (Vec<String>, Option<serde_json::Value>) {
    let base = scan_base();
    let on_base = &base.agents;
    let mut pass = None;
    let key = crate::cli::approval_key_path();
    let staging = crate::cli::approval_staging_path();
    let way = "run makiba down --secretary, then makiba up";
    // Every line goes out as before, on its stream; the ones that need the person are kept.
    let mut needs = Vec::new();
    let mut say = |line: String, on_stderr: bool, needs_person: bool| {
        if on_stderr {
            eprintln!("{line}");
        } else {
            println!("{line}");
        }
        if needs_person {
            needs.push(line);
        }
    };
    let lacking = lacking_deny(dir, &key);
    // The key's line, and whether it could not be printed (on stderr, for the person).
    let signer = |how: &str| match crate::cli::approval_signer_line(&key) {
        Ok(line) => (
            format!(
                "approval key: {} ({how}); its line for .github/acceptance-approvers: {line}",
                key.display()
            ),
            false,
        ),
        Err(e) => (
            format!("approval key: {} ({how}); {e}", key.display()),
            true,
        ),
    };
    match person_key::keep_approval(&key, &staging) {
        Ok(true) => {
            let (line, failed) = signer("kept");
            say(line, failed, failed);
            match &lacking {
                Ok(ids) if ids.is_empty() => {}
                Ok(ids) => say(
                    format!(
                        "approval key: warning: agents launched without its deny rule: {}; {way}",
                        ids.join(" ")
                    ),
                    false,
                    true,
                ),
                Err(e) => say(format!("approval key: warning: {e}"), false, true),
            }
            match &on_base {
                Ok(agents) if agents.is_empty() => {}
                Ok(agents) => say(
                    format!(
                        "approval key: warning: agents on the base may read it: {}; {way}",
                        agents.join(", ")
                    ),
                    false,
                    true,
                ),
                Err(e) => say(format!("approval key: warning: {e}"), false, true),
            }
        }
        Ok(false) => match approval_refusal(dir, on_base, &lacking) {
            // Issue 949: the case the person may pass, or the pass of it they gave.
            Some(why) => {
                let case = up_case_of(dir, &base, &key);
                let sum = case["case_sum"].as_str().unwrap_or_default().to_string();
                match unclaimed_up_pass(dir, &sum) {
                    None => {
                        say(format!("approval key: not made: {why}; {way}"), false, true);
                        pass = Some(case);
                    }
                    Some(event) => {
                        // The scan again, the base too: the case passed must be the one now.
                        let again_base = scan_base();
                        let again = up_case_of(dir, &again_base, &key);
                        let claimed = if again["case_sum"] != case["case_sum"] {
                            Err("the scan changed since it was given".to_string())
                        } else {
                            with_ledger(dir, |w| {
                                claim_up_pass(w, dir, &again_base, event, &sum, &key)
                                    .map_err(|e| (ErrorKind::Internal, e))
                            })
                            .map_err(|(_, e)| e)
                        };
                        match claimed {
                            Err(e) => {
                                say(
                                    format!(
                                        "approval key: not made: {why}; the pass {event} was not \
                                         claimed: {e}; {way}"
                                    ),
                                    false,
                                    true,
                                );
                                pass = Some(again);
                            }
                            Ok(()) => match person_key::make_approval(&key, &staging) {
                                Ok(true) => {
                                    let how = format!("created by the person's pass {event}");
                                    let (line, failed) = signer(&how);
                                    say(line, failed, failed);
                                    if let Err(e) = record_passed_key(dir, &key, &why, event) {
                                        say(
                                            format!(
                                                "approval key: made by the person's pass {event} \
                                                 but approval_key_made was not recorded: {e}"
                                            ),
                                            true,
                                            true,
                                        );
                                    }
                                }
                                made => {
                                    let e = match made {
                                        Err(e) => e.to_string(),
                                        _ => "another call put its key in place first".into(),
                                    };
                                    say(
                                        format!(
                                            "approval key: cannot make {}: {e}; the pass {event} \
                                             is spent",
                                            key.display()
                                        ),
                                        true,
                                        true,
                                    );
                                    pass = Some(again);
                                }
                            },
                        }
                    }
                }
            }
            None => match person_key::make_approval(&key, &staging) {
                // False: another call's link put its key in place first (Issue 700).
                Ok(made) => {
                    let (line, failed) = signer(if made {
                        "created"
                    } else {
                        "made by another call"
                    });
                    say(line, failed, failed);
                }
                Err(e) => say(
                    format!(
                        "approval key: cannot make {}: {e}; makiba merge approve cannot sign \
                             an acceptance approval until it exists",
                        key.display()
                    ),
                    true,
                    true,
                ),
            },
        },
        Err(e) => say(format!("approval key: {e}"), true, true),
    }
    (needs, pass)
}

/// The case of `up`'s approval key stop for the scan of the base `base` (Issue 949).
fn up_case_of(dir: &Path, base: &BaseScan, key: &Path) -> serde_json::Value {
    up_case_on(dir, base, key, None)
}

/// `up_case_of`, the ledger read on `in_tx` when given (`approval_scan`).
fn up_case_on(
    dir: &Path,
    base: &BaseScan,
    key: &Path,
    in_tx: Option<&rusqlite::Connection>,
) -> serde_json::Value {
    let scan = approval_scan(dir, base, key, in_tx).join("\n");
    crate::stop_pass::up_case(&resolved(key), &scan)
}

/// The person's newest `stop_passed` of holder `up` whose case sum is `sum`, that no
/// `stop_pass_used` claims (stop-pass.md section 5.2).
const UP_PASS: &str = "SELECT p.id FROM events p
     WHERE p.kind = 'stop_passed' AND p.actor = 'person'
       AND json_extract(p.payload_json, '$.holder') = 'up'
       AND json_extract(p.payload_json, '$.case_sum') = ?1
       AND NOT EXISTS (SELECT 1 FROM events u WHERE u.kind = 'stop_pass_used'
                         AND json_extract(u.payload_json, '$.pass_event') = p.id)
     ORDER BY p.id DESC LIMIT 1";

/// `UP_PASS` read on a read-only connection; none when the ledger cannot be read.
fn unclaimed_up_pass(dir: &Path, sum: &str) -> Option<i64> {
    use rusqlite::OptionalExtension;
    read_only(dir)?
        .query_row(UP_PASS, [sum], |r| r.get(0))
        .optional()
        .ok()
        .flatten()
}

/// Claim the pass `event` of the case `sum` (Issue 949), in the caller's transaction, before the
/// key is made: the case, its ledger part read in this transaction beside the base's scan `base`,
/// must still give `sum` (stop-pass.md section 4), and the pass must still be the person's
/// unclaimed pass of that case; `stop_pass_used` names it and the key's path. A crash or a
/// failure after this commits leaves the pass spent.
fn claim_up_pass(
    w: &StateWriter,
    dir: &Path,
    base: &BaseScan,
    event: i64,
    sum: &str,
    key: &Path,
) -> Result<(), String> {
    use rusqlite::OptionalExtension;
    if up_case_on(dir, base, key, Some(w.conn()))["case_sum"].as_str() != Some(sum) {
        return Err("the scan changed while the pass was claimed".into());
    }
    let found: Option<i64> = w
        .conn()
        .query_row(UP_PASS, [sum], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?;
    if found != Some(event) {
        return Err(format!(
            "it is not the person's unclaimed pass of this case (found {found:?})"
        ));
    }
    write_event(
        w,
        "stop_pass_used",
        "makibad",
        None,
        &serde_json::json!({
            "pass_event": event, "holder": crate::stop_pass::HOLDER_UP, "case_sum": sum,
            "where": {"key": resolved(key)},
        }),
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Record the key made by the person's pass `event` (Issue 949) as `approval-key --make` records
/// its own: `approval_key_made`, actor `person`, with the refusal the scan gave (`scan`) and the
/// pass.
fn record_passed_key(dir: &Path, key: &Path, why: &str, event: i64) -> Result<(), String> {
    let mut payload =
        serde_json::json!({"path": key.to_string_lossy(), "scan": why, "pass": event});
    match crate::cli::approval_signer_line(key) {
        Ok(line) => payload["public"] = line.into(),
        Err(e) => {
            payload["public"] = serde_json::Value::Null;
            payload["public_error"] = e.into();
        }
    }
    with_ledger(dir, |w| {
        write_event(w, "approval_key_made", "person", None, &payload)
            .map_err(|e| (ErrorKind::Internal, e.to_string()))
    })
    .map(|_| ())
    .map_err(|(_, e)| e)
}

/// The live agents whose settings do not deny the approval key `key`, as the ledger of `dir`
/// knows them.
fn lacking_deny(dir: &Path, key: &Path) -> Result<Vec<String>, String> {
    match read_only(dir) {
        None => Ok(Vec::new()),
        Some(c) => person_key::agents_without_approval_deny(&c, &dir.join("settings"), key)
            .map_err(|e| format!("cannot read the agents of the ledger: {e}")),
    }
}

/// Why `up` would not make the approval key now (Issue 590), or `None` when it would: the scan
/// `up` and `makiba approval-key --make` (Issue 673) share. `on_base`: the agents on a base of
/// this machine that may read it; `lacking`: the live agents launched without its deny rule.
fn approval_refusal(
    dir: &Path,
    on_base: &Result<Vec<String>, String>,
    lacking: &Result<Vec<String>, String>,
) -> Option<String> {
    // A makibad already running may be one from before the key, whose launches would
    // not deny it: the key is made only by an `up` that starts makibad itself.
    if !matches!(daemon_running(dir), Ok(false)) {
        Some("makibad is running".to_string())
    } else if let Err(e) = on_base {
        Some(e.clone())
    } else if let Ok(agents) = on_base
        && !agents.is_empty()
    {
        // Their launches may come from a makiba before the key, or from another
        // organization, whose ledger this `up` does not read.
        Some(format!(
            "agents on the base may read it: {}",
            agents.join(", ")
        ))
    } else {
        match lacking {
            Ok(ids) if ids.is_empty() => None,
            Ok(ids) => Some(format!(
                "agents launched without its deny rule: {}",
                ids.join(" ")
            )),
            Err(e) => Some(e.clone()),
        }
    }
}

/// This organization's `makiba.org` tag: the state folder's absolute path, as `makibad` and
/// `down` write and read it.
fn organization(dir: &Path) -> String {
    std::fs::canonicalize(dir)
        .unwrap_or_else(|_| dir.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

/// The makiba agents running in the base's terminals, of every session on this machine, that may
/// read the approval key: a terminal is what runs, whatever the ledger says of its key (`down`
/// revokes a key before it ends the terminal). Each session is read with `list_session`, which
/// gives every organization's terminals on a connection without one (Issue 661: `list` refuses
/// there, and gives only one organization's). A session nothing listens at runs none; any other
/// failure to list one is an error, so the key is not made.
///
/// Issue 672: a socket of the folder is a session only when it answers `hello` as the pinned
/// base. One that does not (the base's own holder, or a real base failing) is skipped, named only
/// in the scan's lines (Issue 1472), only when a session that answered names the process serving
/// it in its `server.status` (`vouched`); otherwise it is an error, so a failing real base never
/// lets the key be made.
///
/// Issue 949: the scan goes on past a session it cannot read, so its lines (`BaseScan::lines`)
/// name every session, agent and socket; `agents` is the first failure, as before.
fn base_agents_that_may_read(dir: &Path) -> BaseScan {
    base_agents_that_may_read_key(dir, &crate::cli::approval_key_path())
}

/// `base_agents_that_may_read` for the key at `key` (Issue 1201: the operator key too).
fn base_agents_that_may_read_key(dir: &Path, key: &Path) -> BaseScan {
    let timeout = Duration::from_secs(5);
    let mut lines = Vec::new();
    let mut failed: Option<String> = None;
    let mut per_session = Vec::new();
    // The pids each session that answered names, by session.
    let mut named: Vec<(String, Vec<u32>)> = Vec::new();
    // The sockets that did not answer as the base: (socket, the hello error).
    let mut unanswered = Vec::new();
    let sessions = match base::sessions() {
        Ok(s) => s,
        Err(e) => {
            lines.push(format!("sessions: cannot list: {e}"));
            return BaseScan {
                lines,
                agents: Err(e),
            };
        }
    };
    // Each socket as it was listed: in the state layout a holder's socket sits in its session's
    // folder, not where its name alone would place it (Issue 1926).
    for (session, socket) in sessions {
        // Only a socket nothing listens at, or one gone, is a stopped session: the base's own
        // error names every failure to connect alike, so the socket is tried here first.
        if let Err(e) = crate::transport::connect(&socket) {
            if stopped_session(e.kind()) {
                lines.push(format!("session {session}: stopped"));
                continue;
            }
            lines.push(format!("session {session}: cannot connect: {e}"));
            failed.get_or_insert(format!("cannot connect to session {session}: {e}"));
            continue;
        }
        let the_base = base::connect(&socket, timeout);
        if let Err(e) = the_base.hello() {
            lines.push(format!(
                "session {session}: did not answer hello as the base"
            ));
            unanswered.push((socket, e));
            continue;
        }
        match the_base.list_session() {
            Ok(ts) => {
                lines.push(format!("session {session}: listed"));
                per_session.push((session.clone(), ts));
            }
            Err(e) => {
                lines.push(format!("session {session}: cannot list its terminals: {e}"));
                failed.get_or_insert(format!(
                    "cannot list the terminals of session {session}: {e}"
                ));
                continue;
            }
        }
        if let Ok(status) = base::server_status(&socket, timeout) {
            named.push((session, vouched(&status)));
        }
    }
    let conn = read_only(dir);
    let settings = dir.join("settings");
    let denies = |spawn: &str| {
        conn.as_ref().is_some_and(|c| {
            person_key::launch_denies_approval(c, &settings, spawn, key).unwrap_or(false)
        })
    };
    let agents = agents_that_may_read(&per_session, &organization(dir), &denies);
    lines.extend(may_read_lines(&agents));
    let all_named = || {
        let pids: Vec<String> = named
            .iter()
            .flat_map(|(_, p)| p.iter().map(u32::to_string))
            .collect();
        if pids.is_empty() {
            "none".to_string()
        } else {
            pids.join(" ")
        }
    };
    for (socket, e) in unanswered {
        let pid = base::socket_server_pid(&socket);
        match (pid, vouched_by(pid, &named)) {
            (Some(pid), Some(session)) => {
                lines.push(format!(
                    "skipped {}: its server (pid {pid}) belongs to the base of session {session}",
                    socket.display()
                ));
            }
            _ => {
                let pid = pid.map_or("unknown".to_string(), |p| p.to_string());
                lines.push(format!(
                    "not a known base: {} (pid {pid})",
                    socket.display()
                ));
                failed.get_or_insert(format!(
                    "cannot tell whether {} is a base: it did not answer hello as the base ({e}), \
                     and no base of this machine names its server (pid {pid}; the bases name: {})",
                    socket.display(),
                    all_named()
                ));
            }
        }
    }
    BaseScan {
        lines,
        agents: failed.map_or(Ok(agents), Err),
    }
}

/// The snapshot's lines of the agents that may read the key, sorted: a core lists its terminals
/// in an order of its own, and the same agents in another order are the same case (Issue 949).
fn may_read_lines(agents: &[String]) -> Vec<String> {
    let mut lines: Vec<String> = agents.iter().map(|a| format!("may read: {a}")).collect();
    lines.sort();
    lines
}

/// What `base_agents_that_may_read` found (Issue 949): its lines for the scan snapshot, in
/// order, and the agents that may read the key, or the first failure to tell.
struct BaseScan {
    lines: Vec<String>,
    agents: Result<Vec<String>, String>,
}

impl BaseScan {
    /// With the stand-in base (`MAKIBA_BASE=stub`) no base is read.
    fn not_read() -> BaseScan {
        BaseScan {
            lines: vec!["base: not read (the stand-in base)".into()],
            agents: Ok(Vec::new()),
        }
    }
}

/// The scan snapshot of the approval key step (Issue 949, stop-pass.md section 5.2): every reason
/// in a fixed order, none stopping the rest: whether makibad runs; the base's lines (`base`); the
/// live agents of the ledger launched without the key's deny rule; the key's resolved path. The
/// ledger is read on `in_tx` when given (the claiming transaction, stop-pass.md section 4), else
/// on a read-only connection of its own.
fn approval_scan(
    dir: &Path,
    base: &BaseScan,
    key: &Path,
    in_tx: Option<&rusqlite::Connection>,
) -> Vec<String> {
    let mut lines = vec![match daemon_running(dir) {
        Ok(true) => "makibad: running".to_string(),
        Ok(false) => "makibad: not running".to_string(),
        Err((_, e)) => format!("makibad: cannot tell: {e}"),
    }];
    lines.extend(base.lines.iter().cloned());
    let ledger = dir.join("state.db");
    let lacking = |c: &rusqlite::Connection| {
        person_key::agents_without_approval_deny(c, &dir.join("settings"), key)
            .map_err(|e| e.to_string())
    };
    if in_tx.is_some() || ledger.exists() {
        let read = match in_tx {
            Some(c) => lacking(c),
            None => rusqlite::Connection::open_with_flags(
                &ledger,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .map_err(|e| e.to_string())
            .and_then(|c| lacking(&c)),
        };
        match read {
            Ok(ids) => lines.extend(
                ids.iter()
                    .map(|id| format!("launched without its deny rule: {id}")),
            ),
            Err(e) => lines.push(format!("ledger agents: cannot read: {e}")),
        }
    }
    lines.push(format!("key: {}", resolved(key)));
    lines
}

/// The key's path as the case names it: absolute, as `launch_denies_approval` reads it.
fn resolved(key: &Path) -> String {
    std::path::absolute(key)
        .unwrap_or_else(|_| key.to_path_buf())
        .display()
        .to_string()
}

/// The processes a core vouches for as its own (Issue 672): its pid, and each holder that is
/// current or runs no terminal. An older holder that still runs terminals is not one: whether
/// the core's `terminal.list` covers its terminals is not established.
fn vouched(status: &base::ServerStatus) -> Vec<u32> {
    status
        .pid
        .into_iter()
        .chain(
            status
                .holders
                .iter()
                .filter(|h| h.current || h.terminals == Some(0))
                .map(|h| h.pid),
        )
        .collect()
}

/// The session whose base vouches for the process `pid` serving a socket that did not answer
/// (Issue 672): only one that names exactly that pid. No pid read: none.
fn vouched_by(pid: Option<u32>, named: &[(String, Vec<u32>)]) -> Option<&str> {
    let pid = pid?;
    named
        .iter()
        .find(|(_, pids)| pids.contains(&pid))
        .map(|(session, _)| session.as_str())
}

/// Whether a failure to connect to a session's socket means the session is stopped: refused (no
/// listener) or the socket gone. Any other (denied, out of resources) leaves it unknown.
pub(crate) fn stopped_session(kind: std::io::ErrorKind) -> bool {
    matches!(
        kind,
        std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
    )
}

/// Of the terminals of each session, the makiba agents (a live program in a terminal with a
/// `makiba.role` tag) that may read the approval key: every one of another organization (another
/// `makiba.org` tag, or none), and one of `org` whose launch (`makiba.spawn`) `denies` says does
/// not deny it. Each as `<session>: <name>`, with the organization when it is another.
fn agents_that_may_read(
    per_session: &[(String, Vec<base::Terminal>)],
    org: &str,
    denies: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut out = Vec::new();
    for (session, terminals) in per_session {
        for t in terminals {
            if !t.alive || !t.tags.contains_key(crate::spec::TAG_ROLE) {
                continue;
            }
            match t.tags.get(crate::spec::TAG_ORG) {
                Some(theirs) if theirs == org => {
                    let ok = t
                        .tags
                        .get(crate::spec::TAG_SPAWN)
                        .is_some_and(|s| denies(s));
                    if !ok {
                        out.push(format!("{session}: {}", t.name));
                    }
                }
                theirs => out.push(format!(
                    "{session}: {} of organization {}",
                    t.name,
                    theirs.map_or("(none)", String::as_str)
                )),
            }
        }
    }
    out
}

fn read_only(dir: &Path) -> Option<rusqlite::Connection> {
    rusqlite::Connection::open_with_flags(
        dir.join("state.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .ok()
}

/// A stalled `makibad` may hold the ledger's write lock, so it is named before any ledger write
/// and `up` writes and starts nothing (Issue 563). Reads only.
fn refuse_stalled(dir: &Path) -> Result<(), Failure> {
    if daemon_running(dir)?
        && let Some((pid, age)) = stalled(dir)
    {
        println!("{}", stall_line(pid, age));
        return Err((
            ErrorKind::Unavailable,
            "makibad is stalled: up wrote and started nothing".into(),
        ));
    }
    Ok(())
}

/// What `up` says of a stalled `makibad` and the way out (Issue 563).
fn stall_line(pid: i64, age: f64) -> String {
    format!(
        "makibad: pid {pid} holds its lock but its heartbeat is {age:.0} s old: its tick has \
         stopped. Run makiba down; if it says makibad is still running after 20 s, kill -KILL \
         {pid}; then makiba up"
    )
}

/// The running `makibad`'s pid and heartbeat age when the heartbeat is stale (Issue 563). Only
/// when the dispatcher row names the pid in the lock file: a `makibad` that has taken the lock
/// but not yet written its row is starting, not stalled, and the row's pid may be an old one.
fn stalled(dir: &Path) -> Option<(i64, f64)> {
    let holder: i64 = std::fs::read_to_string(dir.join("makibad.lock"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let conn = read_only(dir)?;
    let age = crate::status_local::heartbeat_age(&conn)?;
    if age < crate::status_local::STALE.as_secs_f64() {
        return None;
    }
    let pid: i64 = conn
        .query_row("SELECT pid FROM dispatcher WHERE id = 1", [], |r| r.get(0))
        .ok()?;
    (pid == holder).then_some((pid, age))
}

/// The previous `makibad` when it stopped without recording it (Issue 563); asked only while no
/// `makibad` holds the lock.
fn unrecorded(dir: &Path) -> Option<crate::status_local::Unrecorded> {
    crate::status_local::unrecorded_stop(&read_only(dir)?)
        .ok()
        .flatten()
}

/// A new launch for every `suspended` run with no launch under way (Issue 41): copied from its
/// newest launch, in its workplace as it is, resuming the conversation of its newest `verified`
/// launch if that has one. A resume that is not verified is replaced by a fresh launch
/// (`verify::fail`). The session row goes back to `ACTIVE`. Returns the task ids relaunched; a
/// second call adds nothing. The relaunches are taken by the `person` (`resume_as`).
pub fn resume(w: &StateWriter) -> crate::db::Result<Vec<String>> {
    resume_as(w, "person", None)
}

/// `resume`, with the relaunches taken by `actor`, of the runs `only` when given (every suspended
/// run otherwise, and then the session row goes back to `ACTIVE`): `makibad` resumes the runs it
/// suspended after a core restart it saw (Issue 579, `daemon/recover.rs`), and leaves the session
/// row as it is.
pub fn resume_as(
    w: &StateWriter,
    actor: &str,
    only: Option<&[i64]>,
) -> crate::db::Result<Vec<String>> {
    let only = only.map(|ids| serde_json::json!(ids).to_string());
    w.transaction(|w| {
        let runs: Vec<(String, i64, Option<String>)> = w
            .conn()
            .prepare(
                "SELECT r.task_id, l.id,
                   (SELECT v.conversation_id FROM run_launch v WHERE v.run_id = r.id
                    AND v.stage = 'verified' ORDER BY v.id DESC LIMIT 1)
                 FROM runs r
                 JOIN run_launch l ON l.id = (SELECT max(id) FROM run_launch WHERE run_id = r.id)
                 WHERE r.status = 'suspended' AND l.stage IN ('verified', 'failed')
                   AND (?1 IS NULL OR r.id IN (SELECT value FROM json_each(?1)))
                 ORDER BY r.id",
            )?
            .query_map([&only], |r| r.try_into())?
            .collect::<std::result::Result<_, _>>()?;
        for (_, from, conversation) in &runs {
            daemon::launch::add_relaunch(w, *from, conversation.as_deref(), actor)?;
        }
        // The session row is the whole organization's: only a resume of every run writes it.
        if only.is_none() {
            w.conn().execute(
                "UPDATE org_sessions SET status = 'ACTIVE',
                   resumed_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                   updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                 WHERE id = 1 AND status = 'SUSPENDED'",
                [],
            )?;
        }
        Ok(runs.into_iter().map(|(task, _, _)| task).collect())
    })
}

/// `makiba up [--no-secretary]`.
/// `makiba approval-key --make` (Issue 673): the person makes the approval key when `up`'s scan
/// would not. It refuses inside an agent or a terminal of the base, as `up` does, and when a key
/// exists; it prints what the scan says, makes the key as `up` does (`person_key::make_approval`)
/// and records the act: an `approval_key_made` event in the ledger, or, when the ledger cannot be
/// written (a stalled `makibad`, a ledger busy or unreadable), a line in `approval-key.log` beside it.
pub fn approval_key_make_main() -> ExitCode {
    match approval_key_make() {
        Ok(()) => ExitCode::SUCCESS,
        Err((kind, message)) => {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "makiba approval-key: {message}");
            ExitCode::from(kind.exit_code() as u8)
        }
    }
}

/// `makiba approval-key --operator` (Issue 1201): make the operator key and record its hash.
pub fn operator_key_make_main() -> ExitCode {
    match operator_key_make() {
        Ok(()) => ExitCode::SUCCESS,
        Err((kind, message)) => {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "makiba approval-key: {message}");
            ExitCode::from(kind.exit_code() as u8)
        }
    }
}

/// The operator key is made only where the approval key would be (Issue 1201): no `makibad`
/// running, and no live agent, in the ledger or on a base of this machine, launched without the
/// deny of its path. Unlike `--make`, a scan that says no makes nothing, so no agent launched
/// before its deny rule can read it.
fn operator_key_make() -> Result<(), Failure> {
    if let Some(v) = agent_variable() {
        return Err((
            ErrorKind::Denied,
            agent_refusal(
                "makiba approval-key --operator",
                format!(
                    "{v} is set: this shell is inside an agent or a terminal of the base; run it \
                     from a login shell"
                ),
            ),
        ));
    }
    let key = crate::cli::operator_key_path();
    if std::fs::symlink_metadata(&key).is_ok() {
        return Err((
            ErrorKind::Conflict,
            format!(
                "an operator key exists at {}: nothing made (delete it to make a new one)",
                key.display()
            ),
        ));
    }
    let dir = daemon::state_dir();
    std::fs::create_dir_all(&dir).map_err(unavailable("cannot create the state folder"))?;
    crate::move_org::hold_shared(&dir)?;
    let on_base = if std::env::var("MAKIBA_BASE").as_deref() == Ok("stub") {
        Ok(Vec::new())
    } else {
        say_socket_process_told();
        base_agents_that_may_read_key(&dir, &key).agents
    };
    if let Some(why) = approval_refusal(&dir, &on_base, &lacking_deny(&dir, &key)) {
        return Err((
            ErrorKind::Conflict,
            format!("the operator key is not made: {why}"),
        ));
    }
    with_ledger(&dir, |w| {
        person_key::ensure_operator(w, &key).map_err(|e| (ErrorKind::Internal, e))
    })?;
    say(&format!(
        "operator key: {} (created by approval-key --operator); the person's command sends it \
         instead of the person key when MAKIBA_ACTOR=operator is set",
        key.display()
    ));
    Ok(())
}

/// A line on standard output; a closed output is ignored, so that no failure to print stops the
/// verb between making the key and recording it.
fn say(line: &str) {
    use std::io::Write as _;
    let _ = writeln!(std::io::stdout(), "{line}");
}

/// The line `up` prints before it uses the pid of a socket's process, for the two verbs that run
/// the key step's scan by themselves (Issue 2529).
fn say_socket_process_told() {
    if let Some(line) = base::socket_process_told(base::process::TOLD_BY) {
        say(line);
    }
}

fn approval_key_make() -> Result<(), Failure> {
    if let Some(v) = agent_variable() {
        return Err((
            ErrorKind::Denied,
            agent_refusal(
                "makiba approval-key --make",
                format!(
                    "{v} is set: this shell is inside an agent or a terminal of the base; run it \
                     from a login shell"
                ),
            ),
        ));
    }
    let key = crate::cli::approval_key_path();
    let staging = crate::cli::approval_staging_path();
    let exists = || {
        (
            ErrorKind::Conflict,
            format!("an approval key exists at {}: nothing made", key.display()),
        )
    };
    if std::fs::symlink_metadata(&key).is_ok() {
        return Err(exists());
    }
    let dir = daemon::state_dir();
    std::fs::create_dir_all(&dir).map_err(unavailable("cannot create the state folder"))?;
    crate::move_org::hold_shared(&dir)?;
    // The scan `up` runs; with the stand-in base (`MAKIBA_BASE=stub`) no base is read, as in `up`.
    let on_base = if std::env::var("MAKIBA_BASE").as_deref() == Ok("stub") {
        Ok(Vec::new())
    } else {
        say_socket_process_told();
        base_agents_that_may_read(&dir).agents
    };
    let scan = approval_refusal(&dir, &on_base, &lacking_deny(&dir, &key));
    match &scan {
        Some(why) => say(&format!("approval key: the scan says: not made: {why}")),
        None => say("approval key: the scan says: it may be made"),
    }
    let made = person_key::make_approval(&key, &staging).map_err(|e| {
        (
            ErrorKind::Unavailable,
            format!("cannot make {}: {e}", key.display()),
        )
    })?;
    // Another `up` or `--make` put its key in place first: this one made nothing.
    if !made {
        return Err(exists());
    }
    let how = "created by approval-key --make";
    let mut payload = serde_json::json!({"path": key.to_string_lossy(), "scan": scan});
    let shown = match crate::cli::approval_signer_line(&key) {
        Ok(line) => {
            let shown = format!(
                "approval key: {} ({how}); its line for .github/acceptance-approvers: {line}",
                key.display()
            );
            payload["public"] = line.into();
            shown
        }
        Err(e) => {
            let shown = format!("approval key: {} ({how}); {e}", key.display());
            payload["public"] = serde_json::Value::Null;
            payload["public_error"] = e.into();
            shown
        }
    };
    // Recorded before anything more is printed.
    let in_ledger = if daemon_running(&dir).unwrap_or(false)
        && let Some((pid, age)) = stalled(&dir)
    {
        Err(format!(
            "makibad pid {pid} is stalled (its heartbeat is {age:.0} s old) and may hold the \
             ledger's write lock"
        ))
    } else {
        with_ledger(&dir, |w| {
            let id = write_event(w, "approval_key_made", "person", None, &payload)
                .map_err(|e| (ErrorKind::Internal, e.to_string()))?;
            // Issue 702: the secretary hears of it in the same transaction (Issue 612).
            let body = daemon::approval_key_log::made_notice(&key.to_string_lossy(), id, &payload);
            daemon::door::person_act(w, None, &body)
                .map_err(|e| (ErrorKind::Internal, e.to_string()))?;
            Ok(id)
        })
        .map_err(|(_, e)| e)
    };
    let recorded = match in_ledger {
        Ok(id) => format!("approval key: recorded as event {id} (approval_key_made)"),
        Err(ledger_error) => {
            let log = dir.join("approval-key.log");
            if let Err(e) = beside_the_ledger(&log, &payload, &ledger_error) {
                say(&shown);
                return Err((
                    ErrorKind::Internal,
                    format!(
                        "the key {} is made but not recorded: not in the ledger ({ledger_error}), \
                         not in {} ({e})",
                        key.display(),
                        log.display()
                    ),
                ));
            }
            format!(
                "approval key: not recorded in the ledger: {ledger_error}; recorded in {}",
                log.display()
            )
        }
    };
    say(&shown);
    say(&recorded);
    Ok(())
}

/// Append the record `payload` of `approval-key --make` to `log` (mode 0600), with the time and
/// why the ledger did not take it.
fn beside_the_ledger(
    log: &Path,
    payload: &serde_json::Value,
    ledger_error: &str,
) -> Result<(), String> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let at = now()?;
    let mut line = serde_json::json!({"kind": "approval_key_made", "at": at,
                                      "ledger_error": ledger_error});
    if let (Some(fields), Some(out)) = (payload.as_object(), line.as_object_mut()) {
        for (k, v) in fields {
            out.insert(k.clone(), v.clone());
        }
    }
    // A link at the log's place is never followed: what it leads to is not the record's to
    // chmod or write.
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(log)
        .map_err(|e| e.to_string())?;
    if !f.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err(format!("{} is not a regular file", log.display()));
    }
    // A log that was there already is made private too.
    f.set_permissions(std::fs::Permissions::from_mode(0o600))
        .map_err(|e| e.to_string())?;
    writeln!(f, "{line}")
        .and_then(|()| f.sync_all())
        .map_err(|e| e.to_string())
}

/// The time now, as the ledger writes it.
fn now() -> Result<String, String> {
    rusqlite::Connection::open_in_memory()
        .and_then(|c| {
            c.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| {
                r.get::<_, String>(0)
            })
        })
        .map_err(|e| format!("cannot read the time: {e}"))
}

/// The folder beside the ledger where a failing `up` keeps its record when the ledger cannot be
/// written (Issue 695): one file `<at>.<pid>.json` per failure, written whole under a `.tmp` name
/// and renamed into place, so that a reader never sees part of one. A notice an `up` that went
/// on could not write is kept there too (Issue 2150), as `<at>.<pid>.<subject>.json`.
const KEPT: &str = "up-needs-person";

/// The subject of a kept record that is one notice to the secretary, with no pending entry.
const NOTICE: &str = "notice";

/// How long a failing `up` waits for the ledger's write lock before it keeps its record beside
/// the ledger: it has failed already, perhaps on a busy ledger.
const FAILURE_WAIT: Duration = Duration::from_secs(2);

/// The folder `KEPT` of a state folder, opened once with `O_DIRECTORY | O_NOFOLLOW`: every later
/// step (list, create, rename, open, remove) works on that handle with the `*at` calls, so a
/// link put at the folder's place or at a record's place after the check is never followed.
struct Kept {
    dir: File,
    path: std::path::PathBuf,
}

/// The records `take_kept` took in, removed from their folder once the transaction is committed.
struct Taken {
    kept: Option<Kept>,
    names: Vec<String>,
}

impl Kept {
    fn c_name(name: &str) -> std::io::Result<std::ffi::CString> {
        std::ffi::CString::new(name).map_err(|_| std::io::ErrorKind::InvalidInput.into())
    }

    /// `name` in the folder, opened with `flags` (and `O_NOFOLLOW | O_CLOEXEC`), made with `mode`.
    fn open_at(&self, name: &str, flags: libc::c_int, mode: libc::mode_t) -> std::io::Result<File> {
        use std::os::fd::{AsRawFd, FromRawFd};
        let c = Self::c_name(name)?;
        // SAFETY: a valid folder descriptor and a NUL-terminated name; the descriptor returned is
        // owned by the `File` made from it.
        let fd = unsafe {
            libc::openat(
                self.dir.as_raw_fd(),
                c.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                mode as libc::c_uint,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `fd` was just opened and is owned by nothing else.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    fn rename(&self, from: &str, to: &str) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        let (a, b) = (Self::c_name(from)?, Self::c_name(to)?);
        let fd = self.dir.as_raw_fd();
        // SAFETY: a valid folder descriptor and NUL-terminated names.
        if unsafe { libc::renameat(fd, a.as_ptr(), fd, b.as_ptr()) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn remove(&self, name: &str) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        let c = Self::c_name(name)?;
        // SAFETY: a valid folder descriptor and a NUL-terminated name.
        if unsafe { libc::unlinkat(self.dir.as_raw_fd(), c.as_ptr(), 0) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// The names in the folder, read from its handle.
    fn names(&self) -> std::io::Result<Vec<String>> {
        use std::os::fd::AsRawFd;
        // SAFETY: `dup` of a valid descriptor; `fdopendir` owns the copy, `closedir` ends it.
        let copy = unsafe { libc::dup(self.dir.as_raw_fd()) };
        if copy < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let stream = unsafe { libc::fdopendir(copy) };
        if stream.is_null() {
            let e = std::io::Error::last_os_error();
            unsafe { libc::close(copy) };
            return Err(e);
        }
        // The copy shares the handle's offset: start from the folder's first entry.
        unsafe { libc::rewinddir(stream) };
        let mut names = Vec::new();
        loop {
            // SAFETY: `stream` is open; an entry stays valid until the next `readdir`.
            let entry = unsafe { libc::readdir(stream) };
            if entry.is_null() {
                break;
            }
            let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) };
            if let Ok(name) = name.to_str()
                && name != "."
                && name != ".."
            {
                names.push(name.to_string());
            }
        }
        unsafe { libc::closedir(stream) };
        Ok(names)
    }
}

/// The folder `KEPT` of `dir`, made (mode 0700) when `make`, and opened; a link or anything else
/// there that is not a folder is refused, never followed. `None` when absent and not made.
fn kept_folder(dir: &Path, make: bool) -> Result<Option<Kept>, String> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    let folder = dir.join(KEPT);
    if make {
        match std::fs::DirBuilder::new()
            .recursive(false)
            .mode(0o700)
            .create(&folder)
        {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
                return kept_folder(dir, true);
            }
            Err(e) => return Err(format!("cannot make {}: {e}", folder.display())),
        }
    }
    let handle = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&folder)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !make => return Ok(None),
        Err(e) if matches!(e.raw_os_error(), Some(libc::ELOOP) | Some(libc::ENOTDIR)) => {
            return Err(format!("{} is not a folder", folder.display()));
        }
        Err(e) => return Err(format!("cannot read {}: {e}", folder.display())),
    };
    if make {
        handle
            .set_permissions(std::fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;
    }
    Ok(Some(Kept {
        dir: handle,
        path: folder,
    }))
}

/// Keep the record of a failure of `up` beside the ledger (Issue 695): `lines` and why the ledger
/// did not take it. Returns the file.
fn keep_beside(
    dir: &Path,
    lines: &[String],
    ledger_error: &str,
) -> Result<std::path::PathBuf, String> {
    keep_record(dir, "up", lines, ledger_error)
}

/// A notice to the secretary that could not be written (`error`), of an `up` that goes on: keep
/// it beside the ledger for the next `up` to deliver (Issue 2150) and say where, or, when it
/// cannot be kept either, say its lines for the person to pass on.
fn keep_notice(dir: &Path, what: &str, subject: &str, lines: &[String], error: &str) {
    match keep_record(dir, subject, lines, error) {
        Ok(path) => eprintln!(
            "{what}: the notice to the secretary was not written: {error}; kept in {} for the \
             next makiba up",
            path.display()
        ),
        Err(e) => eprintln!(
            "{what}: the notice to the secretary was not written: {error}; not kept either ({e}); \
             tell the secretary this: {}",
            lines.join(" | ")
        ),
    }
}

/// `keep_beside` for a record of `subject`.
fn keep_record(
    dir: &Path,
    subject: &str,
    lines: &[String],
    ledger_error: &str,
) -> Result<std::path::PathBuf, String> {
    use std::io::Write as _;
    let kept = kept_folder(dir, true)?.ok_or("no folder")?;
    let at = now()?;
    // Two records of one `up` never share a name.
    let stem = match subject {
        "up" => format!("{at}.{}", std::process::id()),
        _ => format!("{at}.{}.{subject}", std::process::id()),
    };
    let (tmp, name) = (format!("{stem}.tmp"), format!("{stem}.json"));
    let path = kept.path.join(&name);
    let record = serde_json::json!({"subject": subject, "lines": lines, "at": at,
                                    "ledger_error": ledger_error});
    let mut f = kept
        .open_at(&tmp, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, 0o600)
        .map_err(|e| format!("cannot write {}: {e}", kept.path.join(&tmp).display()))?;
    writeln!(f, "{record}")
        .and_then(|()| f.sync_all())
        .and_then(|()| kept.rename(&tmp, &name))
        .map_err(|e| {
            let _ = kept.remove(&tmp);
            format!("cannot write {}: {e}", path.display())
        })?;
    Ok(path)
}

/// `take_records` of every record, as the tests take them in.
#[cfg(test)]
fn take_kept(w: &StateWriter, dir: &Path) -> Result<Taken, String> {
    take_records(w, dir, true)
}

/// In the caller's transaction: every record kept beside the ledger, oldest first, becomes its
/// notice and entry (`door::up_needs_person`, of the record's subject), so that the newest lines
/// are the entry's; one of subject `NOTICE` becomes its notice alone (`take_notice`). Returns the
/// records taken, to be removed once the transaction is committed: a commit that fails leaves
/// them for the next `up`. A file that is no record (a link, anything not a regular file, or no
/// JSON record) is said on stderr and taken; one that cannot be read is said and left for the
/// next `up`. Every record is opened in the folder's handle, never by its path.
///
/// Without `key_step`, those of the approval key step stay: their entry carries no pass of its
/// own, so only that step, which writes the pass again, takes them in (Issue 2150).
fn take_records(w: &StateWriter, dir: &Path, key_step: bool) -> Result<Taken, String> {
    use std::io::Read as _;
    let Some(kept) = kept_folder(dir, false)? else {
        return Ok(Taken {
            kept: None,
            names: Vec::new(),
        });
    };
    let mut files: Vec<String> = kept
        .names()
        .map_err(|e| format!("cannot read {}: {e}", kept.path.display()))?
        .into_iter()
        .filter(|n| n.ends_with(".json"))
        .collect();
    files.sort();
    let mut names = Vec::new();
    for name in files {
        let shown = kept.path.join(&name);
        // A link is opened as no record (`ELOOP`), never followed; a file that is no regular one
        // is seen on the opened handle, so nothing put at the name after the check is read.
        let read = match kept.open_at(&name, libc::O_RDONLY | libc::O_NONBLOCK, 0) {
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => Ok(None),
            Err(e) => Err(e),
            Ok(mut f) => match f.metadata() {
                Ok(m) if !m.is_file() => Ok(None),
                Ok(_) => {
                    let mut text = String::new();
                    f.read_to_string(&mut text).map(|_| Some(text))
                }
                Err(e) => Err(e),
            },
        };
        let text = match read {
            Ok(text) => text,
            Err(e) => {
                eprintln!(
                    "makiba up: cannot read {}: {e}; it stays for the next makiba up",
                    shown.display()
                );
                continue;
            }
        };
        let record = text.and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
        let parsed = record.as_ref().and_then(|r| {
            let lines: Option<Vec<String>> = r["lines"]
                .as_array()?
                .iter()
                .map(|l| l.as_str().map(str::to_string))
                .collect();
            let subject = r["subject"].as_str()?;
            ["up", "approval_key", NOTICE]
                .contains(&subject)
                .then_some((subject, lines?, r["at"].as_str()?.to_string()))
        });
        match parsed {
            Some(("approval_key", ..)) if !key_step => continue,
            Some((NOTICE, lines, at)) => take_notice(w, &lines.join(" "), &at)?,
            Some((subject, lines, mut at)) => {
                // A clock stepped back since the record was kept: its time is never after now, so
                // that the key step's own write, with its pass, still supersedes it (Issue 2150).
                if subject == "approval_key" {
                    at = at.min(now()?);
                }
                let id = name.trim_end_matches(".json");
                daemon::door::up_needs_person(
                    w,
                    subject,
                    &lines,
                    Some(daemon::door::UpKept { at: &at, id }),
                )
                .map_err(|e| e.to_string())?;
            }
            None => eprintln!(
                "makiba up: {} is no record of a failure of makiba up; removed",
                shown.display()
            ),
        }
        names.push(name);
    }
    Ok(Taken {
        kept: Some(kept),
        names,
    })
}

/// The notice of a kept record of subject `NOTICE`, kept at `at`, written once: a record whose
/// removal failed is taken in again, and its words with their time are already a message.
fn take_notice(w: &StateWriter, body: &str, at: &str) -> Result<(), String> {
    let body = format!("{body} (kept beside the ledger since {at})");
    let told: bool = w
        .conn()
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM messages
             WHERE sender = 'makibad' AND recipient = ?1 AND kind = 'notice' AND body = ?2)",
            [crate::spec::AGENT_SECRETARY, body.as_str()],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if !told {
        daemon::door::up_notice(w, &body).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn remove_kept(taken: &Taken) {
    let Some(kept) = &taken.kept else {
        return;
    };
    for name in &taken.names {
        if let Err(e) = kept.remove(name) {
            eprintln!(
                "makiba up: cannot remove {} after taking it in: {e}; the next makiba up tells \
                 the secretary once more",
                kept.path.join(name).display()
            );
        }
    }
}

/// The line `up` says when the records kept beside the ledger were not taken in.
fn say_not_taken(e: &str) {
    eprintln!(
        "makiba up: the failures kept beside the ledger were not taken in: {e}; they stay for \
         the next makiba up"
    );
}

/// Whether a record of the approval key step is kept beside the ledger (Issue 2150), told by its
/// name, so that a clean step opens a writer for it.
fn key_record_waits(dir: &Path) -> bool {
    kept_folder(dir, false)
        .ok()
        .flatten()
        .and_then(|kept| kept.names().ok())
        .is_some_and(|names| names.iter().any(|n| n.ends_with(".approval_key.json")))
}

/// In the caller's transaction, what the approval key step leaves in the ledger: the records kept
/// of it, then the entry of its lines `needs_person` with `pass`, or, with no lines, the open
/// entry withdrawn. One transaction, so that a kept record's entry, which carries no pass of its
/// own, is never committed without what this step says of it (Issue 2150).
fn write_key_step(
    w: &StateWriter,
    dir: &Path,
    needs_person: &[String],
    pass: Option<&serde_json::Value>,
) -> Result<Taken, Failure> {
    let taken = take_kept_or_none(w, dir, true)?;
    let written = if needs_person.is_empty() {
        daemon::door::up_clean(w, "approval_key").map(drop)
    } else {
        daemon::door::up_needs_person_pass(w, "approval_key", needs_person, None, pass).map(drop)
    };
    written.map_err(|e| (ErrorKind::Internal, e.to_string()))?;
    Ok(taken)
}

/// `take_records` in a savepoint of the caller's transaction (Issue 836): on its error whatever it
/// wrote is rolled back (a take-in mark without its notice would make every later `up` skip that
/// record), the error is said on stderr, and nothing is taken, so the caller still writes its own
/// record. An error of the savepoint itself is returned.
fn take_kept_or_none(w: &StateWriter, dir: &Path, key_step: bool) -> Result<Taken, Failure> {
    let sql = |q: &str| {
        w.conn()
            .execute_batch(q)
            .map_err(|e| (ErrorKind::Internal, format!("cannot write state.db: {e}")))
    };
    sql("SAVEPOINT take_kept")?;
    match take_records(w, dir, key_step) {
        Ok(taken) => {
            sql("RELEASE take_kept")?;
            Ok(taken)
        }
        Err(e) => {
            sql("ROLLBACK TO take_kept; RELEASE take_kept")?;
            say_not_taken(&e);
            Ok(Taken {
                kept: None,
                names: Vec::new(),
            })
        }
    }
}

/// A failure that stopped `up` (Issue 695): the line it printed, `printed`, reaches the next
/// secretary and the person as a notice and the escalated entry of subject `up`, with the stall
/// line when a stalled `makibad` holds the lock. In the ledger when it can be written (not beside
/// a stalled `makibad`, the write lock waited for `FAILURE_WAIT`), with the records kept beside
/// it first; otherwise kept beside it (`keep_beside`). Never inside an agent or a terminal of the
/// base: from there any agent could put an entry before the person. `base upgrade` calls it too,
/// for a failure of its own call of `run` (Issue 816).
pub(crate) fn record_failure(printed: String) {
    if agent_variable().is_some() {
        return;
    }
    let dir = daemon::state_dir();
    let stall = if daemon_running(&dir).unwrap_or(false) {
        stalled(&dir)
    } else {
        None
    };
    let mut lines = Vec::new();
    if let Some((pid, age)) = stall {
        lines.push(stall_line(pid, age));
    }
    lines.push(printed);
    let in_ledger = match stall {
        Some((pid, age)) => Err(format!(
            "makibad pid {pid} is stalled (its heartbeat is {age:.0} s old) and may hold the \
             ledger's write lock"
        )),
        None => with_ledger_for(&dir, FAILURE_WAIT, |w| {
            let taken = take_kept_or_none(w, &dir, false)?;
            daemon::door::up_needs_person(w, "up", &lines, None)
                .map_err(|e| (ErrorKind::Internal, e.to_string()))?;
            Ok(taken)
        })
        .map_err(|(_, e)| e),
    };
    match in_ledger {
        Ok(taken) => remove_kept(&taken),
        Err(ledger_error) => match keep_beside(&dir, &lines, &ledger_error) {
            Ok(path) => eprintln!(
                "makiba up: not written to the ledger: {ledger_error}; kept in {} for the next \
                 makiba up",
                path.display()
            ),
            Err(e) => eprintln!(
                "makiba up: this failure was not recorded for the secretary: not in the ledger \
                 ({ledger_error}), not beside it ({e}); tell the secretary the lines above"
            ),
        },
    }
}

/// Issue 2676: the listing runs other programs, and `gh` writes under `$XDG_STATE_HOME` (seen with
/// gh 2.96.0 on Linux and 2.108.0 on an Intel Mac). Where no sandbox starts, `up` refuses before
/// `list` runs.
pub fn listed_where_a_sandbox_starts<T>(
    trial: Option<&crate::agents::SandboxTrial>,
    dir: &Path,
    list: impl FnOnce() -> T,
) -> Result<T, (ErrorKind, String)> {
    sandbox_judged(trial, dir)?;
    Ok(list())
}

/// Issue 1865: what is missing on this machine, each with its install line, said once before
/// anything else; nothing is refused here that `run` did not refuse before. `Stop`: a yes to one
/// of its questions, or a write that did not mend, ends `up`.
fn listing() -> crate::prereq::Offer {
    use crate::prereq::Offer;
    let mut problems = crate::doctor::problems();
    crate::prereq::add_identity(&mut problems);
    crate::prereq::list(&problems, &mut std::io::stdout().lock());
    // Issue 1894: a missing git identity is set only after a yes; asked first, as a yes to
    // the next question stops `up`.
    let identity = crate::prereq::offer_identity(
        &problems,
        &mut std::io::stdin().lock(),
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    );
    if identity == Offer::Stop {
        return Offer::Stop;
    }
    // Issue 1870: XDG_RUNTIME_DIR unset: one question before anything changes; after a yes
    // `up` stops here, before the lock, with exit 1 and no failure recorded.
    crate::prereq::offer_runtime(
        &problems,
        &mut std::io::stdin().lock(),
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    )
}

pub fn main(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a != "--no-secretary") {
        eprint!("makiba: bad arguments for up\n{USAGE}");
        return ExitCode::from(ErrorKind::Usage.exit_code() as u8);
    }
    // Issue 2432: a state folder that is not UTF-8 is said first, once; nothing else is listed or made.
    if agent_variable().is_none()
        && let Err(failure) = check_state_folder()
    {
        return failed(failure);
    }
    // Issue 2614: before anything is asked, started or written; held until `up` ends.
    if agent_variable().is_none()
        && let Err(failure) = crate::move_org::hold_shared(&daemon::state_dir())
    {
        return failed(failure);
    }
    // Inside an agent `run` refuses at once, and nothing is listed.
    if agent_variable().is_none() {
        match listed_where_a_sandbox_starts(
            crate::agents::SandboxTrial::here().as_ref(),
            &daemon::state_dir(),
            listing,
        ) {
            Err(failure) => return failed(failure),
            Ok(crate::prereq::Offer::Stop) => return ExitCode::from(1),
            Ok(crate::prereq::Offer::Continue) => {}
        }
    }
    // Held until `up` ends: no `base upgrade` stops or replaces the base meanwhile, and none
    // that runs lets this `up` start the old core between its stop and its rename (Issue 422).
    let session = crate::daemon::base_session();
    let _lock = match crate::base::upgrade::up_lock(&session) {
        Ok(lock) => lock,
        Err(failure) => return failed(failure),
    };
    match run(!args.iter().any(|a| a == "--no-secretary")) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => failed(failure),
    }
}

/// How `up` ends on `failure`: its line on stderr, and for an `unavailable` one, a failure the
/// person acts on, or an `internal` one (Issue 816), its record for the next secretary (Issue
/// 695, `record_failure`).
fn failed((kind, message): Failure) -> ExitCode {
    let line = format!("makiba: {}: {message}", kind.as_str());
    eprintln!("{line}");
    if matches!(kind, ErrorKind::Unavailable | ErrorKind::Internal) {
        record_failure(line);
    }
    ExitCode::from(kind.exit_code() as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn up_rows(w: &StateWriter) -> (Vec<String>, i64) {
        let c = w.conn();
        let lines: Vec<String> = c
            .prepare("SELECT json_extract(context_json, '$.lines') FROM pending ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let notices = c
            .query_row(
                "SELECT count(*) FROM messages WHERE body LIKE 'makiba up:%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        (lines, notices)
    }

    /// Issue 695, diff review: a kept record taken in twice (a crash between the commit and the
    /// removal, or two `up`s) writes once, also after its entry was answered; an older record
    /// never replaces the lines of a newer failure.
    #[test]
    fn a_kept_record_is_taken_in_once_and_never_over_newer_lines() {
        let dir = tempfile::tempdir().unwrap();
        let kept = keep_beside(dir.path(), &["old".into()], "busy").unwrap();
        // The record's own time set well before now, not read from the wall clock, which can
        // step back between two readings (Issue 865).
        let record = serde_json::json!({"subject": "up", "lines": ["old"],
                                        "at": "2000-01-01T00:00:00.000Z", "ledger_error": "busy"});
        std::fs::write(&kept, format!("{record}\n")).unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        // A newer failure written in the ledger first.
        w.begin().unwrap();
        daemon::door::up_needs_person(&w, "up", &["new".into()], None).unwrap();
        w.commit().unwrap();
        for _ in 0..2 {
            w.begin().unwrap();
            assert_eq!(take_kept(&w, dir.path()).unwrap().names.len(), 1);
            w.commit().unwrap();
        }
        assert_eq!(up_rows(&w), (vec!["[\"new\"]".to_string()], 2));
        // Answered, then taken in again: no new entry, no notice.
        w.conn()
            .execute("UPDATE pending SET status = 'answered'", [])
            .unwrap();
        w.begin().unwrap();
        assert_eq!(take_kept(&w, dir.path()).unwrap().names.len(), 1);
        w.commit().unwrap();
        assert_eq!(up_rows(&w), (vec!["[\"new\"]".to_string()], 2));
    }

    /// Issue 2150, diff review: a failing `up` leaves the key step's kept record for an `up` that
    /// reaches the key step, so no entry of it is ever without the pass that step gives.
    #[test]
    fn a_failing_up_leaves_the_key_steps_kept_record() {
        let dir = tempfile::tempdir().unwrap();
        let lines = ["approval key: not made".to_string()];
        let kept = keep_record(dir.path(), "approval_key", &lines, "busy").unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.begin().unwrap();
        let taken = take_kept_or_none(&w, dir.path(), false).unwrap();
        w.commit().unwrap();
        assert!(taken.names.is_empty(), "{:?}", taken.names);
        assert_eq!(up_rows(&w), (Vec::new(), 0));
        assert!(kept.exists());
        assert!(key_record_waits(dir.path()));
        // The key step's own write fails after the record's: neither stays.
        w.conn()
            .execute_batch(
                "CREATE TRIGGER refuse_new BEFORE INSERT ON messages
                 WHEN NEW.body NOT LIKE '%kept beside the ledger since%'
                 BEGIN SELECT RAISE(ABORT, 'test: notice refused'); END;",
            )
            .unwrap();
        w.begin().unwrap();
        assert!(write_key_step(&w, dir.path(), &lines, None).is_err());
        w.rollback().unwrap();
        assert_eq!(up_rows(&w), (Vec::new(), 0));
        assert!(kept.exists());
        w.conn().execute_batch("DROP TRIGGER refuse_new;").unwrap();
        w.begin().unwrap();
        let taken = write_key_step(&w, dir.path(), &lines, None).unwrap();
        w.commit().unwrap();
        assert_eq!(taken.names.len(), 1);
        assert_eq!(up_rows(&w).1, 2);
    }

    /// Issue 2150, diff review: a key step's record kept before the clock stepped back, so dated
    /// after now, is still superseded by the step's own write: the entry carries its pass.
    #[test]
    fn a_key_record_dated_after_now_leaves_the_pass_of_the_step() {
        let dir = tempfile::tempdir().unwrap();
        let lines = ["approval key: not made".to_string()];
        let kept = keep_record(dir.path(), "approval_key", &lines, "busy").unwrap();
        let record = serde_json::json!({"subject": "approval_key", "lines": lines,
                                        "at": "2999-01-01T00:00:00.000Z", "ledger_error": "busy"});
        std::fs::write(&kept, format!("{record}\n")).unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        let pass = serde_json::json!({"case_sum": "current"});
        w.begin().unwrap();
        let taken = write_key_step(&w, dir.path(), &lines, Some(&pass)).unwrap();
        w.commit().unwrap();
        assert_eq!(taken.names.len(), 1);
        let got: String = w
            .conn()
            .query_row(
                "SELECT json_extract(context_json, '$.pass.case_sum') FROM pending",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(got, "current");
    }

    /// Issue 695, diff review: a kept record that cannot be read now is left in place for a later
    /// `up`, not taken as no record and removed.
    #[test]
    fn an_unreadable_kept_record_stays_for_a_later_up() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let kept = keep_beside(dir.path(), &["makiba: unavailable: x".into()], "busy").unwrap();
        std::fs::set_permissions(&kept, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Run as root, the mode does not stop the read: nothing to show then.
        if std::fs::read(&kept).is_ok() {
            return;
        }
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.begin().unwrap();
        let taken = take_kept(&w, dir.path()).unwrap();
        w.commit().unwrap();
        assert!(taken.names.is_empty(), "{:?}", taken.names);
        remove_kept(&taken);
        assert!(kept.exists());
        std::fs::set_permissions(&kept, std::fs::Permissions::from_mode(0o600)).unwrap();
        w.begin().unwrap();
        let taken = take_kept(&w, dir.path()).unwrap();
        w.commit().unwrap();
        let name = kept.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(taken.names, vec![name]);
    }

    /// Issue 695, diff review: a link at a record's name is taken as no record, never followed,
    /// and only the link is removed; a link at the folder's place is refused, never followed.
    #[test]
    fn a_link_beside_the_ledger_is_never_followed() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        // A valid record elsewhere, and a link to it in the folder.
        let real = keep_beside(elsewhere.path(), &["elsewhere".into()], "busy").unwrap();
        keep_beside(dir.path(), &["here".into()], "busy").unwrap();
        let folder = dir.path().join(KEPT);
        let link = folder.join("0000-link.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.begin().unwrap();
        let taken = take_kept(&w, dir.path()).unwrap();
        w.commit().unwrap();
        assert_eq!(taken.names.len(), 2, "{:?}", taken.names);
        remove_kept(&taken);
        assert_eq!(up_rows(&w), (vec!["[\"here\"]".to_string()], 1));
        assert!(std::fs::symlink_metadata(&link).is_err());
        assert!(real.exists());
        // The folder replaced by a link to another: neither kept nor taken through it.
        std::fs::remove_dir_all(&folder).unwrap();
        std::os::unix::fs::symlink(elsewhere.path().join(KEPT), &folder).unwrap();
        assert!(keep_beside(dir.path(), &["x".into()], "busy").is_err());
        w.begin().unwrap();
        assert!(take_kept(&w, dir.path()).is_err());
        w.rollback().unwrap();
        assert!(real.exists());
        assert_eq!(
            std::fs::read_dir(elsewhere.path().join(KEPT))
                .unwrap()
                .count(),
            1
        );
    }

    fn holder(pid: u32, current: bool, terminals: Option<u64>) -> base::Holder {
        base::Holder {
            pid,
            current,
            terminals,
        }
    }

    /// Issue 672: a core vouches for its own pid, a current holder (with live terminals or
    /// not) and an older holder running none; not for an older holder with live terminals or
    /// one whose count it does not give.
    #[test]
    fn a_core_vouches_for_itself_its_current_holder_and_an_empty_older_one() {
        let status = base::ServerStatus {
            pid: Some(10),
            holders: vec![
                holder(11, true, Some(3)),
                holder(12, false, Some(0)),
                holder(13, false, Some(2)),
                holder(14, false, None),
            ],
        };
        assert_eq!(vouched(&status), vec![10, 11, 12]);
        let no_pid = base::ServerStatus {
            pid: None,
            holders: vec![holder(11, true, Some(0))],
        };
        assert_eq!(vouched(&no_pid), vec![11]);
    }

    /// Issue 672: a socket that did not answer is vouched for only by a base naming exactly
    /// the pid serving it; another pid, beside an eligible one, is not; no pid read, none.
    #[test]
    fn only_the_named_pid_is_vouched_for() {
        let named = vec![
            ("makiba".to_string(), vec![10, 11]),
            ("other".to_string(), vec![20]),
        ];
        assert_eq!(vouched_by(Some(10), &named), Some("makiba"));
        assert_eq!(vouched_by(Some(11), &named), Some("makiba"));
        assert_eq!(vouched_by(Some(20), &named), Some("other"));
        assert_eq!(vouched_by(Some(12), &named), None);
        assert_eq!(vouched_by(None, &named), None);
        assert_eq!(vouched_by(Some(10), &[]), None);
    }

    /// A state folder whose dispatcher row names `row_pid` with a heartbeat a minute old, and
    /// whose lock file holds `lock_pid`.
    fn folder(row_pid: i64, lock_pid: i64) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.conn()
            .execute(
                "INSERT INTO dispatcher (id, pid, started_at, heartbeat_at, subscribed)
                 VALUES (1, ?1, strftime('%Y-%m-%dT%H:%M:%fZ','now','-120 seconds'),
                         strftime('%Y-%m-%dT%H:%M:%fZ','now','-60 seconds'), 1)",
                [row_pid],
            )
            .unwrap();
        std::fs::write(dir.path().join("makibad.lock"), lock_pid.to_string()).unwrap();
        dir
    }

    /// Issue 949: the claim reads the ledger's part of the case in its own transaction, so an
    /// agent that landed while `up` waited for the write lock refuses it, and none claims it.
    #[test]
    fn a_ledger_agent_that_lands_before_the_claim_refuses_it() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("approval.key");
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        let base = BaseScan::not_read();
        let sum = up_case_of(dir.path(), &base, &key)["case_sum"]
            .as_str()
            .unwrap()
            .to_string();
        let event = w
            .append_event(&crate::db::writer::NewEvent {
                kind: "stop_passed",
                actor: Some("person"),
                payload: Some(&serde_json::json!({"holder": "up", "case_sum": sum})),
                ..Default::default()
            })
            .unwrap();
        let used = |w: &StateWriter| -> i64 {
            w.conn()
                .query_row(
                    "SELECT count(*) FROM events WHERE kind = 'stop_pass_used'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
        };
        w.conn()
            .execute(
                "INSERT INTO agents (agent_id, role, key_sha256) VALUES ('w9', 'worker', 'k')",
                [],
            )
            .unwrap();
        w.begin().unwrap();
        let r = claim_up_pass(&w, dir.path(), &base, event, &sum, &key);
        w.rollback().unwrap();
        assert!(r.is_err(), "{r:?}");
        assert_eq!(used(&w), 0);
        w.conn()
            .execute("DELETE FROM agents WHERE agent_id = 'w9'", [])
            .unwrap();
        w.begin().unwrap();
        assert_eq!(
            claim_up_pass(&w, dir.path(), &base, event, &sum, &key),
            Ok(())
        );
        w.commit().unwrap();
        assert_eq!(used(&w), 1);
    }

    /// Issue 949: the same agents listed in another order give the same snapshot lines.
    #[test]
    fn the_agents_of_the_snapshot_do_not_follow_the_cores_order() {
        let a = vec!["s: w2".to_string(), "s: w1".to_string()];
        let b = vec!["s: w1".to_string(), "s: w2".to_string()];
        assert_eq!(may_read_lines(&a), may_read_lines(&b));
        assert_eq!(may_read_lines(&a), ["may read: s: w1", "may read: s: w2"]);
    }

    /// Issue 590: only a refused or a missing socket is a stopped session; a socket this user may
    /// not reach, or any other failure, leaves the session unknown, so the approval key is not
    /// made (a sandbox that refuses every socket, `PermissionDenied`, is such a case).
    #[test]
    fn only_a_refused_or_missing_socket_is_a_stopped_session() {
        use std::io::ErrorKind as K;
        assert!(stopped_session(K::ConnectionRefused));
        assert!(stopped_session(K::NotFound));
        for kind in [K::PermissionDenied, K::OutOfMemory, K::TimedOut, K::Other] {
            assert!(!stopped_session(kind), "{kind:?}");
        }
    }

    /// Issue 590: every agent of another organization, in any session, and every agent of this
    /// one whose launch does not deny the approval key, is named, whatever the ledger says of its
    /// key; this organization's agents that deny it, a shell a stopped core left in a kept
    /// terminal, and a terminal that is no makiba agent are not.
    #[test]
    fn the_agents_on_a_base_that_may_read_the_approval_key_are_named() {
        use crate::base::{Terminal, TerminalRef};
        let t = |name: &str, alive: bool, tags: &[(&str, &str)]| Terminal {
            id: TerminalRef(name.into()),
            name: name.into(),
            tags: tags
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            status: None,
            turn: None,
            alive,
            replaced: false,
            exit_code: None,
        };
        use crate::spec::{TAG_ORG as ORG, TAG_ROLE as ROLE, TAG_SPAWN as SPAWN};
        let ours = vec![
            t(
                "secretary",
                true,
                &[(ROLE, "secretary"), (ORG, "/org/a"), (SPAWN, "s-new")],
            ),
            t(
                "w-old",
                true,
                &[(ROLE, "worker"), (ORG, "/org/a"), (SPAWN, "s-old")],
            ),
            t("w-nospawn", true, &[(ROLE, "worker"), (ORG, "/org/a")]),
            t(
                "w-shell",
                false,
                &[(ROLE, "worker"), (ORG, "/org/a"), (SPAWN, "s-old")],
            ),
            t("a shell", true, &[]),
        ];
        let theirs = vec![
            t(
                "secretary",
                true,
                &[(ROLE, "secretary"), (ORG, "/org/b"), (SPAWN, "s-new")],
            ),
            t("curator", true, &[(ROLE, "curator")]),
        ];
        let denies = |spawn: &str| spawn == "s-new";
        let per_session = vec![("makiba".to_string(), ours), ("other".to_string(), theirs)];
        assert_eq!(
            agents_that_may_read(&per_session, "/org/a", &denies),
            vec![
                "makiba: w-old".to_string(),
                "makiba: w-nospawn".to_string(),
                "other: secretary of organization /org/b".to_string(),
                "other: curator of organization (none)".to_string(),
            ]
        );
        assert_eq!(
            agents_that_may_read(&per_session[..1], "/org/a", &|_: &str| true),
            vec!["makiba: w-nospawn".to_string()]
        );
    }

    /// Issue 563: a stale row is a stall only when it is the lock holder's; a makibad that has
    /// taken the lock but not yet written its row is starting, and the row's pid is not named.
    #[test]
    fn a_stale_row_of_another_pid_than_the_lock_holder_is_no_stall() {
        let starting = folder(111, 222);
        assert_eq!(stalled(starting.path()), None);
        let stalled_one = folder(333, 333);
        let (pid, age) = stalled(stalled_one.path()).expect("a stall");
        assert_eq!(pid, 333);
        assert!(age >= 59.0, "{age}");
    }

    /// Issue 563: while a stalled makibad holds its lock and the ledger's write lock, up names it
    /// at once, before any ledger write could wait on that lock.
    #[test]
    fn a_stall_is_named_while_the_ledger_is_locked() {
        let dir = folder(444, 444);
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.path().join("makibad.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        let writer = rusqlite::Connection::open(dir.path().join("state.db")).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        let asked = Instant::now();
        let refused = refuse_stalled(dir.path()).expect_err("a stalled makibad is refused");
        assert!(
            asked.elapsed() < Duration::from_secs(2),
            "it waited on the ledger"
        );
        assert_eq!(refused.0, ErrorKind::Unavailable);
        writer.execute_batch("ROLLBACK").unwrap();
    }
}
