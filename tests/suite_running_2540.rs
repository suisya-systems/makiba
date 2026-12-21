//! Issue 2540 (line S-2): `daemon::suite::running` sees a suite that runs in a folder on Linux and
//! on macOS, through the facts of `base::process` (every process id, a name, a command line, a
//! working folder), and does not see it once it ended.
//!
//! The suite is a stand-in: an executable script named `cargo` in a folder of its own, run with
//! the folder under test as its working folder. A script is used because it needs no copy of a
//! signed system program. Whether the system names the process after the script or after its
//! interpreter, the command line (`sh <folder>/cargo`) names `cargo`, so the process is a suite.
//! The same script named otherwise is none.
//!
//! Not run on macOS by this change's author: see the pull request.

mod common;

use common::exe;
use makiba::base::process;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

/// A started stand-in program, killed with its process group and reaped when dropped.
struct Started(Child);

impl Started {
    /// `name` as an executable script in a folder of its own, run with working folder `dir`.
    /// It writes a mark once it runs, so the process the test looks for is there.
    fn new(name: &str, dir: &Path) -> Started {
        use std::os::unix::process::CommandExt;
        let bin = tempfile::tempdir().unwrap().keep();
        let program = bin.join(name);
        let mark = bin.join("ready");
        exe::write(
            &program,
            format!(
                "#!/bin/sh\n: > '{}'\nsleep 120\ntrue\n",
                mark.to_str().unwrap()
            ),
        );
        let child = Command::new(&program)
            .current_dir(dir)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let started = Started(child);
        let until = Instant::now() + WAIT;
        while !mark.exists() {
            assert!(Instant::now() < until, "the stand-in {name} did not start");
            std::thread::sleep(Duration::from_millis(10));
        }
        started
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        // SAFETY: kill has no preconditions; the group is the child's own (`process_group(0)`).
        unsafe {
            libc::kill(-(self.0.id() as libc::pid_t), libc::SIGKILL);
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 1. A process named `cargo` that runs in a folder is seen there, and not once it ended; a
///    folder it does not run in, and one that does not exist, do not see it.
#[test]
fn a_cargo_process_is_seen_in_its_folder_until_it_ends() {
    let folder = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    assert!(!makiba::daemon::suite::running(folder.path()));
    {
        let _cargo = Started::new("cargo", folder.path());
        assert!(
            makiba::daemon::suite::running(folder.path()),
            "a running cargo is not seen in its folder"
        );
        assert!(!makiba::daemon::suite::running(other.path()));
        assert!(!makiba::daemon::suite::running(
            &folder.path().join("missing")
        ));
    }
    wait_until("the ended cargo is still seen", || {
        !makiba::daemon::suite::running(folder.path())
    });
}

/// 2. A program that is no suite, running in the folder, is not seen.
#[test]
fn a_program_that_is_no_suite_is_not_seen() {
    let folder = tempfile::tempdir().unwrap();
    let _other = Started::new("not-a-suite", folder.path());
    assert!(!makiba::daemon::suite::running(folder.path()));
}

/// 3. The facts a suite is found by, read back from a started process: its id is listed, and its
///    command line and working folder are as it was started.
#[test]
fn the_facts_of_a_started_process_are_read_back() {
    let folder = tempfile::tempdir().unwrap();
    let cargo = Started::new("cargo", folder.path());
    let pid = cargo.pid();
    assert!(process::pids().contains(&pid), "the pid is not listed");
    let cmdline = process::cmdline(pid).expect("a command line");
    let text = String::from_utf8_lossy(&cmdline).into_owned();
    assert!(
        text.split('\0').any(|w| w.ends_with("/cargo")),
        "the command line does not name the script: {text:?}"
    );
    let cwd: PathBuf = process::cwd(pid).expect("a working folder");
    assert_eq!(
        std::fs::canonicalize(&cwd).unwrap(),
        std::fs::canonicalize(folder.path()).unwrap()
    );
    // The name is the script's or its interpreter's, which the system decides.
    let name = process::name(pid).expect("a name");
    assert!(
        name == "cargo" || name == "sh" || name == "dash" || name == "bash",
        "{name}"
    );
}
