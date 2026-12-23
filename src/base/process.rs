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
use std::path::PathBuf;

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
    use super::{PathBuf, ToldBy, UnixStream, Variables, io, variables};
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
}

#[cfg(target_os = "macos")]
mod system {
    use super::{PathBuf, ToldBy, UnixStream, Variables, cmdline_in, environment_in, io};
    use std::ffi::{OsString, c_int};
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStringExt;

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
    use super::{PathBuf, ToldBy, UnixStream, Variables, io};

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
}
