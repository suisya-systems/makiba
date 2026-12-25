//! A worker's heavy build or test waits for one of a fixed number of places on the machine
//! (Issue 2793, step S-31).
//!
//! A place is a file under `<share>/turn`, and holding it is an exclusive `flock` on it. Every
//! worker may read those files and none may write them: a lock needs no more. `env.sh` there, which
//! `CLAUDE_ENV_FILE` of a worker's settings names, puts links to this binary first in `PATH` under
//! the names of [`PROGRAMS`]. So `cargo` in a worker's shell starts this program, which `main` knows
//! by the name it was started by. It takes a place, starts the real program as its child, and gives
//! the place back when that ends.
//!
//! - The child inherits the lock's descriptor. Where this program is killed alone, or the command is
//!   killed by a signal, the kernel frees the place when the last process of the build ends.
//! - makibad hands nothing out: the places work while it is not there, and a restart changes no
//!   lock. It never replaces a lock file, since a new one would be a second lock beside a held one.
//! - Where a place cannot be asked for at all, the command runs without one and says so.
//! - That it waits or holds a place is written for the screen (`turn_state`, Issue 2803). Nothing
//!   here reads it.
//!
//! Known limits:
//! - Only what `PATH` finds comes here: a program named by its path, or `python -m pytest`, takes no
//!   place. This holds against habit, not against intent.
//! - A process that is stopped (SIGSTOP), or what is left of a build whose first process was killed
//!   and then hangs, keeps its place until it is ended.
//! - Where this program or the command alone is killed with SIGKILL, a process of the build that
//!   closed the descriptor it inherited, as Python's `subprocess` does, runs on without a place.
//! - Where the command alone gets a signal and answers it with an exit code of its own, this program
//!   cannot tell that end from a usual one, and what is left of the build runs on without a place.
//! - A process that left the command's process group and does not end with it may run on without a
//!   place after the command's time is up. The other choice, to leave the place to whoever still has
//!   the lock, would let a daemon that a build started take it for good.
//! - The order of the waiting is only roughly first come, first served.

use super::agent_shell;
use super::turn_state::{self, Shown};
use std::collections::hash_map::RandomState;
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions, TryLockError};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

/// The programs whose heavy commands take a place.
pub const PROGRAMS: [&str; 5] = ["cargo", "cargo-nextest", "go", "pytest", "tox"];
/// The most places there can be, and how many lock files there are whatever the number is.
pub const MOST: usize = 64;
/// The variable by which Claude Code is given a file that each Bash command's shell reads first.
pub const ENV_FILE: &str = "CLAUDE_ENV_FILE";
/// The number of places, set by the person where `makibad` is started.
pub const PLACES_ENV: &str = "MAKIBA_HEAVY_PLACES";
/// After how many minutes a command that holds a place is ended, set in the same way.
pub const MINUTES_ENV: &str = "MAKIBA_HEAVY_MAX_MINUTES";
/// The turn folder, given to the program by `env.sh`.
pub const DIR_ENV: &str = "MAKIBA_TURN_DIR";
/// Set for what a heavy command starts: it runs in that command's place.
pub const HELD_ENV: &str = "MAKIBA_TURN_HELD";
/// The program's times in seconds, for a test: until a waiting command first says so, until one
/// passes the head of the queue, between TERM and KILL, and until a command is ended.
pub const SECONDS_ENV: &str = "MAKIBA_TURN_SECONDS";

/// How many threads of the machine one place stands for when the person sets no number.
const THREADS_A_PLACE: usize = 8;
const MINUTES: u64 = 60;
/// What a shell says of a command it found and could not run, and of one it did not find.
const NOT_RUN: u8 = 126;
const NOT_FOUND: u8 = 127;
/// What `timeout` says of a command it ended.
const TIMED_OUT: u8 = 124;

// ---- which commands are heavy -------------------------------------------------------------------

/// The subcommands of cargo that build nothing. In one text, since tests/push_destination_2028.rs
/// reads a lone "fetch" as git's; none of these is a git command.
const CARGO_LIGHT: &str = "fmt metadata tree locate-project pkgid search info add remove new init \
                           clean update fetch vendor generate-lockfile read-manifest help version";
