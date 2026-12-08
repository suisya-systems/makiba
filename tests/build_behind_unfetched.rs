//! Issue 1696: one project whose fetch fails stopped the build-behind watch (Issue 735) for all,
//! with no event, no notice and no log line.
//!
//! A project with no history in common with the build (one whose origin is gone, one
//! whose default branch is not at origin) is left out: `build_behind` of the project that holds the
//! build is still written, and the log names each failed fetch. A fork of the build's repository
//! that cannot be fetched may hold the build too: nothing is written, and the log says that nothing
//! is compared. The same when the clone that holds the build is shallow, which cannot show the first
//! commits of its history. When the build's own project can no longer be fetched, the record
//! written before stays and the log says that nothing is compared.
//!
//! The pass is driven alone (`Behind::pass`), in a child process of this test binary so that its
//! log, makibad's stderr, can be read. Scans follow each other with no pause: a second scan starts
//! only after the first one's result is written, so the second scan's line is the mark that the
//! first is done. The clones have local repositories as their origins. No network, no socket.

use makiba::daemon::behind::Behind;
use makiba::db::writer::StateWriter;
use rusqlite::Connection;
use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The folder of the fixture, set for the child alone.
const ROOT_ENV: &str = "T1696_ROOT";
/// A hang watchdog: every wait is on a line the pass writes.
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

/// A repository `origins/<name>` with one commit of its own, and its clone `repos/<name>`.
fn project(root: &Path, name: &str) {
    let origin = root.join("origins").join(name);
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "-q", "-b", "main"]);
    std::fs::write(origin.join("README.md"), name).unwrap();
    git(&origin, &["add", "README.md"]);
    git(&origin, &["commit", "-q", "-m", name]);
    clone(root, &origin, name);
}

fn clone(root: &Path, from: &Path, name: &str) {
    git(
        &root.join("repos"),
        &["clone", "-q", from.to_str().unwrap(), name],
    );
}

/// The clone's origin is moved to a folder that is not there.
fn unreachable(root: &Path, name: &str) {
    let gone = root.join("gone");
    git(
        &root.join("repos").join(name),
        &["remote", "set-url", "origin", gone.to_str().unwrap()],
    );
}

/// The fixture's folder with its database and the project `p`, and `p`'s first commit: the build.
fn fixture() -> (tempfile::TempDir, PathBuf, String) {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    for d in ["repos", "origins"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    project(&root, "p");
    let build = git(&root.join("origins").join("p"), &["rev-parse", "HEAD"]);
    (tmp, root, build)
}

fn register(root: &Path, slugs: &[&str]) {
    let w = StateWriter::open(&root.join("state.db")).unwrap();
    for slug in slugs {
        w.ensure_project(slug, None, None).unwrap();
    }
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

/// The child that runs the pass over the fixture's projects, built at `build`.
fn pass_child(root: &Path, build: &str) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_runs_the_pass", "--nocapture"])
        .env(ROOT_ENV, root)
        .env("MAKIBA_BUILD_COMMIT", build)
        .env("MAKIBA_BUILD_BEHIND_INTERVAL_MS", "0")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// The child's stderr up to the second line that holds `mark`; the child is killed then.
fn log_until_second(mut child: Child, mark: &str) -> String {
    let mut log = String::new();
    let mut seen = 0;
    // Ends at the child's own watchdog when the line never comes.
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
    log
}

/// The payloads of the `build_behind` events.
fn written(root: &Path) -> Vec<Value> {
    let c = Connection::open(root.join("state.db")).unwrap();
    c.busy_timeout(Duration::from_secs(30)).unwrap();
    let mut q = c
        .prepare("SELECT payload_json FROM events WHERE kind = 'build_behind' ORDER BY id")
        .unwrap();
    q.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|p| serde_json::from_str(&p.unwrap()).unwrap())
        .collect()
}

#[test]
fn an_unrelated_project_that_cannot_be_fetched_does_not_stop_the_watch() {
    let (_tmp, root, build) = fixture();
    project(&root, "away");
    unreachable(&root, "away");
    project(&root, "nobranch");
    register(&root, &["away", "nobranch", "p"]);
    {
        let c = Connection::open(root.join("state.db")).unwrap();
        c.execute(
            "UPDATE projects SET default_branch = 'absent' WHERE slug = 'nobranch'",
            [],
        )
        .unwrap();
    }
    let log = log_until_second(
        pass_child(&root, &build),
        "the fetch of main of away failed",
    );
    assert!(
        log.contains("the fetch of absent of nobranch failed"),
        "{log}"
    );
    assert!(!log.contains("nothing is compared"), "{log}");
    let all = written(&root);
    assert_eq!(all.len(), 1, "{all:?}\n{log}");
    assert_eq!(all[0]["project"], "p", "{all:?}");
    assert_eq!(all[0]["tip"], *build, "{all:?}");
}

#[test]
fn a_fork_that_cannot_be_fetched_stops_the_comparison_and_the_log_says_so() {
    let (_tmp, root, build) = fixture();
    clone(&root, &root.join("origins").join("p"), "fork");
    unreachable(&root, "fork");
    register(&root, &["p", "fork"]);
    let log = log_until_second(
        pass_child(&root, &build),
        "nothing is compared: fork may hold the build",
    );
    assert!(log.contains("the fetch of main of fork failed"), "{log}");
    let all = written(&root);
    assert!(all.is_empty(), "p was taken as the only one: {all:?}");
}

/// The fork was cloned before the build's commit, and the holder's clone is shallow at it: the
/// holder's "first commit" is then one the fork never had, which shows nothing.
#[test]
fn a_shallow_holder_does_not_show_that_a_failed_project_is_no_fork() {
    let (_tmp, root, _) = fixture();
    let origin = root.join("origins").join("p");
    clone(&root, &origin, "fork");
    unreachable(&root, "fork");
    std::fs::write(origin.join("README.md"), "later").unwrap();
    git(&origin, &["commit", "-q", "-a", "-m", "later"]);
    let build = git(&origin, &["rev-parse", "HEAD"]);
    std::fs::remove_dir_all(root.join("repos").join("p")).unwrap();
    let url = format!("file://{}", origin.display());
    git(
        &root.join("repos"),
        &["clone", "-q", "--depth", "1", &url, "p"],
    );
    register(&root, &["p", "fork"]);
    let log = log_until_second(
        pass_child(&root, &build),
        "nothing is compared: fork may hold the build",
    );
    let all = written(&root);
    assert!(
        all.is_empty(),
        "p was taken as the only one: {all:?}\n{log}"
    );
}

#[test]
fn a_holder_that_can_no_longer_be_fetched_keeps_the_record_and_the_log_says_so() {
    let (_tmp, root, build) = fixture();
    register(&root, &["p"]);
    let child = pass_child(&root, &build);
    let until = Instant::now() + WAIT;
    while written(&root).is_empty() {
        assert!(Instant::now() < until, "no build_behind was written");
        std::thread::sleep(Duration::from_millis(20));
    }
    unreachable(&root, "p");
    let log = log_until_second(child, "nothing is compared: p may hold the build");
    let all = written(&root);
    assert_eq!(all.len(), 1, "{all:?}\n{log}");
    assert_eq!(all[0]["project"], "p", "{all:?}");
}
