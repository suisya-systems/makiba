//! What the system tells of another process of the same user (Issue 2529): one function per fact,
//! with a Linux and a macOS body (`system`), so that no caller asks which system it runs on.
//!
//! The macOS bodies rest on the kernel's published source and libc's bindings. They were not
//! measured on a Mac. To measure them, run there, in a checkout:
//!
//! ```text
//! cargo test --locked --test process_facts_2529 -- --nocapture
//! ```
//!
//! It says when the system shows nothing of a started process's environment. The macOS CI job
//! (Issue 2530) is to run that target and the two whose expected values on macOS rest on
//! `peer_pid`: `up_approval_key_not_sessions` and `up_approval_key_state_layout_1926`. The owner
//! chose that this code lands before such a run, as Issue 2529 allows.

use std::io;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

/// Whom `peer_pid` names on this system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToldBy {
    /// The process that called `listen` (Linux).
    Opener,
    /// The process that used the listening socket last (macOS), which a child that inherited the
    /// socket, or a process it was handed to, can be.
    LastUser,
    /// Nobody: `peer_pid` gives none here.
    Nobody,
}

/// What `peer_pid` means on this system.
pub const TOLD_BY: ToldBy = system::TOLD_BY;

/// The variables of an environment, each a name and a value.
pub type Variables = Vec<(Vec<u8>, Vec<u8>)>;

/// The pid of the process at the other end of `stream`, as `TOLD_BY` says: by `SO_PEERCRED` on
/// Linux, `LOCAL_PEERPID` on macOS. Nothing is sent.
pub fn peer_pid(stream: &UnixStream) -> Option<u32> {
    system::peer_pid(stream)
}

/// The file the process `pid` runs: `/proc/<pid>/exe` on Linux, `proc_pidpath` on macOS.
pub fn exe(pid: u32) -> Option<PathBuf> {
    system::exe(pid)
}

/// Every process id the system lists: the numbered folders of `/proc` on Linux,
/// `proc_listallpids` on macOS. A process may be gone by the time it is asked about.
pub fn pids() -> Vec<u32> {
    system::pids()
}

/// The command name of the process `pid`: `/proc/<pid>/comm` on Linux, `proc_name` on macOS.
pub fn name(pid: u32) -> Option<String> {
    system::name(pid)
}

/// The arguments the process `pid` was started with, each followed by a NUL, as
/// `/proc/<pid>/cmdline` holds them: read from it on Linux, cut from `KERN_PROCARGS2` on macOS.
/// Empty for a process that shows none (a zombie's, on Linux). The error is the system's, or of
/// kind `InvalidData` for a macOS buffer that cannot be cut.
pub fn cmdline(pid: u32) -> io::Result<Vec<u8>> {
    system::cmdline(pid)
}

/// Whether `cmdline` can answer on this system. It decides who holds the flag that skips git's
/// hooks on a worker's `git commit` (line L-K3, Issue 2541): where true, git's own hook reads it
/// from git's argv, and refuses a commit whose argv it cannot read (`hooks::git_hook`); where
/// false, the worker's Bash hook reads it in the command's text (`hooks::deny_no_verify`). Both
/// ask this constant, so no system has neither.
pub const SHOWS_ARGV: bool = system::SHOWS_ARGV;

/// The working folder of the process `pid`: `/proc/<pid>/cwd` on Linux, `PROC_PIDVNODEPATHINFO`
/// on macOS. None where the system does not show it to this user.
pub fn cwd(pid: u32) -> Option<PathBuf> {
    system::cwd(pid)
}

/// The processes whose sandbox lets them write the folders `tree` and `git` and not the folder
/// `closed`, each with its pid and name: by `sandbox_check` on macOS, where the three folders must be
/// there and an error says that the system could not tell. On any other system the list is empty.
pub fn in_boundary(tree: &Path, git: &Path, closed: &Path) -> io::Result<Vec<(u32, String)>> {
    system::in_boundary(tree, git, closed)
}

/// A process: its pid, and when it began in seconds and microseconds, which tells a pid given again
/// from the process that had it.
pub type Process = (u32, (i64, i32));

/// How far a process is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Runs,
    Ending,
    /// It has ended and was not waited for.
    Ended,
}

/// The processes of one list.
pub type Processes = std::collections::BTreeMap<Process, Stage>;

