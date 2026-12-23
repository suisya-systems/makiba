//! Issue 2759: a `makibad` that a test starts never uses the share folder of the makiba installed
//! on the machine, whatever the test's environment leads to, and a folder the test names itself
//! wins (`tests/common/makibad.rs`).
//!
//! Nothing here writes into the installed folder, also when the helper is wrong: `check_env` only
//! reads and sets variables, and every command gets a variable that holds a NUL byte, so that
//! `spawn` fails after the helper made the command ready and nothing runs. `CLAUDECODE` is set
//! too, on which `up` refuses before it does anything.

mod common;

use common::makibad;
use std::ffi::{CStr, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

const SHARE: &str = "MAKIBA_SHARE_DIR";
const DATA: &str = "XDG_DATA_HOME";

/// The home of this user by the password database, not by `HOME`; `HOME` where it does not answer
/// (macOS, in an agent's command).
fn real_home() -> PathBuf {
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: `passwd` is plain data, filled by the call.
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found = std::ptr::null_mut();
    // SAFETY: the buffer outlives the reading of `pw_dir`, and its length is given.
    let rc = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut pw,
            buf.as_mut_ptr(),
            buf.len(),
            &mut found,
        )
    };
    if rc != 0 || found.is_null() {
        return std::env::var_os("HOME").expect("HOME").into();
    }
    // SAFETY: a found entry has its home folder, a string in `buf`.
    let dir = unsafe { CStr::from_ptr(pw.pw_dir) };
    OsStr::from_bytes(dir.to_bytes()).into()
}

fn set(name: &str, value: impl AsRef<OsStr>) {
    // SAFETY: this file has one test, and no daemon runs in it.
    unsafe { std::env::set_var(name, value) };
}

fn unset(name: &str) {
    // SAFETY: as in `set`.
    unsafe { std::env::remove_var(name) };
}

/// The share folder a child of `c` would resolve to, as `share_dir` does, once the helper made `c`
/// ready. `cleared` says whether the test cleared the command's environment. Nothing runs.
fn given(c: &mut makibad::Makibad, cleared: bool) -> PathBuf {
    c.env("CLAUDECODE", "1").env("NOTHING_RUNS", "\0");
    assert!(c.spawn().is_err(), "nothing may run");
    let mut share = PathBuf::new();
    c.with(|c| {
        let var = |name: &str| {
            let own = c.get_envs().find(|(k, _)| *k == name);
            match own {
                Some((_, v)) => v.map(OsStr::to_os_string),
                None if cleared => None,
                None => std::env::var_os(name),
            }
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
        };
        share = var(SHARE).unwrap_or_else(|| {
            var(DATA)
                .or_else(|| var("HOME").map(|h| h.join(".local/share")))
                .unwrap_or_else(|| ".".into())
                .join("makiba")
        });
        // A relative one is read from the command's current folder.
        if let Some(dir) = c.get_current_dir() {
            share = dir.join(&share);
        }
    });
    share
}

#[test]
fn a_started_makibad_never_uses_the_installed_share_folder() {
    let home = real_home();
    let installed = home.join(".local/share/makiba");
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let mine = root.join("home");
    let under_mine = mine.join(".local/share/makiba");
    let share = makiba::cli::share_dir;

    // In the process: the variable a worker's terminal passes on.
    set(SHARE, &installed);
    unset(DATA);
    makibad::check_env();
    assert_ne!(share(), installed, "an inherited MAKIBA_SHARE_DIR");
    // In the process: nothing set but the person's home.
    unset(SHARE);
    set("HOME", &home);
    makibad::check_env();
    assert_ne!(share(), installed, "the person's HOME");

    // The test's own choice, made after the first start.
    set("HOME", &mine);
    makibad::check_env();
    assert_eq!(share(), under_mine, "a HOME set after a start");
    set(SHARE, &installed);
    makibad::check_env();
    assert_eq!(share(), under_mine, "a HOME beside an inherited variable");
    set(DATA, home.join(".local/share"));
    makibad::check_env();
    assert_eq!(share(), under_mine, "a HOME beside an inherited data home");
    set(DATA, root.join("data"));
    makibad::check_env();
    assert_eq!(share(), root.join("data/makiba"), "XDG_DATA_HOME");
    set(SHARE, root.join("share"));
    makibad::check_env();
    assert_eq!(share(), root.join("share"), "MAKIBA_SHARE_DIR");

    // The binary. The process names a folder of the test's own throughout.
    unset(DATA);
    set("HOME", &home);
    let mut c = makibad::up(&root);
    c.env(SHARE, &installed);
    assert_ne!(given(&mut c, false), installed, "named on it");

    let mut c = makibad::up(&root);
    c.env_remove(SHARE);
    assert_ne!(given(&mut c, false), installed, "the HOME alone");
    // The same command again, with a HOME of the test's own.
    c.env("HOME", &mine);
    assert_eq!(given(&mut c, false), under_mine, "a second start");

    let mut c = makibad::up(&root);
    c.env(SHARE, &installed).env("HOME", &mine);
    assert_eq!(given(&mut c, false), under_mine, "a HOME on it");

    // A folder the command names wins over its HOME, also the one the process holds.
    let mut c = makibad::up(&root);
    c.env(SHARE, share()).env("HOME", &mine);
    assert_eq!(
        given(&mut c, false),
        root.join("share"),
        "named beside HOME"
    );

    // A relative name that leads to the installed folder from the command's current folder.
    let mut c = makibad::up(&root);
    c.env(SHARE, ".local/share/makiba").current_dir(&home);
    assert_ne!(given(&mut c, false), installed, "a relative name");

    // A HOME that is a link to the person's, also where the folder is not there yet.
    let alias = root.join("alias");
    std::os::unix::fs::symlink(&home, &alias).unwrap();
    let mut c = makibad::up(&root);
    c.env_remove(SHARE).env("HOME", &alias);
    assert_ne!(
        given(&mut c, false),
        alias.join(".local/share/makiba"),
        "a linked HOME"
    );

    // Cleared, the command does not have the process's MAKIBA_SHARE_DIR.
    let knowledge = makibad::knowledge(&root);
    let mut c = makibad::up(&root);
    c.env_clear()
        .env(makibad::KNOWLEDGE_ENV, &knowledge)
        .env("HOME", &home);
    assert_ne!(given(&mut c, true), installed, "env_clear");

    let mut c = makibad::up(&root);
    c.with(|c| {
        c.env_clear()
            .env(makibad::KNOWLEDGE_ENV, &knowledge)
            .env("HOME", &home);
    });
    assert_ne!(given(&mut c, true), installed, "cleared in with");
}
