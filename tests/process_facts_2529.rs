//! Issue 2529: what makiba reads of another process has one place per fact
//! (`makiba::base::process`) with a Linux and a macOS body, and what the system does not give is
//! said. These tests are written for both systems and need no `/proc`: they start a process and
//! read it back. The buffer macOS answers with is cut by code that is compiled everywhere, so its
//! cases run on Linux too, on buffers built here.
//!
//! The started process is this test binary, run as one of the tests that do nothing unless a
//! variable is set: it says on its output that it is ready and ends once its input is closed.

mod common;

use makiba::base::process::{self, ToldBy};
use makiba::base::{self, CoreEnvironment};
use makiba::spec::ErrorKind;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};

const READY: &str = "stand-in process: ready";
const MARKER: &str = "MAKIBA_TEST_MARKER_2529";

/// The started process, when this binary runs as it (`MARKER` set); otherwise nothing.
#[test]
fn stand_in_process() {
    if std::env::var_os(MARKER).is_some() {
        ready_until_the_input_is_closed();
    }
}

fn ready_until_the_input_is_closed() {
    println!("\n{READY}");
    let mut rest = Vec::new();
    std::io::stdin().read_to_end(&mut rest).unwrap();
}

/// A started process, ended and reaped when dropped.
struct Started(Child);

impl Started {
    /// This binary, running its test `name` with the marker and `extra` set.
    fn new(name: &str, extra: &[(&str, &str)]) -> Started {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(MARKER, "a value = with a sign")
            .envs(extra.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let started = Started(child);
        assert!(
            out.lines().any(|l| l.unwrap() == READY),
            "the process ended before it was ready"
        );
        started
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn a_started_process_is_read_back_and_gone_once_it_ended() {
    let p = Started::new("stand_in_process", &[]);
    let pid = p.pid();
    let exe = process::exe(pid).expect("the file the process runs");
    assert_eq!(
        exe.canonicalize().unwrap(),
        std::env::current_exe().unwrap().canonicalize().unwrap()
    );
    match process::environment(pid) {
        Ok(found) => assert!(
            found.contains(&(MARKER.into(), "a value = with a sign".into())),
            "no {MARKER} in {found:?}"
        ),
        // macOS is reported to leave the environment out for some processes; that must be said
        // by this kind alone. Linux always gives it.
        Err(e) if cfg!(target_os = "macos") && e.kind() == std::io::ErrorKind::Unsupported => {
            println!("this system showed nothing of the environment of a started process");
        }
        Err(e) => panic!("the environment cannot be read: {e}"),
    }
    drop(p);
    assert_eq!(process::exe(pid), None);
    let gone = process::environment(pid).unwrap_err();
    assert_ne!(gone.kind(), std::io::ErrorKind::Unsupported, "{gone}");
}

#[test]
fn the_other_end_of_a_socket_pair_is_this_process() {
    let (a, _b) = UnixStream::pair().unwrap();
    assert_eq!(process::peer_pid(&a), Some(std::process::id()));
}

/// The tests whose subject is the Unix socket: CI only (the nextest profile `worker` leaves them out).
mod unix_socket {
    use super::*;

    const SOCKET: &str = "MAKIBA_TEST_SOCKET_2529";

    /// The process that listens at `SOCKET`, when this binary runs as it; otherwise nothing.
    #[test]
    fn stand_in_listener() {
        if let Some(path) = std::env::var_os(SOCKET) {
            let _listener = std::os::unix::net::UnixListener::bind(path).unwrap();
            ready_until_the_input_is_closed();
        }
    }

    #[test]
    fn the_process_that_listens_is_named_and_not_the_one_that_connects() {
        let root = makiba::base::socket_len::make_short_root(&std::env::temp_dir()).unwrap();
        let socket = root.join("s");
        let p = Started::new(
            "unix_socket::stand_in_listener",
            &[(SOCKET, socket.to_str().unwrap())],
        );
        let named = base::socket_server_pid(&socket);
        let pid = p.pid();
        drop(p);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(named, Some(pid));
    }
}

/// A buffer as `KERN_PROCARGS2` gives it: the count, the path, padding, then `words`.
fn buffer(count: i32, words: &[&str]) -> Vec<u8> {
    let mut b = count.to_ne_bytes().to_vec();
    b.extend(b"/opt/base/core\0\0\0\0");
    for w in words {
        b.extend(w.as_bytes());
        b.push(0);
    }
    b
}

fn bytes<'a>(words: &[&'a str]) -> Vec<&'a [u8]> {
    words.iter().map(|w| w.as_bytes()).collect()
}

