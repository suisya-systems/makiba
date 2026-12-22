//! Issue 2555: a close counts the unpushed commits with every git makiba accepts, and a count that
//! fails says git's own message.
//!
//! By git's release notes, a git below 2.42 takes no option, `--not` included, on the standard input
//! of `git rev-list --stdin`. The git of the machine that runs this test may be newer, so a stand-in
//! `git`, first on makibad's PATH, refuses such a line and hands every other call to the real git.
//! No git below 2.42 was run for this test.
//!
//! What is real: the binary as `makiba daemon` on the stand-in base (`MAKIBA_BASE=stub`), the run's
//! own repository and work tree. The state database is prepared before the start with a `completed`
//! run, its `verified` code launch and an `accepted` close, as tests/close_step_slow.rs does.

mod common;

use common::{exe, makibad};
use makiba::daemon::run_repo;
use makiba::db::writer::{RunUpsert, StateWriter};
use rusqlite::{Connection, OpenFlags};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);
const TASK: &str = "o1";
/// What the stand-in says to an option on the standard input of `rev-list`: the words of a git
/// below 2.42 as its source is remembered, not measured. No assertion rests on them.
const NO_OPTION: &str = "fatal: options not supported in --stdin mode";
/// A message no git has, for a count that fails.
const CANNOT_COUNT: &str = "fatal: the stand-in cannot count";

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

/// The first `git` on this test's own PATH.
fn real_git() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|d| d.join("git"))
        .find(|p| p.is_file())
        .expect("git is on PATH")
}

/// A stand-in `git` that runs `on_input` for a `rev-list --stdin`, whose input is in `$input`, and
/// then hands that call, as every other, to the real git.
fn stand_in(on_input: &str) -> String {
    format!(
        r#"#!/bin/sh
list= stdin=
for a; do
  case $a in
    rev-list) list=1 ;;
    --stdin) stdin=1 ;;
  esac
done
if [ -n "$list" ] && [ -n "$stdin" ]; then
  input=$(cat)
  {on_input}
  printf '%s\n' "$input" | '{real}' "$@"
  exit
fi
exec '{real}' "$@"
"#,
        real = real_git().display()
    )
}

/// A git that takes no option on the input of `rev-list`, as one below 2.42.
fn older_git() -> String {
    stand_in(&format!(
        "if printf '%s\\n' \"$input\" | grep -q '^-'; then echo '{NO_OPTION}' >&2; exit 128; fi"
    ))
}

/// What `/usr/bin/git`, whose version a runner decides, says of itself and to `--not` on the input
/// of `rev-list`: shown with a failure, so that a run tells what the real one does.
fn system_git(repo: &Path) -> String {
    let script = "/usr/bin/git --version; \
                  printf 'HEAD\\n--not\\nHEAD\\n' | /usr/bin/git rev-list --count --stdin; \
                  echo \"exit $?\"";
    let out = Command::new("/bin/sh")
        .args(["-c", script])
        .current_dir(repo)
        .output()
        .unwrap();
    format!(
        "/usr/bin/git: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// A temporary root with a project `p` pushed to its origin, a run of `TASK` with its work tree and
/// an accepted close of it, and the `makibad` started on it with a stand-in `git`.
struct Org {
    root: tempfile::TempDir,
    bin: tempfile::TempDir,
    child: Option<Child>,
}

impl Org {
    fn new(stand_in: &str) -> Org {
        let org = Org {
            root: tempfile::tempdir().unwrap(),
            bin: exe::private_folder("older-git"),
            child: None,
        };
        exe::write(&org.bin.path().join("git"), stand_in);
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
        let origin = origin.to_string_lossy();
        git(org.root.path(), &["init", "-q", "--bare", &origin]);
        git(&repo, &["remote", "add", "origin", &origin]);
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);

        fs::write(settings.join(format!("{TASK}.json")), "{}").unwrap();
        let wt = org.worktree();
        run_repo::create(
            &repo,
            &run_repo::dir(&settings, TASK),
            &wt,
            &format!("makiba/{TASK}"),
            "main",
            &state.join("git-hooks"),
        )
        .unwrap();

        let w = StateWriter::open(&state.join("state.db")).unwrap();
        let run = w
            .upsert_run(&RunUpsert {
                task_id: TASK,
                project_slug: "p",
                status: Some("completed"),
                ..Default::default()
            })
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
                rusqlite::params![run, format!("{TASK}-s1"), wt.to_string_lossy()],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json, status)
                 VALUES ('person', 'close', json_object('task_id', ?1), 'accepted')",
                [TASK],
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
        self.path("workers/p").join(TASK)
    }

    fn log(&self) -> String {
        fs::read_to_string(self.state().join("makibad.log")).unwrap_or_default()
    }

    /// The close's status and the message of its error, once it has ended.
    fn ended(&self) -> Option<(String, String)> {
        Connection::open_with_flags(
            self.state().join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .and_then(|c| {
            c.query_row(
                "SELECT status, COALESCE(json_extract(result_json, '$.error.message'), '')
                 FROM commands WHERE verb = 'close' AND status <> 'accepted'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .ok()
    }

    /// Run `makiba daemon` with the stand-in first on its PATH until the close has ended: its
    /// status and the message of its error.
    fn close(&mut self) -> (String, String) {
        let log = fs::File::create(self.state().join("makibad.log")).unwrap();
        let mut c = makibad::daemon(self.root.path());
        c.with(|c| {
            c.env_clear()
                .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(self.root.path()))
                .env(
                    "PATH",
                    format!("{}:/usr/bin:/bin", self.bin.path().display()),
                )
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
        self.child = Some(c.stdout(Stdio::null()).stderr(log).spawn().unwrap());
        let until = Instant::now() + WAIT;
        loop {
            if let Some(ended) = self.ended() {
                return ended;
            }
            assert!(
                Instant::now() < until,
                "the close has not ended within {WAIT:?}:\n{}",
                self.log()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Org {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// With a git that takes no option on the input of `rev-list`, the close of a run whose every
/// commit is at origin is done.
#[test]
fn a_close_with_an_older_git_is_done() {
    let mut org = Org::new(&older_git());
    let (status, why) = org.close();
    assert_eq!(
        status,
        "done",
        "{why}\n{}",
        system_git(&org.path("repos/p"))
    );
    assert!(!org.worktree().exists(), "the worktree is out of its place");
}

/// With that git too, a commit on no remote branch is counted and holds the close.
#[test]
fn an_older_git_counts_a_commit_on_no_remote_branch() {
    let mut org = Org::new(&older_git());
    git(
        &org.worktree(),
        &["commit", "-q", "--allow-empty", "-m", "work"],
    );
    let (status, why) = org.close();
    assert_eq!(status, "failed");
    assert!(
        why.contains("has unpushed commits (1 on no remote branch)"),
        "{why}"
    );
    assert!(org.worktree().exists(), "the work is still there");
}

/// A count that fails holds the close, and the refusal says git's own message.
#[test]
fn a_failed_count_says_gits_own_message() {
    let mut org = Org::new(&stand_in(&format!("echo '{CANNOT_COUNT}' >&2; exit 128")));
    let (status, why) = org.close();
    assert_eq!(status, "failed");
    assert!(why.contains("git cannot read the commits of"), "{why}");
    assert!(why.contains(CANNOT_COUNT), "{why}");
    assert!(org.worktree().exists(), "the work is still there");
}
