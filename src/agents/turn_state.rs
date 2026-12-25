//! What the turn program (`super::turn`) says of itself for the screen (Issue 2803): that its
//! command waits for a place or holds one, and since when. It is the worker's own word: it is shown
//! and decides nothing.
//!
//! The folder [`FOLDER`] of a run's own git folder has [`SLOTS`] slots of two files: the record `N`
//! and `N.claim`. A record counts only while its file is locked, so the kernel takes it back however
//! the program ends.
//!
//! - A writer locks the claim, which keeps other writers out. Each record it writes is a new file,
//!   `N.new`: locked, written whole, then renamed to `N`, and never written again. A writer that is
//!   stopped before the rename shows nothing, nor does it bring back what a killed one left there.
//! - The reader asks for the lock and then reads the same file, so what it reads is what the holder
//!   of that lock wrote, whatever is renamed over it meanwhile.
//! - A record is published only while [`SPARE`] more files can be opened, so that the program still
//!   has those it needs to take its place and to start the command.
//! - Neither waits for a lock or follows a link, and neither says anything: the folder is one the
//!   worker may write, and no build is to be held up for the screen.

use rustix::fs::{self, AtFlags, Mode, OFlags};
use std::fs::{File, TryLockError};
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The run's own git folder, in the settings of a code task's worker.
const RUN_GIT: &str = "MAKIBA_RUN_GIT";
const FOLDER: &str = "makiba-turn";
/// How many commands of one run are shown at once.
const SLOTS: usize = 16;
/// How many files the turn program may open beside its record: more than it does.
const SPARE: usize = 16;
/// The length of every record.
const BYTES: usize = 40;
/// The year 2100, in milliseconds since 1970.
const LATEST: i64 = 4_102_444_800_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Waiting,
    Holding,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Waiting => "waiting",
            Kind::Holding => "holding",
        }
    }
}

/// One record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    pub kind: Kind,
    /// In milliseconds since 1970.
    pub since: i64,
    /// How many places there were when it was written.
    pub places: usize,
}

impl State {
    fn text(&self) -> String {
        let said = format!("{} {} {}", self.kind.name(), self.since, self.places);
        format!("{said:<0$}\n", BYTES - 1)
    }

    /// The record that is written as `text`, to the byte.
    fn parse(text: &[u8]) -> Option<State> {
        let mut words = std::str::from_utf8(text).ok()?.split_whitespace();
        let kind = match words.next()? {
            "waiting" => Kind::Waiting,
            "holding" => Kind::Holding,
            _ => return None,
        };
        let state = State {
            kind,
            since: words.next()?.parse().ok()?,
            places: words.next()?.parse().ok()?,
        };
        let known = (0..=LATEST).contains(&state.since)
            && (1..=super::turn::MOST).contains(&state.places)
            && state.text().as_bytes() == text;
        known.then_some(state)
    }
}

/// Now, in milliseconds since 1970.
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn folder(git: &Path) -> io::Result<OwnedFd> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(fs::open(git.join(FOLDER), flags, Mode::empty())?)
}

/// The file `name` of the folder, only where it is a regular one with no second name.
fn open(folder: &OwnedFd, name: &str, how: OFlags) -> io::Result<File> {
    let how = how | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = File::from(fs::openat(folder, name, how, Mode::from_raw_mode(0o600))?);
    let meta = file.metadata()?;
    match meta.is_file() && meta.nlink() == 1 {
        true => Ok(file),
        false => Err(io::Error::other("not a file of its own")),
    }
}

/// The turn program's own record, which is there until this is dropped or the program ends.
pub struct Shown {
    git: Option<PathBuf>,
    /// Whether it was tried to say that the command waits.
    waited: bool,
    slot: Option<Slot>,
}

/// A published record and the lock that keeps other writers out of it.
struct Slot {
    _record: File,
    _claim: File,
}

impl Slot {
    /// Take the first slot that can be had and publish `state` in it.
    fn take(git: &Path, state: &State) -> io::Result<Option<Slot>> {
        match std::fs::create_dir(git.join(FOLDER)) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        let folder = folder(git)?;
        Ok((0..SLOTS).find_map(|n| Slot::publish(&folder, n, state).ok()))
    }

