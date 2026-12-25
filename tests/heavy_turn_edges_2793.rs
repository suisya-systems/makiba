//! Issue 2793: cases the review of the change found, beside the declared tests/heavy_turn_2793.rs.
//!
//! - A command that answers TERM with an exit code of its own keeps its place while its build runs,
//!   also where the build closed the lock it inherited; so does one that dies of TERM. The time limit
//!   holds for what goes on after it.
//! - The time limit is makibad's, not one the terminal inherited.
//! - `go list` is heavy where it compiles.
//! - A turn folder that a worker could not use refuses the launch, also after a failed start.
//! - A project's settings that are a pipe or a device neither stop makibad nor fill its memory.

mod common;

use makiba::agents::agent_shell::set_at;
use makiba::agents::turn::{DIR_ENV, ENV_FILE, MINUTES_ENV, SECONDS_ENV, Turn, heavy};
use std::ffi::{CString, OsString};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const CAP: Duration = Duration::from_secs(60);

/// The run `a` ends with 5 at TERM and leaves a child in its group that notes TERM and goes on until
/// it is told to; with `$CLOSES` the child first closes each descriptor it inherited, as Python's
/// `subprocess` does, and with `$DIES` the run dies of TERM. Any other run marks what it saw at its
/// start.
/// As `go env GOFLAGS` it answers as go does: the variable, else what `go env -w` kept.
const STAND_IN: &str = r#"#!/bin/bash
[ "$1" != env ] || { echo "${GOFLAGS:-$KEPT}"; exit 0; }
stay() { while [ -d "$MARKS" ] && [ ! -e "$MARKS/$1" ]; do sleep 0.05; done; }
ls "$MARKS" > "$MARKS/$NAME.saw"
echo "$MAKIBA_TURN_HELD" > "$MARKS/$NAME.held"
[ "$NAME" = a ] || ! read -r of < "$MARKS/a.pid" || ! kill -0 -- "-$of" || : > "$MARKS/$NAME.saw-a"
echo $$ > "$MARKS/$NAME.pid"
: > "$MARKS/$NAME.started"
[ "$NAME" = a ] || exit 0
( if [ -n "$CLOSES" ]; then for n in {3..99}; do eval "exec $n>&-"; done; fi
  trap ': > "$MARKS/child-termed"' TERM; : > "$MARKS/child-started"; stay child-go
  : > "$MARKS/child-ended" ) &
[ -n "$DIES" ] || trap 'exit 5' TERM
stay never
"#;

