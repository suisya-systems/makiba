//! The full-suite grant (Issue 667, lines S-1 and S-2 of docs/design/lines.md): one run at a time
//! may run the project's full suite. A worker asks through the door's verb `suite`; makibad grants
//! it when no run holds it, and otherwise names the holder.
//!
//! A run holds the grant
//!
//! - (a) from the ledger: its newest `suite_granted`, until its worker's next `done` or `blocked`
//!   report, a `suite_released`, or the run turning `completed`, `abandoned` or `failed` (a
//!   failed run's worker is gone);
//! - (b) while a suite's process lives in its worktree, read through `base::process` (a `cargo` or
//!   `cargo-nextest` process, or by its command line `go test`, an npm, pnpm or yarn test script,
//!   Vitest, Jest, pytest or tox: `cmdline_is_suite`, Issue 2276), whatever the run's status (a closed run's terminal is torn down after its status changes): a
//!   suite started under a grant holds it until the suite ends.
//!
//! What `base::process` reads comes from `/proc` on Linux and, on macOS, from `proc_listallpids`,
//! `proc_name`, `KERN_PROCARGS2` and `PROC_PIDVNODEPATHINFO` (Issue 2540). The macOS side rests on
//! the documentation and the source of those calls, not on a run on a Mac. That the system shows
//! another process of the same user its working folder and arguments is what it is read to do; a
//! process it shows none of is no suite there, as a process whose `/proc` entry cannot be read is
//! none on Linux. Where the system lists no process at all (neither system), no suite is seen.
//!
//! The grant of (a) is what the door and makibad's pass write as a marker
//! (`prepare::suite_markers`), which the worker's hook `full-suite` reads.
//!
//! A run refused while another holds the grant waits in a first-come queue (Issue 749, line S-20,
//! `queued`); when no run holds it, the door and makibad's pass hand it to the first queued run
//! (`door::suite_hand_off`).
//!
//! The processes and folders of (b) are read before the write transaction that decides
//! (`Folders`, `Look`, Issue 2795), and the transaction decides only from a fresh look. No grant is
//! made from a look that found the marker of a grant that is over, or could not list the markers
//! (`InTheWay`, Issue 2797): the hook would let that marker's run start a suite too.

use rusqlite::{Connection, OptionalExtension};
use rustix::fs::{self, AtFlags, Mode, OFlags};
use rustix::io::Errno;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The marker folder under `<state>/git-hooks`: one file per task holding the grant (a).
pub const SUITE_GRANT: &str = "suite-grant";

/// The marker folder of the organization whose state folder is `state`:
/// `<state>/git-hooks/suite-grant`, where `prepare::hooks_dir` puts the hooks path.
pub fn marker_dir(state: &Path) -> PathBuf {
    state.join("git-hooks").join(SUITE_GRANT)
}

/// Writes the marker of `task`'s grant `event` in `dir` at once, so that the worker's hook does
/// not wait for makibad's next pass; the pass makes the folder agree with the ledger again. What
/// is there and is not a regular file is left as it is, an error (`Markers::write`).
pub fn write_marker(dir: &Path, task: &str, event: i64) -> io::Result<()> {
    Markers::make(dir)?.write(task, event)
}

/// Whether the marker of `task` in `dir` names the grant `event`.
pub(crate) fn marker_names(dir: &Path, task: &str, event: i64) -> bool {
    matches!(Markers::open(dir), Ok(Some(m)) if m.names(task, event))
}

/// The marker folder, held open (Issue 2797). Every marker is listed, read, written and removed
/// relative to the open folder, never by its path again, so a folder swapped for a link meanwhile
/// leads nothing elsewhere.
pub(crate) struct Markers(OwnedFd);

