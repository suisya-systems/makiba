//! What the turn program (`super::turn`) says of itself for the screen (Issue 2803): that its
//! command waits for a place or holds one, and since when. It is the worker's own word: it is shown
//! and decides nothing.
//!
//! The folder [`FOLDER`] of a run's own git folder has [`SLOTS`] slots of two files: the record `N`
//! and `N.claim`. A record counts only while its file is locked, so the kernel takes it back however
//! the program ends.
//!
//! - A writer locks the claim, which keeps other writers out, writes the whole record while its file
//!   is not locked, and publishes it by the lock. One that is stopped before that shows nothing, nor
//!   does it bring back what a killed one left there.
//! - The reader asks for the lock first and reads after it.
//! - Neither waits for a lock or follows a link, and neither says anything: the folder is one the
//!   worker may write, and no build is to be held up for the screen.

use rustix::fs::{self, Mode, OFlags};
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
    slot: Option<Slot>,
}

/// A published record and the lock that keeps other writers out of it.
struct Slot {
    record: File,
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
        let record = open(folder, &n.to_string(), how)?;
        // Nobody else is to have it locked while it is written. A shared lock tells: with it the
        // record still counts as stale.
        record.try_lock_shared()?;
        record.unlock()?;
        let slot = Slot {
            record,
            _claim: claim,
        };
        slot.write(state)?;
        slot.record.set_len(BYTES as u64)?;
        slot.record.try_lock()?;
        Ok(slot)
    }

    fn write(&self, state: &State) -> io::Result<()> {
        match self.record.write_at(state.text().as_bytes(), 0)? {
            BYTES => Ok(()),
            _ => Err(io::Error::from(io::ErrorKind::WriteZero)),
        }
    }
}

impl Shown {
    /// That of a worker's command, by this process's environment. A run with no git folder of its
    /// own shows nothing.
    pub fn here() -> Shown {
        Shown {
            git: std::env::var_os(RUN_GIT)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            slot: None,
        }
    }

    /// The command waits for one of `places` places since `since`; said once.
    pub fn waiting(&mut self, since: i64, places: usize) {
        if self.slot.is_none() {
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

    fn say(&mut self, state: &State) {
        let Some(git) = &self.git else {
            return;
        };
        match &self.slot {
            Some(slot) if slot.write(state).is_ok() => {}
            Some(_) => self.slot = None,
            None => self.slot = Slot::take(git, state).ok().flatten(),
        }
    }
}

/// What the run whose git folder is `git` says of its heavy commands that live: one that holds a
/// place before one that waits, then the oldest.
pub fn read(git: &Path) -> Option<State> {
    let folder = folder(git).ok()?;
    (0..SLOTS)
        .filter_map(|n| living(&folder, n))
        .min_by_key(|s| (s.kind == Kind::Waiting, s.since))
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
