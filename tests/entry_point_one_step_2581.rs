//! Issue 2581: `<share>/makiba`, the program every role hook runs, is pointed at another program in
//! one step: a reader never finds it missing, and a step that fails leaves the old link.
//!
//! This binary defines the C library's `symlink`, `rename` and `unlink`, which `std::fs` calls, so
//! that each test meets the code between its steps: a step on the entry point's folder waits until
//! the reader has looked again, or is made to fail. Each does the real work through its `*at` call.

use makiba::agents::link_entry_point;
use std::ffi::{CStr, OsStr, c_char, c_int};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink as std_symlink;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Whether steps are watched now: only while `link_entry_point` runs.
static WATCHED: AtomicBool = AtomicBool::new(false);
/// The steps taken since `watched` began, and the one (from 1) that fails; 0 fails none.
static STEPS: AtomicUsize = AtomicUsize::new(0);
static FAILS: AtomicUsize = AtomicUsize::new(0);
/// Whether a reader looks at the link, and how many looks it has ended.
static READING: AtomicBool = AtomicBool::new(false);
static LOOKS: AtomicUsize = AtomicUsize::new(0);

/// Wait until the reader has ended a look that began after this call. The time is a watchdog.
fn let_the_reader_look() {
    let from = LOOKS.load(SeqCst);
    let start = Instant::now();
    while READING.load(SeqCst) && LOOKS.load(SeqCst) < from + 2 {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "the reader stopped"
        );
        std::thread::yield_now();
    }
}

/// One step on `path`: `act`, or a failure where this is the step that fails.
fn step(path: *const c_char, act: impl FnOnce() -> c_int) -> c_int {
    // SAFETY: the caller of the C function gave a string that ends with NUL.
    let path = unsafe { CStr::from_ptr(path) };
    let path = Path::new(OsStr::from_bytes(path.to_bytes()));
    if !WATCHED.load(SeqCst) || path.parent() != Some(SHARE.as_path()) {
        return act();
    }
    if STEPS.fetch_add(1, SeqCst) + 1 == FAILS.load(SeqCst) {
        // SAFETY: a call that only sets this thread's errno, by a descriptor that is never open.
        return unsafe { libc::close(-1) };
    }
    let done = act();
    if done == 0 {
        let_the_reader_look();
    }
    done
}

#[unsafe(no_mangle)]
extern "C" fn symlink(target: *const c_char, link: *const c_char) -> c_int {
    // SAFETY: the caller's own arguments, passed on.
    step(link, || unsafe {
        libc::symlinkat(target, libc::AT_FDCWD, link)
    })
}

#[unsafe(no_mangle)]
extern "C" fn rename(from: *const c_char, to: *const c_char) -> c_int {
    // SAFETY: the caller's own arguments, passed on.
    step(to, || unsafe {
        libc::renameat(libc::AT_FDCWD, from, libc::AT_FDCWD, to)
    })
}

#[unsafe(no_mangle)]
extern "C" fn unlink(path: *const c_char) -> c_int {
    // SAFETY: the caller's own argument, passed on.
    step(path, || unsafe { libc::unlinkat(libc::AT_FDCWD, path, 0) })
}

/// The share folder of this process, named in its environment once.
static SHARE: LazyLock<PathBuf> = LazyLock::new(|| {
    let share = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("entry-point-2581-{}", std::process::id()));
    // SAFETY: made once, under `ONE`, before any test here starts a thread or reads the variable.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", &share) };
    share
});

/// One test at a time: they share the folder and the watched steps.
static ONE: Mutex<()> = Mutex::new(());

/// A share folder of the test's own, removed at its end.
struct Share {
    other: PathBuf,
    _one: MutexGuard<'static, ()>,
}

impl Share {
    fn new() -> Share {
        let one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = fs::remove_dir_all(&*SHARE);
        fs::create_dir_all(SHARE.join("other")).unwrap();
        let other = SHARE.join("other").join("makiba");
        fs::write(&other, "another program").unwrap();
        Share { other, _one: one }
    }

