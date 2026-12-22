//! The length of a Unix socket path, for the tests that stay on Unix sockets
//! (docs/design/test-transports.md, section 4 and B3; Issue 946). A path over `sun_path` fails to
//! bind or connect with an opaque error; this names the path and its length instead. A worker's
//! launch TMPDIR is about 56 bytes, so such a test keeps its root short: `<tmp>/m/<n>`, the
//! runtime folder itself, with `n` at most 9999 and a session name of at most 24 bytes, which
//! makes the longest stand-in core socket path 56 + 7 + 12 + 24 + 5 = 104 bytes.

use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

/// The bytes a socket path may have on this system, without the closing NUL. Linux: `sun_path` is
/// 108 bytes, so 107 (seen on Linux). macOS: `sun_path` is 104 bytes, so 103; this rests on the
/// system's `<sys/un.h>` documentation and was not measured here (Issue 974). Other systems keep
/// the Linux value; none is claimed for them.
pub const SUN_PATH_MAX: usize = if cfg!(target_os = "macos") { 103 } else { 107 };
/// The longest session name `core_socket` accepts.
pub const SESSION_MAX: usize = 24;
/// The largest `n` of a short root `<tmp>/m/<n>`.
pub const ROOT_MAX: u32 = 9999;

/// Ok when `path` fits `sun_path`; otherwise a message naming the path and its length.
pub fn check(path: &Path) -> Result<(), String> {
    let len = path.as_os_str().as_bytes().len();
    if len > SUN_PATH_MAX {
        return Err(format!(
            "socket path {} is {len} bytes, over the {SUN_PATH_MAX} bytes a Unix socket path may have (sun_path)",
            path.display()
        ));
    }
    Ok(())
}

/// What is wrong with the sockets makiba itself opens (outside the tests): `None` when each path
/// given fits `sun_path`, else a message that names the path, its length and what to do. `door` is
/// the door's socket (`None` when it is off), `base` the base's session socket (`None` for the
/// stand-in base). Used by `makiba up` and `makiba base upgrade`, before anything is started.
pub fn own_sockets_problem(door: Option<&Path>, base: Option<&Path>) -> Option<String> {
    own_sockets_problem_from(door, base, false)
}

/// `own_sockets_problem`, told whether the door's path comes from `MAKIBA_DOOR` (Issue 2531): then
/// the message names it, as `XDG_RUNTIME_DIR` does not change that path.
pub fn own_sockets_problem_from(
    door: Option<&Path>,
    base: Option<&Path>,
    door_from_env: bool,
) -> Option<String> {
    let too_long = |what: &str, path: &Path, from_env: bool| {
        let len = path.as_os_str().as_bytes().len();
        (len > SUN_PATH_MAX).then(|| {
            let todo = if from_env {
                "MAKIBA_DOOR gives this path and overrides XDG_RUNTIME_DIR: set MAKIBA_DOOR to a \
                 shorter path (or unset it) and run makiba again"
            } else {
                "Set XDG_RUNTIME_DIR to a shorter folder only you can read (for example \
                 $HOME/.makiba-run, made with mkdir -p -m 700), open a new login shell and run \
                 makiba again from there"
            };
            format!(
                "the {what} socket {} would be {len} bytes, over the {SUN_PATH_MAX} bytes a Unix \
                 socket path may have on this system (sun_path); nothing was started. {todo}",
                path.display()
            )
        })
    };
    door.and_then(|p| too_long("door", p, door_from_env))
        .or_else(|| base.and_then(|p| too_long("base session", p, false)))
}

/// The short root `<tmp>/m/<n>`; nothing is made. Refuses `n` over 9999.
pub fn short_root(tmp: &Path, n: u32) -> Result<PathBuf, String> {
    if n > ROOT_MAX {
        return Err(format!(
            "short root number {n} is over {ROOT_MAX}: the socket path budget counts at most 4 digits"
        ));
    }
    Ok(tmp.join("m").join(n.to_string()))
}

/// Make the folder `dir`, mode 0700, when it is absent; one that is there must pass
/// `check_own_folder`. A short folder in a place other users can write to is made under it.
pub fn make_own_folder(dir: &Path) -> Result<(), String> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("cannot make {}: {e}", dir.display())),
    }
    check_own_folder(dir)
}

/// Ok when `dir` is a folder of this user (not a symbolic link) that group and others cannot
/// write.
pub fn check_own_folder(dir: &Path) -> Result<(), String> {
    let meta =
        fs::symlink_metadata(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    if !meta.is_dir() || meta.uid() != uid {
        return Err(format!(
            "{} is not a folder of this user; nothing is made under it",
            dir.display()
        ));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(format!(
            "{} is writable by group or others (mode {:o}); nothing is made under it",
            dir.display(),
            meta.mode() & 0o777
        ));
    }
    Ok(())
}

/// Makes and returns a fresh short root under `tmp`:`<tmp>/m` is made 0700 when absent and must
/// be a folder of this user (not a symbolic link) that group and others cannot write; then the first `<n>` that does not exist yet is
/// made, so two processes never share one. The caller removes the root when done.
pub fn make_short_root(tmp: &Path) -> Result<PathBuf, String> {
    let parent = tmp.join("m");
    make_own_folder(&parent)?;
    for n in 0..=ROOT_MAX {
        let root = short_root(tmp, n)?;
        match fs::DirBuilder::new().mode(0o700).create(&root) {
            Ok(()) => return Ok(root),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("cannot make {}: {e}", root.display())),
        }
    }
    Err(format!(
        "every short root {}/0 to {ROOT_MAX} exists already",
        parent.display()
    ))
}

/// The socket path of a stand-in core's session `session` under `root`, the runtime folder itself
/// (`<root>/herdr-core/<session>.sock`, as the base finds it). Refuses a session name that is
/// empty, `.` or `..`, holds a `/`, or is over 24 bytes, and a path over `sun_path`.
pub fn core_socket(root: &Path, session: &str) -> Result<PathBuf, String> {
    if session.is_empty() || session == "." || session == ".." || session.contains('/') {
        return Err(format!("session name {session:?} is not a plain file name"));
    }
    if session.len() > SESSION_MAX {
        return Err(format!(
            "session name {session} is {} bytes, over the {SESSION_MAX} the socket path budget allows",
            session.len()
        ));
    }
    let path = super::herdr::socket_path(Some(root), session);
    check(&path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_parent_writable_by_others_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("m");
        fs::create_dir(&parent).unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o777)).unwrap();
        let err = make_short_root(tmp.path()).expect_err("a 0777 <tmp>/m");
        assert!(err.contains("writable by group or others"), "{err}");
        assert_eq!(fs::read_dir(&parent).unwrap().count(), 0);
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(make_short_root(tmp.path()).unwrap(), parent.join("0"));
    }
}