/// The heavy subcommands of cargo whose own help and version build nothing. Of any other word
/// `--help` may be handed on by an alias to a program that is built first.
const CARGO_OWN: &[&str] = &[
    "build", "b", "check", "c", "test", "t", "run", "r", "doc", "d", "bench", "clippy", "install",
    "nextest", "rustc", "rustdoc", "package", "publish", "fix",
];
/// The options of cargo before its subcommand that take the word after them.
const CARGO_VALUE: &[&str] = &["--color", "--config", "-Z", "-C"];
const GO_LIGHT: &[&str] = &["version", "env", "fmt", "mod", "doc", "help", "work"];

fn asks_help_or_version(word: &str) -> bool {
    matches!(word, "--help" | "-h" | "--version" | "-V")
}

/// Whether `program` (one of [`PROGRAMS`]) with `args` builds or tests. What is not known counts as
/// heavy: a needless wait costs less than a missed one.
pub fn heavy(program: &str, args: &[OsString]) -> bool {
    let words: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
    let words: Vec<&str> = words.iter().map(AsRef::as_ref).collect();
    match program {
        "cargo" => cargo_heavy(&words),
        "cargo-nextest" => {
            let rest = words.strip_prefix(&["nextest"]).unwrap_or(&words);
            rest.first()
                .is_some_and(|w| *w != "help" && !asks_help_or_version(w))
        }
        "go" => {
            let rest = match words.as_slice() {
                ["-C", _, rest @ ..] => rest,
                [first, rest @ ..] if first.starts_with("-C=") => rest,
                all => all,
            };
            // `go list` compiles what it lists where it is to name the results.
            let compiles = |w: &&str| {
                let w = w.trim_start_matches('-');
                w.starts_with("export") || w.starts_with("compiled")
            };
            match rest {
                ["list", flags @ ..] => flags.iter().any(|w| w.starts_with('-') && compiles(w)),
                [w, ..] => !GO_LIGHT.contains(w) && !asks_help_or_version(w),
                [] => false,
            }
        }
        _ => !words
            .iter()
            .take_while(|w| **w != "--")
            .any(|w| asks_help_or_version(w)),
    }
}

fn cargo_heavy(words: &[&str]) -> bool {
    let mut i = 0;
    while let Some(word) = words.get(i) {
        if CARGO_VALUE.contains(word) {
            i += 2;
            continue;
        }
        if word.starts_with('+') {
            i += 1;
            continue;
        }
        if !word.starts_with('-') {
            break;
        }
        // Short options may be joined (`-Vv`), except after one that takes a value.
        let joined = !word.starts_with("--") && !word.starts_with("-Z") && !word.starts_with("-C");
        if matches!(*word, "--help" | "--version" | "--list" | "--explain")
            || joined && word.contains(['h', 'V'])
        {
            return false;
        }
        i += 1;
    }
    let Some(command) = words.get(i) else {
        return false;
    };
    let own_help = CARGO_OWN.contains(command)
        && words
            .get(i + 1)
            .is_some_and(|w| asks_help_or_version(w) || *command == "nextest" && *w == "help");
    !CARGO_LIGHT.split(' ').any(|light| light == *command) && !own_help
}

// ---- the numbers --------------------------------------------------------------------------------

/// How many threads this machine runs at once; 1 where it cannot be told.
pub fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// The number of places on a machine of `threads` when the person sets none.
pub fn default_places(threads: usize) -> usize {
    (threads / THREADS_A_PLACE).clamp(1, MOST)
}

/// The threads one command may use: its place's share of the machine.
pub fn share(threads: usize, places: usize) -> usize {
    (threads / places.max(1)).max(1)
}

/// The variables that hold a command to `share` threads.
pub const JOBS: [&str; 3] = [
    "CARGO_BUILD_JOBS",
    "RUST_TEST_THREADS",
    "NEXTEST_TEST_THREADS",
];

/// Of [`JOBS`], those to set to `share`: one that `is_set` already stays as it is.
pub fn jobs(is_set: impl Fn(&str) -> bool, share: usize) -> Vec<(&'static str, String)> {
    JOBS.into_iter()
        .filter(|name| !is_set(name))
        .map(|name| (name, share.to_string()))
        .collect()
}