impl Markers {
    /// The folder `dir` (`marker_dir`), none where it does not exist. A link or a file in its
    /// place, or in that of the `git-hooks` folder it lies in, is an error: what a link leads to
    /// holds no markers. The state folder above them is the person's to place, by a link too.
    pub(crate) fn open(dir: &Path) -> io::Result<Option<Markers>> {
        match Markers::walk(dir, false) {
            Ok(markers) => Ok(Some(markers)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// As `open`, and what is not there is made.
    fn make(dir: &Path) -> io::Result<Markers> {
        if let Some(state) = dir.parent().and_then(Path::parent) {
            std::fs::create_dir_all(state)?;
        }
        Markers::walk(dir, true)
    }

    fn walk(dir: &Path, make: bool) -> io::Result<Markers> {
        let (Some(hooks), Some(state)) = (dir.parent(), dir.parent().and_then(Path::parent)) else {
            return Err(io::Error::other("no marker folder of a state folder"));
        };
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let mut at = fs::open(state, flags, Mode::empty())?;
        for folder in [hooks, dir] {
            let name = folder.file_name().unwrap_or_default();
            if make {
                match fs::mkdirat(&at, name, Mode::from_raw_mode(0o777)) {
                    Err(e) if e != Errno::EXIST => return Err(e.into()),
                    _ => {}
                }
            }
            at = fs::openat(&at, name, flags | OFlags::NOFOLLOW, Mode::empty()).map_err(|e| {
                match e {
                    // Which of the two a link gives differs between systems.
                    Errno::LOOP | Errno::NOTDIR => io::Error::other(format!(
                        "{} is a link or a file, not a folder",
                        folder.display()
                    )),
                    e => e.into(),
                }
            })?;
        }
        Ok(Markers(at))
    }

    /// The names of all that is in the folder.
    pub(crate) fn list(&self) -> io::Result<Vec<io::Result<OsString>>> {
        let names = fs::Dir::read_from(&self.0)?.map(|entry| {
            let entry = entry?;
            Ok(OsStr::from_bytes(entry.file_name().to_bytes()).to_owned())
        });
        Ok(names
            .filter(|n| !matches!(n, Ok(n) if n == "." || n == ".."))
            .collect())
    }

    /// Whether the marker of `task` names the grant `event`.
    pub(crate) fn names(&self, task: &str, event: i64) -> bool {
        let read = || -> io::Result<bool> {
            let mut text = String::new();
            self.marker(task, OFlags::RDONLY)?
                .take(64)
                .read_to_string(&mut text)?;
            Ok(text == format!("{event}\n"))
        };
        read().unwrap_or(false)
    }

    /// Writes the marker of `task`'s grant `event`. A file with a second name is not written to,
    /// for it may be no marker under the other: only the name here is taken away, and the marker
    /// is a new file.
    pub(crate) fn write(&self, task: &str, event: i64) -> io::Result<()> {
        let mut file = self.marker(task, OFlags::WRONLY | OFlags::CREATE)?;
        if file.metadata()?.nlink() > 1 {
            self.remove(OsStr::new(task))?;
            file = self.marker(task, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL)?;
        }
        file.set_len(0)?;
        file.write_all(format!("{event}\n").as_bytes())
    }

    /// Removes what is there under `name`, if anything is.
    pub(crate) fn remove(&self, name: &OsStr) -> io::Result<()> {
        match fs::unlinkat(&self.0, name, AtFlags::empty()) {
            Err(e) if e != Errno::NOENT => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Opens a marker only where it is a regular file, and without waiting: a pipe there would
    /// block makibad's loop or its door, and a link would lead to a file that is no marker.
    fn marker(&self, task: &str, how: OFlags) -> io::Result<std::fs::File> {
        let how = how | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let file = std::fs::File::from(fs::openat(&self.0, task, how, Mode::from_raw_mode(0o666))?);
        match file.metadata()?.is_file() {
            true => Ok(file),
            false => Err(io::Error::other("what is there is no regular file")),
        }
    }
}

/// The state folder of the database of `conn`; none for a database in memory.
fn state_of(conn: &Connection) -> rusqlite::Result<Option<PathBuf>> {
    let file: String = conn.query_row(
        "SELECT file FROM pragma_database_list WHERE name = 'main'",
        [],
        |r| r.get(0),
    )?;
    Ok(Path::new(&file).parent().map(Path::to_path_buf))
}

/// Removes the marker of `task` from `dir` at once, if it is there.
pub fn remove_marker(dir: &Path, task: &str) -> io::Result<()> {
    match Markers::open(dir)? {
        Some(markers) => markers.remove(OsStr::new(task)),
        None => Ok(()),
    }
}

/// Removes the marker of `task` in the state folder of `w`'s database, after a write that ended
/// its grant was committed (Issue 1104). A failure is logged, not returned: the ledger holds the
/// grant, and makibad's next pass (`prepare::suite_markers`) repairs the folder.
pub(crate) fn remove_marker_of(w: &crate::db::StateWriter, task: &str) {
    let done = match state_of(w.conn()) {
        Ok(Some(state)) => remove_marker(&marker_dir(&state), task),
        Ok(None) => return,
        Err(e) => Err(std::io::Error::other(e)),
    };
    if let Err(e) = done {
        eprintln!("makibad: the full-suite marker of {task}: {e}");
    }
}

/// The markers made to agree with the committed ledger after a write that may have changed a
/// grant was committed (Issue 1244): the door's `suite`, `report` and `close` of `task`, and
/// makibad's hand-off to `task`. The marker of every run that holds the grant is written, and
/// `task`'s is removed when it holds none; a rolled-back verb reaches none of this, so its
/// markers stay as the ledger has them. The ledger is read under the write lock (an IMMEDIATE
/// transaction, read only, then rolled back), so that a write of makibad's loop comes wholly
/// before or after (Issue 727). A failure is logged, not returned: the ledger holds the grant,
/// and makibad's next pass (`prepare::suite_markers`) repairs the folder.
pub(crate) fn markers_agree(w: &crate::db::StateWriter, task: &str) {
    if let Err(e) = w.begin_as(&format!("suite markers after {task}")) {
        eprintln!("makibad: the full-suite markers after {task}: the write lock: {e}");
        return;
    }
    let r = markers_agree_locked(w.conn(), task);
    let _ = w.rollback();
    if let Err(e) = r {
        eprintln!("makibad: the full-suite markers after {task}: {e}");
    }
}

fn markers_agree_locked(conn: &Connection, task: &str) -> Result<(), String> {
    let Some(state) = state_of(conn).map_err(|e| e.to_string())? else {
        return Ok(());
    };
    let dir = marker_dir(&state);
    let holders = granted(conn).map_err(|e| format!("the grants: {e}"))?;
    // The ended grant's marker goes first, and every marker is tried: a write that fails (a full
    // disk) leaves no ended grant allowed, nor another holder's marker unwritten.
    let mut failed = Vec::new();
    if !holders.iter().any(|h| h.task == task)
        && let Err(e) = remove_marker(&dir, task)
    {
        failed.push(format!("{task}: {e}"));
    }
    for h in &holders {
        if !marker_names(&dir, &h.task, h.event)
            && let Err(e) = write_marker(&dir, &h.task, h.event)
        {
            failed.push(format!("{}: {e}", h.task));
        }
    }
    match failed.is_empty() {
        true => Ok(()),
        false => Err(failed.join("; ")),
    }
}

/// The programs whose process in a worktree is a suite that runs there, by its command name
/// (`/proc/<pid>/comm`). A process of another language is read from its command line
/// (`cmdline_is_suite`).
pub const SUITE_PROGRAMS: &[&str] = &["cargo", "cargo-nextest"];

/// The programs that run the program word after them, read past to find the program of a command
/// line: shells, `env`, and the interpreters of Node and Python.
const INTERPRETERS: &[&str] = &[
    "sh", "bash", "dash", "zsh", "env", "node", "nodejs", "bun", "python", "python3", "pypy3",
];

/// The options of those interpreters that take the word after them as their value.
const INTERPRETER_VALUE: &[&str] = &["-X", "-W", "-r", "--require", "--import"];

/// The options of npm, pnpm and yarn before their command that take a value.
pub const PACKAGE_MANAGER_VALUE: &[&str] = &[
    "--prefix",
    "-w",
    "--workspace",
    "-C",
    "--dir",
    "--filter",
    "-F",
    "--cwd",
];

/// The name a command word runs as: its last path part, with a `.js`, `.mjs` or `.cjs` ending
/// dropped (a Node entry point such as `vitest.mjs` or `jest.js`), and npm's own entry points
/// `npm-cli` and `npx-cli` read as `npm` and `npx`.
pub fn program_name(word: &str) -> &str {
    let base = word.rsplit('/').next().unwrap_or(word);
    let base = [".mjs", ".cjs", ".js"]
        .iter()
        .find_map(|e| base.strip_suffix(e).filter(|b| !b.is_empty()))
        .unwrap_or(base);
    match base {
        "npm-cli" => "npm",
        "npx-cli" => "npx",
        other => other,
    }
}

/// Whether `name` (a `program_name`) is an interpreter or `env`, read past to the program.
fn interpreter(name: &str) -> bool {
    INTERPRETERS.contains(&name)
        || name
            .strip_prefix("python")
            .is_some_and(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit() || c == '.'))
}

/// Whether the words of a command line run a suite: past its interpreters, their options and
/// `NAME=value` words, the program is `cargo`, `cargo-nextest`, `vitest`, `jest`, `pytest`,
/// `py.test` or `tox`; or `go` whose command is `test`; or `npm`, `pnpm` or `yarn` whose command
/// is `test` (`t`, `tst`) or `run test`. The command is parsed, not searched for, so that
/// `npm install test` is no suite.
pub fn argv_is_suite(words: &[&str]) -> bool {
    let mut i = 0;
    while let Some(w) = words.get(i) {
        if w.starts_with('-') {
            if *w == "-m" {
                i += 1;
                break;
            }
            i += if INTERPRETER_VALUE.contains(w) { 2 } else { 1 };
            continue;
        }
        let assignment = w
            .split_once('=')
            .is_some_and(|(n, _)| !n.is_empty() && !n.contains('/'));
        if assignment || interpreter(program_name(w)) {
            i += 1;
            continue;
        }
        break;
    }
    let Some(program) = words.get(i) else {
        return false;
    };
    let rest = &words[i + 1..];
    match program_name(program) {
        "cargo" | "cargo-nextest" | "vitest" | "jest" | "pytest" | "py.test" | "tox" => true,
        "go" => command(rest, &["-C"]).is_some_and(|j| rest[j] == "test"),
        "npm" | "pnpm" | "yarn" => {
            command(rest, PACKAGE_MANAGER_VALUE).is_some_and(|j| match rest[j] {
                "test" | "t" | "tst" => true,
                "run" | "run-script" | "rum" | "urn" => rest.get(j + 1) == Some(&"test"),
                _ => false,
            })
        }
        _ => false,
    }
}

/// The place in `words` of the first word that is not an option, past the options in `takes`
/// and their values.
fn command(words: &[&str], takes: &[&str]) -> Option<usize> {
    let mut i = 0;
    while let Some(w) = words.get(i) {
        if !w.starts_with('-') {
            return Some(i);
        }
        i += if takes.contains(w) { 2 } else { 1 };
    }
    None
}

/// Whether a process whose `/proc/<pid>/cmdline` is `cmdline` runs a suite (`argv_is_suite`).
/// The words are split at NUL only, so that a path with blanks stays one word; trailing empty
/// words are dropped. A process that set its title (Node: `node (vitest 1)`, `npm test`) has it
/// written over its arguments as one word: such a single word with a blank is also read split at
/// blanks, its parentheses trimmed. An empty command line (a zombie's) is no suite.
pub fn cmdline_is_suite(cmdline: &[u8]) -> bool {
    let text = String::from_utf8_lossy(cmdline);
    let mut words: Vec<&str> = text.split('\0').collect();
    while words.last().is_some_and(|w| w.is_empty()) {
        words.pop();
    }
    if words.is_empty() {
        return false;
    }
    if argv_is_suite(&words) {
        return true;
    }
    match words.as_slice() {
        [title] if title.contains(' ') => {
            let split: Vec<&str> = title
                .split_whitespace()
                .map(|w| w.trim_matches(['(', ')']))
                .filter(|w| !w.is_empty())
                .collect();
            argv_is_suite(&split)
        }
        _ => false,
    }
}

/// A run that holds the grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    pub task: String,
    /// The id of its newest `suite_granted`, or 0 when it has none.
    pub event: i64,
    /// When that grant was made, or empty.
    pub since: String,
    /// True: held from the ledger (a); false: held by a suite that runs in its worktree (b).
    pub granted: bool,
}

/// The holders from the ledger (a), newest grant first.
pub fn granted(conn: &Connection) -> rusqlite::Result<Vec<Holder>> {
    let mut q = conn.prepare(
        "SELECT r.task_id, e.id, e.occurred_at
           FROM runs r
           JOIN events e ON e.id = (SELECT max(g.id) FROM events g
                                     WHERE g.run_id = r.id AND g.kind = 'suite_granted')
          WHERE r.status NOT IN ('completed', 'abandoned', 'failed')
            AND NOT EXISTS (
                SELECT 1 FROM events x
                 WHERE x.run_id = r.id AND x.id > e.id
                   AND (x.kind = 'suite_released'
                        OR (x.kind = 'worker_reported'
                            AND json_extract(x.payload_json, '$.state') IN ('done', 'blocked'))))
          ORDER BY e.id DESC",
    )?;
    q.query_map([], |r| {
        Ok(Holder {
            task: r.get(0)?,
            event: r.get(1)?,
            since: r.get(2)?,
            granted: true,
        })
    })?
    .collect()
}

/// How old a look may be when a grant is decided from it.
const LOOK_AGE: Duration = Duration::from_secs(30);

/// What the ledger says before a look for running suites (Issue 2795): `read`, then `look`, which
/// asks the system about processes and folders and takes no connection, so that neither happens
/// under the write lock.
pub struct Folders {
    /// The newest event.
    mark: i64,
    /// The grants of the ledger (a): the task and the event of each.
    granted: Vec<(String, i64)>,
    /// Each run, ended ones too, and the folder of its newest launch.
    runs: Vec<(String, PathBuf)>,
    /// The folder of the markers; none for a database in memory.
    markers: Option<PathBuf>,
}

/// What of the markers keeps every grant back (Issue 2797).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InTheWay {
    /// The marker of a run that does not hold the grant is there.
    Marker,
    /// The folder of the markers cannot be listed, so one may be there.
    Unlisted,
}

/// What of the markers in `dir` is in the way of a grant when `granted` hold it.
fn in_the_way(dir: &Path, granted: &[(String, i64)]) -> Option<InTheWay> {
    let names = match Markers::open(dir) {
        Ok(markers) => markers?.list(),
        Err(e) => Err(e),
    };
    let Ok(names) = names else {
        return Some(InTheWay::Unlisted);
    };
    for name in names {
        let Ok(name) = name else {
            return Some(InTheWay::Unlisted);
        };
        if !granted.iter().any(|(task, _)| name == **task) {
            return Some(InTheWay::Marker);
        }
    }
    None
}

impl Folders {
    pub fn read(conn: &Connection) -> rusqlite::Result<Folders> {
        // The mark first: a grant made while this reads is above it, so the look is not fresh.
        let mark = conn.query_row("SELECT coalesce(max(id), 0) FROM events", [], |r| r.get(0))?;
        let granted = grants(conn)?;
        let mut q = conn.prepare(
            "SELECT r.task_id,
                    (SELECT l.worktree FROM run_launch l WHERE l.run_id = r.id
                      ORDER BY l.id DESC LIMIT 1)
               FROM runs r
              ORDER BY r.id",
        )?;
        let rows: Vec<(String, Option<String>)> = q
            .query_map([], |r| r.try_into())?
            .collect::<rusqlite::Result<_>>()?;
        let runs = rows
            .into_iter()
            .filter_map(|(task, folder)| Some((task, folder.filter(|f| !f.is_empty())?.into())))
            .collect();
        let markers = state_of(conn)?.map(|state| marker_dir(&state));
        Ok(Folders {
            mark,
            granted,
            runs,
            markers,
        })
    }

    /// Looks for the markers in the way of a grant, then for the suites that run now. Called with
    /// no write lock held.
    ///
    /// The markers come after the ledger and before the processes (Issue 2797). After the
    /// processes, a marker removed in between would hide a suite its hook had just let start. A
    /// marker that appears later is of a grant that `fresh` sees made or ended since the ledger
    /// was read, for a marker is written only for a run that holds the grant by then.
    pub fn look(self) -> Look {
        let at = Instant::now();
        let in_the_way = self
            .markers
            .as_deref()
            .and_then(|dir| in_the_way(dir, &self.granted));
        super::crash::hold("suite_listed");
        let look = self.look_by(
            &suite_cwds(),
            &mut |folder| std::fs::canonicalize(folder),
            &mut links_in,
        );
        super::crash::hold("suite_look");
        Look {
            at,
            in_the_way,
            ..look
        }
    }

    /// `look` for the suites alone, with their working folders and the two questions to the file
    /// system given: a folder's real path, and the names in a folder that are symbolic links. The
    /// markers are not listed here, so no grant is given from its answer alone.
    ///
    /// Most runs ended long ago and their folders are gone, and a missing folder can be slow to
    /// ask for (an automounted `/home` on macOS). So a run's folder is resolved only when it can
    /// match: a working folder is a real path, and the real path of a run's folder ends in the
    /// folder's own name unless that name is a link. Each distinct parent is listed once for its
    /// links. The names are compared without case, and one that is not ASCII is always resolved,
    /// for a file system that takes several spellings for one name. The real path decides.
    pub fn look_by(
        self,
        cwds: &[PathBuf],
        resolve: &mut dyn FnMut(&Path) -> io::Result<PathBuf>,
        links: &mut dyn FnMut(&Path) -> io::Result<Vec<OsString>>,
    ) -> Look {
        let mut look = Look {
            at: Instant::now(),
            mark: self.mark,
            granted: self.granted,
            running: Vec::new(),
            in_the_way: Some(InTheWay::Unlisted),
        };
        if cwds.is_empty() {
            return look;
        }
        let names: HashSet<String> = cwds
            .iter()
            .flat_map(|c| c.components())
            .map(|c| lower(c.as_os_str()))
            .collect();
        // The links of each parent; `None` where it cannot be listed, so that any may be one.
        let mut linked: HashMap<PathBuf, Option<HashSet<String>>> = HashMap::new();
        for (task, folder) in self.runs {
            let may_match = match (folder.file_name(), folder.parent()) {
                (Some(name), Some(parent)) if name.is_ascii() => {
                    let name = lower(name);
                    names.contains(&name)
                        || linked
                            .entry(parent.to_path_buf())
                            .or_insert_with(|| match links(parent) {
                                Ok(found) => Some(found.iter().map(|n| lower(n)).collect()),
                                Err(e)
                                    if matches!(
                                        e.kind(),
                                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                                    ) =>
                                {
                                    Some(HashSet::new())
                                }
                                Err(_) => None,
                            })
                            .as_ref()
                            .is_none_or(|l| l.contains(&name))
                }
                _ => true,
            };
            if may_match && resolve(&folder).is_ok_and(|f| cwds.iter().any(|c| c.starts_with(&f))) {
                look.running.push(task);
            }
        }
        look
    }
}

fn lower(name: &OsStr) -> String {
    name.to_string_lossy().to_lowercase()
}

/// The names in `folder` that are, or may be, symbolic links. Only the folder itself missing is
/// an error of kind `NotFound` (or `NotADirectory`), which says that it holds none.
fn links_in(folder: &Path) -> io::Result<Vec<OsString>> {
    links_of(std::fs::read_dir(folder)?.map(|entry| {
        entry.map(|e| {
            let link = e.file_type().map(|t| t.is_symlink());
            (e.file_name(), link)
        })
    }))
}

/// `links_in` for the entries of a folder that is there: a listing cut short is an error of kind
/// `Other`, whatever its own kind was, and an entry whose type cannot be read counts as a link.
fn links_of(
    entries: impl Iterator<Item = io::Result<(OsString, io::Result<bool>)>>,
) -> io::Result<Vec<OsString>> {
    let mut found = Vec::new();
    for entry in entries {
        let (name, link) = entry.map_err(io::Error::other)?;
        if link.unwrap_or(true) {
            found.push(name);
        }
    }
    Ok(found)
}

/// What a look found (`Folders::look`): the runs in whose folder a suite ran, whatever their
/// status (a closed run's terminal is torn down after its status changes).
pub struct Look {
    /// When the look began, before the processes were read.
    at: Instant,
    mark: i64,
    granted: Vec<(String, i64)>,
    running: Vec<String>,
    in_the_way: Option<InTheWay>,
}

impl Look {
    /// The tasks in whose folder a suite ran.
    pub fn running(&self) -> &[String] {
        &self.running
    }

    /// Whether a grant may be decided from this look: no grant was made and none ended since, and
    /// it is not older than `LOOK_AGE`. A run whose grant ended since may have started a suite
    /// the look did not see. Asked in the transaction that writes the grant (`next`, `ask`).
    pub fn fresh(&self, conn: &Connection) -> rusqlite::Result<bool> {
        self.fresh_at(conn, Instant::now())
    }

    /// `fresh`, measured to `now`.
    pub fn fresh_at(&self, conn: &Connection, now: Instant) -> rusqlite::Result<bool> {
        if now.saturating_duration_since(self.at) > LOOK_AGE {
            return Ok(false);
        }
        let made: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE id > ?1 AND kind = 'suite_granted')",
            [self.mark],
            |r| r.get(0),
        )?;
        Ok(!made && grants(conn)? == self.granted)
    }
}

