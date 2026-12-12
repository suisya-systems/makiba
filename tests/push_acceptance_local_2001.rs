//! Issue 2001: before makibad pushes a worker branch (its own push on a done report, the
//! secretary's `push`, and `update`), it runs the acceptance check's own rules on the commit that
//! would go (`scripts/acceptance-check.sh --side test-commit|head`). A judgement that fails for a
//! reason that is not approvable pushes nothing, and the worker is told the checker's lines.
//!
//! - A reported test commit whose declared test already passes there is not pushed; the worker
//!   is told the path and "passes at the test commit".
//! - A fix whose declared test fails at it is not pushed by the secretary's push, nor by `update`;
//!   the worker is told "fails at head". The checker runs with the environment cleared: a token of
//!   makibad's environment is not seen by the test.
//! - A test commit whose declared test fails there, and a fix where it passes, are pushed as today.
//! - A head the push destination already holds is not judged again.
//! - A push destination that cannot be read pushes nothing and tells the worker nothing.
//! - A worker that cannot be told now (its run parked) leaves the secretary a notice that is not
//!   held and carries the checker's lines.
//! - A check that cannot be judged (the boundary cannot run it) pushes as today, with a held
//!   notice of its own to the secretary.
//! - Through the real bubblewrap boundary, Python and Cargo declared tests are judged (skipped
//!   where bubblewrap cannot start).
//!
//! The world is that of tests/auto_push_1768.rs: the project's clone has an origin URL naming the
//! repository, mapped to a local bare origin, and `gh` is a stand-in (`MAKIBA_GH`). The base names
//! an acceptance check (`.github/acceptance-check`). The boundary is a stand-in
//! (`MAKIBA_ACCEPTANCE_BOUNDARY`) that drops bubblewrap's arguments and runs the checker as it is,
//! except for a project named `real…`, whose run it hands to bubblewrap itself, and a project
//! named `broken…`, whose run it fails. `makibad` runs in this process; a case waits on a record.
//! No network and no socket.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{Role, worker_agent_id};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(120);

/// A value in makibad's environment that no checker run may see.
const SENTINEL: &str = "sentinel-2001";

const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  d="$FAKE_GH_DIR/${5#*/}"
  if [ -e "$d/view" ]; then cat "$d/view"; exit 0; fi
fi
if [ "$1" = "api" ]; then
  post=
  path=
  for a in "$@"; do
    case "$a" in
      POST) post=1 ;;
      repos/*) path=${a#repos/o/} ;;
    esac
  done
  d="$FAKE_GH_DIR/${path%%/*}"
  if [ -n "$post" ]; then
    echo post >> "$d/posts"
    if [ -e "$d/on-post" ]; then sh "$d/on-post" >/dev/null 2>&1; fi
    if [ -e "$d/post-answer" ]; then cat "$d/post-answer"; exit 0; fi
    echo "the answer was lost" >&2; exit 1
  fi
  if [ -e "$d/list" ]; then cat "$d/list"; exit 0; fi
fi
echo "unexpected call: $*" >&2; exit 1
"#;

/// The stand-in boundary: bubblewrap's arguments up to `--` are dropped and the rest is run as it
/// is, in the scratch clone; a run of a project `real…` goes to bubblewrap with every argument,
/// and one of a project `broken…` fails as a boundary that cannot start.
const BOUNDARY: &str = r#"#!/bin/sh
case "$PWD" in
  */state-real*) exec bwrap "$@" ;;
  */state-broken*) echo "bwrap: setting up uid map: Permission denied" >&2; exit 1 ;;
esac
while [ $# -gt 0 ] && [ "$1" != "--" ]; do shift; done
shift
exec "$@"
"#;

/// The declared test of the branch: it passes once flag.txt says "fixed", and its failure shows
/// the environment's token, or "no-token".
const TEST_FLAG: &str = "import os\n\n\ndef test_flag():\n    with open(\"flag.txt\") as f:\n        \
                         assert f.read().strip() == \"fixed\", \"token \" + os.environ.get(\"GH_TOKEN\", \"no-token\")\n";
/// A declared test that passes before any fix.
const TEST_ALREADY: &str = "def test_already():\n    assert True\n";

/// The organization's folders and the stand-ins, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        common::makibad::process_knowledge();
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs", "answers"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let gh = root.join("gh");
        common::exe::write(&gh, STAND_IN);
        let boundary = root.join("boundary");
        common::exe::write(&boundary, BOUNDARY);
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_GH", &gh);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_ACCEPTANCE_BOUNDARY", &boundary);
            std::env::set_var("GH_TOKEN", SENTINEL);
        }
        root
    })
}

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
            "-c",
            "init.defaultBranch=main",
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