/// The number in `text` when it is one of 1 to `most`; `Ok(None)` for an empty text.
fn number(text: &str, most: u64) -> Result<Option<u64>, String> {
    match text.trim() {
        "" => Ok(None),
        t => match t.parse::<u64>() {
            Ok(n) if (1..=most).contains(&n) => Ok(Some(n)),
            _ => Err(format!("{text:?} is not a number from 1 to {most}")),
        },
    }
}

/// The program's times.
#[derive(Clone, Copy, Debug)]
struct Times {
    say: Duration,
    pass: Duration,
    kill: Duration,
    end: Duration,
}

impl Times {
    fn here() -> Times {
        let text = |name| std::env::var(name).unwrap_or_default();
        let minutes = number(&text(MINUTES_ENV), MOST_MINUTES).ok().flatten();
        let mut times = Times {
            say: Duration::from_secs(2),
            pass: Duration::from_secs(60),
            // Over the 10 s cargo-nextest gives its own tests (its documentation, slow-timeout):
            // each has a process group of its own, which only nextest ends.
            kill: Duration::from_secs(15),
            end: Duration::from_secs(60 * minutes.unwrap_or(MINUTES)),
        };
        let given: Vec<Duration> = text(SECONDS_ENV)
            .split(',')
            .filter_map(|s| s.parse::<u32>().ok())
            .map(|s| Duration::from_secs(s.into()))
            .collect();
        if let [say, pass, kill, end] = given[..] {
            times = Times {
                say,
                pass,
                kill,
                end,
            };
        }
        times
    }
}

/// A week: more is a typing mistake.
const MOST_MINUTES: u64 = 7 * 24 * 60;

// ---- the turn program ---------------------------------------------------------------------------

/// The name in [`PROGRAMS`] that `argv0`, the name a process was started by, ends in.
pub fn called(argv0: Option<&OsStr>) -> Option<&'static str> {
    let name = Path::new(argv0?).file_name()?;
    PROGRAMS.into_iter().find(|p| name == OsStr::new(p))
}

fn say(text: &str) {
    // A closed standard error stops no build.
    let _ = writeln!(io::stderr(), "makiba: {text}");
}

/// The program: run the real `program` with `args`, in a place where it is heavy.
pub fn main(program: &str, args: &[OsString]) -> ExitCode {
    let dir = std::env::var_os(DIR_ENV)
        .filter(|v| !v.is_empty())
        .map_or_else(folder, PathBuf::from);
    let path = std::env::var_os("PATH").unwrap_or_default();
    let own = std::env::current_exe()
        .ok()
        .and_then(|p| p.canonicalize().ok());
    let Some(real) = real(program, &path, &dir, own.as_deref()) else {
        say(&format!("{program}: command not found"));
        return ExitCode::from(NOT_FOUND);
    };
    let held = std::env::var_os(HELD_ENV).is_some_and(|v| !v.is_empty());
    let mut command = Command::new(&real);
    command.args(args);
    let is_heavy = || {
        heavy(program, args)
            || program == "go"
                && args.iter().any(|a| a == "list")
                && heavy(program, &[args, &go_flags(&real)].concat())
    };
    if held || !is_heavy() {
        // Returns only when it could not be started.
        let e = command.exec();
        return not_started(&real, &e);
    }
    let times = Times::here();
    // For the screen; it goes when this function returns, or with this process.
    let mut shown = Shown::here();
    let place = match wait(&dir, &times, &mut shown) {
        Ok(place) => {
            shown.holding(places(&dir));
            Some(place)
        }
        Err(why) => {
            shown.end();
            say(&format!(
                "no place to build or test could be asked for ({why}); running without one."
            ));
            None
        }
    };
    let share = share(threads(), places(&dir));
    command
        .envs(jobs(|name| std::env::var_os(name).is_some(), share))
        .env(HELD_ENV, "1")
        .env("PATH", without_turn(&path, &dir));
    run(command, &real, place, &times)
}

