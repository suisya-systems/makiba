//! Issue 1803, the exception: a failed CI of a head that is not a test commit alone reaches the worker too, with
//! the failed jobs' links and the log excerpt as the secretary's notice carries them; the
//! secretary's notice stays, and `makibad` never reruns a job.
//!
//! The harness is that of tests/test_commit_go_on.rs: the daemon runs in this process on the
//! stand-in base, `gh` is a stand-in script, and every wait is on a recorded result.

mod common;

use common::makibad;
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::daemon::{door::Door, door::issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const STAND_IN: &str = r#"#!/bin/sh
# gh api [--paginate] <endpoint> [--jq <expr>]: a head's check runs from its file; any other
# list is empty; any other call fails.
echo "$*" >> "$FAKE_GH_DIR/calls"
ep=""
for a in "$@"; do
  case "$a" in repos/*) ep="$a"; break ;; esac
done
case "$ep" in
  repos/*/commits/*/check-runs*) oid=${ep#*/commits/}; oid=${oid%%/*}
    path=${ep#repos/}; owner=${path%%/*}; rest=${path#*/}; name=${rest%%/*}
    file="$FAKE_GH_DIR/${owner}_${name}.$oid"
    if [ -e "$file" ]; then cat "$file"; fi ;;
  repos/*/commits/*/status*|repos/*/actions/runs*) ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
exit 0
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The stand-in's folder, which also holds the clones. The environment is set once, before any
/// daemon of this process starts.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "40");
            std::env::set_var("MAKIBA_PRWATCH_BUDGET_MS", "600");
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn commit(dir: &Path, file: &str, message: &str) -> String {
    let path = dir.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, message).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "-m", message]);
    git(dir, &["rev-parse", "HEAD"])
}

const TRAILED: &str = "Add the test\n\nAcceptance-Test: tests/t.rs";

/// What the head sent to CI holds over the default branch.
#[derive(Clone, Copy)]
enum Head {
    /// The test commit and one more.
    PastTestCommit,
}

/// A clone at `dir` with `origin/main` and a branch of the shape `head`; its head.
fn clone(dir: &Path, head: Head) -> String {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    let base = commit(dir, "README.md", "Start");
    git(dir, &["update-ref", "refs/remotes/origin/main", &base]);
    git(dir, &["switch", "-q", "-c", "work"]);
    match head {
        Head::PastTestCommit => {
            commit(dir, "tests/t.rs", TRAILED);
            commit(dir, "src/lib.rs", "The change")
        }
    }
}

/// One organization: its `state.db`, a run `t1` in review of a project with a clone, and pull
/// request 5 recorded at the clone's head.
struct Org {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    door: Door,
    key: String,
    repo: String,
    head: String,
}

impl Org {
    /// `name` is unique in this file: the project's slug and the repository `o/<name>`. CI's one
    /// check at the head concludes `conclusion`.
    fn new(name: &str, shape: Head, conclusion: &str, run_status: &str) -> Org {
        let home = init();
        let head = clone(&home.join("repos").join(name), shape);
        let gh = home.join(format!("o_{name}.{head}"));
        let check = json!({"name": "acceptance", "status": "completed", "conclusion": conclusion,
                           "id": 1, "app": "other-ci", "url": null});
        std::fs::write(&gh, format!("{check}\n")).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: name,
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let key = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let org = Org {
            _tmp: tmp,
            dir,
            door,
            key,
            repo: format!("o/{name}"),
            head,
        };
        org.pr("opened");
        org.db()
            .execute(
                "UPDATE runs SET status = ?1 WHERE task_id = 't1'",
                [run_status],
            )
            .unwrap();
        org
    }

    fn pr(&self, state: &str) -> Value {
        self.door
            .handle(
                Some(&self.key),
                "pr",
                json!({"state": state, "repo": self.repo, "pr": 5, "head": self.head,
                       "task": "t1"}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("pr {state}: {e:?}"))
    }

    fn db(&self) -> Connection {
        let c = Connection::open(self.dir.join("state.db")).unwrap();
        c.busy_timeout(Duration::from_secs(5)).unwrap();
        c
    }

    fn run_status(&self) -> String {
        self.db()
            .query_row("SELECT status FROM runs WHERE task_id = 't1'", [], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// The results of CI recorded so far.
    fn results(&self) -> i64 {
        self.db()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'ci_completed'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// `(body, held)` of the messages to `recipient` that begin with `start`, oldest first.
    fn messages(&self, recipient: &str, start: &str) -> Vec<(String, bool)> {
        let db = self.db();
        let mut stmt = db
            .prepare(
                "SELECT m.body, coalesce(json_extract(e.payload_json, '$.held'), 0)
                 FROM messages m JOIN events e ON e.id = m.event_id
                 WHERE m.recipient = ?1 ORDER BY m.id",
            )
            .unwrap();
        stmt.query_map([recipient], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .filter(|(body, _): &(String, bool)| body.starts_with(start))
            .collect()
    }

    /// The secretary's notices of a CI result of pull request 5.
    fn notices(&self) -> Vec<(String, bool)> {
        let mut all = self.messages("secretary", &format!("CI failed for {}#5 ", self.repo));
        all.extend(self.messages("secretary", &format!("CI passed for {}#5 ", self.repo)));
        all
    }

    /// What the worker was sent, oldest first.
    fn worker(&self) -> Vec<String> {
        self.messages("w-t1", "")
            .into_iter()
            .map(|(body, _)| body)
            .collect()
    }

    fn start(&self) -> Daemon {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (dir, stop) = (self.dir.clone(), Arc::clone(&stop));
            std::thread::spawn(move || {
                makibad::run_until(&dir, &|| Box::new(Stub::new()) as Box<dyn Base>, stop)
            })
        };
        Daemon {
            stop,
            thread: Some(thread),
        }
    }
}

/// `makibad` in this process, stopped when dropped.
struct Daemon {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<(), String>>>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(60);
    while !ok() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A head whose only failed check is `acceptance` but not a GitHub Actions job with approvable
/// lines is a plain failure (skills/pull-request): the worker is sent it.
#[test]
fn an_acceptance_failure_that_is_not_approvable_is_sent_to_the_worker() {
    let org = Org::new("accept", Head::PastTestCommit, "failure", "review");
    let _daemon = org.start();
    wait("the result", || org.results() == 1);

    assert_eq!(org.worker().len(), 1);
    assert_eq!(org.notices().len(), 1);
    assert_eq!(org.run_status(), "in_use");
}