/// The bytes of one process in the list of `kern.proc.all`: a `kinfo_proc` of a 64-bit macOS, which
/// libc does not declare.
#[cfg(any(target_os = "macos", test))]
const ROW: usize = 648;

/// The processes in `bytes`, a list of `kern.proc.all` asked for by the process `own`, which it must
/// name. It may lack a process that ended while the list was made.
#[cfg(any(target_os = "macos", test))]
fn listed(bytes: &[u8], own: u32) -> io::Result<Processes> {
    /// `P_WEXIT` of `p_flag`.
    const ENDING: i32 = 0x2000;
    /// `SZOMB` of `p_stat`.
    const ENDED: u8 = 5;
    let (rows, rest) = bytes.as_chunks::<ROW>();
    let int = |row: &[u8; ROW], at: usize| {
        i32::from_ne_bytes([row[at], row[at + 1], row[at + 2], row[at + 3]])
    };
    let mut found = Processes::new();
    for row in rows {
        // `p_starttime` is at 0, `p_flag` at 32, `p_stat` at 36 and `p_pid` at 40.
        let mut seconds = [0; 8];
        seconds.copy_from_slice(&row[..8]);
        let began = (i64::from_ne_bytes(seconds), int(row, 8));
        let stage = match (row[36], int(row, 32) & ENDING) {
            (ENDED, _) => Stage::Ended,
            (_, 0) => Stage::Runs,
            _ => Stage::Ending,
        };
        let pid = u32::try_from(int(row, 40)).map_err(io::Error::other)?;
        found.insert((pid, began), stage);
    }
    if !rest.is_empty() || !found.keys().any(|(pid, _)| *pid == own) {
        return Err(io::Error::other("the list of processes cannot be read"));
    }
    // The kernel itself has the pid 0.
    found.retain(|(pid, _), _| *pid > 0);
    Ok(found)
}

/// The most times `settled` asks.
const MOST_LISTS: usize = 20;

/// The rounds of `settled` that follow each other at once.
const AT_ONCE: usize = 4;

/// `settled_resting`, resting in this thread.
#[cfg(any(target_os = "macos", test))]
fn settled(
    list: impl FnMut() -> io::Result<Processes>,
    pids: impl FnMut() -> io::Result<std::collections::BTreeSet<u32>>,
    ask: impl FnMut(u32) -> io::Result<bool>,
) -> io::Result<Vec<u32>> {
    settled_resting(list, pids, ask, std::thread::sleep)
}

/// The processes `ask` says yes to. `pids` gives the pids of one moment, and `list` tells the
/// processes, of which it may lack some. A process that ends before it is asked may have started
/// another, so this goes on until each pid of a moment is that of a process listed both before and
/// after it, which had ended before or ran before and after it was asked. Each is asked until then.
///
/// An answer about a process that ended while it was asked says nothing. A yes is told only of a
/// process that ran before and after it was asked and that may still have been there at the last
/// moment: one that has ended since may have started another after it.
///
/// Any process that starts or ends beside a round spoils it, so after `AT_ONCE` rounds this rests
/// (`rest`) before each one, longer each time, to outlast a burst of them. That changes nothing of
/// what a round must show: when none does, the answer is an error, never an empty list.
pub fn settled_resting(
    mut list: impl FnMut() -> io::Result<Processes>,
    mut pids: impl FnMut() -> io::Result<std::collections::BTreeSet<u32>>,
    mut ask: impl FnMut(u32) -> io::Result<bool>,
    mut rest: impl FnMut(std::time::Duration),
) -> io::Result<Vec<u32>> {
    let mut judged = std::collections::BTreeSet::new();
    let mut found = std::collections::BTreeSet::new();
    let mut before = list()?;
    for round in 0..MOST_LISTS {
        if let Some(rested) = round.checked_sub(AT_ONCE) {
            // 1, 2, 4, 8, 16, then 32 ms.
            rest(std::time::Duration::from_millis(1 << rested.min(5)));
            before = list()?;
        }
        let moment = pids()?;
        let mut yes = std::collections::BTreeSet::new();
        for (process, stage) in &before {
            if *stage != Stage::Ended && !judged.contains(process) && ask(process.0)? {
                yes.insert(*process);
            }
        }
        let after = list()?;
        let mut stayed = std::collections::BTreeSet::new();
        let mut told = Vec::new();
        let mut all_judged = true;
        for (process, stage) in &before {
            let then = after.get(process);
            let ran = (*stage, then) == (Stage::Runs, Some(&Stage::Runs));
            if ran && yes.contains(process) {
                found.insert(*process);
            }
            if ran || *stage == Stage::Ended {
                judged.insert(*process);
            }
            if then.is_some() {
                stayed.insert(process.0);
                all_judged &= judged.contains(process);
                if *stage != Stage::Ended && found.contains(process) {
                    told.push(process.0);
                }
            }
        }
        // A process that stayed and is not among the pids shows that they are not all there.
        if all_judged && stayed == moment {
            return Ok(told);
        }
        before = after;
    }
    Err(io::Error::other("the list of processes does not settle"))
}

