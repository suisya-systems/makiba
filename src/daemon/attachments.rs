//! The files the person attaches for the secretary (Issue 1440). The base keeps an attached file
//! beside the receiving terminal, in a folder named by the terminal's id under
//! `base::attachments_root`, which every agent role's settings deny. This thread of `makibad`,
//! which runs outside any sandbox, copies each regular file found directly in the folder of a live
//! secretary terminal to `<state>/attachments/<terminal>/<name>`, which the secretary can read;
//! its launch settings name that folder as `MAKIBA_ATTACHMENTS`.
//!
//! It reads only those folders, never writes, renames or removes anything in the base's folder,
//! and copies only what it can tell is a regular file: a link, a folder or anything else is
//! skipped, the source is opened without following a link and checked again on the open handle,
//! and a file over `MAX_BYTES` is skipped. A copy is written under `attachments/.incoming/` and
//! renamed into place, so a name of the person's never meets a name of its own; what a stopped
//! copy left there is removed when the thread starts. A copy that exists is never written again.
//! It runs off the loop, at most `PER_PASS` copies a pass, so a slow copy delays nothing else.

use crate::base::Base;
use crate::spec::TAG_ORG;
use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The variable that names the copies' folder in the secretary's launch settings.
pub const ENV: &str = "MAKIBA_ATTACHMENTS";
/// How often the folders are looked at.
pub const EVERY: Duration = Duration::from_secs(2);
/// The largest file copied (the base takes at most 8 MB for one file).
pub const MAX_BYTES: u64 = 16 * 1024 * 1024;
/// The most copies made in one pass.
pub const PER_PASS: usize = 32;
/// The name of the secretary's terminals.
const SECRETARY: &str = crate::spec::AGENT_SECRETARY;
/// Where a copy is written before it is renamed into place.
const INCOMING: &str = ".incoming";

/// `<state>/attachments`, the folder the copies go to, absolute: the secretary reads it from its
/// own working folder, so a relative state folder is resolved against `makibad`'s.
pub fn dir(state: &Path) -> PathBuf {
    let to = state.join("attachments");
    std::path::absolute(&to).unwrap_or(to)
}

