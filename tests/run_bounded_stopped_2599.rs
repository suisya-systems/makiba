//! Issue 2599: a call whose cancel flag is already set starts no program.
//!
//! The program named here does not exist, so any attempt to start it answers `Missing`: the
//! answer `Cancelled` shows that no start was tried, with no race against a program's run.

use makiba::daemon::gh::{GhError, run_gh, run_git_in};
use std::sync::atomic::AtomicBool;

#[test]
fn a_stopped_call_starts_no_program() {
    let stop = AtomicBool::new(true);
    assert!(matches!(
        run_gh("no-such-program-2599", &["--version"], &stop),
        Err(GhError::Cancelled)
    ));
}

/// The same for the git a folder is read with: its folder is gone, which a start would report.
#[test]
fn a_stopped_git_call_is_cancelled_before_its_folder_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let gone = dir.path().join("gone");
    let stop = AtomicBool::new(true);
    assert!(matches!(
        run_git_in(&gone, &["--version"], &stop),
        Err(GhError::Cancelled)
    ));
}