/// The flags go adds to a command by itself, from `GOFLAGS` or what `go env -w` kept: `go list` is
/// heavy by its flags. go is asked, which knows where it keeps them. Where it does not answer there
/// are none: it will not list either. Quotes may stand around a flag, and none is in one that counts.
fn go_flags(real: &Path) -> Vec<OsString> {
    let asked = Command::new(real)
        .args(["env", "GOFLAGS"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let said = asked.map(|out| out.stdout).unwrap_or_default();
    String::from_utf8_lossy(&said)
        .split(|c: char| c.is_whitespace() || c == '\'' || c == '"')
        .map(OsString::from)
        .collect()
}

fn not_started(real: &Path, e: &io::Error) -> ExitCode {
    say(&format!("{} could not be started: {e}", real.display()));
    ExitCode::from(NOT_RUN)
}

/// Whether the `PATH` entry `entry` is one of the turn folder `dir`'s.
fn of_turn(entry: &Path, dir: &Path) -> bool {
    entry.parent() == Some(&dir.join("bin"))
}

/// The program `name` on `path` that is not this one (`own`), nor in the turn folder `dir`.
fn real(name: &str, path: &OsStr, dir: &Path, own: Option<&Path>) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|entry| !of_turn(entry, dir))
        // An empty entry is the working folder; without a `/` the name would be looked up again.
        .map(|entry| Path::new(".").join(entry).join(name))
        .find(|p| super::can_run(p) && (own.is_none() || p.canonicalize().ok().as_deref() != own))
}

/// `path` without the turn folder `dir`'s entries.
fn without_turn(path: &OsStr, dir: &Path) -> OsString {
    let kept = std::env::split_paths(path).filter(|entry| !of_turn(entry, dir));
    std::env::join_paths(kept).unwrap_or_else(|_| path.to_os_string())
}

/// The number of places now: what makibad wrote, else this machine's default.
fn places(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("places"))
        .ok()
        .and_then(|t| number(&t, MOST as u64).ok().flatten())
        .map_or_else(|| default_places(threads()), |n| n as usize)
}

fn place_file(dir: &Path, n: usize) -> PathBuf {
    dir.join(format!("place-{n}"))
}

