//! Issue 2569: a push scans what it sends with every git makiba accepts.
//!
//! By git's release notes, a git below 2.42 takes no option, `--not` included, on the standard input
//! of `git rev-list --stdin` and `git log --stdin`. The git of the machine that runs this test may be
//! newer, so a stand-in `git`, first on this process's PATH, refuses such a line and hands every
//! other call to the real git. No git below 2.42 was run for this test.
//!
//! The harness is that of `tests/push_private_strings_2010.rs`: `makibad` and the door in this
//! process on the stand-in base, a local bare `origin`, commits written with git's plumbing so no
//! hook runs. The token-shaped text is joined from parts at run time, and the private string is a
//! stand-in, so that no file of the repository holds a line a scanner would flag.

mod common;

use common::{exe, makibad};
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::hooks::private_strings;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

/// The stand-in e-mail makibad is told is private to the machine.
const EMAIL: &str = "person@example.com";

/// What the stand-in says to an option on that input: the words the Issue quotes, from a stand-in
/// too. No assertion takes them for a real git's.
const NO_OPTION: &str = "fatal: options not supported in --stdin mode";

fn git(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A line shaped like an AWS access key id, distinct per `n` (an uppercase letter).
fn token(n: char) -> String {
    format!("key = {}{}QWERTYUIOPASDF{n}{n}", "AK", "IA")
}

/// A git that takes no option on the input of `rev-list` and `log`, as one below 2.42.
fn older_git() -> String {
    let real = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|d| d.join("git"))
        .find(|p| p.is_file())
        .expect("git is on PATH");
    format!(
        r#"#!/bin/sh
walk= stdin=
for a; do
  case $a in
    rev-list|log) walk=1 ;;
    --stdin) stdin=1 ;;
  esac
done
if [ -n "$walk" ] && [ -n "$stdin" ]; then
  input=$(cat)
  if printf '%s\n' "$input" | grep -q '^-'; then
    echo '{NO_OPTION}' >&2
    exit 128
  fi
  printf '%s\n' "$input" | '{real}' "$@"
  exit
fi
exec '{real}' "$@"
"#,
        real = real.display()
    )
}

/// The root of the organization's folders, made once per process, with the older git first on PATH.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("file.txt"), "first\n").unwrap();
        git(&repo, &["add", "file.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git");
        git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let bin = exe::private_folder("older-git").keep();
        exe::write(&bin.join("git"), older_git());
        let path = std::env::join_paths(
            std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("PATH", path);
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        }
        root
    })
}

fn origin() -> PathBuf {
    root().join("origin.git")
}

/// Whether `git <args>` in the origin succeeds.
fn in_origin(args: &[&str]) -> bool {
    Command::new("git")
        .arg("--git-dir")
        .arg(origin())
        .args(args)
        .output()
        .unwrap()
        .status
        .success()
}

/// Whether the origin holds the object `oid` at all.
fn origin_has(oid: &str) -> bool {
    in_origin(&["cat-file", "-e", oid])
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

struct Org {
    task: String,
    branch: String,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    secretary: String,
    daemon: Option<Daemon>,
}

/// Stops the daemon when the test ends, passed or failed.
impl Drop for Org {
    fn drop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }
}

/// An `in_use` code run of `task` with a `verified` launch whose worktree is on `makiba/<task>`,
/// made from `main`, and the secretary's key; `makibad` started, and the stand-in private string
/// written over the list its start derived.
fn org(task: &str) -> Org {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let worktree = root.join("workers/p").join(task);
    let hooks = state.join("git-hooks");
    // One at a time: the runs read the one clone.
    static ADD: Mutex<()> = Mutex::new(());
    let added = ADD.lock().unwrap_or_else(|e| e.into_inner());
    makiba::daemon::run_repo::create(
        &root.join("repos/p"),
        &makiba::daemon::run_repo::dir(&state.join("settings"), task),
        &worktree,
        &branch,
        "main",
        &hooks,
    )
    .unwrap();
    drop(added);
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, format!("{task}-s1"), worktree.to_string_lossy()],
        )
        .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let mut org = Org {
        task: task.into(),
        branch,
        state: state.clone(),
        worktree,
        door: Door::new(
            StateWriter::open(&state.join("state.db")).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        ),
        secretary,
        daemon: None,
    };
    org.start();
    private_strings::write(
        &hooks,
        &private_strings::derive(None, None, Some(EMAIL.into()), None),
    )
    .unwrap();
    org
}

