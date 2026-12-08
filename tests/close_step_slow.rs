//! Issue 725: a close times each step of its pass and says a slow one, so a stopped tick names the
//! step that held it.
//!
//! A step of a close's pass (ending the terminals, the unsaved and unpushed checks, keep, each
//! take-out, `git worktree prune`, each launch's temporary take-out, the settings file delete) of
//! `SLOW_PASS` (1 s) or longer writes one line to `makibad.log`:
//! `makibad: close of <task>: <step> took <n> s`. A quicker step writes nothing.
//!
//! How long a step the test does not hold takes is the runner's speed: on a loaded one `keep` has
//! taken over 1 s and written its own line (Issue 1689). So no test here counts the lines of such
//! steps; every line written must read the threshold or more. The line gives one decimal, so a
//! line wrongly written for a step of 0.95 s up to 1 s reads `1.0 s` and is not seen.
//!
//! What is real: the binary as `makiba daemon` on the stand-in base (`MAKIBA_BASE=stub`), its
//! standard error in `<state>/makibad.log`; the run's own repository and work tree, made as
//! tests/close_off_tick.rs makes them. The state database is prepared before the start with a
//! `completed` run, its `verified` code launch and an `accepted` close, as a restart finds a
//! close half done: the pass finishes it. The slow step is made by a debug build's hold point
//! (`close_git` in `<state>/makibad.hold-at`, before the unsaved-work check), released only once
//! the test's monotonic clock has passed the threshold since the hold began.

mod common;

use common::makibad;
use makiba::db::writer::{RunUpsert, StateWriter};
use rusqlite::{Connection, OpenFlags};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// makibad's threshold for a slow step (`tick::SLOW_PASS`), in seconds.
const SLOW_STEP_S: f64 = 1.0;
/// How long past the threshold the hold is kept.
const MARGIN_S: f64 = 0.5;
const WAIT: Duration = Duration::from_secs(60);

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A temporary root with the organization's folders, a project `p` pushed to its origin, a run of
/// `task` with its work tree and an accepted close of it, and the `makibad` started on it.
struct Org {
    root: tempfile::TempDir,
    task: String,
    child: Option<Child>,
}

impl Org {
    fn new(task: &str) -> Org {
        let root = tempfile::tempdir().unwrap();
        let org = Org {
            root,
            task: task.into(),
            child: None,
        };
        let state = org.state();
        let settings = state.join("settings");
        fs::create_dir_all(&settings).unwrap();
        fs::create_dir_all(org.path("workers")).unwrap();
        fs::create_dir_all(org.path("docs")).unwrap();
        let repo = org.path("repos/p");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let origin = org.path("origin.git");
        git(
            org.root.path(),
            &["init", "-q", "--bare", &origin.to_string_lossy()],
        );
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);

        fs::write(settings.join(format!("{task}.json")), "{}").unwrap();
        let wt = org.worktree();
        makiba::daemon::run_repo::create(
            &repo,
            &makiba::daemon::run_repo::dir(&settings, task),
            &wt,
            &format!("makiba/{task}"),
            "main",
            &state.join("git-hooks"),
        )
        .unwrap();

