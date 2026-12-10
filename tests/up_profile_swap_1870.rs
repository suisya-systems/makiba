//! Issue 1870, diff review round 1: a login profile changed while `makiba up`'s question waits is
//! not written. The lines go only to the file that was read before the question: a profile made a
//! symlink to another file meanwhile, or one that appears where none was, is refused, and the
//! other file keeps its bytes.

mod common;

use common::makibad;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

const QUESTION: &str = "[y/N] ";
/// A hang watchdog only.
const WATCHDOG: Duration = Duration::from_secs(120);

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// `makiba up` in a home of its own (`SHELL=/bin/bash`, no XDG_RUNTIME_DIR), answered `y` after
/// `meanwhile(home)` ran while the question waited.
fn up_changed_while_asked(prepare: impl FnOnce(&Path), meanwhile: impl FnOnce(&Path)) -> Run {
    let root = fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    for d in ["bin", "home", "config", "state"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    let home = root.join("home");
    prepare(&root);
    let mut c = makibad::up(&root);
    c.env_clear()
        .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(&root))
        .env("PATH", root.join("bin"))
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("SHELL", "/bin/bash")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    // stdout is read on a thread of its own, so the watchdog holds also before the question.
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = stdout.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let err = thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let mut seen = Vec::new();
    while !String::from_utf8_lossy(&seen).contains(QUESTION) {
        match rx.recv_timeout(WATCHDOG) {
            Ok(chunk) => seen.extend(chunk),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("no question ({e}): {}", String::from_utf8_lossy(&seen));
            }
        }
    }
    meanwhile(&root);
    stdin.write_all(b"y\n").unwrap();
    drop(stdin);
    let mut rest = Vec::new();
    loop {
        match rx.recv_timeout(WATCHDOG) {
            Ok(chunk) => rest.extend(chunk),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("makiba up did not end ({e})");
            }
        }
    }
    let code = child.wait().unwrap().code();
    seen.extend(rest);
    Run {
        code,
        stdout: String::from_utf8_lossy(&seen).into_owned(),
        stderr: err.join().unwrap(),
    }
}

fn text(r: &Run) -> String {
    format!(
        "code: {:?}\nstdout:\n{}\nstderr:\n{}",
        r.code, r.stdout, r.stderr
    )
}

fn other(root: &Path) -> PathBuf {
    root.join("other")
}

#[test]
fn a_profile_made_a_symlink_while_the_question_waits_is_not_written() {
    // There was a profile; it is replaced by a symlink to another file.
    let r = up_changed_while_asked(
        |root| {
            fs::write(root.join("home/.profile"), "P=1\n").unwrap();
            fs::write(other(root), "O=1\n").unwrap();
        },
        |root| {
            let p = root.join("home/.profile");
            fs::remove_file(&p).unwrap();
            std::os::unix::fs::symlink(other(root), &p).unwrap();
        },
    );
    assert_eq!(r.code, Some(1), "{}", text(&r));
    assert!(
        r.stderr.contains("makiba up: cannot add the lines to "),
        "{}",
        text(&r)
    );
    assert!(!r.stdout.contains("now sets"), "{}", text(&r));

    // There was none; a symlink to another file appears.
    let root = std::cell::RefCell::new(PathBuf::new());
    let r = up_changed_while_asked(
        |r| {
            fs::write(other(r), "O=1\n").unwrap();
            *root.borrow_mut() = r.to_path_buf();
        },
        |r| std::os::unix::fs::symlink(other(r), r.join("home/.profile")).unwrap(),
    );
    assert_eq!(r.code, Some(1), "{}", text(&r));
    assert!(
        r.stderr.contains("makiba up: cannot add the lines to "),
        "{}",
        text(&r)
    );
    assert_eq!(fs::read_to_string(other(&root.borrow())).unwrap(), "O=1\n");
}

#[test]
fn a_profile_linked_before_the_question_is_still_written_through_its_link() {
    // Dotfile managers link profiles: a link that was there when the question was asked is
    // followed, and the file it names gets the lines.
    let root = std::cell::RefCell::new(PathBuf::new());
    let r = up_changed_while_asked(
        |r| {
            fs::write(other(r), "O=1\n").unwrap();
            std::os::unix::fs::symlink(other(r), r.join("home/.profile")).unwrap();
            *root.borrow_mut() = r.to_path_buf();
        },
        |_| {},
    );
    assert_eq!(r.code, Some(1), "{}", text(&r));
    assert!(
        r.stdout.contains("now sets XDG_RUNTIME_DIR"),
        "{}",
        text(&r)
    );
    assert_eq!(
        fs::read_to_string(other(&root.borrow())).unwrap(),
        "O=1\nexport XDG_RUNTIME_DIR=\"$HOME/.makiba-run\"\nmkdir -p -m 700 \"$XDG_RUNTIME_DIR\"\n"
    );
}
