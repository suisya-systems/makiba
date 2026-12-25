//! Issue 2853: an end that comes together with a signal keeps the place until the command's group is
//! gone, whichever the turn program is told first.
//!
//! - A signal that is there, and that no handler was run for yet, counts at the command's end.
//! - The kernel gives a process's signal to any thread that does not block it. Where another thread
//!   than the main one takes it, its handler may still be to run when the main one is told the end.
//!   So the main thread alone may take the signals that are passed on, and the command inherits no
//!   blocked one. Linux shows each thread's mask in `/proc`; macOS shows it nowhere, so macOS does
//!   not run this test, `masks`; only Linux does.

mod common;

use makiba::agents::turn::{DIR_ENV, SECONDS_ENV, Turn};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const CAP: Duration = Duration::from_secs(60);
const PASSED_ON: [i32; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

/// A folder with one place, and with `stand_in` for the real cargo.
fn scene(stand_in: &str) -> (PathBuf, tempfile::TempDir) {
    let tmp = common::exe::private_folder("turn-");
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    std::fs::create_dir_all(root.join("bin")).unwrap();
    common::exe::write(&root.join("bin/cargo"), stand_in);
    let managed = root.join("managed");
    let turn = Turn::of(root.join("turn"), Some(MAKIBA.into()), managed, 1);
    turn.make().unwrap();
    (root, tmp)
}

/// The turn program as `cargo test`, which takes the signals passed on but for those of `blocked`.
fn program(root: &Path, blocked: &'static [i32]) -> Command {
    let mut program = Command::new(root.join("turn/bin/cargo/cargo"));
    program
        .arg("test")
        .env_clear()
        .env("PATH", format!("{}/bin:/usr/bin:/bin", root.display()))
        .env(DIR_ENV, root.join("turn"))
        .env(SECONDS_ENV, "0,1,1,3600")
        .env("ROOT", root)
        .stdin(Stdio::null());
    // A signal this test inherited as ignored would not be passed on.
    // SAFETY: the calls may be made between fork and exec, and touch only what they are given.
    unsafe {
        program.pre_exec(move || {
            let mut mask: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut mask);
            for signal in blocked {
                libc::sigaddset(&mut mask, *signal);
            }
            libc::sigprocmask(libc::SIG_SETMASK, &mask, std::ptr::null_mut());
            for signal in PASSED_ON {
                libc::signal(signal, libc::SIG_DFL);
            }
            Ok(())
        });
    }
    program
}

/// `a` leaves a build in its group that goes on until it is told to end, and ends with 5 when told.
const BUILDS: &str = r#"#!/bin/bash
stay() { while [ -d "$ROOT" ] && [ ! -e "$ROOT/$1" ]; do sleep 0.05; done; }
[ "$NAME" = a ] || { : > "$ROOT/b.started"; exit 0; }
stay build-go &
: > "$ROOT/a.started"
stay a-go
exit 5
"#;

fn until(what: &str, is: impl Fn() -> bool) {
    let start = Instant::now();
    while !is() {
        assert!(start.elapsed() < CAP, "still waiting: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The turn program is started with TERM blocked, so one sent to it waits for as long as it runs: no
/// handler is run, and nothing is passed on. The command and its build inherit the blocked TERM; they
/// are sent none, and end by the marks. That the mask alone keeps no place is seen first, by the same
/// run without the signal.
#[test]
fn a_signal_that_still_waits_at_the_commands_end_keeps_the_place() {
    for sent in [false, true] {
        let (root, _tmp) = scene(BUILDS);
        let mark = |name: &str| std::fs::write(root.join(name), "").unwrap();
        let marked = |name: &str| root.join(name).exists();
        let mut a = program(&root, &[libc::SIGTERM]);
        let mut a = a.env("NAME", "a").spawn().unwrap();
        until("the build runs", || marked("a.started"));
        let mut b = program(&root, &[]).env("NAME", "b").spawn().unwrap();
        if sent {
            // SAFETY: the call takes two numbers; the process was not waited for yet.
            assert_eq!(unsafe { libc::kill(a.id() as i32, libc::SIGTERM) }, 0);
        }
        mark("a-go");
        if sent {
            std::thread::sleep(Duration::from_secs(2));
        } else {
            until("an end with no signal gives the place back", || {
                marked("b.started")
            });
        }
        let early = marked("b.started");
        mark("build-go");
        assert_eq!(a.wait().unwrap().code(), Some(5));
        assert_eq!(b.wait().unwrap().code(), Some(0));
        assert_eq!(early, !sent, "b started while the build ran");
    }
}

#[cfg(target_os = "linux")]
mod masks {
    use super::*;

    /// The signals the thread `task` of the process `pid` blocks, one bit each; `None` when it is
    /// gone.
    fn blocked(pid: u32, task: &str) -> Option<u64> {
        let status = std::fs::read_to_string(format!("/proc/{pid}/task/{task}/status")).ok()?;
        let mask = status.lines().find_map(|l| l.strip_prefix("SigBlk:"))?;
        Some(u64::from_str_radix(mask.trim(), 16).unwrap())
    }

    /// Each thread of `pid` but the main one, with what it blocks.
    fn others(pid: u32) -> Vec<(String, u64)> {
        std::fs::read_dir(format!("/proc/{pid}/task"))
            .unwrap()
            .map(|t| t.unwrap().file_name().into_string().unwrap())
            .filter(|task| *task != pid.to_string())
            .filter_map(|task| blocked(pid, &task).map(|mask| (task, mask)))
            .collect()
    }

    fn bit(signal: i32) -> u64 {
        1 << (signal - 1)
    }

    /// It starts no process: a shell that waits for one may block signals for that time.
    const READS: &str =
        "#!/bin/sh\necho $$ > \"$ROOT/pid\"\n: > \"$ROOT/pid.written\"\nread -r _\nexit 7\n";

    #[test]
    fn the_main_thread_alone_takes_the_signals_that_are_passed_on() {
        let (root, _tmp) = scene(READS);
        let mut program = program(&root, &[]);
        let mut program = program.stdin(Stdio::piped()).spawn().unwrap();
        let pid = program.id();

        // The listener and the watcher. A thread that is just being made, and the one that makes
        // it, may block every signal for a moment: SIGUSR1 tells that apart.
        let start = Instant::now();
        let settled = |mask: u64| mask & bit(libc::SIGUSR1) == 0;
        let (main, others) = loop {
            let (main, others) = (blocked(pid, &pid.to_string()).unwrap(), others(pid));
            assert!(
                start.elapsed() < CAP,
                "main does not take the signals, or the threads do not settle: {main:x} {others:x?}"
            );
            // The main thread blocks the signals too while it makes a thread.
            let takes = settled(main) && PASSED_ON.iter().all(|s| main & bit(*s) == 0);
            let all = others.iter().all(|(_, mask)| settled(*mask));
            if root.join("pid.written").exists() && others.len() == 2 && takes && all {
                break (main, others);
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let command = std::fs::read_to_string(root.join("pid")).unwrap();
        let command = command.trim();
        let inherited = blocked(command.parse().unwrap(), command).unwrap();
        // The command reads the end of its input and ends.
        drop(program.stdin.take());
        assert_eq!(program.wait().unwrap().code(), Some(7));

        for signal in PASSED_ON {
            assert_eq!(main & bit(signal), 0, "the main thread takes {signal}");
            assert_eq!(inherited & bit(signal), 0, "the command takes {signal}");
            for (task, mask) in &others {
                assert_ne!(mask & bit(signal), 0, "thread {task} may take {signal}");
            }
        }
    }
}