/// Open the lock file `path` as a worker may: for reading. An error names the file.
fn open(path: &Path) -> Result<File, String> {
    File::open(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Whether a lock asked of the file `path` was given; an error is any answer but "taken".
fn given(asked: Result<(), TryLockError>, path: &Path) -> Result<bool, String> {
    match asked {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(e)) => Err(format!("{}: {e}", path.display())),
    }
}

/// One try to take a place: the lock, or `None` where there is none now.
///
/// The lock is taken first and the taken places are counted after it, all [`MOST`] of them. Of the
/// commands that hold a place at one time the last to take its own sees all the others, so no more
/// than the number start, also just after it was lowered. Others are asked for a shared lock, which
/// is refused only by a holder: two that count at once do not see each other's asking as a holder.
fn try_place(dir: &Path) -> Result<Option<File>, String> {
    let mut mine = None;
    for n in 1..=places(dir) {
        let path = place_file(dir, n);
        let file = open(&path)?;
        if given(file.try_lock(), &path)? {
            mine = Some((n, file));
            break;
        }
    }
    let Some((mine, file)) = mine else {
        return Ok(None);
    };
    let most = places(dir);
    let mut taken = 1;
    for n in (1..=MOST).filter(|n| *n != mine) {
        let path = place_file(dir, n);
        // Dropped at once, and the lock with it.
        if !given(open(&path)?.try_lock_shared(), &path)? {
            taken += 1;
        }
    }
    Ok((taken <= most).then_some(file))
}

/// A wait of 150 to 350 ms, by chance: two that step back for each other do not meet again.
fn pause() -> Duration {
    let chance = RandomState::new().build_hasher().finish();
    Duration::from_millis(150 + chance % 201)
}

/// `3 min 10 s`.
fn spoken(d: Duration) -> String {
    match (d.as_secs() / 60, d.as_secs() % 60) {
        (0, s) => format!("{s} s"),
        (m, 0) => format!("{m} min"),
        (m, s) => format!("{m} min {s} s"),
    }
}

/// Wait for a place and take it. An error says why none can be asked for. Nothing here blocks in a
/// lock, so a waiting command can always speak and be ended. `shown` tells the screen of the wait.
fn wait(dir: &Path, times: &Times, shown: &mut Shown) -> Result<File, String> {
    let queue = dir.join("queue");
    let start = Instant::now();
    let since = turn_state::now();
    let mut head = None;
    let mut next_word = times.say;
    let mut spoke = false;
    loop {
        if head.is_none() {
            let file = open(&queue)?;
            if given(file.try_lock(), &queue)? {
                head = Some(file);
            }
        }
        if (head.is_some() || start.elapsed() > times.pass)
            && let Some(place) = try_place(dir)?
        {
            if spoke {
                let waited = spoken(start.elapsed());
                say(&format!("its turn came after {waited}; starting."));
            }
            return Ok(place);
        }
        shown.waiting(since, places(dir));
        let waited = start.elapsed();
        if waited >= next_word {
            say(&format!(
                "waiting for its turn to build or test (at most {} at once on this machine), {} so far.",
                places(dir),
                spoken(waited)
            ));
            say(
                "this wait counts in this call's time limit. If the call is moved to the background it keeps waiting there: do not start it again.",
            );
            spoke = true;
            next_word = waited + Duration::from_secs(60);
        }
        std::thread::sleep(pause());
    }
}

// ---- running the command ------------------------------------------------------------------------

/// What the command's keeper is told.
enum Told {
    Ended(io::Result<ExitStatus>),
    Signal(i32),
}

/// The signals passed on to the command; one this process was started to ignore stays ignored, by
/// the command too.
fn passed_on() -> Vec<i32> {
    [libc::SIGTERM, libc::SIGINT, libc::SIGHUP]
        .into_iter()
        .filter(|signal| {
            // SAFETY: with no new action the call only writes the present one to `now`, which it
            // outlives; an all-zero `sigaction` is a valid value.
            unsafe {
                let mut now: libc::sigaction = std::mem::zeroed();
                libc::sigaction(*signal, std::ptr::null(), &mut now) != 0
                    || now.sa_sigaction != libc::SIG_IGN
            }
        })
        .collect()
}

/// Do `work` while this thread blocks the signals passed on, then put its former mask back; one that
/// came meanwhile is handled then. A thread that `work` starts blocks them for good.
///
/// So the main thread alone takes them, and has run their handlers before it goes on. On another
/// thread a handler may still be to run when the main one is told of the command's end, which then
/// looks like one with no signal (Issue 2853).
fn deaf<T>(work: impl FnOnce() -> T) -> T {
    let failed = |e: i32| {
        if e != 0 {
            let e = io::Error::from_raw_os_error(e);
            say(&format!("the signals' mask could not be set: {e}"));
        }
        e != 0
    };
    // SAFETY: an all-zero `sigset_t` is a valid value, and the calls touch only the two sets, which
    // outlive them.
    let (blocked, before) = unsafe {
        let mut ours: libc::sigset_t = std::mem::zeroed();
        let mut before: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut ours);
        for signal in passed_on() {
            libc::sigaddset(&mut ours, signal);
        }
        let e = libc::pthread_sigmask(libc::SIG_BLOCK, &ours, &mut before);
        (!failed(e), before)
    };
    let done = work();
    if blocked {
        // SAFETY: the call reads `before`, which the one above filled.
        failed(unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &before, std::ptr::null_mut()) });
    }
    done
}

/// Whether a signal to pass on is there that no handler was run for yet. Only a blocked one is
/// shown, so they are blocked for the look. One that comes after it is not known.
fn waits() -> bool {
    deaf(|| {
        // SAFETY: an all-zero `sigset_t` is a valid value, and the calls touch only this one.
        unsafe {
            let mut there: libc::sigset_t = std::mem::zeroed();
            if libc::sigpending(&mut there) != 0 {
                let e = io::Error::last_os_error();
                say(&format!("a waiting signal could not be looked for: {e}"));
                return false;
            }
            passed_on()
                .into_iter()
                .any(|signal| libc::sigismember(&there, signal) == 1)
        }
    })
}

