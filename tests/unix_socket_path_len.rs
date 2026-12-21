//! Issue 946 (docs/design/test-transports.md, B3): the length of a Unix-only test's socket path.
//! A path over the platform's sun_path limit (107 bytes on Linux, 103 on macOS; Issue 974) fails
//! with a message naming the path and its length, and so do the sockets makiba itself opens;
//! under a TMPDIR of 56 bytes, the longest stand-in core socket path the helper makes is 104
//! bytes (a case run off macOS, where 104 is over the limit).

use makiba::base::socket_len::{self, ROOT_MAX, SESSION_MAX, SUN_PATH_MAX};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

fn len(p: &Path) -> usize {
    p.as_os_str().as_bytes().len()
}

/// An absolute path of exactly `bytes` bytes; nothing is made there.
fn path_of(bytes: usize) -> PathBuf {
    let p = PathBuf::from(format!("/{}", "a".repeat(bytes - 1)));
    assert_eq!(len(&p), bytes);
    p
}

/// The platform's limit, written out here: 107 on Linux (seen), 103 on macOS (from the system's
/// documentation, not measured here; Issue 974).
const LIMIT: usize = if cfg!(target_os = "macos") { 103 } else { 107 };

#[test]
fn a_path_over_sun_path_fails_naming_it_and_its_length_and_the_limit_is_accepted() {
    assert_eq!(SUN_PATH_MAX, LIMIT);
    let long = path_of(LIMIT + 1);
    let err = socket_len::check(&long).expect_err("one byte over must fail");
    assert!(err.contains(&long.display().to_string()), "{err}");
    assert!(err.contains(&format!("{} bytes", LIMIT + 1)), "{err}");
    assert!(err.contains(&LIMIT.to_string()), "{err}");
    socket_len::check(&path_of(LIMIT)).expect("the limit fits sun_path");
}

#[test]
fn the_sockets_makiba_opens_are_checked_and_the_message_says_what_to_do() {
    let ok_door = path_of(LIMIT);
    let long_door = path_of(LIMIT + 1);
    assert_eq!(socket_len::own_sockets_problem(None, None), None);
    assert_eq!(
        socket_len::own_sockets_problem(Some(&ok_door), Some(&ok_door)),
        None
    );
    let msg = socket_len::own_sockets_problem(Some(&long_door), None).expect("door too long");
    assert!(msg.contains("door"), "{msg}");
    assert!(msg.contains(&long_door.display().to_string()), "{msg}");
    assert!(msg.contains(&format!("{} bytes", LIMIT + 1)), "{msg}");
    assert!(msg.contains(&format!("over the {LIMIT} bytes")), "{msg}");
    assert!(
        msg.contains("XDG_RUNTIME_DIR") && msg.contains(".makiba-run"),
        "{msg}"
    );
    let msg = socket_len::own_sockets_problem(Some(&ok_door), Some(&long_door))
        .expect("base socket too long");
    assert!(msg.contains("base session"), "{msg}");
}

#[cfg(not(target_os = "macos"))]
#[test]
fn the_longest_core_socket_under_a_56_byte_tmpdir_is_104_bytes() {
    assert_eq!(SESSION_MAX, 24);
    assert_eq!(ROOT_MAX, 9999);
    let tmp = path_of(56);
    let root = socket_len::short_root(&tmp, ROOT_MAX).expect("n = 9999 is accepted");
    assert_eq!(root, tmp.join("m").join("9999"));
    let session = "s".repeat(SESSION_MAX);
    let sock = socket_len::core_socket(&root, &session).expect("the longest values fit");
    assert_eq!(
        sock,
        root.join("herdr-core").join(format!("{session}.sock"))
    );
    assert_eq!(len(&sock), 56 + 7 + 12 + 24 + 5);
    assert_eq!(len(&sock), 104);
    assert!(len(&sock) <= SUN_PATH_MAX);
}