/// The task and the event of each grant of the ledger (a).
fn grants(conn: &Connection) -> rusqlite::Result<Vec<(String, i64)>> {
    Ok(granted(conn)?
        .into_iter()
        .map(|h| (h.task, h.event))
        .collect())
}

/// Every holder: those of the ledger (a), read now, then the runs not held under (a) in whose
/// folder `look` found a suite (b).
pub fn holders(conn: &Connection, look: &Look) -> rusqlite::Result<Vec<Holder>> {
    let mut all = granted(conn)?;
    for task in &look.running {
        if all.iter().any(|h| h.task == *task) {
            continue;
        }
        let newest: Option<(i64, String)> = conn
            .query_row(
                "SELECT e.id, e.occurred_at FROM events e JOIN runs r ON r.id = e.run_id
                  WHERE r.task_id = ?1 AND e.kind = 'suite_granted'
                  ORDER BY e.id DESC LIMIT 1",
                [task],
                |r| r.try_into(),
            )
            .optional()?;
        let (event, since) = newest.unwrap_or_default();
        all.push(Holder {
            task: task.clone(),
            event,
            since,
            granted: false,
        });
    }
    Ok(all)
}

/// Whether a suite runs with its working folder in `folder` (or below it), read from `/proc`: a
/// process of `SUITE_PROGRAMS`, or one whose command line runs a suite (`cmdline_is_suite`). An
/// entry that cannot be read is skipped; no `/proc`, or a folder that does not exist, gives false.
pub fn running(folder: &Path) -> bool {
    runs_in(&suite_cwds(), folder)
}

