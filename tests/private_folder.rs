//! Issue 669: a folder a test makes for its scripts has its modes whatever the umask.
//!
//! The person's call refuses a command under a folder writable by group or others, and checks
//! every folder above it (src/daemon/call.rs, `disk_rule`). tempfile makes a folder 0o777 minus the
//! umask, and cargo makes `target/` and `target/tmp` the same way, so under a umask of 002 every
//! one of them was 775 and tests/person_call.rs failed. `common::exe::private_folder` makes the
//! folder 0o700 and clears group and other write on the target's temporary folder and the target
//! folder (when the user owns them); this test checks it under several umasks.
//!
//! The umask is the process's, so all of it is one test.

mod common;

use common::exe;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

/// The permission bits of `p`.
fn mode(p: &Path) -> u32 {
    fs::metadata(p).unwrap().permissions().mode() & 0o7777
}

/// Set the process's umask; its previous value.
fn umask(mask: u32) -> u32 {
    // SAFETY: umask has no preconditions; it only changes this process's file mode mask.
    unsafe { libc::umask(mask as libc::mode_t) as u32 }
}

#[test]
fn a_private_folder_has_its_modes_under_any_umask() {
    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let first = umask(0o022);

    for mask in [0o022, 0o002, 0o000] {
        umask(mask);
        let d = exe::private_folder("private-folder-");
        assert_eq!(mode(d.path()), 0o700, "umask {mask:o}");
        assert!(
            fs::canonicalize(d.path())
                .unwrap()
                .starts_with(fs::canonicalize(tmp).unwrap()),
            "{} is not under {}",
            d.path().display(),
            tmp.display()
        );
        for p in [tmp, tmp.parent().unwrap()] {
            assert_eq!(
                mode(p) & 0o022,
                0,
                "umask {mask:o}: {} is mode {:o}",
                p.display(),
                mode(p)
            );
        }
        let s = d.path().join("s");
        exe::write(&s, "#!/bin/sh\nexit 0\n");
        assert_eq!(mode(&s), 0o755, "umask {mask:o}");
        let st = Command::new(&s).status().unwrap();
        assert!(st.success(), "umask {mask:o}: {st}");
    }

    // A stand-in root, so the real target is never loosened while other tests run.
    umask(0o022);
    let root = exe::private_folder("private-folder-root-");

    // A mask that removes the owner's bits too: the folder is still 0o700.
    let m = root.path().join("m");
    fs::create_dir_all(m.join("tmp")).unwrap();
    umask(0o777);
    let made = exe::private_folder_in(&m.join("tmp"), "m-");
    umask(0o022);
    assert_eq!(mode(made.path()), 0o700, "umask 777");

    // Group and other write on the temporary folder and the folder above it is cleared.
    let r = root.path().join("r");
    fs::create_dir_all(r.join("tmp")).unwrap();
    // not an executable: a directory's mode
    fs::set_permissions(&r, fs::Permissions::from_mode(0o775)).unwrap();
    // not an executable: a directory's mode
    fs::set_permissions(r.join("tmp"), fs::Permissions::from_mode(0o777)).unwrap();
    umask(0o002);
    let e = exe::private_folder_in(&r.join("tmp"), "x-");
    umask(0o022);
    assert_eq!(mode(&r), 0o755);
    assert_eq!(mode(&r.join("tmp")), 0o755);
    assert_eq!(mode(e.path()), 0o700);

    // Only those bits: a folder already closed to group and others is left as it is.
    let r2 = root.path().join("r2");
    fs::create_dir_all(r2.join("tmp")).unwrap();
    // not an executable: a directory's mode
    fs::set_permissions(&r2, fs::Permissions::from_mode(0o750)).unwrap();
    // not an executable: a directory's mode
    fs::set_permissions(r2.join("tmp"), fs::Permissions::from_mode(0o700)).unwrap();
    let e2 = exe::private_folder_in(&r2.join("tmp"), "y-");
    assert_eq!(mode(&r2), 0o750);
    assert_eq!(mode(&r2.join("tmp")), 0o700);
    assert_eq!(mode(e2.path()), 0o700);

    umask(first);
}