/// The thread that copies; dropping it stops and joins the thread.
pub struct Attachments {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Attachments {
    /// Start copying for the base session `session` into `dir(state)`. With no folder the base
    /// keeps attachments in (`base::attachments_root` is `None`), nothing is started.
    pub fn start(state: &Path, org: &str, session: &str, base: Arc<dyn Base>) -> Attachments {
        let stop = Arc::new(AtomicBool::new(false));
        let Some(root) = crate::base::attachments_root(session) else {
            eprintln!("makibad: no folder of attachments for the session {session:?}");
            return Attachments { stop, thread: None };
        };
        let to = dir(state);
        let org = org.to_string();
        let flag = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("attachments".into())
            .spawn(move || {
                let mut copier = Copier {
                    root,
                    to,
                    org,
                    logged: HashSet::new(),
                    next: 0,
                };
                copier.clear_incoming();
                while !flag.load(Ordering::SeqCst) {
                    copier.pass(base.as_ref());
                    let until = Instant::now() + EVERY;
                    while !flag.load(Ordering::SeqCst) && Instant::now() < until {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            });
        let thread = match thread {
            Ok(t) => Some(t),
            Err(e) => {
                eprintln!(
                    "makibad: the attachments thread did not start ({e}): no attachment is copied until the next start"
                );
                None
            }
        };
        Attachments { stop, thread }
    }
}

impl Drop for Attachments {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Copier {
    /// The base's folder of attachments, one folder per terminal id.
    root: PathBuf,
    /// `<state>/attachments`.
    to: PathBuf,
    /// The organization's tag on its terminals.
    org: String,
    /// The sources whose failure was logged, so each is logged once.
    logged: HashSet<PathBuf>,
    /// The next name under `.incoming`.
    next: u64,
}

/// A real folder: not a link, not missing.
fn real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

/// Make `p` (whose parent exists) as a folder of mode 0700, or take it when it is a real folder.
fn own_dir(p: &Path) -> io::Result<()> {
    match std::fs::DirBuilder::new().mode(0o700).create(p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && real_dir(p) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            Err(io::Error::other(format!("{} is not a folder", p.display())))
        }
        Err(e) => Err(e),
    }
}

impl Copier {
    /// Remove what a stopped copy left under `.incoming`.
    fn clear_incoming(&self) {
        let incoming = self.to.join(INCOMING);
        if !real_dir(&self.to) || !real_dir(&incoming) {
            return;
        }
        let Ok(entries) = std::fs::read_dir(&incoming) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            let gone = match std::fs::symlink_metadata(&p) {
                Ok(m) if m.is_dir() => std::fs::remove_dir_all(&p),
                _ => std::fs::remove_file(&p),
            };
            if let Err(e) = gone {
                eprintln!("makibad: {}: {e}", p.display());
            }
        }
    }

    /// One pass: the folder of each live secretary terminal of this organization (a terminal the
    /// base keeps after its program ended is not alive, and is skipped).
    fn pass(&mut self, base: &dyn Base) {
        let Ok(terminals) = base.list() else {
            return;
        };
        if !real_dir(&self.root) {
            return;
        }
        let mut left = PER_PASS;
        let org = self.org.clone();
        let ours = terminals
            .iter()
            .filter(|t| t.alive && t.name == SECRETARY && t.tags.get(TAG_ORG) == Some(&org));
        for t in ours {
            let id = &t.id.0;
            if !crate::base::is_plain_name(id) {
                continue;
            }
            let from = self.root.join(id);
            if !real_dir(&from) {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&from) else {
                continue;
            };
            for e in entries.flatten() {
                if left == 0 {
                    return;
                }
                let name = e.file_name();
                let source = from.join(&name);
                let target = self.to.join(id).join(&name);
                if std::fs::symlink_metadata(&target).is_ok() {
                    continue;
                }
                if !std::fs::symlink_metadata(&source).is_ok_and(|m| m.file_type().is_file()) {
                    continue;
                }
                match self.copy(&source, id, &target) {
                    Ok(true) => left -= 1,
                    Ok(false) => {}
                    Err(why) => {
                        if self.logged.insert(source.clone()) {
                            eprintln!(
                                "makibad: the attachment {} was not copied: {why}",
                                source.display()
                            );
                        }
                    }
                }
            }
        }
    }

    /// Copy the regular file `source` to `target` in the folder of terminal `id`; `false` when it
    /// turns out not to be a regular file.
    fn copy(&mut self, source: &Path, id: &str, target: &Path) -> io::Result<bool> {
        let mut src = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(source)?;
        let meta = src.metadata()?;
        if !meta.file_type().is_file() {
            return Ok(false);
        }
        if meta.len() > MAX_BYTES {
            return Err(io::Error::other(format!(
                "it is {} bytes, over {MAX_BYTES}",
                meta.len()
            )));
        }
        own_dir(&self.to)?;
        let incoming = self.to.join(INCOMING);
        own_dir(&incoming)?;
        own_dir(&self.to.join(id))?;
        self.next += 1;
        let part = incoming.join(format!("{}-{}", std::process::id(), self.next));
        let written = (|| {
            let mut out = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&part)?;
            let mut bytes = Vec::new();
            (&mut src).take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > MAX_BYTES {
                return Err(io::Error::other(format!("it grew over {MAX_BYTES} bytes")));
            }
            out.write_all(&bytes)?;
            out.sync_all()?;
            drop(out);
            if std::fs::symlink_metadata(target).is_ok() {
                return Err(io::Error::other("its copy appeared meanwhile"));
            }
            std::fs::rename(&part, target)
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        written.map(|()| true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relative_state_folder_gives_an_absolute_folder_of_copies() {
        let got = dir(Path::new("rel/state"));
        assert!(got.is_absolute(), "{}", got.display());
        assert_eq!(
            got,
            std::env::current_dir()
                .unwrap()
                .join("rel/state/attachments")
        );
        assert_eq!(
            dir(Path::new("/s/state")),
            PathBuf::from("/s/state/attachments")
        );
    }

    /// A secretary terminal is copied for only while its program runs and only when it is of this
    /// organization: one the base keeps after its program ended, and another organization's, are
    /// skipped.
    #[test]
    fn only_a_live_secretary_terminal_of_this_organization_is_copied_for() {
        use crate::base::stub::Stub;
        use crate::base::{LaunchSpec, TerminalRef};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("files");
        let to = tmp.path().join("state").join("attachments");
        std::fs::create_dir(tmp.path().join("state")).unwrap();
        let launch = |base: &Stub, name: &str, org: &str| {
            let spec = LaunchSpec {
                argv: vec!["true".into()],
                cwd: tmp.path().to_path_buf(),
                name: name.into(),
                tags: [(TAG_ORG.to_string(), org.to_string())].into(),
                env: Default::default(),
                unset: vec![],
            };
            let id = base.launch(&spec).unwrap();
            std::fs::create_dir_all(root.join(&id.0)).unwrap();
            std::fs::write(root.join(&id.0).join("shot.png"), b"bytes").unwrap();
            id
        };
        let copied = |base: &Stub, id: &TerminalRef| {
            let mut c = Copier {
                root: root.clone(),
                to: to.clone(),
                org: "o".into(),
                logged: HashSet::new(),
                next: 0,
            };
            c.pass(base);
            to.join(&id.0).join("shot.png").is_file()
        };
        let live = Stub::new();
        let id = launch(&live, SECRETARY, "o");
        assert!(
            copied(&live, &id),
            "the live secretary of this organization"
        );
        std::fs::remove_dir_all(&to).unwrap();
        live.exit(&id, 0);
        assert!(!copied(&live, &id), "a secretary whose program ended");
        let other = Stub::new();
        let id = launch(&other, SECRETARY, "another");
        assert!(!copied(&other, &id), "another organization's secretary");
        let worker = Stub::new();
        let id = launch(&worker, "w-task", "o");
        assert!(
            !copied(&worker, &id),
            "a terminal that is not the secretary"
        );
    }
}
