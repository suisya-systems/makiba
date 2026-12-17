//! Issue 2291: a transfer's write into the kept folder never replaces a different file of the same
//! name, never follows a symbolic link, and a second yes to the same bytes is recovered, not
//! written again. It replaces tests/transfer_noreplace_macos_2202.rs, which read libc names in
//! the source; this one tries the behaviour, and CI runs it on Linux and on macOS.

use makiba::daemon::run_repo::KEEP;
use makiba::daemon::transfer::{FOLDER, Placed, place, place_in};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A worktree with its kept folder and the folder the copies go into.
fn worktree() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join(KEEP).join(FOLDER);
    std::fs::create_dir_all(&folder).unwrap();
    (tmp, folder)
}

fn open(dir: &Path) -> OwnedFd {
    OwnedFd::from(std::fs::File::open(dir).unwrap())
}

#[test]
fn a_different_file_of_the_same_name_is_never_replaced() {
    let (_tmp, folder) = worktree();
    std::fs::write(folder.join("f"), b"theirs").unwrap();
    let dir = open(&folder);
    let why = place_in(&dir, ".part-1", "f", b"ours", |f, b| f.write_all(b)).unwrap_err();
    assert_eq!(why, "f is in the kept folder already");
    assert_eq!(std::fs::read(folder.join("f")).unwrap(), b"theirs");
    assert!(!folder.join(".part-1").exists());
}

#[test]
fn a_symbolic_link_of_the_same_name_is_neither_followed_nor_replaced() {
    let (tmp, folder) = worktree();
    let outside = tmp.path().join("outside");
    std::fs::write(&outside, b"outside").unwrap();
    std::os::unix::fs::symlink(&outside, folder.join("f")).unwrap();
    let dir = open(&folder);
    let why = place_in(&dir, ".part-1", "f", b"ours", |f, b| f.write_all(b)).unwrap_err();
    assert_eq!(why, "f is in the kept folder already");
    assert!(
        std::fs::symlink_metadata(folder.join("f"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read(&outside).unwrap(), b"outside");
    assert!(!folder.join(".part-1").exists());

    // Through `place`, the link is read without being followed, and nothing is written.
    let why = place(tmp.path(), "f", 1, Some(b"ours"), &sha(b"outside")).unwrap_err();
    assert_eq!(
        why,
        "f in the kept folder is a symbolic link, which a transfer never follows"
    );
    assert_eq!(std::fs::read(&outside).unwrap(), b"outside");
}

#[test]
fn a_second_yes_to_the_same_bytes_is_recovered_and_a_different_file_refused() {
    let (tmp, folder) = worktree();
    let s = sha(b"bytes");
    assert_eq!(
        place(tmp.path(), "f", 1, Some(b"bytes"), &s),
        Ok(Placed::Written)
    );
    assert_eq!(std::fs::read(folder.join("f")).unwrap(), b"bytes");
    // The same bytes again, also with the staged copy gone: recorded, nothing written.
    assert_eq!(
        place(tmp.path(), "f", 1, Some(b"bytes"), &s),
        Ok(Placed::Recovered)
    );
    assert_eq!(place(tmp.path(), "f", 1, None, &s), Ok(Placed::Recovered));
    // Other bytes under that name: refused, the file in place kept.
    let why = place(tmp.path(), "f", 2, Some(b"other"), &sha(b"other")).unwrap_err();
    assert_eq!(why, "f is in the kept folder already");
    assert_eq!(std::fs::read(folder.join("f")).unwrap(), b"bytes");
    assert!(!folder.join(".part-2").exists());
}
