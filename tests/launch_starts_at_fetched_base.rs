//! Issue 1184: a code run's branch starts at the newest `origin/<default branch>` the project's
//! clone has fetched (`refs/remotes/origin/<branch>`), not at the clone's local default branch,
//! which only the verb `project` moves. The clone's local `main` is left behind its fetched
//! `origin/main`; a code launch, one-off or dispatched by a range with no landings, is prepared
//! and its workplace's `HEAD` is the fetched tip, while the clone's local `main` stays where it
//! was.
//!
//! `makibad` runs as its own process (`MAKIBA_DOOR=none`, the stand-in base, the `fake` agent).
//! The remote is a local bare repository: no network.

mod common;

use common::makibad;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A `makibad` that is killed when the test ends, so a failed test leaves nothing running.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The clone `repos/p` whose local `main` is at `first` while its `refs/remotes/origin/main`
/// is at `second` (pushed from another clone and fetched); a state folder with a queued code
/// run of `task` and its `planned` launch.
struct Org {
    _dir: tempfile::TempDir,
    root: PathBuf,
    clone: PathBuf,
    task: &'static str,
    first: String,
    second: String,
}

impl Org {
    /// `range`: the run carries a `belt_dispatched` with no landings, as a range's dispatch of
    /// an Issue with no dependency writes it.
    fn new(task: &'static str, range: bool) -> Org {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let clone = root.join("repos/p");
        std::fs::create_dir_all(&clone).unwrap();
        std::fs::write(clone.join("README.md"), "readme\n").unwrap();
        git(&clone, &["init", "-q", "-b", "main"]);
        git(&clone, &["add", "README.md"]);
        git(&clone, &["commit", "-q", "-m", "first"]);
        let first = git(&clone, &["rev-parse", "HEAD"]);
        let origin = root.join("origin.git");
        git(
            &root,
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                &origin.to_string_lossy(),
            ],
        );
        git(
            &clone,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&clone, &["push", "-q", "origin", "main"]);
        git(&clone, &["fetch", "-q", "origin"]);
        // Another clone lands a commit at origin; the project clone fetches it, and its local
        // `main` stays behind, as only the verb `project` would move it.
        let other = root.join("other");
        git(
            &root,
            &[
                "clone",
                "-q",
                &origin.to_string_lossy(),
                &other.to_string_lossy(),
            ],
        );
        std::fs::write(other.join("landed.txt"), "landed\n").unwrap();
        git(&other, &["add", "landed.txt"]);
        git(&other, &["commit", "-q", "-m", "second"]);
        git(&other, &["push", "-q", "origin", "main"]);
        let second = git(&other, &["rev-parse", "HEAD"]);
        git(&clone, &["fetch", "-q", "origin"]);
        assert_eq!(
            git(&clone, &["rev-parse", "refs/remotes/origin/main"]),
            second
        );
        assert_eq!(git(&clone, &["rev-parse", "refs/heads/main"]), first);

        std::fs::create_dir_all(root.join("tmp")).unwrap();
        let state = root.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        w.ensure_project("p", None, None).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("queued"),
            ..Default::default()
        })
        .unwrap();
        if range {
            let payload = json!({"landed": []});
            w.append_event(&NewEvent {
                kind: "belt_dispatched",
                actor: Some("makibad"),
                payload: Some(&payload),
                occurred_at: None,
                run_task_id: Some(task),
                project_slug: Some("p"),
                workstream_slug: None,
            })
            .unwrap();
        }
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, 'code', 'fake', 'b', ?3)",
                rusqlite::params![
                    task,
                    format!("spawn-{task}"),
                    root.join("workers/p").join(task).to_string_lossy()
                ],
            )
            .unwrap();
        Org {
            _dir: dir,
            root,
            clone,
            task,
            first,
            second,
        }
    }

    fn state(&self) -> PathBuf {
        self.root.join("state")
    }

    fn start(&self) -> Daemon {
        Daemon(
            makibad::daemon(&self.root)
                .env("MAKIBA_STATE_DIR", self.state())
                .env("MAKIBA_DOOR", "none")
                .env("MAKIBA_PORT", "0")
                .env("MAKIBA_PERSON_KEY", self.root.join("key/person.key"))
                .env("MAKIBA_BASE", "stub")
                .env("MAKIBA_WORKERS_DIR", self.root.join("workers"))
                .env("MAKIBA_REPOS_DIR", self.root.join("repos"))
                .env("MAKIBA_DOCS_DIR", self.root.join("docs"))
                .env("TMPDIR", self.root.join("tmp"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }

    fn conn(&self) -> Connection {
        let c = Connection::open_with_flags(
            self.state().join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        c.busy_timeout(Duration::from_secs(5)).unwrap();
        c
    }

    /// Wait until the launch is past `worktree_ready`'s write; its workplace.
    fn prepared(&self) -> PathBuf {
        let until = Instant::now() + WAIT;
        loop {
            let (stage, worktree, why): (String, String, Option<String>) = self
                .conn()
                .query_row(
                    "SELECT stage, worktree, failed_reason FROM run_launch
                     WHERE run_id = (SELECT id FROM runs WHERE task_id = ?1)",
                    [self.task],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert!(stage != "failed", "the launch failed: {why:?}");
            if stage != "planned" {
                return PathBuf::from(worktree);
            }
            assert!(Instant::now() < until, "still {stage}");
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// The launch's branch starts at the fetched `origin/main`, and the clone's local `main`
    /// is not moved.
    fn check(&self) {
        let _d = self.start();
        let wt = self.prepared();
        assert_eq!(
            git(&wt, &["symbolic-ref", "--short", "HEAD"]),
            format!("makiba/{}", self.task)
        );
        let head = git(&wt, &["rev-parse", "HEAD"]);
        assert_eq!(
            head, self.second,
            "the run's branch starts at {head}, not at the clone's fetched origin/main {} (the local main is {})",
            self.second, self.first
        );
        assert_eq!(
            git(&self.clone, &["rev-parse", "refs/heads/main"]),
            self.first,
            "makibad moved the clone's local main"
        );
    }
}

#[test]
fn a_one_off_code_launch_starts_at_the_fetched_origin_tip() {
    Org::new("fetched1", false).check();
}

#[test]
fn a_range_code_launch_without_landings_starts_at_the_fetched_origin_tip() {
    Org::new("fetched2", true).check();
}