    fn link(&self) -> PathBuf {
        SHARE.join("makiba")
    }

    /// Point the entry point at the other program, in one step of the test's own.
    fn point_elsewhere(&self) {
        let fresh = SHARE.join("other").join("fresh");
        std_symlink(&self.other, &fresh).unwrap();
        fs::rename(&fresh, self.link()).unwrap();
    }

    /// The names in the share folder.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&*SHARE)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&*SHARE);
    }
}

/// Ends the reader when the test ends, by a failure too.
struct EndsReader<'a>(&'a AtomicBool);

impl Drop for EndsReader<'_> {
    fn drop(&mut self) {
        READING.store(false, SeqCst);
        self.0.store(true, SeqCst);
    }
}

/// `link_entry_point` with its steps watched and the step `fails` (from 1; 0 for none) failing.
/// Its answer, and how many steps it took.
fn watched(fails: usize) -> (io::Result<()>, usize) {
    STEPS.store(0, SeqCst);
    FAILS.store(fails, SeqCst);
    WATCHED.store(true, SeqCst);
    let answer = link_entry_point();
    WATCHED.store(false, SeqCst);
    (answer, STEPS.load(SeqCst))
}

#[test]
fn a_reader_never_finds_the_entry_point_missing_while_it_is_pointed_again_and_again() {
    let share = Share::new();
    let exe = std::env::current_exe().unwrap();
    share.point_elsewhere();
    let stop = AtomicBool::new(false);
    let link = share.link();
    let missing = std::thread::scope(|s| {
        READING.store(true, SeqCst);
        let reader = s.spawn(|| {
            let mut missing = Vec::new();
            while !stop.load(SeqCst) {
                if let Err(e) = fs::File::open(&link) {
                    missing.push(e.to_string());
                }
                LOOKS.fetch_add(1, SeqCst);
            }
            missing
        });
        let ends = EndsReader(&stop);
        for _ in 0..50 {
            share.point_elsewhere();
            let (answer, steps) = watched(0);
            answer.unwrap();
            assert!(steps > 0, "the steps were not seen, so no reader met them");
            assert_eq!(fs::read_link(&link).unwrap(), exe);
        }
        drop(ends);
        reader.join().unwrap()
    });
    assert!(
        missing.is_empty(),
        "{} looks found no entry point, the first: {}",
        missing.len(),
        missing[0]
    );
    assert_eq!(
        share.names(),
        ["makiba", "other"],
        "something was left beside it"
    );
}

#[test]
fn a_step_that_fails_leaves_the_old_link_and_nothing_beside_it() {
    let share = Share::new();
    for fails in [2, 1] {
        share.point_elsewhere();
        let (answer, steps) = watched(fails);
        assert!(steps >= fails, "step {fails} was never taken");
        assert!(answer.is_err(), "step {fails} failed and nothing said so");
        assert_eq!(
            fs::read_link(share.link()).ok().as_ref(),
            Some(&share.other),
            "step {fails} failed and the old link is not there"
        );
        assert_eq!(share.names(), ["makiba", "other"], "step {fails}");
    }
    // The next launch that succeeds points it here.
    watched(0).0.unwrap();
    assert_eq!(
        fs::read_link(share.link()).unwrap(),
        std::env::current_exe().unwrap()
    );
}

#[test]
fn a_file_that_is_not_a_link_is_kept_and_a_missing_link_is_made() {
    let share = Share::new();
    fs::write(share.link(), "the person's own").unwrap();
    let (answer, steps) = watched(0);
    answer.unwrap();
    assert_eq!(steps, 0, "a file that is not a link was touched");
    assert_eq!(
        fs::read_to_string(share.link()).unwrap(),
        "the person's own"
    );

    fs::remove_dir_all(&*SHARE).unwrap();
    watched(0).0.unwrap();
    assert_eq!(
        fs::read_link(share.link()).unwrap(),
        std::env::current_exe().unwrap()
    );
    assert_eq!(share.names(), ["makiba"]);
}
