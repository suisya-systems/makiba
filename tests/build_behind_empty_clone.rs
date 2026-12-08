//! Issue 1696: a clone made while its repository was empty holds no commit, so it cannot show that
//! the repository is no fork of the build's. When its fetch fails, no other project is taken as the
//! only holder of the build.
//!
//! The pass is driven as in tests/build_behind_unfetched.rs: in a child process, so that its log
//! can be read; the second scan's line is the mark that the first one's result is written.

use makiba::daemon::behind::Behind;
use makiba::db::writer::StateWriter;
use rusqlite::Connection;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The folder of the fixture, set for the child alone.
const ROOT_ENV: &str = "T1696_EMPTY_ROOT";
/// A hang watchdog: the wait is on a line the pass writes.
const WAIT: Duration = Duration::from_secs(60);

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The child: the pass over the fixture's projects until the parent kills it.
#[test]
fn child_runs_the_pass() {
    let Some(root) = std::env::var_os(ROOT_ENV).map(PathBuf::from) else {
        return;
    };
    let w = StateWriter::open(&root.join("state.db")).unwrap();
    let mut behind = Behind::from_env(root.join("repos"));
    let until = Instant::now() + WAIT;
    while Instant::now() < until {
        behind.pass(&w).unwrap();
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_clone_without_a_commit_may_be_a_fork() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let (origin, repos) = (root.join("origin"), root.join("repos"));
    for d in [&origin, &repos, &root.join("empty")] {
        std::fs::create_dir_all(d).unwrap();
    }
    git(&origin, &["init", "-q", "-b", "main"]);
    std::fs::write(origin.join("README.md"), "base").unwrap();
    git(&origin, &["add", "README.md"]);
    git(&origin, &["commit", "-q", "-m", "base"]);
    let build = git(&origin, &["rev-parse", "HEAD"]);
    git(&repos, &["clone", "-q", origin.to_str().unwrap(), "p"]);
    git(&root.join("empty"), &["init", "-q", "--bare", "-b", "main"]);
    git(
        &repos,
        &["clone", "-q", root.join("empty").to_str().unwrap(), "fork"],
    );
    // What the empty repository received since cannot be read: its origin is gone.
    let gone = root.join("gone");
    git(
        &repos.join("fork"),
        &["remote", "set-url", "origin", gone.to_str().unwrap()],
    );
    {
        let w = StateWriter::open(&root.join("state.db")).unwrap();
        for slug in ["p", "fork"] {
            w.ensure_project(slug, None, None).unwrap();
        }
    }

    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_runs_the_pass", "--nocapture"])
        .env(ROOT_ENV, &root)
        .env("MAKIBA_BUILD_COMMIT", &build)
        .env("MAKIBA_BUILD_BEHIND_INTERVAL_MS", "0")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mark = "the fetch of main of fork failed";
    let mut log = String::new();
    let mut seen = 0;
    for line in BufReader::new(child.stderr.take().unwrap()).lines() {
        let line = line.unwrap();
        log.push_str(&line);
        log.push('\n');
        seen += usize::from(line.contains(mark));
        if seen == 2 {
            break;
        }
    }
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(seen, 2, "no second line with {mark:?} in the log:\n{log}");
    let c = Connection::open(root.join("state.db")).unwrap();
    c.busy_timeout(Duration::from_secs(30)).unwrap();
    let written: i64 = c
        .query_row(
            "SELECT count(*) FROM events WHERE kind = 'build_behind'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(written, 0, "p was taken as the only one:\n{log}");
}
