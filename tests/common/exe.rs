//! Making an executable in a test (Issues 374, 379). Every test that makes a file and then runs it
//! does it through this module; `tools/check_test_executables.py` (run by the tests job through
//! `tests/test_check_test_executables.py`) refuses any other place under `tests/` that sets an
//! executable mode, copies a file with `fs::copy` or runs `chmod`.
//!
//! Why: a descriptor this process opens for writing is inherited by every child that another test
//! thread forks, until that child execs. Exec of a file some process holds open for writing fails
//! with ETXTBSY ("Text file busy"). A rename does not help: the inherited descriptor still points
//! at the renamed inode. So this process never opens the executable for writing. The bytes go to a
//! staging file outside the target folder (which is never run), a `cp` child writes the
//! executable from it, and once `cp` has exited no process holds a write descriptor to it. The
//! mode and the rename go by path and open nothing. A stress program measured 1445 failures in
//! 20000 rounds with an in-process write and rename, and 0 in 20000 with `cp` (Issue 374).
//!
//! The folder an executable goes in (Issue 669): `private_folder` makes it 0o700 under the
//! target's temporary folder whatever the umask, and clears group and other write on that folder
//! and the target folder above it when the user owns them. tempfile and cargo make folders 0o777
//! minus the umask, so under a umask of 002 they were 775, and the person's call refuses a command
//! under any folder writable by group or others (src/daemon/call.rs, `disk_rule`).

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

/// A new folder named `prefix…` under the target's temporary folder, mode 0o700, with group and
/// other write cleared on the temporary folder and the target folder (see `private_folder_in`).
pub fn private_folder(prefix: &str) -> tempfile::TempDir {
    private_folder_in(Path::new(env!("CARGO_TARGET_TMPDIR")), prefix)
}

/// A new folder named `prefix…` in `tmp`, mode 0o700 whatever the umask. Before it is made, `tmp`
/// and the folder above it lose group and other write when the user owns them; a folder of
/// another owner is left as it is.
pub fn private_folder_in(tmp: &Path, prefix: &str) -> tempfile::TempDir {
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    for p in [Some(tmp), tmp.parent()].into_iter().flatten() {
        let m = fs::metadata(p).unwrap();
        let mode = m.permissions().mode() & 0o7777;
        if m.uid() == uid && mode & 0o022 != 0 {
            fs::set_permissions(p, fs::Permissions::from_mode(mode & !0o022)).unwrap();
        }
    }
    let d = tempfile::Builder::new()
        .prefix(prefix)
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(tmp)
        .unwrap();
    fs::set_permissions(d.path(), fs::Permissions::from_mode(0o700)).unwrap();
    d
}

/// Put `bytes` at `path` as an executable file (mode 0o755), replacing what is there.
pub fn write(path: &Path, bytes: impl AsRef<[u8]>) {
    let staging = tempfile::tempdir().unwrap();
    let staged = staging.path().join("bytes");
    fs::write(&staged, bytes).unwrap();
    copy(&staged, path);
}

/// Put a copy of the file `from` at `to` as an executable file (mode 0o755), replacing what is
/// there.
pub fn copy(from: &Path, to: &Path) {
    let name = to
        .file_name()
        .unwrap_or_else(|| panic!("{} names no file", to.display()))
        .to_string_lossy();
    let side = to.with_file_name(format!(
        ".{name}.exe-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let cp = Command::new("cp")
        .arg("--")
        .arg(from)
        .arg(&side)
        .stdin(Stdio::null())
        .status()
        .unwrap();
    assert!(
        cp.success(),
        "cp {} {}: {cp}",
        from.display(),
        side.display()
    );
    fs::set_permissions(&side, fs::Permissions::from_mode(0o755)).unwrap();
    fs::rename(&side, to).unwrap();
}