/// Start `command` in a process group of its own and stay until it ends; its exit code.
fn run(mut command: Command, real: &Path, place: Option<File>, times: &Times) -> ExitCode {
    let (tell, told) = channel();
    // The last signal, 0 for none. Set in its handler, not when it is told: the command may get the
    // same signal, and its end may be told first.
    let signalled = Arc::new(AtomicUsize::new(0));
    // Before the command starts: a signal from here on reaches it. The listener comes first, so that
    // no signal is only noted, and none is taken between the two.
    deaf(|| match signal_hook::iterator::Signals::new(passed_on()) {
        Ok(mut signals) => {
            for signal in passed_on() {
                let noted = Arc::clone(&signalled);
                if let Err(e) = signal_hook::flag::register_usize(signal, noted, signal as usize) {
                    say(&format!("signal {signal} is not noted: {e}"));
                }
            }
            let tell = tell.clone();
            std::thread::spawn(move || {
                for signal in signals.forever() {
                    if tell.send(Told::Signal(signal)).is_err() {
                        return;
                    }
                }
            });
        }
        Err(e) => say(&format!("signals are not passed on to the command: {e}")),
    });
    // The command inherits the place: it is held as long as any process of the build has it.
    if let Some(place) = &place
        && let Err(e) = rustix::io::fcntl_setfd(place, rustix::io::FdFlags::empty())
    {
        say(&format!("the command does not inherit its place: {e}"));
    }
    // Asked to end already: nothing is started.
    match signalled.load(Ordering::SeqCst) {
        0 => {}
        signal => return ExitCode::from(128 + signal as u8),
    }
    let child = match command.process_group(0).spawn() {
        Ok(child) => child,
        Err(e) => return not_started(real, &e),
    };
    let group = child.id() as i32;
    deaf(|| watch(child, tell));
    let status = match keep(&told, &signalled, group, times) {
        Kept::Ended(status) => status,
        Kept::TimedOut => {
            free(place);
            return ExitCode::from(TIMED_OUT);
        }
    };
    match status {
        Ok(status) => match status.code() {
            Some(code) => {
                // Also from a process the command left behind on purpose, which has the lock too.
                free(place);
                ExitCode::from(code as u8)
            }
            // Its compilers and tests may go on: the place is theirs until the last one ends.
            None => ExitCode::from(128 + status.signal().unwrap_or(0) as u8),
        },
        Err(e) => {
            say(&format!("the command's end could not be told: {e}"));
            ExitCode::from(NOT_RUN)
        }
    }
}

fn watch(mut child: Child, tell: Sender<Told>) {
    std::thread::spawn(move || {
        let _ = tell.send(Told::Ended(child.wait()));
    });
}

/// Unlock `place`, also for each process that inherited it.
fn free(place: Option<File>) {
    if let Some(Err(e)) = place.map(|p| p.unlock()) {
        say(&format!("the place could not be given back: {e}"));
    }
}

enum Kept {
    /// It ended, and where a signal was passed on to it before or it [`died`], so did its whole
    /// group.
    Ended(io::Result<ExitStatus>),
    /// Its time was up, and no process of its group is left.
    TimedOut,
}

