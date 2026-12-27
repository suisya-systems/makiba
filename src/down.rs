//! `makiba down` (spec section 12, Issue 41): stop the organization so that `makiba up` brings
//! its work back. It runs locally, like `up`: it stops `makibad`, records the state, ends the
//! worker and curator terminals of this organization (the secretary's only with `--secretary`) and
//! stops the base only with `--stop-base`. A curator it ends is cut off first
//! (`daemon::curator::cut_off`, Issue 2726).
//!
//! Recording the state is one transaction (`suspend`): every run `in_use` or `review`, and every
//! run with a launch under way, becomes `suspended`; launches under way are failed with the reason
//! `makiba down`; the workers' keys of those runs are revoked; the session row says `SUSPENDED`
//! with the suspended task ids. A terminal is ended only when its `makiba.org` tag is this
//! organization's, checked here whatever the base's `list` returns.

use crate::base::Base;
use crate::db::Result;
use crate::db::writer::StateWriter;
use crate::spec::{ErrorKind, TAG_ORG, TAG_ROLE};
use rusqlite::params;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

const USAGE: &str = "usage: makiba down [--secretary] [--stop-base]\n";

#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    /// End the secretary's terminal too.
    pub secretary: bool,
    /// Stop the base after the terminals are ended.
    pub stop_base: bool,
}

#[derive(Debug, Default)]
pub struct Summary {
    /// The task ids of the runs that are `suspended`.
    pub suspended: Vec<String>,
    /// The names of the terminals ended.
    pub ended: Vec<String>,
}

const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ','now')";

/// A run at work, for a suspend, over `runs r`: `in_use`, `review`, or `queued` with a launch
/// under way.
pub const AT_WORK: &str = "(r.status IN ('in_use', 'review')
    OR (r.status = 'queued' AND EXISTS (SELECT 1 FROM run_launch l WHERE l.run_id = r.id
        AND l.stage IN ('worktree_ready', 'settings_ready', 'launched', 'dialog_passed'))))";

/// The runs `ids` become `suspended`, their launches under way are failed with `reason`, and
/// their workers' keys are revoked. No other run is touched, and the session row is not written:
/// `suspend` writes it for `makiba down`; a core restart that `makibad` saw (Issue 579,
/// `daemon/recover.rs`) suspends only the runs it replaces.
pub fn suspend_runs(w: &StateWriter, ids: &[i64], reason: &str) -> Result<()> {
    let ids = serde_json::json!(ids).to_string();
    w.conn().execute(
        "UPDATE runs SET status = 'suspended' WHERE id IN (SELECT value FROM json_each(?1))",
        [&ids],
    )?;
    w.conn().execute(
        "UPDATE run_launch SET stage = 'failed', failed_reason = ?2
         WHERE stage IN ('worktree_ready', 'settings_ready', 'launched', 'dialog_passed')
           AND run_id IN (SELECT value FROM json_each(?1))",
        params![ids, reason],
    )?;
    w.conn().execute(
        &format!(
            "UPDATE agents SET revoked_at = {NOW} WHERE role = 'worker' AND revoked_at IS NULL
             AND run_id IN (SELECT value FROM json_each(?1))"
        ),
        [&ids],
    )?;
    Ok(())
}

/// Record the state: the runs at work become `suspended` (see the module comment). Returns the
/// task ids of every suspended run. Also used by `makiba up` after a stop of the base.
pub fn suspend(w: &StateWriter) -> Result<Vec<String>> {
    w.transaction(|w| {
        // The runs at work, and every run already suspended: their launches under way fail and
        // their workers' keys are revoked too.
        let ids: Vec<i64> = w
            .conn()
            .prepare(&format!(
                "SELECT id FROM runs r WHERE {AT_WORK} OR r.status = 'suspended' ORDER BY id"
            ))?
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        suspend_runs(w, &ids, "makiba down")?;
        let tasks: Vec<String> = w
            .conn()
            .prepare("SELECT task_id FROM runs WHERE status = 'suspended' ORDER BY id")?
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        w.conn().execute(
            &format!(
                "UPDATE org_sessions SET status = 'SUSPENDED', suspended_at = {NOW},
                   updated_at = {NOW}, resume_instructions = ?1, last_writer_at = {NOW}
                 WHERE id = 1"
            ),
            params![serde_json::json!({ "suspended": tasks }).to_string()],
        )?;
        Ok(tasks)
    })
}

