//! Issue 2793 (step S-31): a worker's heavy builds and tests take one of a fixed number of places on
//! the machine, and wait while none is free.
//!
//! The real makiba binary runs under the names of the build and test programs, started by a shell
//! that has read the `env.sh` makibad writes, in a turn folder of the test's own. The programs it
//! finds are stand-ins: one marks its start, stays until it is told to go on, and marks its end. No
//! real build runs, and no port or socket is used. Every wait is for a mark; `CAP` only ends a hang.

mod common;

use makiba::agents::SandboxTrial;
use makiba::agents::agent_shell::set_at;
use makiba::agents::turn::{
    DIR_ENV, ENV_FILE, HELD_ENV, JOBS, MOST, PROGRAMS, SECONDS_ENV, Turn, default_places, heavy,
    jobs, share, threads,
};
use makiba::base::stub::Stub;
use makiba::daemon::launch::{Launch, add_launch};
use makiba::daemon::suite;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::hooks::full_suite::full_suite;
use makiba::spec::Role;
use serde_json::{Value, json};
use std::ffi::{OsStr, OsString};
use std::fs::{File, Permissions, TryLockError};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const CAP: Duration = Duration::from_secs(60);
/// Say at once that one waits; pass a stopped head after 1 s; KILL 1 s after TERM; an hour to run.
const SECONDS: &str = "0,1,1,3600";

/// Every build and test program here. `$NAME` names the run, `$MODE` what it does besides:
/// `parent` leaves a child in its group that marks `child-started` and `child-ended`; `stubborn` is
/// a parent whose child notes TERM and goes on; `polite` ends with 5 at TERM; `nested` runs cargo
/// twice, by its name and from a shell that reads `env.sh` again.
const STAND_IN: &str = r#"#!/bin/sh
mark() { : > "$MARKS/$NAME.$1"; }
stay() {
  while [ -d "$MARKS" ] && [ ! -e "$MARKS/$NAME.$1" ] && [ ! -e "$MARKS/all.go" ]; do sleep 0.05; done
}
ls "$MARKS" > "$MARKS/$NAME.saw"
env > "$MARKS/$NAME.env"
echo $$ > "$MARKS/$NAME.pid"
case "$MODE" in
  parent) ( mark child-started; stay child-go; mark child-ended ) & ;;
  stubborn)
    ( trap 'mark child-termed' TERM; mark child-started; stay child-go ) &
    echo $! > "$MARKS/$NAME.child-pid" ;;
  polite) trap 'mark termed; exit 5' TERM ;;
  nested)
    NAME=inner MODE= cargo test || exit 90
    NAME=again MODE= /bin/bash -c '. "$ENV_SH"; cargo test' || exit 91 ;;
esac
mark started
stay go
mark ended
exit "${CODE:-0}"
"#;

/// This process's home and share folder, set once, before a test reads them.
fn process() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::write(
            root.join("home/.gitconfig"),
            "[user]\n\tname = Somebody Else\n\temail = somebody@example.com\n",
        )
        .unwrap();
        // SAFETY: every test calls this first, before it starts a thread.
        unsafe {
            std::env::set_var("HOME", root.join("home"));
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
            std::env::set_var("MAKIBA_PERSON_KEY", root.join("config/person.key"));
            std::env::remove_var("CLAUDE_CONFIG_DIR");
            std::env::remove_var(ENV_FILE);
        }
        root
    })
}

/// A turn folder of a test's own, the stand-in programs and the folder of their marks.
struct Scene {
    root: PathBuf,
    _tmp: tempfile::TempDir,
}

