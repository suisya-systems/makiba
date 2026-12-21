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
fn variables<'a>(words: impl IntoIterator<Item = &'a [u8]>) -> Variables {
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
}

#[cfg(target_os = "macos")]
mod system {
    use super::{PathBuf, ToldBy, UnixStream, Variables, environment_in, io};
    use std::ffi::{OsString, c_int};
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStringExt;

    pub const TOLD_BY: ToldBy = ToldBy::LastUser;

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
        environment_in(&buf[..n.min(buf.len())])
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

    pub fn peer_pid(_stream: &UnixStream) -> Option<u32> {
        None
    }

    pub fn exe(_pid: u32) -> Option<PathBuf> {
        None
    }

    pub fn environment(_pid: u32) -> io::Result<Variables> {
        Err(io::ErrorKind::Unsupported.into())
    }
}