fn commit_in(dir: &Path, msg: &str, files: &[(&str, &str)]) -> String {
    for (file, text) in files {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        git(dir, &["add", file]);
    }
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// A code run `<name>` of the project `<name>` (`https://github.com/o/<name>`) for Issue 7, its
/// worktree on `makiba/<name>`, with the keys of its worker and of the secretary. The base names
/// an acceptance check and holds flag.txt ("broken") and the files `base` names.
struct Org {
    name: String,
    repo: String,
    branch: String,
    origin: PathBuf,
    state: PathBuf,
    worktree: PathBuf,
    answers: PathBuf,
    door: Door,
    secretary: String,
    worker: String,
    daemon: Option<Daemon>,
}

impl Drop for Org {
    fn drop(&mut self) {
        self.stop();
    }
}

fn org(name: &str) -> Org {
    org_with(name, &[])
}

fn org_with(name: &str, base: &[(&str, &str)]) -> Org {
    let root = root();
    let origin = root.join(format!("origin-{name}.git"));
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    let url = format!("https://github.com/o/{name}");
    let clone = root.join("repos").join(name);
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    let mut files = vec![
        ("file.txt", "first\n"),
        (".github/acceptance-check", "acceptance\n"),
        ("flag.txt", "broken\n"),
    ];
    files.extend_from_slice(base);
    commit_in(&clone, "first", &files);
    if base.iter().any(|(f, _)| *f == "Cargo.toml") {
        let out = Command::new("cargo")
            .args(["generate-lockfile", "--offline"])
            .current_dir(&clone)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        git(&clone, &["add", "Cargo.lock"]);
        git(&clone, &["commit", "-q", "-m", "lock"]);
    }
    git(&clone, &["remote", "add", "origin", &url]);
    git(
        &clone,
        &[
            "config",
            &format!("url.{}.insteadOf", origin.display()),
            &url,
        ],
    );
    git(&clone, &["push", "-q", "origin", "main"]);
    git(&clone, &["fetch", "-q", "origin"]);
    let state = root.join(format!("state-{name}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{name}");
    let worktree = root.join("workers").join(name);
    makiba::daemon::run_repo::create(
        &clone,
        &makiba::daemon::run_repo::dir(&state.join("settings"), name),
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let issue = format!("{name}#7");
    let run = w
        .upsert_run(&RunUpsert {
            task_id: name,
            project_slug: name,
            status: Some("in_use"),
            branch: Some(&branch),
            issue_refs: Some(&[issue.as_str()]),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
            [name, &url],
        )
        .unwrap();
    let spawn = format!("{name}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, spawn, worktree.to_string_lossy()],
        )
        .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let worker = issue_key(
        &w,
        Role::Worker,
        &worker_agent_id(name),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
    let answers = root.join("answers").join(name);
    std::fs::create_dir_all(&answers).unwrap();
    std::fs::write(answers.join("list"), "[]").unwrap();
    Org {
        name: name.into(),
        repo: format!("o/{name}"),
        branch,
        origin,
        state,
        worktree,
        answers,
        door: Door::new(w, Arc::new(Stub::new()), "fake".into()),
        secretary,
        worker,
        daemon: None,
    }
}

impl Org {
    /// The branch's test commit, declaring `path` with `text`.
    fn test_commit(&self, path: &str, text: &str) -> String {
        commit_in(
            &self.worktree,
            &format!("Flags are fixed (#7)\n\nAcceptance-Test: {path}"),
            &[(path, text)],
        )
    }

    /// A commit of the worker's that sets flag.txt to `flag`, and the worker's done report of it.
    fn fix(&self, flag: &str) -> String {
        let fix = commit_in(
            &self.worktree,
            "The fix",
            &[("flag.txt", &format!("{flag}\n"))],
        );
        self.report_done(&format!("fix committed at {fix}."));
        fix
    }

    /// What the POST makes at the stand-in: pull request 1 at `head`, its pull ref at origin.
    fn opens_at(&self, head: &str) {
        let view = json!({"number": 1, "url": format!("https://github.com/{}/pull/1", self.repo),
                          "baseRefName": "main", "headRefOid": head, "headRefName": self.branch});
        std::fs::write(self.answers.join("view"), view.to_string()).unwrap();
        std::fs::write(
            self.answers.join("on-post"),
            format!(
                "git --git-dir '{}' update-ref refs/pull/1/head {head}\n",
                self.origin.display()
            ),
        )
        .unwrap();
        let answer = json!({"number": 1, "base": {"repo": {"full_name": self.repo}}});
        std::fs::write(self.answers.join("post-answer"), answer.to_string()).unwrap();
    }

    /// `head` sent to `remote`'s branch by hand, as an earlier push would have.
    fn push_to(&self, remote: &Path, head: &str) {
        let to = format!("{head}:refs/heads/{}", self.branch);
        git(
            &self.worktree,
            &["push", "-q", &remote.to_string_lossy(), &to],
        );
    }

    /// The test commit `m` at origin, its pull request 1 watched by this run, with a failed CI
    /// run at `m`, written while no makibad runs.
    fn failed_at_origin(&self, m: &str) {
        self.push_to(&self.origin, m);
        self.opens_at(m);
        let w = self.write();
        let run: i64 = w
            .conn()
            .query_row(
                "SELECT id FROM runs WHERE task_id = ?1",
                [&self.name],
                |r| r.get(0),
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id, status, conclusion,
                                         finished_at)
                 VALUES (?1, 1, ?2, ?3, 'completed', 'failure', '2026-12-01T00:00:00.000Z')",
                rusqlite::params![self.repo, m, run],
            )
            .unwrap();
        w.append_event(&NewEvent {
            kind: "ci_completed",
            actor: Some("makibad"),
            payload: Some(
                &json!({"repo": self.repo, "pr": 1, "head_oid": m, "status": "failed",
                        "fail_count": 1, "pending_count": 0, "total_checks": 1,
                        "probe_attempts": 1}),
            ),
            ..Default::default()
        })
        .unwrap();
    }

    fn write(&self) -> StateWriter {
        StateWriter::open(&self.state.join("state.db")).unwrap()
    }

    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.state.clone(), stop.clone());
        let d =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
        self.daemon = Some((stop, d));
        wait("makibad's first Resync", || {
            self.count("SELECT count(*) FROM events WHERE kind = 'base_resynced'") > 0
        });
    }

    fn stop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }

    /// The worker's done report.
    fn report_done(&self, text: &str) {
        let r = self.door.handle(
            Some(&self.worker),
            "report",
            json!({"state": "done", "task": self.name, "text": text,
                   "lessons": "Lessons: none matched"}),
            None,
            true,
        );
        assert!(r.is_ok(), "report: {r:?}");
    }

    /// The secretary's `verb` (`push` or `update`) of the worktree's head; waits for its end and
    /// returns its status.
    fn secretary(&self, verb: &str, args: serde_json::Value) -> String {
        let r = self
            .door
            .handle(Some(&self.secretary), verb, args, None, true);
        assert!(r.is_ok(), "{verb}: {r:?}");
        let sql = format!(
            "SELECT status FROM commands WHERE verb = '{verb}' AND actor != 'makibad'
             ORDER BY id DESC LIMIT 1"
        );
        wait(&format!("the secretary's {verb}"), || {
            self.text(&sql).is_some_and(|s| s != "accepted")
        });
        self.text(&sql).unwrap()
    }

    fn conn(&self) -> Option<Connection> {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .ok()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn()
            .and_then(|c| c.query_row(sql, [], |r| r.get(0)).ok())
            .unwrap_or(0)
    }

    fn text(&self, sql: &str) -> Option<String> {
        self.conn()
            .and_then(|c| c.query_row(sql, [], |r| r.get(0)).ok())
    }

    /// Wait for makibad's own push to end, and return its status.
    fn own_push_ended(&self) -> String {
        let sql = "SELECT status FROM commands WHERE verb = 'push' AND actor = 'makibad'
                   ORDER BY id LIMIT 1";
        wait("makibad's own push", || {
            self.text(sql).is_some_and(|s| s != "accepted")
        });
        self.text(sql).unwrap()
    }

    /// makibad's notices to the secretary about this task: (body, held).
    fn notices(&self) -> Vec<(String, bool)> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT m.body, COALESCE(json_extract(e.payload_json, '$.held'), 0)
                 FROM messages m JOIN events e ON e.id = m.event_id
                 WHERE m.kind = 'notice' AND m.sender = 'makibad' AND m.recipient = 'secretary'
                   AND m.run_id = (SELECT id FROM runs WHERE task_id = ?1)
                 ORDER BY m.id",
            )
            .unwrap();
        q.query_map([&self.name], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? == 1)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// makibad's messages to the worker about a push.
    fn told_worker(&self) -> Vec<String> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = ?1
                   AND body LIKE '%push%' ORDER BY id",
            )
            .unwrap();
        q.query_map([worker_agent_id(&self.name)], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The branch's head at origin, if it is there.
    fn at_origin(&self) -> Option<String> {
        branch_at(self, &self.origin)
    }
}