fn scene(places: usize) -> Scene {
    process();
    let tmp = common::exe::private_folder("turn-");
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    for d in ["bin", "marks", "work", "managed", "settings"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    for name in PROGRAMS {
        common::exe::write(&root.join("bin").join(name), STAND_IN);
    }
    let s = Scene { root, _tmp: tmp };
    s.turn(places).make().unwrap();
    s
}

impl Drop for Scene {
    /// What a failed test left waiting goes on and ends.
    fn drop(&mut self) {
        let _ = std::fs::write(self.root.join("marks/all.go"), "");
    }
}

fn until(what: &str, mut is: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is() {
        assert!(start.elapsed() < CAP, "still waiting: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn signal(pid: u32, signal: i32) {
    // SAFETY: the call takes two numbers.
    assert_eq!(unsafe { libc::kill(pid as i32, signal) }, 0, "{pid}");
}

/// One run of a program through a shell, which it takes the place of.
struct Run {
    name: String,
    child: Child,
}

impl Scene {
    fn dir(&self) -> PathBuf {
        self.root.join("turn")
    }

    fn turn(&self, places: usize) -> Turn {
        let managed = self.root.join("managed");
        Turn::of(self.dir(), Some(MAKIBA.into()), managed, places)
    }

    fn path(&self) -> OsString {
        let own = self.root.join("bin");
        std::env::join_paths([own.as_path(), Path::new("/usr/bin"), Path::new("/bin")]).unwrap()
    }

    /// A command with the environment of a worker's shell before it reads `env.sh`, and no other.
    fn command(&self, program: impl AsRef<OsStr>, name: &str) -> Command {
        let mut c = Command::new(program);
        c.env_clear()
            .env("PATH", self.path())
            .env("HOME", self.root.join("work"))
            .env("ENV_SH", self.dir().join("env.sh"))
            .env("MARKS", self.root.join("marks"))
            .env("NAME", name)
            .env(SECONDS_ENV, SECONDS)
            .current_dir(self.root.join("work"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(File::create(self.root.join("marks").join(format!("{name}.err"))).unwrap());
        c
    }

    fn start_with(&self, name: &str, line: &str, set: impl FnOnce(&mut Command)) -> Run {
        let mut c = self.command("/bin/bash", name);
        c.arg("-c").arg(format!(". \"$ENV_SH\"; exec {line}"));
        set(&mut c);
        Run {
            name: name.into(),
            child: c.spawn().unwrap(),
        }
    }

    fn start(&self, name: &str, mode: &str, code: i32) -> Run {
        self.start_with(name, "cargo test", |c| {
            c.env("MODE", mode).env("CODE", code.to_string());
        })
    }

    fn mark(&self, run: &str, mark: &str) {
        std::fs::write(self.root.join("marks").join(format!("{run}.{mark}")), "").unwrap();
    }

    fn marked(&self, run: &str, mark: &str) -> bool {
        let path = self.root.join("marks").join(format!("{run}.{mark}"));
        path.exists()
    }

    fn text(&self, run: &str, mark: &str) -> String {
        let path = self.root.join("marks").join(format!("{run}.{mark}"));
        std::fs::read_to_string(&path).unwrap_or_default()
    }

    fn pid(&self, run: &str, mark: &str) -> u32 {
        self.text(run, mark).trim().parse().unwrap()
    }

    fn until(&self, run: &str, mark: &str) {
        until(&format!("{run} {mark}"), || self.marked(run, mark));
    }

    fn until_waiting(&self, run: &str) {
        until(&format!("{run} says that it waits"), || {
            self.text(run, "err").contains("waiting for its turn")
        });
    }

    /// Whether `run`, when it started, saw the mark `mark` (`<run>.<mark>`).
    fn saw(&self, run: &str, mark: &str) -> bool {
        self.text(run, "saw").lines().any(|l| l == mark)
    }

    /// How many places are taken now.
    fn taken(&self) -> usize {
        (1..=MOST)
            .filter(|n| {
                let file = File::open(self.dir().join(format!("place-{n}"))).unwrap();
                matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock))
            })
            .count()
    }

    /// Hold the one place with a run named `a`.
    fn holder(&self, mode: &str) -> Run {
        let a = self.start("a", mode, 0);
        self.until("a", "started");
        a
    }
}

impl Run {
    /// Its exit code once it has ended.
    fn end(&mut self) -> Option<i32> {
        let mut status = None;
        until(&format!("{} ends", self.name), || {
            status = self.child.try_wait().unwrap();
            status.is_some()
        });
        status.unwrap().code()
    }

    fn kill(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}

fn gone(pid: u32) -> bool {
    // SAFETY: signal 0 sends nothing.
    let asked = unsafe { libc::kill(pid as i32, 0) };
    asked != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

// ---- the bound ----------------------------------------------------------------------------------

#[test]
fn no_more_than_the_places_run_at_once_and_each_waiting_one_starts() {
    let s = scene(2);
    let mut runs: Vec<Run> = (0..6).map(|i| s.start(&format!("r{i}"), "", i)).collect();
    let started = || -> Vec<usize> {
        let is = |i: &usize| s.marked(&format!("r{i}"), "started");
        (0..6).filter(is).collect()
    };
    until("two of six start", || started().len() == 2);
    let first = started();
    for i in (0..6).filter(|i| !first.contains(i)) {
        s.until_waiting(&format!("r{i}"));
    }
    assert_eq!(started(), first, "the others wait");
    let mut let_go: Vec<usize> = Vec::new();
    while let_go.len() < 6 {
        let next = *started().iter().find(|i| !let_go.contains(i)).unwrap();
        s.mark(&format!("r{next}"), "go");
        let_go.push(next);
        assert_eq!(runs[next].end(), Some(next as i32), "its own exit code");
        let most = (let_go.len() + 2).min(6);
        until("the next one starts", || started().len() >= most);
        assert_eq!(started().len(), most, "two at once and no more");
    }
    until("every place is free", || s.taken() == 0);
    // One of the first two says nothing of a wait, and may be let go last.
    let waited = let_go.iter().rfind(|i| !first.contains(i)).unwrap();
    let said = s.text(&format!("r{waited}"), "err");
    assert!(said.contains("at most 2 at once"), "{said}");
    assert!(said.contains("do not start it again"), "{said}");
    assert!(said.contains("its turn came after"), "{said}");
}

#[test]
fn a_killed_commands_place_is_taken_until_its_build_is_gone() {
    for (front, command) in [(true, true), (true, false), (false, true)] {
        let s = scene(1);
        let mut a = s.holder("parent");
        s.until("a", "child-started");
        let mut b = s.start("b", "", 0);
        s.until_waiting("b");
        let pid = s.pid("a", "pid");
        if front {
            a.kill();
        }
        if command {
            signal(pid, libc::SIGKILL);
        }
        if !front {
            assert_eq!(a.end(), Some(128 + libc::SIGKILL));
        }
        let case = format!("front killed: {front}, command killed: {command}");
        assert_eq!(s.taken(), 1, "{case}: what is left holds the place");
        assert!(!s.marked("b", "started"), "{case}");
        if !command {
            s.mark("a", "go");
            s.until("a", "ended");
            assert_eq!(s.taken(), 1, "{case}: its child still runs");
        }
        s.mark("a", "child-go");
        s.until("b", "started");
        assert!(s.saw("b", "a.child-ended"), "{case}: started too early");
        s.mark("b", "go");
        assert_eq!(b.end(), Some(0), "{case}");
    }
}

#[test]
fn what_a_command_leaves_behind_at_its_own_end_keeps_no_place() {
    let s = scene(1);
    let mut a = s.holder("parent");
    s.until("a", "child-started");
    let mut b = s.start("b", "", 0);
    s.until_waiting("b");
    s.mark("a", "go");
    assert_eq!(a.end(), Some(0));
    s.until("b", "started");
    assert!(!s.marked("a", "child-ended"), "the child still runs");
    s.mark("b", "go");
    assert_eq!(b.end(), Some(0));
}

#[test]
fn a_command_over_its_time_is_ended_whole_before_the_next_one_starts() {
    // The time runs from the command's start, which takes seconds on a loaded machine. A try whose
    // time was up before the command and its child stood, or whose child was killed before it could
    // answer TERM, shows nothing: the next one has twice the time, and the last one must do.
    let tries = [2, 4, 8, 16, 32];
    for time in tries {
        let s = scene(1);
        let mut a = s.start_with("a", "cargo test", |c| {
            let seconds = format!("0,1,{},{time}", time / 2);
            c.env("MODE", "stubborn").env(SECONDS_ENV, seconds);
        });
        // The child marks its start once it notes TERM.
        let stands = || s.marked("a", "started") && s.marked("a", "child-started");
        until("a stands or is ended", || {
            a.child.try_wait().unwrap().is_some() || stands()
        });
        let stood = stands();
        let mut b = s.start("b", "", 0);
        s.mark("b", "go");
        assert_eq!(a.end(), Some(124));
        assert_eq!(b.end(), Some(0));
        let said = s.text("a", "err");
        assert!(said.contains("the longest it may"), "{said}");
        let termed = s.saw("b", "a.child-termed");
        if !(stood && termed) && time != tries[tries.len() - 1] {
            continue;
        }
        assert!(stood, "it stood before its time was up");
        assert!(termed, "it was asked to end first");
        for mark in ["pid", "child-pid"] {
            assert!(gone(s.pid("a", mark)), "{mark} still runs");
        }
        return;
    }
}

// ---- makibad's part -----------------------------------------------------------------------------

#[test]
fn making_the_folder_again_replaces_no_lock() {
    let s = scene(2);
    let inodes = || -> Vec<u64> {
        let places = (1..=MOST).map(|n| format!("place-{n}"));
        let files = places.chain(["queue".to_string()]);
        files
            .map(|f| std::fs::metadata(s.dir().join(f)).unwrap().ino())
            .collect()
    };
    let before = inodes();
    let mut runs: Vec<Run> = ["a", "b"].map(|n| s.start(n, "", 0)).into();
    s.until("a", "started");
    s.until("b", "started");
    for n in ["c", "d"] {
        runs.push(s.start(n, "", 0));
        s.until_waiting(n);
    }
    s.turn(2).make().unwrap();
    s.turn(2).make().unwrap();
    assert_eq!(inodes(), before);
    assert_eq!(s.taken(), 2);
    s.mark("a", "go");
    assert_eq!(runs[0].end(), Some(0));
    until("one of the waiting starts", || {
        s.marked("c", "started") || s.marked("d", "started")
    });
    assert!(!(s.marked("c", "started") && s.marked("d", "started")));
    for n in ["b", "c", "d"] {
        s.mark(n, "go");
    }
    for run in &mut runs[1..] {
        assert_eq!(run.end(), Some(0), "{}", run.name);
    }
}

#[test]
fn a_lower_number_holds_whichever_holder_ends_first() {
    for order in [["a", "b"], ["b", "a"]] {
        let s = scene(2);
        // One after the other: `a` has the first place and `b` the second.
        let mut a = s.holder("");
        let mut b = s.start("b", "", 0);
        s.until("b", "started");
        s.turn(1).make().unwrap();
        let mut c = s.start("c", "", 0);
        s.until_waiting("c");
        for name in order {
            assert!(!s.marked("c", "started"), "{order:?}: before {name} ended");
            s.mark(name, "go");
            let run = if name == "a" { &mut a } else { &mut b };
            assert_eq!(run.end(), Some(0));
            // Time for a wrong start: several tries of the waiting one.
            std::thread::sleep(Duration::from_secs(1));
        }
        s.until("c", "started");
        assert!(s.saw("c", "a.ended") && s.saw("c", "b.ended"), "{order:?}");
        s.mark("c", "go");
        assert_eq!(c.end(), Some(0));
    }
}

#[test]
fn a_stopped_head_of_the_queue_does_not_stop_the_others() {
    let s = scene(1);
    let mut a = s.holder("");
    // The first to wait is the head.
    let mut w: Vec<Run> = Vec::new();
    for n in ["w0", "w1", "w2"] {
        w.push(s.start(n, "", 0));
        s.until_waiting(n);
    }
    signal(w[0].child.id(), libc::SIGSTOP);
    s.mark("a", "go");
    assert_eq!(a.end(), Some(0));
    until("another starts", || {
        s.marked("w1", "started") || s.marked("w2", "started")
    });
    assert!(!(s.marked("w1", "started") && s.marked("w2", "started")));
    assert!(!s.marked("w0", "started"));
    signal(w[0].child.id(), libc::SIGCONT);
    for run in &mut w {
        s.mark(&run.name, "go");
    }
    for run in &mut w {
        assert_eq!(run.end(), Some(0), "{}", run.name);
        assert!(!s.text(&run.name, "err").contains("running without one"));
    }
}

// ---- which commands -----------------------------------------------------------------------------

#[test]
fn builds_and_tests_are_heavy_and_the_rest_is_light() {
    let is = |line: &str| {
        let mut words = line.split(' ');
        let program = words.next().unwrap();
        assert!(PROGRAMS.contains(&program), "{line}");
        heavy(program, &words.map(OsString::from).collect::<Vec<_>>())
    };
    for line in [
        "cargo build",
        "cargo b",
        "cargo test --test x",
        "cargo +nightly test",
        "cargo --config net.offline=true -Z unstable-options check",
        "cargo --color always clippy --all-targets",
        "cargo -q run -- --help",
        "cargo test -- --help",
        "cargo nextest run",
        "cargo nextest list",
        "cargo doc",
        "cargo bench",
        "cargo install --path .",
        "cargo xtask --help",
        "cargo some-alias",
        "cargo-nextest nextest run",
        "cargo-nextest run",
        "go build ./...",
        "go test ./...",
        "go -C sub test ./...",
        "go vet ./...",
        "go run .",
        "pytest",
        "pytest tests/a.py -k one",
        "tox",
        "tox -e py312 -- --help",
    ] {
        assert!(is(line), "{line} is heavy");
    }
    for line in [
        "cargo",
        "cargo --version",
        "cargo -V",
        "cargo -Vv",
        "cargo --list",
        "cargo --explain E0308",
        "cargo help build",
        "cargo build --help",
        "cargo nextest --version",
        "cargo +nightly fmt --all -- --check",
        "cargo --color never metadata --no-deps",
        "cargo tree",
        "cargo locate-project",
        "cargo pkgid",
        "cargo search x",
        "cargo info x",
        "cargo add x",
        "cargo remove x",
        "cargo new x",
        "cargo init",
        "cargo clean",
        "cargo update",
        "cargo fetch",
        "cargo vendor",
        "cargo generate-lockfile",
        "cargo-nextest",
        "cargo-nextest --version",
        "cargo-nextest nextest --help",
        "go",
        "go version",
        "go env GOPATH",
        "go fmt ./...",
        "go mod tidy",
        "go list ./...",
        "go doc fmt",
        "go help test",
        "go -C sub mod tidy",
        "go work sync",
        "pytest --version",
        "pytest -h",
        "tox --help",
    ] {
        assert!(!is(line), "{line} is light");
    }
}

#[test]
fn a_light_command_runs_while_a_heavy_one_of_the_same_program_waits() {
    let s = scene(1);
    let mut a = s.holder("");
    let mut waiting = Vec::new();
    for (i, (light, heavy)) in [
        ("cargo fmt", "cargo build"),
        ("cargo-nextest --version", "cargo-nextest nextest run"),
        ("go version", "go test ./..."),
        ("pytest --version", "pytest tests"),
        ("tox --version", "tox"),
    ]
    .into_iter()
    .enumerate()
    {
        let (l, h) = (format!("light{i}"), format!("heavy{i}"));
        s.mark(&l, "go");
        s.mark(&h, "go");
        let mut run = s.start_with(&l, light, |_| {});
        assert_eq!(run.end(), Some(0), "{light}");
        assert!(s.marked(&l, "ended"), "{light}");
        assert_eq!(s.text(&l, "err"), "", "{light}");
        let run = s.start_with(&h, heavy, |_| {});
        s.until_waiting(&h);
        assert!(!s.marked(&h, "started"), "{heavy}");
        waiting.push(run);
    }
    s.mark("a", "go");
    assert_eq!(a.end(), Some(0));
    for run in &mut waiting {
        assert_eq!(run.end(), Some(0), "{}", run.name);
    }
}

#[test]
fn a_command_gets_its_places_share_of_the_threads() {
    for (threads, places) in [(1, 1), (8, 1), (16, 2), (1024, MOST)] {
        assert_eq!(default_places(threads), places, "{threads} threads");
    }
    assert_eq!(share(16, 2), 8);
    assert_eq!(share(4, MOST), 1);
    assert_eq!(share(16, 1), 16);
    let all = JOBS.map(|name| (name, "8".to_string()));
    assert_eq!(jobs(|_| false, 8), all);
    assert_eq!(jobs(|name| name == JOBS[0], 8), all[1..]);

    let s = scene(2);
    for (name, set) in [("a", false), ("b", true)] {
        s.mark(name, "go");
        let mut run = s.start_with(name, "cargo test", |c| {
            if set {
                c.env(JOBS[0], "3");
            }
        });
        assert_eq!(run.end(), Some(0));
        let env = s.text(name, "env");
        let mine = share(threads(), 2).to_string();
        for job in JOBS {
            let want = if set && job == JOBS[0] { "3" } else { &mine };
            let line = format!("{job}={want}");
            assert!(env.lines().any(|l| l == line), "{line} in {env}");
        }
    }
}

// ---- running the command ------------------------------------------------------------------------

#[test]
fn a_signal_to_the_waiter_reaches_the_command() {
    let s = scene(1);
    let mut a = s.holder("polite");
    signal(a.child.id(), libc::SIGTERM);
    assert_eq!(a.end(), Some(5));
    assert!(s.marked("a", "termed"));
    let mut b = s.start("b", "", 0);
    s.until("b", "started");
    signal(b.child.id(), libc::SIGTERM);
    assert_eq!(b.end(), Some(128 + libc::SIGTERM));
    // One that waits is ended by it, and runs nothing.
    let mut c = s.start("c", "", 0);
    s.until("c", "started");
    let mut d = s.start("d", "", 0);
    s.until_waiting("d");
    signal(d.child.id(), libc::SIGTERM);
    assert_eq!(d.end(), None);
    s.mark("c", "go");
    assert_eq!(c.end(), Some(0));
    assert!(!s.marked("d", "started"));
}

#[test]
fn a_build_started_by_a_build_runs_in_its_place() {
    let s = scene(1);
    for name in ["inner", "again", "a"] {
        s.mark(name, "go");
    }
    let mut a = s.start("a", "nested", 0);
    assert_eq!(a.end(), Some(0));
    for name in ["inner", "again"] {
        assert!(s.marked(name, "ended"), "{name}");
    }
    let path = s.text("a", "env");
    let path = path.lines().find(|l| l.starts_with("PATH=")).unwrap();
    assert!(!path.contains("/turn/bin/"), "{path}");
}

#[test]
fn a_lock_file_that_cannot_be_written_holds_and_a_missing_one_stops_nothing() {
    let s = scene(1);
    let mode = |path: &Path, mode| {
        // not an executable: a folder's mode, or a lock file's without an execute bit
        std::fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    };
    let locks: Vec<PathBuf> = (1..=MOST)
        .map(|n| s.dir().join(format!("place-{n}")))
        .chain([s.dir().join("queue")])
        .collect();
    for lock in &locks {
        mode(lock, 0o444);
    }
    mode(&s.dir(), 0o555);
    let mut a = s.holder("");
    let mut b = s.start("b", "", 0);
    s.until_waiting("b");
    assert!(!s.marked("b", "started"));
    s.mark("a", "go");
    s.mark("b", "go");
    assert_eq!(a.end(), Some(0));
    assert_eq!(b.end(), Some(0));
    mode(&s.dir(), 0o755);

    std::fs::remove_file(&locks[0]).unwrap();
    s.mark("c", "go");
    let mut c = s.start("c", "", 7);
    assert_eq!(c.end(), Some(7));
    let said = s.text("c", "err");
    assert!(said.contains("running without one"), "{said}");
    assert!(said.contains("place-1"), "{said}");
}

#[test]
fn a_program_that_is_not_there_is_not_found() {
    let s = scene(1);
    let links = s.dir().join("bin/tox");
    let status = s
        .command(links.join("tox"), "a")
        .env("PATH", &links)
        .env(DIR_ENV, s.dir())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(127));
    let said = s.text("a", "err");
    assert!(said.contains("tox: command not found"), "{said}");
}

// ---- beside the full-suite grant ----------------------------------------------------------------

#[test]
fn a_waiting_full_suite_counts_as_one_that_runs_in_its_folder() {
    let s = scene(1);
    let mut a = s.holder("");
    let lines = [
        "cargo test",
        "cargo nextest run",
        "cargo-nextest nextest run",
        "go test ./...",
        "pytest",
        "tox",
    ];
    for name in PROGRAMS {
        let first = |l: &&str| l.split(' ').next() == Some(name);
        assert!(lines.iter().any(first), "a line of {name}");
    }
    let mut runs = Vec::new();
    for (i, line) in lines.into_iter().enumerate() {
        assert!(full_suite(line), "{line}");
        let folder = s.root.join(format!("tree{i}"));
        std::fs::create_dir(&folder).unwrap();
        assert!(!suite::running(&folder), "{line}");
        let name = format!("s{i}");
        s.mark(&name, "go");
        let run = s.start_with(&name, line, |c| {
            c.current_dir(&folder);
        });
        s.until_waiting(&name);
        assert!(!s.marked(&name, "started"), "{line}");
        assert!(suite::running(&folder), "{line} waits in its folder");
        runs.push(run);
    }
    s.mark("a", "go");
    assert_eq!(a.end(), Some(0));
    for run in &mut runs {
        assert_eq!(run.end(), Some(0), "{}", run.name);
    }
}

// ---- the settings -------------------------------------------------------------------------------

/// A program that succeeds whatever it is given: a sandbox starts here.
#[cfg(target_os = "macos")]
const TRUE: &str = "/usr/bin/true";
#[cfg(not(target_os = "macos"))]
const TRUE: &str = "/bin/true";

/// One pass of the launch step over a launch of `role` that an older makibad prepared: the settings
/// after it, and the launch's stage with the reason of a failure.
fn launched(s: &Scene, role: Role) -> (Value, String) {
    let state = s.root.join(format!("state-{role:?}"));
    std::fs::create_dir_all(state.join("settings")).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let work = s.root.join("work");
    let (spawn, file) = if role == Role::Worker {
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            status: Some("queued"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree)
                 VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 's-t1', 'claude_code', 'b', ?1)",
                [&*work.to_string_lossy()],
            )
            .unwrap();
        ("s-t1".to_string(), "t1.json".to_string())
    } else {
        let spawn = add_launch(&w, role, &work, "b", None, "claude_code").unwrap();
        let name = if role == Role::Secretary {
            "secretary"
        } else {
            "curator"
        };
        let file = format!("{name}-{spawn}.json");
        (spawn, file)
    };
    w.conn()
        .execute(
            "UPDATE run_launch SET stage = 'settings_ready' WHERE spawn_id = ?1",
            [&spawn],
        )
        .unwrap();
    let file = state.join("settings").join(file);
    std::fs::write(&file, json!({"env": {"KEPT": "yes"}}).to_string()).unwrap();
    Launch::new(&state, "127.0.0.1:1".into())
        .with_turn(Some(s.turn(2)))
        .with_sandbox(SandboxTrial::of(Path::new(TRUE)))
        .pass(&w, &Stub::new())
        .unwrap();
    let stage = w
        .conn()
        .query_row(
            "SELECT stage || ': ' || COALESCE(failed_reason, '') FROM run_launch
             WHERE spawn_id = ?1",
            [&spawn],
            |r| r.get(0),
        )
        .unwrap();
    let settings = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    (settings, stage)
}

#[test]
fn only_a_workers_settings_name_the_file_that_leads_to_the_turns() {
    let s = scene(2);
    let (settings, stage) = launched(&s, Role::Worker);
    assert!(!stage.starts_with("failed"), "{stage}");
    let file = s.dir().join("env.sh");
    assert_eq!(settings["env"][ENV_FILE], json!(file), "{stage}");
    assert_eq!(settings["env"]["KEPT"], "yes");
    for role in [Role::Secretary, Role::Curator] {
        let (settings, stage) = launched(&s, role);
        assert!(!stage.starts_with("failed"), "{role:?}: {stage}");
        assert_eq!(settings["env"].get(ENV_FILE), None, "{role:?}");
        assert_eq!(settings["env"]["KEPT"], "yes");
    }
}

#[test]
fn a_worker_does_not_start_where_its_turns_cannot_be_made() {
    let s = scene(2);
    std::fs::remove_dir_all(s.dir()).unwrap();
    std::fs::write(s.dir(), "in the way").unwrap();
    let (_, stage) = launched(&s, Role::Worker);
    assert!(stage.starts_with("failed: "), "{stage}");
    assert!(stage.contains("cannot be made to take turns"), "{stage}");
}

#[test]
fn another_file_of_the_persons_or_the_managers_is_named() {
    let s = scene(2);
    let ours = s.root.join("work/settings.json");
    std::fs::write(&ours, json!({"env": {ENV_FILE: "/mine"}}).to_string()).unwrap();
    let other = s.root.join("work/other.json");
    std::fs::write(&other, json!({"env": {"OTHER": "1"}}).to_string()).unwrap();
    let named = set_at(ENV_FILE, Some(OsStr::new("/mine")), &[ours.clone(), other]);
    assert_eq!(
        named,
        ["the environment".to_string(), ours.display().to_string()]
    );
    assert!(set_at(ENV_FILE, None, &[]).is_empty());

    assert!(s.turn(2).managed().is_empty());
    let managed = s.root.join("managed/managed-settings.d/10.json");
    std::fs::create_dir_all(managed.parent().unwrap()).unwrap();
    std::fs::write(&managed, json!({"env": {ENV_FILE: ""}}).to_string()).unwrap();
    assert_eq!(s.turn(2).managed(), [managed.display().to_string()]);
}

#[test]
fn the_shells_find_a_link_only_for_a_program_they_have() {
    let s = scene(2);
    let few = s.root.join("few");
    std::fs::create_dir(&few).unwrap();
    common::exe::write(&few.join("cargo"), STAND_IN);
    // `sh` stands for zsh, which CI's Linux has not: the file is plain shell.
    for shell in ["/bin/bash", "/bin/sh"] {
        let found = |held: &str| {
            let out = s
                .command(shell, "a")
                .args(["-c", ". \"$ENV_SH\"; command -v cargo; command -v go; :"])
                .env("PATH", &few)
                .env(HELD_ENV, held)
                .stdout(Stdio::piped())
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap()
        };
        let link = s.dir().join("bin/cargo/cargo");
        assert_eq!(found(""), format!("{}\n", link.display()), "{shell}");
        let real = few.join("cargo");
        assert_eq!(found("1"), format!("{}\n", real.display()), "{shell}");
    }
}