fn until(what: &str, mut is: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is() {
        assert!(start.elapsed() < CAP, "still waiting: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn folder() -> (PathBuf, tempfile::TempDir) {
    let tmp = common::exe::private_folder("turn-");
    (std::fs::canonicalize(tmp.path()).unwrap(), tmp)
}

fn turn(root: &Path) -> Turn {
    let managed = root.join("managed");
    Turn::of(root.join("turn"), Some(MAKIBA.into()), managed, 1)
}

#[test]
fn a_command_that_ends_itself_at_term_keeps_its_place_while_its_build_runs() {
    the_place_outlives_term(&[], false, 5);
}

#[test]
fn a_build_that_closed_the_lock_keeps_the_place_after_term_too() {
    the_place_outlives_term(&["CLOSES"], false, 5);
}

#[test]
fn a_build_that_closed_the_lock_keeps_the_place_when_term_reaches_the_command_alone() {
    the_place_outlives_term(&["CLOSES", "DIES"], true, 128 + libc::SIGTERM);
}

#[test]
fn a_build_that_goes_on_after_term_is_ended_when_its_time_is_up() {
    // As in tests/heavy_turn_2793.rs: a try whose time was up before the build ran shows nothing.
    let tries = [4, 8, 16, 32];
    for time in tries {
        let s = scene(&format!("0,1,{},{time}", time / 2));
        let mut a = s.start("a", &["CLOSES"]);
        let mut ended = false;
        until("the build runs or is ended", || {
            ended = a.try_wait().unwrap().is_some();
            ended || s.marked("a.started") && s.marked("child-started")
        });
        if ended && time != tries[tries.len() - 1] {
            assert_eq!(a.wait().unwrap().code(), Some(124));
            continue;
        }
        assert!(!ended, "the build ran before its time was up");
        signal(a.id() as i32, libc::SIGTERM);
        until("the child was asked too", || s.marked("child-termed"));
        let mut b = s.start("b", &[]);
        assert_eq!(a.wait().unwrap().code(), Some(124));
        assert_eq!(b.wait().unwrap().code(), Some(0));
        assert!(!s.marked("b.saw-a"), "b started while the build ran");
        assert!(!s.marked("child-ended"), "it did not end by itself");
        return;
    }
}

#[test]
fn a_command_that_ends_before_the_turn_program_saw_the_signal_keeps_the_place() {
    for _ in 0..5 {
        let s = scene("0,1,1,3600");
        let mut a = s.start("a", &[]);
        until("the build runs", || {
            s.marked("a.started") && s.marked("child-started")
        });
        let mut b = s.start("b", &[]);
        // Stopped, the turn program finds both at once when it goes on: the end and the signal.
        let front = a.id() as i32;
        signal(front, libc::SIGSTOP);
        signal(s.pid("a"), libc::SIGTERM);
        std::thread::sleep(Duration::from_millis(300));
        signal(front, libc::SIGTERM);
        signal(front, libc::SIGCONT);
        std::thread::sleep(Duration::from_secs(1));
        let early = s.marked("b.started");
        std::fs::write(s.marks.join("child-go"), "").unwrap();
        assert_eq!(a.wait().unwrap().code(), Some(5));
        assert_eq!(b.wait().unwrap().code(), Some(0));
        assert!(!early, "b started while the build ran");
    }
}

#[test]
fn go_list_takes_a_place_where_goflags_make_it_compile() {
    let s = scene("0,1,1,3600");
    for (name, from, flags, held) in [
        ("plain", "GOFLAGS", "", false),
        ("tags", "GOFLAGS", "-tags=export", false),
        ("export", "GOFLAGS", "-tags=x -export", true),
        ("quoted", "GOFLAGS", "'-tags=x y' '-export'", true),
        ("kept", "KEPT", "\"-export\"", true),
    ] {
        let mut go = s.command("go", &["list", "./..."], name);
        assert!(go.env(from, flags).status().unwrap().success());
        let said = s.text(&format!("{name}.held"));
        assert_eq!(!said.trim().is_empty(), held, "{name}: {said}");
    }
}

struct Scene {
    root: PathBuf,
    marks: PathBuf,
    seconds: String,
    _tmp: tempfile::TempDir,
}

/// One place, and the program's times.
fn scene(seconds: &str) -> Scene {
    let (root, _tmp) = folder();
    let marks = root.join("marks");
    for d in [&marks, &root.join("bin")] {
        std::fs::create_dir_all(d).unwrap();
    }
    for program in ["cargo", "go"] {
        common::exe::write(&root.join("bin").join(program), STAND_IN);
    }
    turn(&root).make().unwrap();
    Scene {
        root,
        marks,
        seconds: seconds.into(),
        _tmp,
    }
}

impl Scene {
    fn start(&self, name: &str, how: &[&str]) -> Child {
        let mut cargo = self.command("cargo", &["test"], name);
        cargo.envs(how.iter().map(|h| (h, "1"))).spawn().unwrap()
    }

    fn command(&self, program: &str, args: &[&str], name: &str) -> Command {
        let root = &self.root;
        let mut command = Command::new(root.join("turn/bin").join(program).join(program));
        command
            .args(args)
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", root.join("bin").display()),
            )
            .env(DIR_ENV, root.join("turn"))
            .env(SECONDS_ENV, &self.seconds)
            .env("MARKS", &self.marks)
            .env("NAME", name)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(root.join(format!("{name}.err"))).unwrap());
        command
    }

    fn marked(&self, mark: &str) -> bool {
        self.marks.join(mark).exists()
    }

    fn text(&self, mark: &str) -> String {
        std::fs::read_to_string(self.marks.join(mark)).unwrap()
    }

    /// The command itself, not the turn program; also the number of its process group.
    fn pid(&self, name: &str) -> i32 {
        self.text(&format!("{name}.pid")).trim().parse().unwrap()
    }
}

fn signal(pid: i32, signal: i32) {
    // SAFETY: the call takes two numbers; the process was not waited for yet, so the number is its.
    assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
}