#[test]
fn values_past_the_bounds_are_refused_with_a_clear_message() {
    let tmp = path_of(56);
    let err = socket_len::short_root(&tmp, ROOT_MAX + 1).expect_err("n over 9999");
    assert!(err.contains("10000"), "{err}");
    let root = socket_len::short_root(&tmp, 1).unwrap();
    let session = "s".repeat(SESSION_MAX + 1);
    let err = socket_len::core_socket(&root, &session).expect_err("a 25-byte session");
    assert!(err.contains(&session) && err.contains("25"), "{err}");
    for bad in ["", "a/b", "..", "."] {
        let err = socket_len::core_socket(&root, bad).expect_err("not a plain name");
        assert!(err.contains("session"), "{bad:?}: {err}");
    }
    // A TMPDIR long enough that even a short name passes sun_path fails on the length.
    let root = socket_len::short_root(&path_of(90), 1).unwrap();
    let err = socket_len::core_socket(&root, "s").expect_err("over the limit");
    assert!(
        err.contains("bytes") && err.contains(&LIMIT.to_string()),
        "{err}"
    );
}

#[test]
fn make_short_root_claims_a_fresh_private_folder_each_time() {
    let tmp = tempfile::tempdir().unwrap();
    let a = socket_len::make_short_root(tmp.path()).unwrap();
    let b = socket_len::make_short_root(tmp.path()).unwrap();
    assert_ne!(a, b);
    for r in [&a, &b] {
        assert_eq!(r.parent(), Some(tmp.path().join("m").as_path()));
        assert!(r.is_dir());
    }
    let m = std::fs::symlink_metadata(tmp.path().join("m")).unwrap();
    assert!(m.is_dir());
    assert_eq!(m.permissions().mode() & 0o777, 0o700);
    // SAFETY: geteuid has no preconditions.
    assert_eq!(m.uid(), unsafe { libc::geteuid() });
}

#[test]
fn make_short_root_refuses_a_parent_that_is_a_symbolic_link() {
    let tmp = tempfile::tempdir().unwrap();
    let elsewhere = tmp.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, tmp.path().join("m")).unwrap();
    let err = socket_len::make_short_root(tmp.path()).expect_err("a link at <tmp>/m");
    assert!(
        err.contains(&tmp.path().join("m").display().to_string()),
        "{err}"
    );
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
}

#[test]
fn make_short_root_names_are_numbers_up_to_9999_and_it_fails_when_all_are_taken() {
    let tmp = tempfile::tempdir().unwrap();
    let first = socket_len::make_short_root(tmp.path()).unwrap();
    assert_eq!(first, tmp.path().join("m").join("0"));
    for n in 1..ROOT_MAX {
        std::fs::create_dir(tmp.path().join("m").join(n.to_string())).unwrap();
    }
    let last = socket_len::make_short_root(tmp.path()).unwrap();
    assert_eq!(last, tmp.path().join("m").join("9999"));
    let err = socket_len::make_short_root(tmp.path()).expect_err("every root is taken");
    assert!(err.contains("9999"), "{err}");
    assert!(!tmp.path().join("m").join("10000").exists());
}

#[test]
fn lengths_are_counted_in_bytes_not_characters() {
    // 55 characters, 109 bytes.
    let p = PathBuf::from(format!("/{}é", "é".repeat(53)));
    assert_eq!(p.to_str().unwrap().chars().count(), 55);
    assert_eq!(len(&p), 109);
    let err = socket_len::check(&p).expect_err("109 bytes");
    assert!(err.contains("109 bytes"), "{err}");
    // 13 characters, 26 bytes: over the 24-byte session budget.
    let root = socket_len::short_root(Path::new("/t"), 1).unwrap();
    let session = "é".repeat(13);
    let err = socket_len::core_socket(&root, &session).expect_err("26 bytes");
    assert!(err.contains("26"), "{err}");
}
