//! Issue 1054: a symbolic link at the secretary's memory folder `<state>/memory/<slug>` or at its
//! parent `<state>/memory` is refused before anything is written there or added to the settings.
//! The launch goes on as before: the settings `makibad` writes for the secretary give no
//! `sandbox.filesystem.allowWrite` entry at, under or above the link or the folder it points to,
//! no `autoMemoryDirectory` and no `MAKIBA_SECRETARY_MEMORY` in a hook's command; `makibad` says
//! on standard error that the memory folder is a link and stays read-only; and nothing is
//! written through the link (the first copy of the old memory folder included).
//!
//! `makibad` runs as its own process (`MAKIBA_BASE=stub`, `MAKIBA_DOOR=none`, the `fake` agent,
//! `CLAUDE_CONFIG_DIR` set to a scratch folder `claude/`), its standard error sent to a file. The
//! test waits on the launch's recorded stage; the time cap is only a hang watchdog.

mod common;

use common::makibad;
use makiba::daemon::launch::add_launch;
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(30);

/// The start of the line `makibad` writes when the memory folder stays read-only.
const LINE: &str = "makibad: the secretary's memory folder: ";

/// A `makibad` that is killed when the test ends, so a failed test leaves nothing running.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Claude Code's project folder name for a path: every character that is not an ASCII letter or
/// digit becomes `-`.
fn slug(p: &Path) -> String {
    p.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// A settings path as the sandbox reads it: `~/` is the home folder; an existing path resolved.
fn resolved(entry: &str) -> PathBuf {
    let p = match entry.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(rest),
        None => PathBuf::from(entry),
    };
    std::fs::canonicalize(&p).unwrap_or(p)
}

/// Where the link is put.
enum Link {
    /// `<state>/memory/<slug>` is the link.
    Folder,
    /// `<state>/memory` is the link.
    Parent,
}

/// What one launch left: its scratch root, the link, the settings and the standard error.
struct Seen {
    _dir: tempfile::TempDir,
    root: PathBuf,
    link: PathBuf,
    settings: Value,
    text: String,
    stderr: String,
}

impl Seen {
    fn elsewhere(&self) -> PathBuf {
        self.root.join("elsewhere")
    }

    fn list(&self, at: &[&str]) -> Vec<String> {
        let mut v = &self.settings;
        for k in at {
            v = &v[*k];
        }
        v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|e| e.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Make the organization with the link of `kind` in place, start `makibad`, wait until the
/// secretary's launch is past `worktree_ready`, and read what it left.
fn launch(kind: Link) -> Seen {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    for f in [
        "state",
        "tmp",
        "share",
        "secretary",
        "claude",
        "workers",
        "docs",
        "repos",
        "elsewhere",
    ] {
        std::fs::create_dir_all(root.join(f)).unwrap();
    }
    let state = root.join("state");
    let secretary = root.join("secretary");
    let elsewhere = root.join("elsewhere");
    // The memory Claude Code kept before Issue 1056, so the first copy would run.
    let old = root
        .join("claude/projects")
        .join(slug(&secretary))
        .join("memory");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("MEMORY.md"), "- [A fact](a-fact.md)\n").unwrap();
    let link = match kind {
        Link::Folder => {
            std::fs::create_dir_all(state.join("memory")).unwrap();
            state.join("memory").join(slug(&secretary))
        }
        Link::Parent => state.join("memory"),
    };
    std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
    let spawn = {
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        add_launch(&w, Role::Secretary, &secretary, "the brief", None, "fake").unwrap()
    };
    let stderr_path = root.join("makibad.stderr");
    let daemon = Daemon(
        makibad::daemon(&root)
            .env("MAKIBA_STATE_DIR", &state)
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_PERSON_KEY", root.join("key/person.key"))
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_SHARE_DIR", root.join("share"))
            .env("MAKIBA_WORKERS_DIR", root.join("workers"))
            .env("MAKIBA_REPOS_DIR", root.join("repos"))
            .env("MAKIBA_DOCS_DIR", root.join("docs"))
            .env("CLAUDE_CONFIG_DIR", root.join("claude"))
            .env("TMPDIR", root.join("tmp"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&stderr_path).unwrap())
            .spawn()
            .unwrap(),
    );
    let until = Instant::now() + WAIT;
    loop {
        let c =
            Connection::open_with_flags(state.join("state.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        c.busy_timeout(Duration::from_secs(5)).unwrap();
        let (stage, why): (String, Option<String>) = c
            .query_row(
                "SELECT stage, failed_reason FROM run_launch WHERE spawn_id = ?1",
                [&spawn],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(stage != "failed", "the secretary's launch failed: {why:?}");
        if !matches!(stage.as_str(), "planned" | "worktree_ready") {
            break;
        }
        assert!(
            Instant::now() < until,
            "the secretary's launch is still {stage}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    drop(daemon);
    let path = state.join(format!("settings/secretary-{spawn}.json"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    Seen {
        settings: serde_json::from_str(&text).unwrap(),
        text,
        stderr: std::fs::read_to_string(&stderr_path).unwrap(),
        _dir: dir,
        root,
        link,
    }
}

/// Every assertion of Issue 1054 on what one launch left.
fn refused(seen: &Seen) {
    let elsewhere = seen.elsewhere();
    let guarded = [seen.link.clone(), elsewhere.clone()];
    for entry in seen.list(&["sandbox", "filesystem", "allowWrite"]) {
        for e in [PathBuf::from(&entry), resolved(&entry)] {
            for g in &guarded {
                assert!(
                    !e.starts_with(g) && !g.starts_with(&e),
                    "allowWrite {entry} reaches {}: {}",
                    g.display(),
                    seen.text
                );
            }
        }
    }
    assert!(
        seen.settings.get("autoMemoryDirectory").is_none(),
        "the settings name a memory folder: {}",
        seen.text
    );
    assert!(
        !seen.text.contains("MAKIBA_SECRETARY_MEMORY"),
        "a hook's command names a memory folder: {}",
        seen.text
    );
    let link = seen.link.display().to_string();
    assert!(
        seen.stderr.lines().any(|l| l.starts_with(LINE)
            && l.contains(&link)
            && l.contains("is a link")
            && l.ends_with("it stays read-only")),
        "makibad did not say the memory folder {link} is a link and stays read-only:\n{}",
        seen.stderr
    );
    let written: Vec<_> = std::fs::read_dir(&elsewhere)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(
        written.is_empty(),
        "makibad wrote through the link into {}: {written:?}",
        elsewhere.display()
    );
}

#[test]
fn memory_folder_link_is_refused() {
    refused(&launch(Link::Folder));
}

#[test]
fn memory_parent_link_is_refused() {
    refused(&launch(Link::Parent));
}