/// Pass signals on to the command's `group` until the command ends, or end the group when the
/// command's time is up. `signalled` is not 0 once this program got a signal to pass on.
fn keep(told: &Receiver<Told>, signalled: &AtomicUsize, group: i32, times: &Times) -> Kept {
    let end = Instant::now() + times.end;
    // The end of a command by a signal, or after one, whose group may still be there: what it leaves
    // is a build that was not done, and may have closed the descriptor it inherited.
    let mut ended: Option<(io::Result<ExitStatus>, Instant)> = None;
    let mut spoke = false;
    loop {
        let mut wait = end.saturating_duration_since(Instant::now());
        if let Some((status, since)) = ended.take() {
            if !send(group, 0) {
                return Kept::Ended(status);
            }
            if !spoke && since.elapsed() >= times.say {
                say("the command has ended; its place stays taken until what it started has too.");
                spoke = true;
            }
            ended = Some((status, since));
            wait = wait.min(Duration::from_millis(50));
        }
        match told.recv_timeout(wait) {
            // In this order: what does not wait any more was noted.
            Ok(Told::Ended(status))
                if waits() || signalled.load(Ordering::SeqCst) != 0 || died(&status) =>
            {
                ended = Some((status, Instant::now()));
            }
            Ok(Told::Ended(status)) => return Kept::Ended(status),
            Ok(Told::Signal(signal)) => {
                send(group, signal);
                // Also one whose noting could not be set up.
                signalled.store(signal as usize, Ordering::SeqCst);
            }
            Err(RecvTimeoutError::Timeout) if Instant::now() < end => {}
            Err(RecvTimeoutError::Timeout) => break,
            Err(RecvTimeoutError::Disconnected) => {
                return Kept::Ended(Err(io::Error::other("nobody watches it")));
            }
        }
    }
    say(&format!(
        "this command held its place for {}, the longest it may; it is ended now.",
        spoken(times.end)
    ));
    send(group, libc::SIGTERM);
    let start = Instant::now();
    let mut killed = false;
    let mut next_word = Duration::from_secs(60);
    // A process the system cannot end still uses the machine, so the place stays taken with it.
    while send(group, 0) {
        let waited = start.elapsed();
        if !killed && waited >= times.kill {
            send(group, libc::SIGKILL);
            killed = true;
        }
        if waited >= next_word {
            say(&format!(
                "a process of this command does not end ({} so far); its place stays taken.",
                spoken(waited)
            ));
            next_word = waited + Duration::from_secs(60);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Kept::TimedOut
}

/// Whether a signal that this program did not pass on ended the command. Not SIGKILL: who kills the
/// command alone gets its end at once, and what is left of the build has the lock.
fn died(status: &io::Result<ExitStatus>) -> bool {
    let by = status.as_ref().ok().and_then(|s| s.signal());
    by.is_some_and(|signal| signal != libc::SIGKILL)
}

/// Send `signal` (0: none) to the process group `group`: whether the group is still there.
fn send(group: i32, signal: i32) -> bool {
    // SAFETY: the call takes two numbers and touches no memory of this process.
    let done = unsafe { libc::kill(-group, signal) };
    done == 0 || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

// ---- makibad's side -----------------------------------------------------------------------------

/// The turn folder, `<share>/turn`.
pub fn folder() -> PathBuf {
    crate::cli::share_dir().join("turn")
}

/// Where Claude Code reads managed settings (its documentation, settings).
const MANAGED: &str = if cfg!(target_os = "macos") {
    "/Library/Application Support/ClaudeCode"
} else {
    "/etc/claude-code"
};

/// What makibad makes for the workers' turns: the turn folder, and the variable in the settings.
#[derive(Clone, Debug)]
pub struct Turn {
    dir: PathBuf,
    own: Option<PathBuf>,
    managed: PathBuf,
    places: usize,
    minutes: Option<u64>,
}

/// Whether a worker can read the file `path`; an error says why not.
fn readable(path: &Path) -> Result<(), String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    open(path).map(drop)
}

impl Turn {
    /// This machine's, by this process's environment. A number that is not one is logged and not
    /// used.
    pub fn here() -> Turn {
        let read = |name: &str, most| {
            let text = std::env::var(name).unwrap_or_default();
            number(&text, most).unwrap_or_else(|why| {
                eprintln!("makibad: {name}: {why}; not applied");
                None
            })
        };
        let own = crate::daemon::exe::started_path().map(Path::to_path_buf);
        let places =
            read(PLACES_ENV, MOST as u64).map_or_else(|| default_places(threads()), |n| n as usize);
        Turn {
            minutes: read(MINUTES_ENV, MOST_MINUTES),
            ..Turn::of(folder(), own, MANAGED.into(), places)
        }
    }

    /// The folder `dir` with links to the program `own`, `places` places, and the managed settings
    /// in the folder `managed`.
    pub fn of(dir: PathBuf, own: Option<PathBuf>, managed: PathBuf, places: usize) -> Turn {
        Turn {
            dir,
            own,
            managed,
            places: places.clamp(1, MOST),
            minutes: None,
        }
    }

    /// The file `CLAUDE_ENV_FILE` names.
    pub fn env_file(&self) -> PathBuf {
        self.dir.join("env.sh")
    }

    /// Make the folder, once at makibad's start: what is missing, the links to this program, and
    /// this makibad's number of places. A lock file that is there is left alone.
    pub fn make(&self) -> Result<(), String> {
        self.missing()?;
        self.write("places", &format!("{}\n", self.places))?;
        self.write("env.sh", &self.script()?)
    }

    /// Make what is missing. The number and `env.sh` stay as whoever started last wrote them.
    fn missing(&self) -> Result<(), String> {
        let said = |path: &Path, e: io::Error| format!("{}: {e}", path.display());
        let own = self
            .own
            .as_deref()
            .ok_or("makibad cannot tell the path of its own program")?;
        for name in PROGRAMS {
            let bin = self.dir.join("bin").join(name);
            std::fs::create_dir_all(&bin).map_err(|e| said(&bin, e))?;
            let link = bin.join(name);
            super::link_program(own, &link).map_err(|e| said(&link, e))?;
            agent_shell::leads_to(&link, own)?;
        }
        let locks = (1..=MOST).map(|n| place_file(&self.dir, n));
        for path in locks.chain([self.dir.join("queue")]) {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o644)
                .open(&path)
            {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => readable(&path)?,
                Err(e) => return Err(said(&path, e)),
            }
        }
        for (name, text) in [
            ("places", format!("{}\n", self.places)),
            ("env.sh", self.script()?),
        ] {
            let path = self.dir.join(name);
            // Not `exists`: what cannot be looked at is there, and `readable` says why it is no use.
            if std::fs::symlink_metadata(&path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            {
                self.write(name, &text)?;
            }
            readable(&path)?;
        }
        Ok(())
    }

    /// Put `text` at `name` in the folder by a rename, so that no reader sees half of it.
    fn write(&self, name: &str, text: &str) -> Result<(), String> {
        let path = self.dir.join(name);
        let fresh = self.dir.join(format!("{name}.{}.new", std::process::id()));
        std::fs::write(&fresh, text)
            .and_then(|()| std::fs::rename(&fresh, &path))
            .map_err(|e| format!("{}: {e}", path.display()))
    }

    /// `env.sh`, which bash and zsh read before each Bash command of a worker. A shell started by a
    /// command that holds a place keeps its `PATH`: a build there runs in that place.
    fn script(&self) -> Result<String, String> {
        let dir = self
            .dir
            .to_str()
            .filter(|d| !d.contains([':', '\n']))
            .ok_or_else(|| format!("{} cannot be an entry of PATH", self.dir.display()))?;
        let quoted = format!("'{}'", dir.replace('\'', r"'\''"));
        // Always written, so that no value the terminal inherited from the base is taken for it.
        let minutes = format!(
            "  export {MINUTES_ENV}={}\n",
            self.minutes.unwrap_or(MINUTES)
        );
        Ok(format!(
            "# Written by makibad (makiba#2793): a worker's heavy builds and tests take turns.\n\
             if [ -z \"${{{HELD_ENV}:-}}\" ]; then\n\
             \x20 export {DIR_ENV}={quoted}\n\
             {minutes}\
             \x20 for makiba_turn in {}; do\n\
             \x20   if command -v \"$makiba_turn\" >/dev/null 2>&1; then\n\
             \x20     PATH=\"${DIR_ENV}/bin/$makiba_turn:$PATH\"\n\
             \x20   fi\n\
             \x20 done\n\
             \x20 export PATH\n\
             \x20 unset makiba_turn\n\
             fi\n",
            PROGRAMS.join(" ")
        ))
    }

    /// Before a worker's launch: make what is missing and have its settings file at `settings` name
    /// `env.sh`, or say why the launch cannot go on.
    pub fn ready(&self, settings: &Path) -> Result<(), String> {
        self.missing()?;
        super::set_env(settings, ENV_FILE, &self.env_file().display().to_string())
            .map_err(|e| format!("the settings file {}: {e}", settings.display()))
    }

    /// The managed settings that name a `CLAUDE_ENV_FILE`, which outranks makiba's: a worker's
    /// commands take no place then. A file that cannot be read is named with why.
    pub fn managed(&self) -> Vec<String> {
        let files = match agent_shell::managed_files(&self.managed) {
            Ok(files) => files,
            Err(why) => return vec![why],
        };
        files
            .into_iter()
            .filter_map(|file| match agent_shell::settings(&file) {
                Ok(found) => found
                    .is_some_and(|s| s["env"].get(ENV_FILE).is_some())
                    .then(|| file.display().to_string()),
                Err(e) => Some(format!("{}: {e}", file.display())),
            })
            .collect()
    }
}