/// The run's branch in the bare repository `remote`, if it is there.
fn branch_at(o: &Org, remote: &Path) -> Option<String> {
    let full = format!("refs/heads/{}", o.branch);
    let refs = git(
        root(),
        &["ls-remote", "--heads", &remote.to_string_lossy(), &full],
    );
    refs.split_whitespace().next().map(str::to_string)
}

/// A second bare repository that the project's clone pushes to, while it fetches from `o.origin`.
fn push_destination(o: &Org) -> PathBuf {
    let bare = root().join(format!("push-{}.git", o.name));
    git(root(), &["init", "-q", "--bare", &bare.to_string_lossy()]);
    git(
        &root().join("repos").join(&o.name),
        &[
            "config",
            &format!("url.{}.pushInsteadOf", bare.display()),
            &format!("https://github.com/{}", o.repo),
        ],
    );
    bare
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < until, "{what} is not there after {WAIT:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// The one message to the worker, which names every word of `words`.
fn assert_told(o: &Org, words: &[&str]) -> String {
    let told = o.told_worker();
    assert_eq!(
        told.len(),
        1,
        "{told:?}; the secretary's notices: {:?}",
        o.notices()
    );
    for w in words {
        assert!(
            told[0].contains(w),
            "the worker is not told {w:?}: {}",
            told[0]
        );
    }
    told[0].clone()
}

/// Whether the checker can judge a Python test here: it asks pytest's own discovery, so a job
/// without pytest (the real base's shards) leaves every Python judgement unjudged.
fn pytest_here() -> bool {
    let here = Command::new("python3")
        .args(["-c", "import _pytest.config.findpaths"])
        .output()
        .is_ok_and(|o| o.status.success());
    if !here {
        eprintln!("skipped: pytest is not installed here");
    }
    here
}

/// No notice or message says that a push was refused by the local check.
fn assert_not_refused(o: &Org) {
    for (n, _) in o.notices() {
        assert!(!n.contains("acceptance check's judgement"), "{n}");
    }
    for m in o.told_worker() {
        assert!(!m.contains("acceptance check's judgement"), "{m}");
    }
}

#[test]
fn a_reported_test_commit_whose_declared_test_already_passes_is_not_pushed() {
    if !pytest_here() {
        return;
    }
    let mut o = org("already");
    let head = o.test_commit("tests/test_already.py", TEST_ALREADY);
    o.opens_at(&head);
    o.report_done(&format!(
        "test commit {head}: the test fails without the change."
    ));
    o.start();
    assert_eq!(o.own_push_ended(), "failed");
    assert_eq!(o.at_origin(), None, "nothing goes to origin");
    assert_told(
        &o,
        &[
            &head,
            "tests/test_already.py",
            "passes at the test commit",
            "made again",
        ],
    );
    let notices = o.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    let (said, held) = &notices[0];
    assert!(said.contains("test-commit side"), "{said}");
    assert!(said.contains("tests/test_already.py"), "{said}");
    assert!(
        *held,
        "the worker is told, so the notice asks nothing: {said}"
    );
}

#[test]
fn a_reported_test_commit_whose_declared_test_fails_there_is_pushed_as_today() {
    let mut o = org("failsfirst");
    let head = o.test_commit("tests/test_flag.py", TEST_FLAG);
    o.opens_at(&head);
    o.report_done(&format!(
        "test commit {head}: the test fails without the change."
    ));
    o.start();
    assert_eq!(o.own_push_ended(), "done");
    assert_eq!(o.at_origin().as_deref(), Some(head.as_str()));
    assert_not_refused(&o);
}

#[test]
fn a_fix_whose_declared_test_fails_at_it_is_not_pushed_by_the_secretary() {
    if !pytest_here() {
        return;
    }
    let mut o = org("headfail");
    let m = o.test_commit("tests/test_flag.py", TEST_FLAG);
    o.failed_at_origin(&m);
    let fix = o.fix("other");
    o.start();
    assert_eq!(o.secretary("push", json!({"task": o.name})), "failed");
    assert_eq!(
        o.at_origin().as_deref(),
        Some(m.as_str()),
        "origin stays at the test commit"
    );
    let told = assert_told(
        &o,
        &[
            &fix,
            "tests/test_flag.py",
            "fails at head",
            "new commit",
            "no-token",
        ],
    );
    assert!(
        !told.contains(SENTINEL),
        "the checker saw makibad's environment: {told}"
    );
    let notices = o.notices();
    let said = &notices.last().unwrap().0;
    assert!(said.contains("head side"), "{said}");
    assert!(said.contains(&fix), "{said}");
}

#[test]
fn a_fix_whose_declared_test_passes_at_it_is_pushed() {
    let mut o = org("headpass");
    let m = o.test_commit("tests/test_flag.py", TEST_FLAG);
    o.failed_at_origin(&m);
    let fix = o.fix("fixed");
    o.start();
    assert_eq!(o.secretary("push", json!({"task": o.name})), "done");
    assert_eq!(o.at_origin().as_deref(), Some(fix.as_str()));
    assert_not_refused(&o);
}

#[test]
fn an_update_with_an_unpublished_failing_fix_is_not_pushed() {
    if !pytest_here() {
        return;
    }
    let mut o = org("updatefail");
    let m = o.test_commit("tests/test_flag.py", TEST_FLAG);
    o.failed_at_origin(&m);
    let fix = o.fix("other");
    o.start();
    assert_eq!(
        o.secretary("update", json!({"task": o.name, "base": "main"})),
        "failed"
    );
    assert_eq!(
        o.at_origin().as_deref(),
        Some(m.as_str()),
        "origin stays at the test commit"
    );
    assert_told(&o, &[&fix, "fails at head"]);
}

#[test]
fn a_test_commit_already_at_origin_is_not_judged_again() {
    let mut o = org("held");
    let head = o.test_commit("tests/test_already.py", TEST_ALREADY);
    o.opens_at(&head);
    o.report_done(&format!("test commit {head}."));
    o.push_to(&o.origin, &head);
    o.start();
    assert_eq!(o.own_push_ended(), "done");
    assert_eq!(o.at_origin().as_deref(), Some(head.as_str()));
    assert_not_refused(&o);
}

#[test]
fn a_test_commit_at_the_push_destination_alone_is_not_judged_again() {
    let mut o = org("heldpush");
    let destination = push_destination(&o);
    let base = git(&o.worktree, &["rev-parse", "HEAD"]);
    let head = o.test_commit("tests/test_already.py", TEST_ALREADY);
    o.report_done(&format!(
        "test commit {head}: fails without the change. Started from {base}."
    ));
    o.push_to(&destination, &head);
    o.start();
    assert_eq!(o.own_push_ended(), "done");
    assert_eq!(branch_at(&o, &destination), Some(head.clone()));
    assert_not_refused(&o);
}

#[test]
fn an_unreadable_push_destination_pushes_nothing_and_tells_the_worker_nothing() {
    let mut o = org("unreadable");
    git(
        &root().join("repos").join(&o.name),
        &[
            "config",
            &format!(
                "url.{}.pushInsteadOf",
                root().join("no-such-destination.git").display()
            ),
            &format!("https://github.com/{}", o.repo),
        ],
    );
    let head = o.test_commit("tests/test_flag.py", TEST_FLAG);
    o.opens_at(&head);
    o.report_done(&format!("test commit {head}."));
    o.start();
    assert_eq!(o.own_push_ended(), "failed");
    assert_eq!(o.at_origin(), None);
    assert_eq!(o.told_worker(), Vec::<String>::new());
    let notices = o.notices();
    assert!(
        notices
            .iter()
            .any(|(n, _)| n.contains("the push destination cannot be read")),
        "{notices:?}"
    );
}

#[test]
fn a_refusal_for_a_worker_that_cannot_be_told_is_handed_to_the_secretary_with_the_lines() {
    if !pytest_here() {
        return;
    }
    let mut o = org("held-worker");
    let head = o.test_commit("tests/test_already.py", TEST_ALREADY);
    o.opens_at(&head);
    o.report_done(&format!("test commit {head}."));
    // The worker is held: auto mode refused its step, and the entry went to the person.
    o.write()
        .conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, context_json, status)
             VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'question', 'Run it again?',
                     '{\"stop_line\": \"auto_mode\"}', 'escalated')",
            [&o.name],
        )
        .unwrap();
    o.start();
    assert_eq!(o.own_push_ended(), "failed");
    assert_eq!(o.at_origin(), None);
    assert_eq!(o.told_worker(), Vec::<String>::new());
    let notices = o.notices();
    let (said, held) = notices
        .iter()
        .find(|(n, _)| n.contains("acceptance check's judgement"))
        .unwrap_or_else(|| panic!("{notices:?}"));
    assert!(said.contains("could not be told"), "{said}");
    assert!(
        said.contains("tests/test_already.py passes at the test commit"),
        "{said}"
    );
    assert!(
        !*held,
        "the secretary has the worker's lines to give: {said}"
    );
}