/// The whole list `fill` gives: it writes bytes into the room it is given and answers how many. A
/// list that has no room, or leaves none to spare, is asked for again with twice the room.
#[cfg(any(target_os = "macos", test))]
fn whole_list(
    mut room: usize,
    mut fill: impl FnMut(&mut [u8]) -> io::Result<usize>,
) -> io::Result<Vec<u8>> {
    /// More than any system's list takes.
    const MOST: usize = 1 << 28;
    while room <= MOST {
        let mut buf = vec![0; room];
        match fill(&mut buf) {
            Ok(n) if n < room => {
                buf.truncate(n);
                return Ok(buf);
            }
            Ok(_) => {}
            Err(e) if e.raw_os_error() == Some(libc::ENOMEM) => {}
            Err(e) => return Err(e),
        }
        room *= 2;
    }
    Err(io::Error::other("the list of processes has no end"))
}

/// The name a process is told by: its own, or its pid where it shows none.
#[cfg(any(target_os = "macos", test))]
fn told_name(pid: u32, name: Option<String>) -> String {
    name.unwrap_or_else(|| format!("process {pid}"))
}

/// The arguments of a `KERN_PROCARGS2` buffer as `/proc/<pid>/cmdline` holds them. Compiled on
/// every system, so that its test runs on Linux too.
pub fn cmdline_in(buffer: &[u8]) -> Option<Vec<u8>> {
    let args = procargs2(buffer)?;
    let mut out = Vec::new();
    for word in args.argv {
        out.extend_from_slice(word);
        out.push(0);
    }
    Some(out)
}

/// The environment the process `pid` was started with: `/proc/<pid>/environ` on Linux,
/// `KERN_PROCARGS2` on macOS (`environment_in`). An error of kind `Unsupported` says that the
/// system showed nothing of it, which on macOS may also be an environment with nothing in it.
pub fn environment(pid: u32) -> io::Result<Variables> {
    system::environment(pid)
}

/// The words of a `KERN_PROCARGS2` buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Procargs<'a> {
    pub argv: Vec<&'a [u8]>,
    /// `None` when the buffer shows no environment.
    pub environment: Option<Vec<&'a [u8]>>,
}

/// Cuts a `KERN_PROCARGS2` buffer: the number of arguments as an int, the path that was run,
/// NULs, the arguments, then the environment up to an empty word or the end. `None` when it ends
/// before its last argument does. Compiled on every system, so that its tests run on Linux too.
///
/// The kernel puts strings of its own after the environment, their names in lowercase
/// (`ptr_munge=`, `executable_path=`), and macOS is reported to leave the environment out for some
/// processes. So words with no uppercase letter in any name show no environment: it was left out,
/// or it held nothing else, which the system does not tell apart.
pub fn procargs2(buffer: &[u8]) -> Option<Procargs<'_>> {
    let (count, rest) = buffer.split_first_chunk::<4>()?;
    let count = usize::try_from(i32::from_ne_bytes(*count)).ok()?;
    let path_end = rest.iter().position(|b| *b == 0)?;
    let mut rest = &rest[path_end..];
    while let [0, after @ ..] = rest {
        rest = after;
    }
    let mut argv = Vec::new();
    for _ in 0..count {
        let end = rest.iter().position(|b| *b == 0)?;
        argv.push(&rest[..end]);
        rest = &rest[end + 1..];
    }
    let words: Vec<&[u8]> = rest
        .split(|b| *b == 0)
        .take_while(|w| !w.is_empty())
        .collect();
    let shown = words.iter().any(|w| {
        w.iter()
            .position(|b| *b == b'=')
            .is_some_and(|at| w[..at].iter().any(u8::is_ascii_uppercase))
    });
    Some(Procargs {
        argv,
        environment: shown.then_some(words),
    })
}

