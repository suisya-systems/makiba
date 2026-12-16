//! Issue 2266: the secretary can keep makibad from pushing a reported test commit it is about to
//! have rebuilt, and makibad's own push skips a head the worker's branch no longer holds.
//!
//! - A hold of the task (`merge`, action hold, with task) stops makibad's own push of the test
//!   commit a worker reported done: nothing goes to origin and the secretary is told; after the
//!   lift, the worker's next done report sends it.
//! - A hold made while makibad's own push of the task is accepted answers `push_under_way` with
//!   that command; a hold with no such push does not.
//! - A worker that rebuilds its test commit while makibad's push of it runs (held at the debug
//!   hold point `push_sending`, just before the send) has nothing pushed, unless origin's branch is
//!   exactly the reported head already (a push replayed after a restart), which is recorded as
//!   pushed; a descendant of it at origin is no such exception.
//! - The merge tool, as the secretary's `tools/list` shows it, says so.
//!
//! The world is that of tests/auto_push_first_1640.rs: the project's clone has an origin URL naming
//! the repository, mapped to a local bare origin, and `gh` is a stand-in (`MAKIBA_GH`). `makibad`
//! runs in this process; a case waits on a record or on makibad's held mark. The tool description
//! is read as tests/merge_tool_once_per_head.rs reads it, from the real binary.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{Role, worker_agent_id};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(60);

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

/// The organization's folders and the stand-in, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        common::makibad::process_knowledge();
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs", "answers", "share"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let gh = root.join("gh");
        common::exe::write(&gh, STAND_IN);
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_GH", &gh);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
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
/// worktree on `makiba/<name>`, with the keys of its worker and of the secretary, under
/// merge_approval_mode acceptance.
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
        let _ = std::fs::remove_file(self.state.join("makibad.held"));
        self.stop();
    }
}