/// Whether one of `cwds` is `folder` or below it; a folder that does not exist holds none.
fn runs_in(cwds: &[PathBuf], folder: &Path) -> bool {
    std::fs::canonicalize(folder).is_ok_and(|f| cwds.iter().any(|c| c.starts_with(&f)))
}

/// The working folders of the processes that run a suite (a command name of `SUITE_PROGRAMS`, or
/// a command line of `cmdline_is_suite`), read from `/proc` once. An entry that cannot be read is
/// skipped; no `/proc` gives none.
fn suite_cwds() -> Vec<PathBuf> {
    use crate::base::process;
    process::pids()
        .into_iter()
        .filter_map(|pid| {
            // A process whose name cannot be read is skipped, as its `/proc` entry was.
            let name = process::name(pid)?;
            let suite = SUITE_PROGRAMS.contains(&name.trim())
                || process::cmdline(pid).is_ok_and(|c| cmdline_is_suite(&c));
            suite.then(|| process::cwd(pid))?
        })
        .collect()
}

/// The answer to a worker's ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    /// No run holds the grant: it is the asker's now.
    Grant,
    /// The asker holds it already (a).
    Held(Holder),
    /// Another run holds it; or, with the asker itself named, the asker waits its turn: another
    /// run is first in the queue while a suite still runs in the asker's own worktree, or the
    /// look is not fresh.
    Refused(Holder),
    /// No run holds it, but no grant is made while this is in the way (Issue 2797).
    Kept(InTheWay),
}