/// The environment a `KERN_PROCARGS2` buffer shows, as `environment` answers it on macOS.
pub fn environment_in(buffer: &[u8]) -> io::Result<Variables> {
    let args = procargs2(buffer).ok_or(io::ErrorKind::InvalidData)?;
    let words = args.environment.ok_or(io::ErrorKind::Unsupported)?;
    Ok(variables(words))
}

/// The words that hold a `=`, cut at the first one.
pub(super) fn variables<'a>(words: impl IntoIterator<Item = &'a [u8]>) -> Variables {
    words
        .into_iter()
        .filter_map(|w| {
            let at = w.iter().position(|b| *b == b'=')?;
            Some((w[..at].to_vec(), w[at + 1..].to_vec()))
        })
        .collect()
}

#[cfg(target_os = "linux")]
mod system {
    use super::{Path, PathBuf, ToldBy, UnixStream, Variables, io, variables};
    use std::os::fd::AsRawFd;

    pub const TOLD_BY: ToldBy = ToldBy::Opener;
    pub const SHOWS_ARGV: bool = true;

    pub fn peer_pid(stream: &UnixStream) -> Option<u32> {
        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: the buffer is a ucred of the length given, owned by this frame.
        let rc = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            )
        };
        (rc == 0 && cred.pid > 0).then_some(cred.pid as u32)
    }

    pub fn exe(pid: u32) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/{pid}/exe")).ok()
    }

    pub fn environment(pid: u32) -> io::Result<Variables> {
        let bytes = std::fs::read(format!("/proc/{pid}/environ"))?;
        Ok(variables(bytes.split(|b| *b == 0)))
    }

    pub fn pids() -> Vec<u32> {
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse().ok())
            .collect()
    }

    pub fn name(pid: u32) -> Option<String> {
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
        Some(comm.trim_end_matches('\n').to_string())
    }

    pub fn cmdline(pid: u32) -> io::Result<Vec<u8>> {
        std::fs::read(format!("/proc/{pid}/cmdline"))
    }

    pub fn cwd(pid: u32) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
    }

    pub fn in_boundary(_: &Path, _: &Path, _: &Path) -> io::Result<Vec<(u32, String)>> {
        Ok(Vec::new())
    }
}

#[cfg(target_os = "macos")]
mod system {
    use super::{Path, PathBuf, ToldBy, UnixStream, Variables, cmdline_in, environment_in, io};
    use super::{Processes, ROW, listed, settled, told_name, whole_list};
    use std::collections::BTreeSet;
    use std::ffi::{CStr, CString, OsString, c_char, c_int};
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    pub const TOLD_BY: ToldBy = ToldBy::LastUser;
    pub const SHOWS_ARGV: bool = true;