    fn publish(folder: &OwnedFd, n: usize, state: &State) -> io::Result<Slot> {
        let how = OFlags::RDWR | OFlags::CREATE;
        let claim = open(folder, &format!("{n}.claim"), how)?;
        claim.try_lock()?;
        // Only a record that does not live is replaced: nobody has the lock on it that counts. A
        // reader may ask for its shared one just now. What else is there under its name stays.
        match open(folder, &n.to_string(), OFlags::RDONLY) {
            Ok(old) => old.try_lock_shared()?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        Ok(Slot {
            _record: put(folder, n, state)?,
            _claim: claim,
        })
    }
}

/// Whether this process may write a file as long as a record. To write one over its limit ends a
/// process by SIGXFSZ, so this is asked before.
fn may_write() -> bool {
    // SAFETY: an all-zero `rlimit` is a valid value, and the call writes only to it.
    unsafe {
        let mut most: libc::rlimit = std::mem::zeroed();
        libc::getrlimit(libc::RLIMIT_FSIZE, &mut most) == 0 && most.rlim_cur >= BYTES as _
    }
}

/// Publish `state` as the record `n`, for one that has its claim; the file, which keeps the lock.
fn put(folder: &OwnedFd, n: usize, state: &State) -> io::Result<File> {
    if !may_write() {
        return Err(io::Error::from(io::ErrorKind::FileTooLarge));
    }
    let new = format!("{n}.new");
    match fs::unlinkat(folder, &new, AtFlags::empty()) {
        Ok(()) | Err(rustix::io::Errno::NOENT) => {}
        Err(e) => return Err(e.into()),
    }
    let how = OFlags::RDWR | OFlags::CREATE | OFlags::EXCL;
    let record = open(folder, &new, how)?;
    record.try_lock()?;
    if record.write_at(state.text().as_bytes(), 0)? != BYTES {
        return Err(io::Error::from(io::ErrorKind::WriteZero));
    }
    // Closed at once, which leaves the lock: it goes with the last descriptor of the file.
    let spare: io::Result<Vec<File>> = (0..SPARE).map(|_| record.try_clone()).collect();
    drop(spare?);
    fs::renameat(folder, &new, folder, n.to_string())?;
    Ok(record)
}

impl Shown {
    /// That of a worker's command, by this process's environment. A run with no git folder of its
    /// own shows nothing.
    pub fn here() -> Shown {
        Shown {
            git: std::env::var_os(RUN_GIT)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            waited: false,
            slot: None,
        }
    }

    /// The command waits for one of `places` places since `since`. Only the first call says so, also
    /// where that failed: the calls come at each look for a place, and none is to be held up.
    pub fn waiting(&mut self, since: i64, places: usize) {
        if !std::mem::replace(&mut self.waited, true) {
            self.say(&State {
                kind: Kind::Waiting,
                since,
                places,
            });
        }
    }

    /// The command has one of `places` places from now on.
    pub fn holding(&mut self, places: usize) {
        self.say(&State {
            kind: Kind::Holding,
            since: now(),
            places,
        });
    }

    /// The command neither waits nor holds a place.
    pub fn end(&mut self) {
        self.slot = None;
    }