fn org(name: &str) -> Org {
    let root = root();
    let origin = root.join(format!("origin-{name}.git"));
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    let url = format!("https://github.com/o/{name}");
    let clone = root.join("repos").join(name);
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    commit_in(
        &clone,
        "first",
        &[("file.txt", "first\n"), ("src/lib.rs", "pub fn f() {}\n")],
    );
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
    w.append_event(&NewEvent {
        kind: "config_set",
        actor: Some("person"),
        payload: Some(
            &json!({"project": name, "key": "merge_approval_mode", "value": "acceptance"}),
        ),
        ..Default::default()
    })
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
    /// The branch's test commit: the declared test alone, with `text` as the test.
    fn test_commit(&self, text: &str) -> String {
        commit_in(
            &self.worktree,
            "Widgets name their owner (#7)\n\nAcceptance-Test: tests/widgets.rs",
            &[("tests/widgets.rs", text)],
        )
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

    fn merge(&self, args: Value) -> Value {
        let r = self
            .door
            .handle(Some(&self.secretary), "merge", args.clone(), None, true);
        r.unwrap_or_else(|e| panic!("merge {args}: {e:?}"))
    }

    /// The secretary holds the task, before any pull request.
    fn hold(&self) -> Value {
        self.merge(json!({"action": "hold", "task": self.name,
                          "reason": "the person objects to the wording the test pins"}))
    }

    fn lift(&self) -> Value {
        self.merge(json!({"action": "lift", "task": self.name}))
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

    /// makibad's own push commands: (id, status, skipped).
    fn own_pushes(&self) -> Vec<(i64, String, Option<String>)> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT id, status, json_extract(result_json, '$.skipped') FROM commands
                 WHERE verb = 'push' AND actor = 'makibad' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// Wait for makibad's `n`-th own push to end; its status and the reason it kept.
    fn own_push_ended(&self, n: usize) -> (String, Option<String>) {
        wait("makibad's own push", || {
            self.own_pushes()
                .get(n - 1)
                .is_some_and(|(_, s, _)| s != "accepted")
        });
        let pushes = self.own_pushes();
        assert_eq!(pushes.len(), n, "{pushes:?}");
        let (_, status, why) = pushes[n - 1].clone();
        (status, why)
    }

    /// makibad's notices to the secretary about this task.
    fn notices(&self) -> Vec<String> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT m.body FROM messages m
                 WHERE m.kind = 'notice' AND m.sender = 'makibad' AND m.recipient = 'secretary'
                   AND m.run_id = (SELECT id FROM runs WHERE task_id = ?1)
                 ORDER BY m.id",
            )
            .unwrap();
        q.query_map([&self.name], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The branch's head at origin, if it is there.
    fn at_origin(&self) -> Option<String> {
        let out = Command::new("git")
            .arg("--git-dir")
            .arg(&self.origin)
            .args(["rev-parse", "--verify", "-q"])
            .arg(format!("refs/heads/{}", self.branch))
            .output()
            .unwrap();
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Put `head` of the worktree on origin's branch, as a push that ran before would have.
    fn put_at_origin(&self, head: &str) {
        git(
            &self.worktree,
            &[
                "push",
                "-q",
                &self.origin.to_string_lossy(),
                &format!("{head}:refs/heads/{}", self.branch),
            ],
        );
    }

    /// The heads `branch_pushed` records for the run, in order.
    fn pushed_heads(&self) -> Vec<String> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT json_extract(e.payload_json, '$.head') FROM events e
                 JOIN runs r ON r.id = e.run_id
                 WHERE r.task_id = ?1 AND e.kind = 'branch_pushed' ORDER BY e.id",
            )
            .unwrap();
        q.query_map([&self.name], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// Arm makibad's push thread to stop just before it sends (the debug hold point
    /// `push_sending`); must be called before `start`.
    fn arm_push_sending(&self) {
        std::fs::write(self.state.join("makibad.hold-at"), "push_sending").unwrap();
    }

    /// Wait until makibad's push is held at `push_sending`, or its first own push ended (with no
    /// such point, the push goes on); whether it is held.
    fn held_at_sending(&self) -> bool {
        let held = self.state.join("makibad.held");
        wait("makibad's push held, or ended", || {
            held.exists()
                || self
                    .own_pushes()
                    .first()
                    .is_some_and(|(_, s, _)| s != "accepted")
        });
        held.exists()
    }

    fn release(&self) {
        std::fs::remove_file(self.state.join("makibad.held")).unwrap();
    }

    /// The worker rebuilds its unpushed test commit: `git reset --soft` and a new test commit.
    fn rebuild(&self) -> String {
        git(&self.worktree, &["reset", "-q", "--soft", "HEAD~1"]);
        self.test_commit("#[test]\nfn widgets_name_their_owner() {}\n")
    }
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < until, "{what} is not there after {WAIT:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

const FIRST_TEST: &str = "#[test]\nfn widgets() {}\n";

#[test]
fn a_held_task_s_reported_test_commit_is_not_pushed_until_the_lift() {
    let mut o = org("heldtc");
    o.hold();
    let head = o.test_commit(FIRST_TEST);
    o.opens_at(&head);
    o.report_done(&format!("test commit {head}."));
    o.start();
    let (status, why) = o.own_push_ended(1);
    assert_eq!(
        status, "rejected",
        "a held task's test commit is not pushed"
    );
    assert_eq!(
        o.at_origin(),
        None,
        "nothing goes to origin while the hold stands"
    );
    let why = why.expect("the reason is kept");
    assert!(why.contains("hold"), "{why}");
    let notices = o.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].starts_with(&format!(
            "makibad did not push the head {head} that {} reported done: ",
            o.name
        )),
        "{}",
        notices[0]
    );
    assert!(notices[0].contains("hold"), "{}", notices[0]);

    let lifted = o.lift();
    assert_eq!(lifted["status"], "lifted", "{lifted}");
    o.report_done(&format!("test commit {head}, again after the lift."));
    let (status, _) = o.own_push_ended(2);
    assert_eq!(
        status, "done",
        "after the lift the next done report sends it"
    );
    assert_eq!(o.at_origin().as_deref(), Some(head.as_str()));
}

#[test]
fn a_hold_answers_push_under_way_while_makibad_s_push_is_accepted() {
    // No push of the task: the hold names none.
    let quiet = org("quiethold");
    let answer = quiet.hold();
    assert_eq!(answer["status"], "held", "{answer}");
    assert!(answer.get("push_under_way").is_none(), "{answer}");

    let mut o = org("underway");
    let head = o.test_commit(FIRST_TEST);
    o.opens_at(&head);
    o.report_done(&format!("test commit {head}."));
    let pushes = o.own_pushes();
    assert_eq!(pushes.len(), 1, "{pushes:?}");
    assert_eq!(pushes[0].1, "accepted");
    let answer = o.hold();
    assert_eq!(answer["status"], "held", "{answer}");
    assert_eq!(
        answer["push_under_way"],
        json!(pushes[0].0),
        "the hold names makibad's push that may be under way: {answer}"
    );
    // Not started yet: the job reads the hold when it starts.
    o.start();
    let (status, why) = o.own_push_ended(1);
    assert_eq!(status, "rejected", "{why:?}");
    assert_eq!(o.at_origin(), None);
}

#[test]
fn a_test_commit_rebuilt_while_its_push_runs_is_not_pushed() {
    let mut o = org("rebuilt");
    let head = o.test_commit(FIRST_TEST);
    o.opens_at(&head);
    o.arm_push_sending();
    o.report_done(&format!("test commit {head}."));
    o.start();
    if o.held_at_sending() {
        let new = o.rebuild();
        assert_ne!(new, head);
        o.release();
    }
    let (status, why) = o.own_push_ended(1);
    assert_eq!(
        o.at_origin(),
        None,
        "a head the worker's branch no longer holds is not pushed"
    );
    assert_eq!(status, "rejected");
    let why = why.expect("the reason is kept");
    assert!(why.contains("no longer holds it"), "{why}");
    let notices = o.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("Nothing was pushed"), "{}", notices[0]);
}

#[test]
fn a_rebuilt_branch_whose_reported_head_is_at_origin_already_is_recorded_pushed() {
    let mut o = org("replayed");
    let head = o.test_commit(FIRST_TEST);
    o.opens_at(&head);
    o.arm_push_sending();
    o.report_done(&format!("test commit {head}."));
    o.start();
    if o.held_at_sending() {
        o.put_at_origin(&head);
        o.rebuild();
        o.release();
    }
    let (status, why) = o.own_push_ended(1);
    assert_eq!(status, "done", "{why:?}");
    assert_eq!(o.at_origin().as_deref(), Some(head.as_str()));
    assert_eq!(o.pushed_heads(), vec![head.clone()]);
    let notices = o.notices();
    assert!(
        notices.iter().any(|n| n.starts_with(&format!(
            "makibad pushed the test commit {head} of {} on its done report",
            o.name
        ))),
        "{notices:?}"
    );
    assert!(
        !notices.iter().any(|n| n.contains("Nothing was pushed")),
        "{notices:?}"
    );
}

#[test]
fn a_rebuilt_branch_whose_reported_head_has_a_descendant_at_origin_is_not_pushed() {
    let mut o = org("descendant");
    let head = o.test_commit(FIRST_TEST);
    o.opens_at(&head);
    o.arm_push_sending();
    o.report_done(&format!("test commit {head}."));
    o.start();
    let mut on_top = None;
    if o.held_at_sending() {
        let d = commit_in(&o.worktree, "On top", &[("README.md", "on top\n")]);
        o.put_at_origin(&d);
        git(&o.worktree, &["reset", "-q", "--hard", "HEAD~2"]);
        o.test_commit("#[test]\nfn widgets_name_their_owner() {}\n");
        on_top = Some(d);
        o.release();
    }
    let (status, why) = o.own_push_ended(1);
    assert!(
        on_top.is_some(),
        "makibad's push was never held before it sent"
    );
    assert_eq!(o.at_origin(), on_top, "origin's branch is left as it was");
    assert_eq!(status, "rejected");
    let why = why.expect("the reason is kept");
    assert!(why.contains("no longer holds it"), "{why}");
}

// The merge tool's description, read from the real binary as tests/merge_tool_once_per_head.rs
// reads it.

const SECRETARY_KEY: &str = "5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5";

/// The daemon, stopped when dropped.
struct Child2(Child);

impl Drop for Child2 {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn door_port(log: &Path, child: &mut Child) -> u16 {
    const SAID: &str = "makibad: the agents' door listens on 127.0.0.1:";
    let until = Instant::now() + WAIT;
    loop {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        if let Some(port) = text
            .lines()
            .find_map(|l| l.strip_prefix(SAID))
            .and_then(|p| p.trim().parse().ok())
        {
            return port;
        }
        if let Some(st) = child.try_wait().unwrap() {
            panic!("makibad ended ({st}) without naming its port: {text}");
        }
        assert!(
            Instant::now() < until,
            "watchdog: makibad never named its port: {text}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn start_binary(root: &Path) -> (Child2, u16) {
    for d in ["home", "state", "config", "data", "run", "xdg-state"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    // not an executable: the run folder, kept to its owner
    std::fs::set_permissions(root.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
    let w = StateWriter::open(&root.join("state/state.db")).unwrap();
    w.conn()
        .execute(
            "INSERT INTO agents (agent_id, role, key_sha256) VALUES ('secretary', 'secretary', ?1)",
            [makiba::daemon::door::sha256_hex(SECRETARY_KEY)],
        )
        .unwrap();
    drop(w);
    let log = root.join("makibad.stderr");
    let mut c = makibad::daemon(root);
    c.with(|c| {
        c.env("HOME", root.join("home"))
            .env("MAKIBA_STATE_DIR", root.join("state"))
            .env("XDG_STATE_HOME", root.join("xdg-state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_STUB_SUBSCRIBE_DELAY_MS", "0")
            .env("MAKIBA_DOOR", "none");
        for v in [
            "MAKIBA_PERSON_KEY",
            "MAKIBA_SHARE_DIR",
            "MAKIBA_WORKERS_DIR",
            "MAKIBA_DOCS_DIR",
            "MAKIBA_REPOS_DIR",
            "MAKIBA_GH",
            "FAKE_GH_DIR",
        ] {
            c.env_remove(v);
        }
    });
    let child = c
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let mut d = Child2(child);
    let port = door_port(&log, &mut d.0);
    (d, port)
}

fn tools_list(port: u16) -> Value {
    let body = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/list", "params": {}}).to_string();
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    write!(
        s,
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nAuthorization: Bearer {SECRETARY_KEY}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut all = String::new();
    s.read_to_string(&mut all).unwrap();
    let body = all.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    serde_json::from_str(body).unwrap_or_else(|e| panic!("not JSON: {all:?}: {e}"))
}

#[test]
fn the_merge_tool_says_a_hold_stops_makibad_s_push_of_a_reported_test_commit() {
    root();
    let tmp = tempfile::tempdir().unwrap();
    let (_d, port) = start_binary(tmp.path());
    let r = tools_list(port);
    let merge = r["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("no tool list: {r}"))
        .iter()
        .find(|t| t["name"] == "merge")
        .unwrap_or_else(|| panic!("the secretary has no merge tool: {r}"));
    let description = merge["description"].as_str().unwrap();
    for part in [
        "A hold of a task also keeps makibad from pushing by itself the test commit a worker reported done",
        "push_under_way",
        "wait for its notice before asking the worker to change that commit",
    ] {
        assert!(
            description.contains(part),
            "the merge tool's description lacks {part:?}: {description}"
        );
    }
}