/// What an ask of `task` gets, by `look`.
pub fn ask(conn: &Connection, task: &str, look: &Look) -> rusqlite::Result<Ask> {
    let all = holders(conn, look)?;
    let fresh = look.fresh(conn)?;
    // The asker was handed the grant since the look: the ledger says so, and what the look saw
    // running then does not queue it behind itself.
    if all.iter().all(|h| h.task == task || !h.granted)
        && let Some(own) = all
            .iter()
            .find(|h| h.task == task && h.granted && h.event > look.mark)
    {
        return Ok(Ask::Held(own.clone()));
    }
    if let Some(other) = all.iter().find(|h| h.task != task) {
        return Ok(Ask::Refused(other.clone()));
    }
    let own = all.into_iter().next();
    if let Some(own) = own.clone().filter(|h| h.granted) {
        return Ok(Ask::Held(own));
    }
    if own.is_none()
        && fresh
        && let Some(what) = look.in_the_way
    {
        return Ok(Ask::Kept(what));
    }
    let first = queued(conn)?.into_iter().next();
    if first.is_none_or(|f| f == task) && fresh && look.in_the_way.is_none() {
        return Ok(Ask::Grant);
    }
    Ok(Ask::Refused(own.unwrap_or_else(|| Holder {
        task: task.to_string(),
        event: 0,
        since: String::new(),
        granted: false,
    })))
}

