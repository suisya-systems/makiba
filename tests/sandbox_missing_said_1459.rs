//! Issue 1459: every agent runs in Claude Code's sandbox, which on Linux needs `bwrap` and `socat`
//! and does not start without them. `makiba up`, and `makiba status` while the secretary is gone,
//! name in one line which of the two the shell's `PATH` does not hold. `PATH` here is one folder
//! of the test's own, so what the host has installed decides nothing.
#![cfg(target_os = "linux")]

mod common;

use common::makibad;
use makiba::db::writer::StateWriter;
use std::fs::{self, File, OpenOptions};
use std::path::PathBuf;
use std::process::{Command, Output};

const BWRAP: &str = "bwrap (package bubblewrap)";
const SOCAT: &str = "socat (package socat)";

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// The lines about the sandbox in `said`.
fn sandbox_lines(said: &str) -> Vec<&str> {
    said.lines()
        .filter(|l| l.starts_with("sandbox: "))
        .collect()
}

/// The program `name` of this test's own `PATH`.
fn real(name: &str) -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|d| d.join(name))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("no {name} on PATH"))
}

/// An organization's folders, and the one folder of `PATH`: a stand-in `claude`, the host's git,
/// and a stand-in for each of `programs`.
struct Host {
    root: tempfile::TempDir,
}

impl Host {
    fn new(programs: &[&str]) -> Host {
        let h = Host {
            root: tempfile::tempdir().unwrap(),
        };
        fs::create_dir_all(h.path("bin")).unwrap();
        fs::create_dir_all(h.state()).unwrap();
        let (a, b, c) = makiba::agents::version::LOWEST;
        common::exe::write(
            &h.path("bin/claude"),
            format!("#!/bin/sh\necho '{a}.{b}.{c} (Claude Code)'\n"),
        );
        common::exe::write(&h.path("hc"), "#!/bin/sh\nexit 0\n");
        std::os::unix::fs::symlink(real("git"), h.path("bin/git")).unwrap();
        for p in programs {
            common::exe::write(&h.path("bin").join(p), "#!/bin/sh\nexit 0\n");
        }
        h
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.path().join(p)
    }

    fn state(&self) -> PathBuf {
        self.path("state/makiba")
    }

    fn env(&self, c: &mut Command) {
        c.env_clear()
            .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(self.root.path()))
            .env("PATH", self.path("bin"))
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("HC_BIN", self.path("hc"))
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0");
    }

    /// `makiba up`, run to its end beside a held `makibad.lock`, so that it starts no makibad.
    fn up(&self) -> String {
        let lock: File = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(self.state().join("makibad.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        let mut c = makibad::up(self.root.path());
        c.arg("--no-secretary").with(|c| self.env(c));
        let out = c.output().unwrap();
        let said = text(&out);
        assert!(out.status.success(), "{said}");
        // `up` went on to its end.
        assert!(said.contains("makibad: already running"), "{said}");
        said
    }

    /// A ledger with a heartbeat and one launch of the secretary at `stage`.
    fn ledger(&self, stage: &str) -> StateWriter {
        let w = StateWriter::open(&self.state().join("state.db")).unwrap();
        w.conn()
            .execute_batch(&format!(
                "INSERT INTO dispatcher (id, pid, started_at, heartbeat_at)
                 VALUES (1, 1, strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                         strftime('%Y-%m-%dT%H:%M:%fZ','now'));
                 INSERT INTO run_launch (role, spawn_id, agent, brief, worktree, stage)
                 VALUES ('secretary', 's1', 'claude_code', 'b', '/w', '{stage}');"
            ))
            .unwrap();
        w
    }

    fn status(&self) -> String {
        let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
        c.arg("status");
        self.env(&mut c);
        text(&c.output().unwrap())
    }
}

/// The line that follows the `secretary:` line, which must start with `state`.
fn after_secretary<'a>(said: &'a str, state: &str) -> &'a str {
    let mut lines = said.lines();
    let found = lines
        .find(|l| l.starts_with("secretary: "))
        .unwrap_or_else(|| panic!("no secretary line:\n{said}"));
    assert!(found.starts_with(state), "{said}");
    lines.next().unwrap_or("")
}

fn names_both(line: &str, said: &str) {
    assert!(line.starts_with("sandbox: "), "{said}");
    assert!(line.contains(BWRAP) && line.contains(SOCAT), "{said}");
    assert!(line.contains("run makiba up"), "{said}");
}

#[test]
fn up_names_the_programs_the_sandbox_needs_and_goes_on() {
    let said = Host::new(&[]).up();
    let lines = sandbox_lines(&said);
    assert_eq!(lines.len(), 1, "{said}");
    names_both(lines[0], &said);

    let said = Host::new(&["bwrap", "socat"]).up();
    assert!(sandbox_lines(&said).is_empty(), "{said}");
}

#[test]
fn up_names_only_the_program_that_is_missing() {
    for (there, missing, found) in [("socat", BWRAP, SOCAT), ("bwrap", SOCAT, BWRAP)] {
        let said = Host::new(&[there]).up();
        let lines = sandbox_lines(&said);
        assert_eq!(lines.len(), 1, "{said}");
        assert!(lines[0].contains(missing), "{said}");
        assert!(!lines[0].contains(found), "{said}");
    }
}

/// A file that cannot be run is no program.
#[test]
fn up_counts_a_file_that_cannot_run_as_missing() {
    let h = Host::new(&["socat"]);
    fs::write(h.path("bin/bwrap"), "").unwrap();
    let said = h.up();
    let lines = sandbox_lines(&said);
    assert_eq!(lines.len(), 1, "{said}");
    assert!(lines[0].contains(BWRAP), "{said}");
}

#[test]
fn status_names_them_while_the_secretary_is_gone_and_relaunched() {
    let gone = "secretary: gone; makibad relaunches it";
    let h = Host::new(&[]);
    h.ledger("failed");
    let said = h.status();
    names_both(after_secretary(&said, gone), &said);
    assert_eq!(sandbox_lines(&said).len(), 1, "{said}");

    // Both programs there: the secretary is gone for another cause.
    let h = Host::new(&["bwrap", "socat"]);
    h.ledger("failed");
    let said = h.status();
    after_secretary(&said, gone);
    assert!(sandbox_lines(&said).is_empty(), "{said}");

    // A secretary that runs needs no line.
    let h = Host::new(&[]);
    h.ledger("verified");
    let said = h.status();
    after_secretary(&said, "secretary: verified");
    assert!(sandbox_lines(&said).is_empty(), "{said}");
}

#[test]
fn status_names_them_once_the_relaunches_stopped() {
    let h = Host::new(&[]);
    stop_relaunches(&h.ledger("failed"));
    let said = h.status();
    names_both(
        after_secretary(&said, "secretary: gone: relaunched twice in 10 minutes"),
        &said,
    );
}

/// makibad's refused relaunch, received after the newest launch.
fn stop_relaunches(w: &StateWriter) {
    w.conn()
        .execute(
            "INSERT INTO commands (actor, verb, args_json, status, received_at)
             VALUES ('makibad', 'renew', '{}', 'rejected',
                     strftime('%Y-%m-%dT%H:%M:%fZ','now','+1 second'))",
            [],
        )
        .unwrap();
}