#[test]
fn a_check_that_cannot_run_pushes_as_today_with_a_notice_of_its_own() {
    let mut o = org("broken");
    let head = o.test_commit("tests/test_already.py", TEST_ALREADY);
    o.opens_at(&head);
    o.report_done(&format!("test commit {head}."));
    o.start();
    assert_eq!(o.own_push_ended(), "done");
    assert_eq!(o.at_origin().as_deref(), Some(head.as_str()));
    assert_eq!(o.told_worker(), Vec::<String>::new());
    let notices = o.notices();
    let (said, held) = notices
        .iter()
        .find(|(n, _)| n.contains("could not judge the declared tests"))
        .unwrap_or_else(|| panic!("{notices:?}"));
    assert!(said.contains(&head), "{said}");
    assert!(*held, "it asks nothing: {said}");
}

/// Whether bubblewrap can start here (it cannot inside another sandbox).
fn bwrap_starts() -> bool {
    Command::new("bwrap")
        .args([
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--unshare-net",
            "true",
        ])
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn through_the_real_boundary_a_python_test_that_already_passes_is_refused() {
    if !bwrap_starts() || !pytest_here() {
        eprintln!("skipped: bubblewrap cannot start here");
        return;
    }
    let mut o = org("realpy");
    let head = o.test_commit("tests/test_already.py", TEST_ALREADY);
    o.opens_at(&head);
    o.report_done(&format!("test commit {head}."));
    o.start();
    assert_eq!(o.own_push_ended(), "failed", "{:?}", o.notices());
    assert_eq!(o.at_origin(), None);
    assert_told(&o, &["tests/test_already.py", "passes at the test commit"]);
}

#[test]
fn through_the_real_boundary_a_cargo_fix_that_fails_is_refused_and_one_that_passes_goes() {
    if !bwrap_starts() {
        eprintln!("skipped: bubblewrap cannot start here");
        return;
    }
    let mut o = org_with(
        "realrs",
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
            ),
            (
                "src/lib.rs",
                "pub fn flag() -> &'static str {\n    \"broken\"\n}\n",
            ),
        ],
    );
    let m = o.test_commit(
        "tests/flag.rs",
        "#[test]\nfn flag() {\n    assert_eq!(fixture::flag(), \"fixed\");\n}\n",
    );
    o.failed_at_origin(&m);
    let lib = |v: &str| format!("pub fn flag() -> &'static str {{\n    \"{v}\"\n}}\n");
    let wrong = commit_in(&o.worktree, "A wrong fix", &[("src/lib.rs", &lib("other"))]);
    o.report_done(&format!("fix committed at {wrong}."));
    o.start();
    assert_eq!(
        o.secretary("push", json!({"task": o.name})),
        "failed",
        "{:?}",
        o.notices()
    );
    assert_eq!(o.at_origin().as_deref(), Some(m.as_str()));
    assert_told(&o, &["fails at head"]);
    let fix = commit_in(&o.worktree, "The fix", &[("src/lib.rs", &lib("fixed"))]);
    o.report_done(&format!("fix committed at {fix}."));
    assert_eq!(
        o.secretary("push", json!({"task": o.name})),
        "done",
        "{:?}",
        o.notices()
    );
    assert_eq!(o.at_origin().as_deref(), Some(fix.as_str()));
}