/// The grant (a) `task` holds, if it holds one.
pub fn granted_to(conn: &Connection, task: &str) -> rusqlite::Result<Option<Holder>> {
    Ok(granted(conn)?.into_iter().find(|h| h.task == task))
}

/// The queue of the grant (Issue 749, line S-20): the runs not `completed`, `abandoned` or
/// `failed` with a `suite_refused` newer than their newest `suite_granted` and `suite_released`,
/// first come first, by the oldest such refusal. A second ask of a queued run keeps its place; its
/// own done or blocked report keeps it too; a grant, a release or the run's close takes it out.
pub fn queued(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut q = conn.prepare(
        "SELECT task_id FROM (
            SELECT r.task_id AS task_id,
                   (SELECT min(q.id) FROM events q
                     WHERE q.run_id = r.id AND q.kind = 'suite_refused'
                       AND q.id > coalesce((SELECT max(x.id) FROM events x
                                             WHERE x.run_id = r.id
                                               AND x.kind IN ('suite_granted', 'suite_released')),
                                           0)) AS since
              FROM runs r
             WHERE r.status NOT IN ('completed', 'abandoned', 'failed'))
          WHERE since IS NOT NULL
          ORDER BY since",
    )?;
    q.query_map([], |r| r.get(0))?.collect()
}