/// `a` gets TERM, by the turn program or, with `alone`, only the command itself, and ends with
/// `code`; its child goes on, and `b` does not start before that one has ended.
fn the_place_outlives_term(how: &[&str], alone: bool, code: i32) {
    let s = scene("0,1,1,3600");
    let mut a = s.start("a", how);
    until("the build runs", || {
        s.marked("a.started") && s.marked("child-started")
    });
    let mut b = s.start("b", &[]);
    until("b waits", || {
        std::fs::read_to_string(s.root.join("b.err"))
            .unwrap()
            .contains("waiting for its turn")
    });
    if alone {
        signal(s.pid("a"), libc::SIGTERM);
    } else {
        signal(a.id() as i32, libc::SIGTERM);
        until("the child was asked too", || s.marked("child-termed"));
    }
    // Time for a wrong start: several tries of the waiting one.
    std::thread::sleep(Duration::from_secs(1));
    let early = s.marked("b.started");
    std::fs::write(s.marks.join("child-go"), "").unwrap();
    assert_eq!(a.wait().unwrap().code(), Some(code));
    assert_eq!(b.wait().unwrap().code(), Some(0));
    assert!(!early, "b started while the build ran");
    let saw = s.text("b.saw");
    assert!(saw.lines().any(|l| l == "child-ended"), "{saw}");
}

#[test]
fn go_list_is_heavy_where_it_compiles() {
    let is = |line: &str| {
        let words: Vec<OsString> = line.split(' ').map(OsString::from).collect();
        heavy("go", &words)
    };
    for line in [
        "list -export -deps ./...",
        "list -deps -export=true ./...",
        "list --export ./...",
        "list -compiled ./...",
        "-C sub list -export ./...",
    ] {
        assert!(is(line), "go {line}");
    }
    for line in ["list ./...", "list -deps -json ./...", "list export"] {
        assert!(!is(line), "go {line}");
    }
}

#[test]
fn a_folder_a_worker_could_not_use_is_refused_at_the_launch() {
    for name in ["env.sh", "places", "queue", "place-7"] {
        let (root, _tmp) = folder();
        let settings = root.join("settings.json");
        std::fs::write(&settings, "{}").unwrap();
        std::fs::create_dir_all(root.join("turn").join(name)).unwrap();
        assert!(turn(&root).make().is_err(), "{name}: at the start");
        let why = turn(&root).ready(&settings).unwrap_err();
        assert!(why.contains(name), "{name}: {why}");
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), "{}", "{name}");
    }
}

#[test]
fn settings_that_are_no_file_are_passed_by() {
    let (root, _tmp) = folder();
    let read = |path: PathBuf| {
        let (tell, told) = channel();
        std::thread::spawn(move || tell.send(set_at(ENV_FILE, None, &[path])));
        told.recv_timeout(Duration::from_secs(10))
    };
    let pipe = root.join("pipe.json");
    let name = CString::new(pipe.as_os_str().as_bytes()).unwrap();
    // SAFETY: `name` ends with NUL and outlives the call.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    assert_eq!(read(pipe), Ok(Vec::new()), "a pipe nobody writes to");
    let device = root.join("device.json");
    symlink("/dev/zero", &device).unwrap();
    assert_eq!(read(device), Ok(Vec::new()), "a device without an end");
    // 4 MiB is the most that is read; blanks after the settings are part of a file.
    for (more, named) in [(0, 1), (1, 0)] {
        let file = root.join(format!("large-{more}.json"));
        let mut text = format!("{{\"env\":{{\"{ENV_FILE}\":\"/mine\"}}}}");
        text.push_str(&" ".repeat((4 << 20) + more - text.len()));
        std::fs::write(&file, text).unwrap();
        assert_eq!(read(file).unwrap().len(), named, "{more} over 4 MiB");
    }
}

#[test]
fn a_time_limit_the_terminal_inherited_is_not_the_workers() {
    let (root, _tmp) = folder();
    turn(&root).make().unwrap();
    let out = Command::new("/bin/bash")
        .args(["-c", ". \"$1\"; echo \"$MAKIBA_HEAVY_MAX_MINUTES\"", "sh"])
        .arg(root.join("turn/env.sh"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env(MINUTES_ENV, "1")
        .output()
        .unwrap();
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "60\n");
}