impl Org {
    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.state.clone(), stop.clone());
        let d =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
        self.daemon = Some((stop, d));
        // The first `Resync` handled (`base_resynced` is written last), so the start's own list is
        // written and the door's writes cannot race makibad's start writes (Issue 181).
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            if self.conn().is_ok_and(|c| {
                c.query_row(
                    "SELECT count(*) FROM events WHERE kind = 'base_resynced'",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .is_ok_and(|n| n > 0)
            }) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("makibad did not handle its first Resync within {WAIT:?}");
    }

    fn conn(&self) -> rusqlite::Result<Connection> {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
    }

    /// `push` called as a tool by the secretary and finished by `makibad`: its final status, and
    /// the newest notice to the secretary about this run.
    fn push(&self) -> (String, String) {
        let r = self.door.handle(
            Some(&self.secretary),
            "push",
            json!({"task": self.task}),
            None,
            true,
        );
        assert!(r.is_ok(), "push: {r:?}");
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            let status: Option<String> = self
                .conn()
                .and_then(|c| {
                    c.query_row(
                        "SELECT status FROM commands WHERE verb = 'push'
                         AND status <> 'accepted' ORDER BY id DESC LIMIT 1",
                        [],
                        |r| r.get(0),
                    )
                    .optional()
                })
                .unwrap_or(None);
            if let Some(status) = status {
                let notice = self.conn().unwrap().query_row(
                    "SELECT body FROM messages WHERE kind = 'notice' AND sender = 'makibad'
                     AND recipient = 'secretary' ORDER BY id DESC LIMIT 1",
                    [],
                    |r| r.get(0),
                );
                return (status, notice.unwrap());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("the push of {} is not finished after {WAIT:?}", self.task);
    }

    /// A commit on the run's branch written with git's plumbing (no hook runs): `text` as the file
    /// `name`. Returns its id; the worktree is left clean.
    fn plumb(&self, name: &str, text: &str) -> String {
        let wt = &self.worktree;
        std::fs::write(wt.join(name), text).unwrap();
        let blob = git(wt, &["hash-object", "-w", name]);
        let entry = format!("100644,{blob},{name}");
        git(wt, &["update-index", "--add", "--cacheinfo", &entry]);
        let tree = git(wt, &["write-tree"]);
        let commit = git(wt, &["commit-tree", &tree, "-p", "HEAD", "-m", name]);
        let full = format!("refs/heads/{}", self.branch);
        git(wt, &["update-ref", &full, &commit]);
        commit
    }

    /// Nothing of the refused commit `bad` is at the origin.
    fn nothing_sent(&self, bad: &str) {
        let full = format!("refs/heads/{}", self.branch);
        assert!(!in_origin(&["rev-parse", "--verify", "-q", &full]));
        assert!(!origin_has(bad), "the refused commit reached the origin");
    }
}

/// A clean branch is sent. What the remote holds is still left out of the scan: a token that only
/// an annotated tag of the remote reaches is not refused again, and a branch of the remote whose
/// commit the run's repository does not hold stops nothing.
#[test]
fn an_older_git_sends_a_clean_branch() {
    let org = org("o1");
    let held = org.plumb("held.txt", &format!("{}\n", token('B')));
    git(&org.worktree, &["tag", "-a", "-m", "held", "held", &held]);
    git(&org.worktree, &["push", "-q", "origin", "refs/tags/held"]);
    let theirs = root().join("theirs");
    git(
        root(),
        &[
            "clone",
            "-q",
            &origin().to_string_lossy(),
            &theirs.to_string_lossy(),
        ],
    );
    git(
        &theirs,
        &["commit", "-q", "--allow-empty", "-m", "not held here"],
    );
    git(&theirs, &["push", "-q", "origin", "HEAD:refs/heads/theirs"]);

    let head = org.plumb("one.txt", "one\n");
    let (status, notice) = org.push();
    assert_eq!(status, "done", "{notice}");
    let full = format!("refs/heads/{}", org.branch);
    assert_eq!(git(&origin(), &["rev-parse", &full]), head);
}

/// A secret in a commit is refused by the scanner, which names the commit that brings it (read by
/// `git log --stdin`), the file and the shape; a later commit that takes it out changes nothing.
#[test]
fn an_older_git_lets_the_scanner_refuse_a_secret() {
    let org = org("o2");
    let bad = org.plumb("conf.txt", &format!("plain\n{}\n", token('C')));
    org.plumb("conf.txt", "plain\n");
    let (status, notice) = org.push();
    assert_eq!(status, "failed");
    for word in [&format!("commit {bad} adds conf.txt"), "AWS access key"] {
        assert!(notice.contains(word), "the notice lacks {word:?}: {notice}");
    }
    org.nothing_sent(&bad);
}

/// A string private to the person's machine is refused by its own scan, which reads the range too.
#[test]
fn an_older_git_lets_the_scanner_refuse_a_private_string() {
    let org = org("o3");
    let bad = org.plumb("mail.txt", &format!("write to {EMAIL}\n"));
    let (status, notice) = org.push();
    assert_eq!(status, "failed");
    let word = format!("commit {bad} adds ");
    assert!(
        notice.contains(&word),
        "the notice lacks {word:?}: {notice}"
    );
    assert!(notice.contains("mail.txt"), "{notice}");
    assert!(!notice.contains(EMAIL), "{notice}");
    org.nothing_sent(&bad);
}