/// Record the state, end this organization's terminals as `opts` says, stop the base if asked.
/// `makibad` must not be running (`main` stops it first).
pub fn run(dir: &Path, base: &dyn Base, opts: Options) -> std::result::Result<Summary, String> {
    let org = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let org = org.to_string_lossy().into_owned();
    crate::move_org::hold_shared(dir).map_err(|(_, e)| e)?;
    let w = StateWriter::open(&dir.join("state.db")).map_err(|e| e.to_string())?;
    let suspended = suspend(&w).map_err(|e| e.to_string())?;
    if opts.secretary {
        w.write(|| {
            w.conn().execute(
                &format!(
                    "UPDATE agents SET revoked_at = {NOW}
                     WHERE role = 'secretary' AND revoked_at IS NULL"
                ),
                [],
            )
        })
        .map_err(|e| e.to_string())?;
    }
    crate::daemon::curator::cut_off(&w).map_err(|e| e.to_string())?;
    let terminals = base
        .list()
        .map_err(|e| format!("cannot list the base's terminals: {e}"))?;
    let mut ended = Vec::new();
    for t in terminals {
        // Never a terminal without this organization's tag, whatever `list` returned.
        if t.tags.get(TAG_ORG) != Some(&org) {
            continue;
        }
        match t.tags.get(TAG_ROLE).map(String::as_str) {
            Some("worker" | "curator") => {}
            Some("secretary") if opts.secretary => {}
            _ => continue,
        }
        base.end(&t.id)
            .map_err(|e| format!("cannot end {:?}: {e}", t.name))?;
        ended.push(t.name);
    }
    if opts.stop_base {
        base.stop()
            .map_err(|e| format!("cannot stop the base: {e}"))?;
    }
    Ok(Summary { suspended, ended })
}

