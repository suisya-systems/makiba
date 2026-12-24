//! Issue 2793: cases the review of the change found, beside the declared tests/heavy_turn_2793.rs.
//!
//! - A command that answers TERM with an exit code of its own keeps its place while its build runs,
//!   also where the build closed the lock it inherited.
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
/// `subprocess` does. Any other run marks what it saw at its start.
const STAND_IN: &str = r#"#!/bin/bash
stay() { while [ -d "$MARKS" ] && [ ! -e "$MARKS/$1" ]; do sleep 0.05; done; }
ls "$MARKS" > "$MARKS/$NAME.saw"
: > "$MARKS/$NAME.started"
[ "$NAME" = a ] || exit 0
( if [ -n "$CLOSES" ]; then for n in {3..99}; do eval "exec $n>&-"; done; fi
  trap ': > "$MARKS/child-termed"' TERM; : > "$MARKS/child-started"; stay child-go
  : > "$MARKS/child-ended" ) &
trap 'exit 5' TERM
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
    ends_itself_at_term("");
}

#[test]
fn a_build_that_closed_the_lock_keeps_the_place_after_term_too() {
    ends_itself_at_term("1");
}

fn ends_itself_at_term(closes: &str) {
    let (root, _tmp) = folder();
    let marks = root.join("marks");
    for d in [&marks, &root.join("bin")] {
        std::fs::create_dir_all(d).unwrap();
    }
    common::exe::write(&root.join("bin/cargo"), STAND_IN);
    turn(&root).make().unwrap();
    let start = |name: &str| -> Child {
        Command::new(root.join("turn/bin/cargo/cargo"))
            .arg("test")
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", root.join("bin").display()),
            )
            .env(DIR_ENV, root.join("turn"))
            .env(SECONDS_ENV, "0,1,1,3600")
            .env("MARKS", &marks)
            .env("NAME", name)
            .env("CLOSES", closes)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(root.join(format!("{name}.err"))).unwrap())
            .spawn()
            .unwrap()
    };
    let marked = |mark: &str| marks.join(mark).exists();
    let mut a = start("a");
    until("the build runs", || {
        marked("a.started") && marked("child-started")
    });
    let mut b = start("b");
    until("b waits", || {
        std::fs::read_to_string(root.join("b.err"))
            .unwrap()
            .contains("waiting for its turn")
    });
    // SAFETY: the call takes two numbers; `a` is not waited for yet, so its number is its own.
    assert_eq!(unsafe { libc::kill(a.id() as i32, libc::SIGTERM) }, 0);
    until("the child was asked too", || marked("child-termed"));
    // Time for a wrong start: several tries of the waiting one.
    std::thread::sleep(Duration::from_secs(1));
    let early = marked("b.started");
    std::fs::write(marks.join("child-go"), "").unwrap();
    assert_eq!(a.wait().unwrap().code(), Some(5));
    assert_eq!(b.wait().unwrap().code(), Some(0));
    assert!(!early, "b started while the build ran");
    let saw = std::fs::read_to_string(marks.join("b.saw")).unwrap();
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