#[test]
fn a_macos_buffer_is_cut_into_arguments_and_environment() {
    let b = buffer(
        3,
        &[
            "core",
            "",
            "PATH=an argument",
            "PATH=/bin",
            "a=b=c",
            "",
            "X=1",
        ],
    );
    let cut = process::procargs2(&b).unwrap();
    assert_eq!(cut.argv, bytes(&["core", "", "PATH=an argument"]));
    assert_eq!(cut.environment, Some(bytes(&["PATH=/bin", "a=b=c"])));
    assert_eq!(
        process::environment_in(&b).unwrap(),
        [
            (b"PATH".to_vec(), b"/bin".to_vec()),
            (b"a".to_vec(), b"b=c".to_vec())
        ]
    );
}

#[test]
fn a_macos_buffer_that_ends_before_its_last_argument_is_no_answer() {
    let short = |b: &[u8]| {
        assert_eq!(process::procargs2(b), None, "{b:?}");
        let kind = process::environment_in(b).unwrap_err().kind();
        assert_eq!(kind, std::io::ErrorKind::InvalidData, "{b:?}");
    };
    short(&buffer(3, &["core", "one"]));
    short(&buffer(-1, &["core"]));
    short(b"");
    short(&[1, 0]);
    short(&1i32.to_ne_bytes());
    let whole = buffer(1, &["core"]);
    short(&whole[..whole.len() - 1]);
}

/// What `makiba up` does with the core of process 42 whose macOS buffer is `b`.
fn up_on(b: &[u8]) -> Result<Option<String>, (ErrorKind, String)> {
    let found = base::judge_environment(42, process::environment_in(b));
    makiba::up::judged("s1", found, None)
}

#[test]
fn an_environment_macos_shows_nothing_of_is_said_and_up_goes_on() {
    for words in [
        // Left out, or empty.
        &["core"][..],
        // The kernel's own strings alone.
        &["core", "ptr_munge=", "executable_path=/opt/base/core"],
        // Lowercase names alone, which the system does not tell from its own.
        &["core", "http_proxy=http://127.0.0.1:1"],
    ] {
        let b = buffer(1, words);
        assert_eq!(
            process::environment_in(&b).unwrap_err().kind(),
            std::io::ErrorKind::Unsupported,
            "{words:?}"
        );
        let line = up_on(&b).unwrap().expect("a line to print");
        assert_eq!(
            line,
            "base: the environment of the core of session s1 (pid 42) was not checked: this \
             system showed nothing of it",
            "{words:?}"
        );
    }
}

#[test]
fn an_environment_that_is_shown_or_cannot_be_read_is_judged_as_on_linux() {
    // One uppercase name is enough to know that the environment is shown: it lacks makiba's.
    let (kind, why) = up_on(&buffer(1, &["core", "PATH=/bin"])).unwrap_err();
    assert_eq!(kind, ErrorKind::Unavailable, "{why}");
    assert!(
        why.contains("does not carry the environment `makiba up` gives the core"),
        "{why}"
    );
    // On Linux an empty environment is one that lacks the variables.
    let empty = base::judge_environment(42, Ok(Vec::new()));
    assert!(
        matches!(&empty, CoreEnvironment::Lacks { pid: 42, gaps } if !gaps.is_empty()),
        "{empty:?}"
    );
    let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
    let unreadable = base::judge_environment(42, Err(denied));
    let (kind, why) = makiba::up::judged("s1", unreadable, None).unwrap_err();
    assert_eq!(kind, ErrorKind::Unavailable, "{why}");
    assert!(why.contains("(pid 42) cannot be read"), "{why}");
    let carried = makiba::up::judged("s1", CoreEnvironment::Carried, None);
    assert_eq!(carried.unwrap(), None);
}

#[test]
fn a_socket_told_by_its_last_user_is_said_and_one_told_by_its_opener_is_not() {
    let line = base::socket_process_told(ToldBy::LastUser).expect("a line to print");
    assert!(
        line.contains("by the last user of the socket, not by its opener"),
        "{line}"
    );
    assert_eq!(base::socket_process_told(ToldBy::Opener), None);
    let here = if cfg!(target_os = "macos") {
        ToldBy::LastUser
    } else {
        ToldBy::Opener
    };
    assert_eq!(process::TOLD_BY, here);
}