/// The place of `task` in the queue (1 first), if it is queued.
pub fn place(conn: &Connection, task: &str) -> rusqlite::Result<Option<usize>> {
    Ok(queued(conn)?.iter().position(|t| t == task).map(|i| i + 1))
}

/// The first queued run, when no run holds the grant (a, or b by `look`), `look` is fresh and no
/// marker is in the way: the run to hand it to.
pub fn next(conn: &Connection, look: &Look) -> rusqlite::Result<Option<String>> {
    if look.in_the_way.is_some() {
        return Ok(None);
    }
    let Some(first) = queued(conn)?.into_iter().next() else {
        return Ok(None);
    };
    Ok((holders(conn, look)?.is_empty() && look.fresh(conn)?).then_some(first))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue 2795: an entry that vanished, or a listing cut short, is not a folder with no links.
    #[test]
    fn an_entry_that_cannot_be_read_does_not_hide_the_links() {
        let gone = || io::Error::from(io::ErrorKind::NotFound);
        let found = links_of(
            [
                Ok(("plain".into(), Ok(false))),
                Ok(("vanished".into(), Err(gone()))),
                Ok(("link".into(), Ok(true))),
            ]
            .into_iter(),
        );
        assert_eq!(found.unwrap(), ["vanished", "link"]);
        let cut = links_of([Ok(("plain".into(), Ok(false))), Err(gone())].into_iter());
        assert_eq!(cut.unwrap_err().kind(), io::ErrorKind::Other);
        let missing = links_in(Path::new("/nonexistent/folder"));
        assert_eq!(missing.unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_folder_with_no_suite_or_that_does_not_exist_is_not_running() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!running(dir.path()));
        assert!(!running(&dir.path().join("missing")));
    }
}