        let w = StateWriter::open(&state.join("state.db")).unwrap();
        let run = w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                status: Some("completed"),
                ..Default::default()
            })
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
                rusqlite::params![run, format!("{task}-s1"), wt.to_string_lossy()],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json, status)
                 VALUES ('person', 'close', json_object('task_id', ?1), 'accepted')",
                [task],
            )
            .unwrap();
        org
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.path().join(p)
    }

    fn state(&self) -> PathBuf {
        self.path("state/makiba")
    }

    fn worktree(&self) -> PathBuf {
        self.path("workers/p").join(&self.task)
    }

    fn log(&self) -> String {
        fs::read_to_string(self.state().join("makibad.log")).unwrap_or_default()
    }

    /// `makiba daemon` on this state folder, no door, its standard error in `makibad.log`.
    fn start(&mut self) {
        let log = fs::File::create(self.state().join("makibad.log")).unwrap();
        let mut c = makibad::daemon(self.root.path());
        c.with(|c| {
            c.env_clear()
                .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(self.root.path()))
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", self.path("home"))
                .env("XDG_CONFIG_HOME", self.path("config"))
                .env("XDG_STATE_HOME", self.path("state"))
                .env("MAKIBA_STATE_DIR", self.state())
                .env("MAKIBA_PERSON_KEY", self.path("config/makiba/person.key"))
                .env("MAKIBA_WORKERS_DIR", self.path("workers"))
                .env("MAKIBA_DOCS_DIR", self.path("docs"))
                .env("MAKIBA_REPOS_DIR", self.path("repos"))
                .env("MAKIBA_BASE", "stub")
                .env("MAKIBA_STUB_SUBSCRIBE_DELAY_MS", "0")
                .env("MAKIBA_DOOR", "none")
                .env("MAKIBA_PORT", "0")
                .stdin(Stdio::null());
        });
        let child = c.stdout(Stdio::null()).stderr(log).spawn().unwrap();
        self.child = Some(child);
    }

    /// End `makibad` cleanly (SIGTERM) and wait for it.
    fn stop(&mut self) {
        let mut child = self.child.take().expect("makibad was started");
        // SAFETY: kill(2) of a child this test started.
        unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
        let until = Instant::now() + Duration::from_secs(30);
        while Instant::now() < until {
            if child.try_wait().unwrap().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
        panic!("makibad did not end within 30 s of SIGTERM");
    }

    fn close_status(&self) -> Option<String> {
        Connection::open_with_flags(
            self.state().join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .and_then(|c| {
            c.query_row(
                "SELECT status FROM commands WHERE verb = 'close' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
        })
        .ok()
    }

    /// Wait for the close to be `done`, then stop makibad.
    fn finish(&mut self) {
        let done = wait_for(WAIT, || self.close_status().as_deref() == Some("done"));
        self.stop();
        assert!(
            done,
            "the close is not done within {WAIT:?}: {:?}\n{}",
            self.close_status(),
            self.log()
        );
        assert!(
            !self.worktree().exists(),
            "the worktree is out of its place"
        );
    }

    /// The steps makibad.log says were slow in this task's close, each with its seconds. Every
    /// such line has the form of a slow-step line and reads the threshold or more.
    fn slow_steps(&self) -> Vec<(String, f64)> {
        let mark = format!("close of {}: ", self.task);
        let start = format!("makibad: {mark}");
        self.log()
            .lines()
            .filter(|l| l.contains(&mark) && l.contains(" took "))
            .map(|line| {
                let (step, secs) = line
                    .strip_prefix(&start)
                    .and_then(|r| r.strip_suffix(" s"))
                    .and_then(|r| r.rsplit_once(" took "))
                    .unwrap_or_else(|| panic!("not a slow-step line as it should be: {line}"));
                let secs: f64 = secs.parse().unwrap();
                assert!(secs >= SLOW_STEP_S, "the step's time is {secs}: {line}");
                (step.to_string(), secs)
            })
            .collect()
    }
}

impl Drop for Org {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.state().join("makibad.held"));
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Whether `f` holds within `limit`.
fn wait_for(limit: Duration, mut f: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + limit;
    loop {
        if f() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A close held at its unsaved-work check for longer than the threshold writes exactly one slow
/// step line naming that check, with a time of at least the threshold.
#[test]
fn a_close_held_at_one_step_writes_one_line_naming_it() {
    let mut org = Org::new("s1");
    let held = org.state().join("makibad.held");
    fs::write(org.state().join("makibad.hold-at"), "close_git").unwrap();
    org.start();
    // A close that never reaches the hold finishes; then nothing is held.
    wait_for(WAIT, || {
        held.exists() || org.close_status().as_deref() == Some("done")
    });
    if held.exists() {
        let since = Instant::now();
        wait_for(WAIT, || {
            since.elapsed().as_secs_f64() >= SLOW_STEP_S + MARGIN_S
        });
        fs::remove_file(&held).unwrap();
    }
    org.finish();

    let held_lines = org
        .slow_steps()
        .into_iter()
        .filter(|(step, _)| step == "the unsaved check")
        .count();
    assert_eq!(
        held_lines,
        1,
        "not one slow-step line of the unsaved check in makibad.log:\n{}",
        org.log()
    );
}

/// A close with no held step finishes and writes no line for a step under the threshold.
#[test]
fn a_close_with_no_hold_writes_no_line_under_the_threshold() {
    let mut org = Org::new("s2");
    org.start();
    org.finish();
    // Reading them checks each one.
    org.slow_steps();
}