    /// Publish `state` in a slot taken now, and let the former one go after it. The former one is not
    /// written again: the worker may have cleared the folder since, and another command may have a
    /// slot of the same number there. Where no slot is to be had beside it, it goes first.
    fn say(&mut self, state: &State) {
        let Some(git) = &self.git else {
            return;
        };
        let take = || Slot::take(git, state).ok().flatten();
        let had = self.slot.is_some();
        self.slot = take();
        if had && self.slot.is_none() {
            self.slot = take();
        }
    }
}

/// What the run whose git folder is `git` says of its heavy commands that live: one that holds a
/// place before one that waits, then the oldest.
pub fn read(git: &Path) -> Option<State> {
    let folder = folder(git).ok()?;
    let look = || {
        (0..SLOTS)
            .filter_map(|n| living(&folder, n))
            .min_by_key(|s| (s.kind == Kind::Waiting, s.since))
    };
    // Once more where none lives: a command whose turn came may have gone from a slot not yet looked
    // at to one already looked at.
    look().or_else(look)
}

fn living(folder: &OwnedFd, n: usize) -> Option<State> {
    let record = open(folder, &n.to_string(), OFlags::RDONLY).ok()?;
    // A lock that is given goes when `record` is dropped here.
    if !matches!(record.try_lock_shared(), Err(TryLockError::WouldBlock)) {
        return None;
    }
    let mut text = Vec::new();
    record.take(BYTES as u64 + 1).read_to_end(&mut text).ok()?;
    State::parse(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(git: &Path) -> Shown {
        Shown {
            git: Some(git.to_path_buf()),
            waited: false,
            slot: None,
        }
    }

    /// The record in slot 0 as a reader has it that opened it and saw its lock, and reads it later.
    fn opened(git: &Path) -> File {
        let record = open(&folder(git).unwrap(), "0", OFlags::RDONLY).unwrap();
        let asked = record.try_lock_shared();
        assert!(matches!(asked, Err(TryLockError::WouldBlock)), "{asked:?}");
        record
    }

    fn text(mut record: File) -> String {
        let mut text = String::new();
        record.read_to_string(&mut text).unwrap();
        text
    }

    #[test]
    fn a_reader_between_the_lock_and_the_text_gets_no_word_of_the_slots_next_writer() {
        let git = tempfile::tempdir().unwrap();
        let mut first = shown(git.path());
        first.waiting(1000, 2);
        let record = opened(git.path());
        first.end();
        let mut next = shown(git.path());
        next.holding(3);
        assert!(text(record).starts_with("waiting 1000 2 "));
        assert_eq!(read(git.path()).unwrap().places, 3);
    }

    /// `one` waits, `lose` does away with what it wrote, `other` waits, and the turn of `one` comes.
    fn a_turn_after(lose: impl Fn(&Path)) {
        let git = tempfile::tempdir().unwrap();
        let mut one = shown(git.path());
        one.waiting(1000, 2);
        lose(&git.path().join(FOLDER));
        let mut other = shown(git.path());
        other.waiting(2000, 2);
        one.holding(3);
        assert!(text(opened(git.path())).starts_with("waiting 2000 2 "));
        one.end();
        let said = read(git.path()).unwrap();
        assert_eq!((said.kind, said.since), (Kind::Waiting, 2000));
    }

    #[test]
    fn a_turn_that_comes_after_the_folder_was_replaced_touches_no_other_commands_record() {
        a_turn_after(|folder| std::fs::rename(folder, folder.with_file_name("moved")).unwrap());
    }

    #[test]
    fn a_turn_that_comes_after_the_folder_was_cleared_touches_no_other_commands_record() {
        a_turn_after(|folder| {
            for file in std::fs::read_dir(folder).unwrap() {
                std::fs::remove_file(file.unwrap().path()).unwrap();
            }
        });
    }

    #[test]
    fn a_turn_shows_also_where_waiting_commands_have_every_slot() {
        let git = tempfile::tempdir().unwrap();
        let mut all: Vec<Shown> = (0..SLOTS).map(|_| shown(git.path())).collect();
        for (n, one) in all.iter_mut().enumerate() {
            one.waiting(n as i64, 2);
            assert!(one.slot.is_some(), "{n}");
        }
        all[SLOTS / 2].holding(2);
        assert_eq!(read(git.path()).unwrap().kind, Kind::Holding);
    }

    #[test]
    fn a_reader_between_the_lock_and_the_text_gets_the_wait_whole_when_the_turn_comes() {
        let git = tempfile::tempdir().unwrap();
        let mut one = shown(git.path());
        one.waiting(1000, 2);
        let record = opened(git.path());
        one.holding(3);
        assert!(text(record).starts_with("waiting 1000 2 "));
        assert_eq!(read(git.path()).unwrap().kind, Kind::Holding);
    }
}