/// SIGTERM to the `makibad` holding the lock of `dir`, and wait until its process has ended and
/// the lock is free. The lock alone is not enough (Issue 2928): `makibad` lets it go before it
/// drops what else it holds, its door's port among it.
pub(crate) fn stop_daemon(dir: &Path) -> std::result::Result<bool, String> {
    let running = |d: &Path| crate::up::daemon_running(d).map_err(|(_, e)| e);
    if !running(dir)? {
        return Ok(false);
    }
    let pid: i32 = std::fs::read_to_string(dir.join("makibad.lock"))
        .ok()
        .and_then(|p| p.trim().parse().ok())
        .filter(|p| *p > 0)
        .ok_or("makibad holds its lock but its pid is not in the lock file")?;
    let until = Instant::now() + Duration::from_secs(20);
    let late = || format!("makibad (pid {pid}) is still running after 20 s");
    // Opened before the signal, so that the wait is for the process that has the pid now and not
    // for a later one that is given the same number.
    let process = exit::Watch::open(pid)
        .map_err(|e| format!("cannot watch makibad (pid {pid}) for its end: {e}"))?;
    // No process of that pid, or the lock let go meanwhile: nothing to signal.
    if let Some(process) = process {
        if running(dir)? {
            // SAFETY: a plain kill(2) of the pid makibad wrote into its own lock file.
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
        if !process
            .ended_by(until)
            .map_err(|e| format!("cannot wait for makibad (pid {pid}) to end: {e}"))?
        {
            return Err(late());
        }
    }
    while running(dir)? {
        if Instant::now() >= until {
            return Err(late());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(true)
}

/// The end of a process that is not this one's child: a pidfd on Linux, a kqueue's `NOTE_EXIT`
/// elsewhere. Either names the process itself, not its number, and counts one that has ended and
/// that its parent has not yet reaped as ended.
mod exit {
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::time::Instant;

    pub(super) struct Watch(OwnedFd);

    /// `None` for a call that failed because there is no such process.
    fn gone_or_error<T>() -> io::Result<Option<T>> {
        let e = io::Error::last_os_error();
        if e.raw_os_error() == Some(libc::ESRCH) {
            return Ok(None);
        }
        Err(e)
    }

    /// `call` with the time left until `until`, again when a signal interrupted it; whether it
    /// reported the event.
    fn wait(until: Instant, mut call: impl FnMut(std::time::Duration) -> i32) -> io::Result<bool> {
        loop {
            let n = call(until.saturating_duration_since(Instant::now()));
            if n >= 0 {
                return Ok(n > 0);
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
    }

    #[cfg(target_os = "linux")]
    impl Watch {
        pub(super) fn open(pid: i32) -> io::Result<Option<Watch>> {
            // SAFETY: pidfd_open(2) takes a pid and flags and returns a new descriptor or -1.
            let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
            if fd < 0 {
                return gone_or_error();
            }
            // SAFETY: a new descriptor that nothing else owns.
            Ok(Some(Watch(unsafe { OwnedFd::from_raw_fd(fd as i32) })))
        }

        pub(super) fn ended_by(&self, until: Instant) -> io::Result<bool> {
            let mut fd = libc::pollfd {
                fd: self.0.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            wait(until, |left| {
                let ms = left.as_millis() as libc::c_int;
                // SAFETY: one pollfd, owned by this frame.
                unsafe { libc::poll(&mut fd, 1, ms) }
            })
        }
    }

    #[cfg(not(target_os = "linux"))]
    impl Watch {
        pub(super) fn open(pid: i32) -> io::Result<Option<Watch>> {
            // SAFETY: kqueue(2) takes nothing and returns a new descriptor or -1.
            let fd = unsafe { libc::kqueue() };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: a new descriptor that nothing else owns.
            let queue = unsafe { OwnedFd::from_raw_fd(fd) };
            // SAFETY: a zeroed kevent is a valid value; the fields that matter are set below.
            let mut change: libc::kevent = unsafe { std::mem::zeroed() };
            change.ident = pid as libc::uintptr_t;
            change.filter = libc::EVFILT_PROC;
            change.flags = libc::EV_ADD;
            change.fflags = libc::NOTE_EXIT;
            // SAFETY: one change, no events asked for and no timeout.
            let n =
                unsafe { libc::kevent(fd, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
            if n < 0 {
                return gone_or_error();
            }
            Ok(Some(Watch(queue)))
        }

        pub(super) fn ended_by(&self, until: Instant) -> io::Result<bool> {
            // SAFETY: a zeroed kevent is a valid value for the kernel to write over.
            let mut event: libc::kevent = unsafe { std::mem::zeroed() };
            wait(until, |left| {
                let timeout = libc::timespec {
                    tv_sec: left.as_secs() as libc::time_t,
                    tv_nsec: left.subsec_nanos() as _,
                };
                // SAFETY: no changes, room for one event, and a timeout of this frame.
                unsafe {
                    libc::kevent(
                        self.0.as_raw_fd(),
                        std::ptr::null(),
                        0,
                        &mut event,
                        1,
                        &timeout,
                    )
                }
            })
        }
    }
}

/// `makiba down [--secretary] [--stop-base]`.
pub fn main(args: &[String]) -> ExitCode {
    let mut opts = Options::default();
    for a in args {
        match a.as_str() {
            "--secretary" => opts.secretary = true,
            "--stop-base" => opts.stop_base = true,
            _ => {
                eprint!("makiba: bad arguments for down\n{USAGE}");
                return ExitCode::from(ErrorKind::Usage.exit_code() as u8);
            }
        }
    }
    let fail = |kind: ErrorKind, message: String| {
        eprintln!("makiba: {}: {message}", kind.as_str());
        ExitCode::from(kind.exit_code() as u8)
    };
    if let Some(v) = crate::up::agent_variable() {
        return fail(
            ErrorKind::Denied,
            crate::up::agent_refusal(
                "makiba down",
                format!("{v} is set: run `makiba down` from the person's login shell"),
            ),
        );
    }
    let dir = crate::daemon::state_dir();
    // Issue 2614: no `makiba move` reads the ledger while this writes it.
    if let Err((kind, e)) = crate::move_org::hold_shared(&dir) {
        return fail(kind, e);
    }
    match stop_daemon(&dir) {
        Ok(true) => println!("makibad: stopped"),
        Ok(false) => println!("makibad: not running"),
        Err(e) => return fail(ErrorKind::Unavailable, e),
    }
    let base = crate::daemon::connect_base(&dir);
    match run(&dir, &*base, opts) {
        Ok(s) => {
            println!("suspended: {}", s.suspended.join(" "));
            println!("ended: {}", s.ended.join(" "));
            if opts.stop_base {
                println!("base: stopped");
            }
            ExitCode::SUCCESS
        }
        Err(e) => fail(ErrorKind::Unavailable, e),
    }
}