    pub fn peer_pid(stream: &UnixStream) -> Option<u32> {
        let mut pid: libc::pid_t = 0;
        let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
        // SAFETY: the buffer is a pid_t of the length given, owned by this frame.
        let rc = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&mut pid as *mut libc::pid_t).cast(),
                &mut len,
            )
        };
        (rc == 0 && pid > 0).then_some(pid as u32)
    }

    pub fn exe(pid: u32) -> Option<PathBuf> {
        let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: the buffer is `buf`, of the length given.
        let n = unsafe {
            libc::proc_pidpath(
                c_int::try_from(pid).ok()?,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
            )
        };
        let n = usize::try_from(n).ok().filter(|n| *n > 0)?;
        buf.truncate(n);
        Some(OsString::from_vec(buf).into())
    }

    pub fn environment(pid: u32) -> io::Result<Variables> {
        environment_in(&procargs_buffer(pid)?)
    }

    pub fn cmdline(pid: u32) -> io::Result<Vec<u8>> {
        cmdline_in(&procargs_buffer(pid)?).ok_or_else(|| io::ErrorKind::InvalidData.into())
    }

    pub fn pids() -> Vec<u32> {
        // SAFETY: a null buffer of size 0 asks only for the size the list needs.
        let want = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        let Ok(want) = usize::try_from(want).map(|n| n.max(1)) else {
            return Vec::new();
        };
        // Room for processes that start between the two calls.
        let mut buf: Vec<libc::pid_t> = vec![0; want + 64];
        let bytes = (buf.len() * std::mem::size_of::<libc::pid_t>()) as c_int;
        // SAFETY: the buffer is `buf`, of the byte length given.
        let n = unsafe { libc::proc_listallpids(buf.as_mut_ptr().cast(), bytes) };
        // The call answers the number of ids it wrote.
        let n = usize::try_from(n).unwrap_or(0).min(buf.len());
        buf[..n]
            .iter()
            .filter_map(|p| u32::try_from(*p).ok().filter(|p| *p > 0))
            .collect()
    }

    pub fn name(pid: u32) -> Option<String> {
        let mut buf = vec![0u8; 256];
        // SAFETY: the buffer is `buf`, of the length given.
        let n = unsafe {
            libc::proc_name(
                c_int::try_from(pid).ok()?,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
            )
        };
        let n = usize::try_from(n).ok().filter(|n| *n > 0)?;
        buf.truncate(n.min(buf.len()));
        Some(String::from_utf8_lossy(&buf).into_owned())
    }

    pub fn cwd(pid: u32) -> Option<PathBuf> {
        // SAFETY: an all-zero proc_vnodepathinfo is a valid value (integers and byte arrays).
        let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as c_int;
        // SAFETY: the buffer is `info`, of the length given.
        let n = unsafe {
            libc::proc_pidinfo(
                c_int::try_from(pid).ok()?,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                (&mut info as *mut libc::proc_vnodepathinfo).cast(),
                size,
            )
        };
        if n < size {
            return None;
        }
        // `vip_path` is a char array of MAXPATHLEN bytes, which libc declares as 32 times 32.
        // SAFETY: the bytes are those of the array inside `info`, which lives through this frame.
        let path: &[u8] = unsafe {
            std::slice::from_raw_parts(
                info.pvi_cdir.vip_path.as_ptr().cast::<u8>(),
                std::mem::size_of_val(&info.pvi_cdir.vip_path),
            )
        };
        let end = path.iter().position(|b| *b == 0)?;
        (end > 0).then(|| OsString::from_vec(path[..end].to_vec()).into())
    }

    /// `sandbox_check` of libSystem, which no public header declares: whether the sandbox of a
    /// process refuses an operation (1) or not (0). With no operation: whether it has a sandbox.
    type SandboxCheck = unsafe extern "C" fn(libc::pid_t, *const c_char, c_int, ...) -> c_int;

    /// The filter of `sandbox_check` that says the next argument is a path
    /// (`SANDBOX_FILTER_PATH`), and the flag that keeps the question out of the system's log
    /// (`SANDBOX_CHECK_NO_REPORT`).
    const PATH_QUIETLY: c_int = 1 | 0x4000_0000;

    fn sandbox_check() -> io::Result<SandboxCheck> {
        // SAFETY: the name is a C string, and the default handle needs no other.
        let at = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"sandbox_check".as_ptr()) };
        if at.is_null() {
            return Err(io::Error::other("the system has no sandbox_check"));
        }
        // SAFETY: the symbol is a C function of this type.
        Ok(unsafe { std::mem::transmute::<*mut libc::c_void, SandboxCheck>(at) })
    }

    pub fn in_boundary(tree: &Path, git: &Path, closed: &Path) -> io::Result<Vec<(u32, String)>> {
        let check = sandbox_check()?;
        // The question is right only of a path that is there, by its real name.
        let real = |path: &Path| -> io::Result<CString> {
            let real = std::fs::canonicalize(path)?;
            CString::new(real.as_os_str().as_bytes()).map_err(io::Error::other)
        };
        let (tree, git, closed) = (real(tree)?, real(git)?, real(closed)?);
        let yes = |answer: c_int| match answer {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(io::Error::other(format!("sandbox_check answered {other}"))),
        };
        let may_write = |pid: libc::pid_t, path: &CStr| {
            // SAFETY: the operation and the path are C strings that live through the call.
            let answer = unsafe {
                check(
                    pid,
                    c"file-write-data".as_ptr(),
                    PATH_QUIETLY,
                    path.as_ptr(),
                )
            };
            yes(answer).map(|refused| !refused)
        };
        let mut any_sandboxed = false;
        let found = settled(every_process, every_pid, |pid| {
            let pid = libc::pid_t::try_from(pid).map_err(io::Error::other)?;
            // SAFETY: with no operation and no filter the call reads no further argument.
            let sandboxed = yes(unsafe { check(pid, std::ptr::null(), 0) })?;
            any_sandboxed |= sandboxed;
            Ok(sandboxed
                && may_write(pid, &tree)?
                && may_write(pid, &git)?
                && !may_write(pid, &closed)?)
        })?;
        // The system's own programs run in sandboxes: with none, the call tells nothing.
        if !any_sandboxed {
            return Err(io::Error::other("sandbox_check finds no sandbox"));
        }
        Ok(found
            .into_iter()
            .map(|pid| (pid, told_name(pid, name(pid))))
            .collect())
    }

    /// Every process, by the sysctl `kern.proc.all`, which `ps` reads too.
    fn every_process() -> io::Result<Processes> {
        let bytes = whole_list(2048 * ROW, |buf| {
            let mut name = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_ALL];
            sysctl(&mut name, buf)
        })?;
        listed(&bytes, std::process::id())
    }

    /// The pid of every process.
    fn every_pid() -> io::Result<BTreeSet<u32>> {
        const PID: usize = std::mem::size_of::<libc::pid_t>();
        let bytes = whole_list(4096 * PID, |buf| {
            let room = c_int::try_from(buf.len()).map_err(io::Error::other)?;
            // SAFETY: the buffer is `buf`, of the byte length given; the kernel copies into it, so
            // it needs no alignment.
            let n = unsafe { libc::proc_listallpids(buf.as_mut_ptr().cast(), room) };
            // The call answers the number of pids it wrote.
            match usize::try_from(n) {
                Ok(n) if n > 0 => Ok(n * PID),
                _ => Err(io::Error::last_os_error()),
            }
        })?;
        let (pids, _) = bytes.as_chunks::<PID>();
        let pids = pids.iter().map(|p| libc::pid_t::from_ne_bytes(*p));
        // The kernel itself has the pid 0.
        Ok(pids
            .filter_map(|p| u32::try_from(p).ok())
            .filter(|p| *p > 0)
            .collect())
    }

    /// The `KERN_PROCARGS2` buffer of `pid`.
    fn procargs_buffer(pid: u32) -> io::Result<Vec<u8>> {
        let pid = c_int::try_from(pid).map_err(|_| io::ErrorKind::InvalidInput)?;
        // The most bytes the arguments and the environment of a process may take. A smaller
        // buffer would be filled without an error and lack the start.
        let mut max: c_int = 0;
        // SAFETY: a c_int is written as the bytes of a c_int, owned by this frame.
        let max_bytes = unsafe {
            std::slice::from_raw_parts_mut(
                (&mut max as *mut c_int).cast::<u8>(),
                std::mem::size_of::<c_int>(),
            )
        };
        sysctl(&mut [libc::CTL_KERN, libc::KERN_ARGMAX], max_bytes)?;
        let mut buf = vec![0u8; usize::try_from(max).map_err(|_| io::ErrorKind::InvalidData)?];
        let n = sysctl(&mut [libc::CTL_KERN, libc::KERN_PROCARGS2, pid], &mut buf)?;
        buf.truncate(n.min(buf.len()));
        Ok(buf)
    }

    /// Reads the sysctl `name` into `out` and gives the bytes written.
    fn sysctl(name: &mut [c_int], out: &mut [u8]) -> io::Result<usize> {
        let mut len = out.len();
        // SAFETY: `name` and `out` are given with their own lengths; nothing is set.
        let rc = unsafe {
            libc::sysctl(
                name.as_mut_ptr(),
                name.len() as libc::c_uint,
                out.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(len)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod system {
    use super::{Path, PathBuf, ToldBy, UnixStream, Variables, io};

    pub const TOLD_BY: ToldBy = ToldBy::Nobody;
    pub const SHOWS_ARGV: bool = false;

    pub fn peer_pid(_stream: &UnixStream) -> Option<u32> {
        None
    }

    pub fn exe(_pid: u32) -> Option<PathBuf> {
        None
    }

    pub fn environment(_pid: u32) -> io::Result<Variables> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub fn pids() -> Vec<u32> {
        Vec::new()
    }

    pub fn name(_pid: u32) -> Option<String> {
        None
    }

    pub fn cmdline(_pid: u32) -> io::Result<Vec<u8>> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub fn cwd(_pid: u32) -> Option<PathBuf> {
        None
    }

    pub fn in_boundary(_: &Path, _: &Path, _: &Path) -> io::Result<Vec<(u32, String)>> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use Stage::{Ended, Ending, Runs};
    use std::collections::BTreeSet;

    /// The processes of `rows`: a pid, the second it began, and how far it is.
    fn processes(rows: &[(u32, i64, Stage)]) -> Processes {
        rows.iter()
            .map(|(pid, began, stage)| ((*pid, (*began, 0)), *stage))
            .collect()
    }

    /// `settled` over `lists` and, between each two of them, the pids of `moments`, all of which it
    /// must ask for: the processes found, of which `yes` says which pids at which question, and the
    /// pids asked.
    fn over(
        lists: &[&[(u32, i64, Stage)]],
        moments: &[&[u32]],
        yes: impl Fn(u32, usize) -> bool,
    ) -> (Vec<u32>, Vec<u32>) {
        assert_eq!(lists.len(), moments.len() + 1);
        let mut lists = lists.iter();
        let mut moments = moments.iter();
        let mut asked = Vec::new();
        let found = settled(
            || Ok(processes(lists.next().expect("one list too many"))),
            || Ok(moments.next().unwrap().iter().copied().collect()),
            |pid| {
                asked.push(pid);
                Ok(yes(pid, asked.len()))
            },
        );
        assert!(lists.next().is_none(), "one list too few");
        (found.unwrap(), asked)
    }

    /// A process that is gone once it was asked has those of the new list asked: here 3, which
    /// started 4. Each process is asked once.
    #[test]
    fn the_lists_settle() {
        let first = [(1, 1, Runs), (2, 1, Runs), (3, 1, Runs)];
        let then = [(1, 1, Runs), (2, 1, Runs), (4, 2, Runs)];
        let (found, asked) = over(
            &[&first, &then, &then],
            &[&[1, 2, 3], &[1, 2, 4]],
            |pid, _| pid == 1 || pid == 4,
        );
        assert_eq!(found, [1, 4]);
        assert_eq!(asked, [1, 2, 3, 4]);
    }

    /// No other is asked where every process still runs once it was asked, whatever starts since.
    #[test]
    fn a_list_whose_processes_all_run_is_enough() {
        let first = [(1, 1, Runs), (2, 1, Runs)];
        let then = [(1, 1, Runs), (2, 1, Runs), (3, 2, Runs)];
        let (found, asked) = over(&[&first, &then], &[&[1, 2]], |pid, _| pid == 2);
        assert_eq!(found, [2]);
        assert_eq!(asked, [1, 2]);
    }

    /// A process that a list lacks is still among the pids, so what it started is asked: here 8,
    /// which 7 started.
    #[test]
    fn a_process_that_a_list_lacks_has_it_asked_for_again() {
        let first = [(1, 1, Runs)];
        let then = [(1, 1, Runs), (8, 2, Runs)];
        let (found, asked) = over(&[&first, &then, &then], &[&[1, 7], &[1, 8]], |pid, _| {
            pid == 8
        });
        assert_eq!(found, [8]);
        assert_eq!(asked, [1, 8]);
    }

    /// Pids that lack a process that stayed are not all there.
    #[test]
    fn pids_that_lack_a_process_are_asked_for_again() {
        let list = [(1, 1, Runs), (2, 1, Runs)];
        let (found, asked) = over(&[&list, &list, &list], &[&[2], &[1, 2]], |_, _| false);
        assert!(found.is_empty());
        assert_eq!(asked, [1, 2]);
    }

    /// A pid given again is another process and is asked too, whether the clock shows its start
    /// after that of the one that had it or, set back, before.
    #[test]
    fn a_pid_given_again_is_asked_again() {
        for began in [6, 4] {
            let (first, then) = ([(7, 5, Runs)], [(7, began, Runs)]);
            let (found, asked) = over(&[&first, &then, &then], &[&[7], &[7]], |_, nth| nth == 2);
            assert_eq!(found, [7]);
            assert_eq!(asked, [7, 7]);
        }
    }

    /// One that is ending is asked for again until it has ended; one that has ended is not asked,
    /// and what it started is: here 8.
    #[test]
    fn a_process_that_is_ending_is_waited_for() {
        let ending = [(7, 1, Ending)];
        let ended = [(7, 1, Ended), (8, 1, Runs)];
        let (found, asked) = over(&[&ending, &ended, &ended], &[&[7, 8], &[7, 8]], |pid, _| {
            pid == 8
        });
        assert_eq!(found, [8]);
        assert_eq!(asked, [7, 8]);
    }

    /// What cannot be told is an error, never an empty list.
    #[test]
    fn what_cannot_be_told_is_an_error() {
        let one = || Ok(processes(&[(1, 1, Runs)]));
        let pids = || Ok(BTreeSet::from([1]));
        let no = |_| Ok(false);
        let failed = || io::Error::other("no");
        assert!(settled(one, pids, no).unwrap().is_empty());
        assert!(settled(one, || Ok(BTreeSet::from([1, 2])), no).is_err());
        assert!(settled(|| Ok(processes(&[(1, 1, Ending)])), pids, no).is_err());
        assert!(settled(|| Err(failed()), pids, no).is_err());
        assert!(settled(one, || Err(failed()), no).is_err());
        assert!(settled(one, pids, |_| Err(failed())).is_err());
        assert!(whole_list(4, |_| Err(failed())).is_err());
        assert!(whole_list(1 << 27, |buf| Ok(buf.len())).is_err());
    }

    /// A list that has no room, or fills it, is asked for again.
    #[test]
    fn a_full_list_is_asked_for_again() {
        let mut rooms = Vec::new();
        let bytes = whole_list(2, |buf| {
            rooms.push(buf.len());
            match buf.len() {
                2 => Err(io::Error::from_raw_os_error(libc::ENOMEM)),
                n => {
                    let n = n.min(5);
                    buf[..n].fill(1);
                    Ok(n)
                }
            }
        });
        assert_eq!(bytes.unwrap(), [1; 5]);
        assert_eq!(rooms, [2, 4, 8]);
    }

    /// A row of the system's list says which process it is and how far it is.
    #[test]
    fn a_row_tells_a_process() {
        let row = |pid: i32, began: (i64, i32), flag: i32, stat: u8| {
            let mut row = vec![0; ROW];
            row[..8].copy_from_slice(&began.0.to_ne_bytes());
            row[8..12].copy_from_slice(&began.1.to_ne_bytes());
            row[32..36].copy_from_slice(&flag.to_ne_bytes());
            row[36] = stat;
            row[40..44].copy_from_slice(&pid.to_ne_bytes());
            row
        };
        let rows = [
            row(0, (1, 0), 0, 2),
            row(1, (9, 4), 0x4004, 2),
            row(2, (1, 0), 0x2000, 2),
            row(3, (1, 0), 0x2000, 5),
        ];
        let told = listed(&rows.concat(), 1).unwrap();
        let expected = [
            ((1, (9, 4)), Runs),
            ((2, (1, 0)), Ending),
            ((3, (1, 0)), Ended),
        ];
        assert_eq!(told, expected.into());
        // A list that does not name the asking process, or is cut, is none.
        assert!(listed(&rows.concat(), 5).is_err());
        assert!(listed(&rows.concat()[..ROW * 2 + 1], 1).is_err());
        assert!(listed(&[], 1).is_err());
    }

    /// A process that shows no name is still told.
    #[test]
    fn a_process_with_no_name_is_told_by_its_pid() {
        assert_eq!(told_name(7, None), "process 7");
        assert_eq!(told_name(7, Some("sh".into())), "sh");
    }

    /// This process may write all three folders, so it is not in the boundary, and the system can
    /// tell.
    #[test]
    fn a_process_outside_the_boundary_is_not_told() {
        let temp = tempfile::tempdir().unwrap();
        let at = temp.path();
        let found = in_boundary(at, at, at).unwrap();
        assert!(found.iter().all(|(pid, _)| *pid != std::process::id()));
    }
}
