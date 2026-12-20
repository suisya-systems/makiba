//! Issue 2479: under `repository_mode` `limits` the test-first proof comes from the local
//! judgement, and the test commit is never pushed alone.
//!
//! - Under `limits`, a reported test commit is not pushed and puts no push gate entry: makibad
//!   runs the local acceptance judgement there and records `test_commit_judged_locally`. Where the
//!   declared tests fail there (`proved`), the worker is told to go on to the fix. The fix's head
//!   is then put to the person's push gate once, and goes, with its pull request, after the yes.
//! - Where the local judgement shows nothing (`unproven`), the person is asked in an entry of its
//!   own (line `local_proof`): only the person's own yes lets the fix go; a no leaves it refused.
//! - A test commit the push destination holds already goes as before.
//! - Under `adapt` the test commit goes as today.
//! - The merge gate takes a local proof under `limits` as `ci_not_failed` (never `passed` from it
//!   alone), keeps today's verdict where a failed CI run is recorded at the test commit, and under
//!   `adapt` does not read it.
//!
//! Two worlds in this process, with one stand-in `gh` (`MAKIBA_GH`) and one repositories folder:
//!
//! - Push: that of tests/push_limits_gate_2402.rs. The project's clone has an origin URL naming
//!   the repository, mapped to a local bare origin; the acceptance check's boundary is a stand-in
//!   (`MAKIBA_ACCEPTANCE_BOUNDARY`) that runs the checker as it is; `makibad` runs here.
//! - Gate: that of tests/test_commit_unproven_2329.rs, world B: the door on real git repositories,
//!   the CI records written as makibad writes them, the gate's verdict read from the door.
//!
//! Every wait is on a record; its time cap only ends a hang. No network and no socket.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{Role, worker_agent_id};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(120);

/// The stand-in for `gh`, for both worlds. `pr view <n> --repo o/<name>` prints
/// `<name>/view.<n>`, else `<name>/view`. `api ... repos/o/<name>/commits/<sha>/check-runs`,
/// `.../status` and `.../actions/runs?head_sha=<sha>` print `<name>/<sha>.<kind>` (nothing when it
/// is missing). Any other `api` call to `repos/o/<name>/...`: a POST adds a line to
/// `<name>/posts`, runs `<name>/on-post` and prints `<name>/post-answer`; otherwise it prints
/// `<name>/list`. Any other call fails.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  d="$FAKE_GH_DIR/${5#*/}"
  if [ -e "$d/view.$3" ]; then cat "$d/view.$3"; exit 0; fi
  if [ -e "$d/view" ]; then cat "$d/view"; exit 0; fi
fi
if [ "$1" = "api" ]; then
  post=
  ep=
  for a in "$@"; do
    case "$a" in
      POST) post=1 ;;
      repos/*) if [ -z "$ep" ]; then ep=$a; fi ;;
    esac
  done
  path=${ep#repos/o/}
  d="$FAKE_GH_DIR/${path%%/*}"
  kind=
  case "$ep" in
    repos/*/commits/*/check-runs*) kind=check-runs; oid=${ep#*/commits/}; oid=${oid%%/*} ;;
    repos/*/commits/*/status*) kind=status; oid=${ep#*/commits/}; oid=${oid%%/*} ;;
    repos/*/actions/runs*) kind=runs; oid=${ep#*head_sha=}; oid=${oid%%&*} ;;
  esac
  if [ -n "$kind" ]; then
    if [ -e "$d/$oid.$kind" ]; then cat "$d/$oid.$kind"; fi
    exit 0
  fi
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
/// is, in the scratch clone.
const BOUNDARY: &str = r#"#!/bin/sh
while [ $# -gt 0 ] && [ "$1" != "--" ]; do shift; done
shift
exec "$@"
"#;

/// The declared test of the push world's branch: it passes once flag.txt says "fixed".
const TEST_FLAG: &str = "def test_flag():\n    with open(\"flag.txt\") as f:\n        \
                         assert f.read().strip() == \"fixed\"\n";

/// The folders and the stand-ins, made once per process, before any thread of a test starts.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        makibad::process_knowledge();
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
            std::env::set_var("MAKIBA_GATE_READ_WAIT_MS", "0");
            std::env::remove_var("MAKIBA_MERGE_APPROVAL_MODE");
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
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// One commit of `files` with `msg` in `dir`; its id.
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

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < until, "{what} is not there after {WAIT:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Whether the checker can judge a Python test here (it asks pytest's own discovery).
fn pytest_here() -> bool {
    let here = Command::new("python3")
        .args(["-c", "import _pytest.config.findpaths"])
        .output()
        .is_ok_and(|o| o.status.success());
    if !here {
        eprintln!("the local judgement is unjudged here: pytest is not installed");
    }
    here
}

/// Append `kind` with `payload` to the `state.db` at `db`, as makibad writes it.
fn append(db: &Path, kind: &str, task: Option<&str>, payload: Value) {
    let w = StateWriter::open(db).unwrap();
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: task,
        ..Default::default()
    })
    .unwrap();
}

// ==== Push: makibad pushes to a local bare origin =================================================

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// A code run `<name>` of the project `<name>` (`https://github.com/o/<name>`) for Issue 7, its
/// worktree on `makiba/<name>`, with the keys of its worker, of the secretary and of the person.
/// The base holds flag.txt ("broken") and, when `check`, names an acceptance check.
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
    person: String,
    daemon: Option<Daemon>,
}

impl Drop for Org {
    fn drop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }
}

fn org(name: &str, check: bool) -> Org {
    let root = root();
    let origin = root.join(format!("origin-{name}.git"));
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    let url = format!("https://github.com/o/{name}");
    let clone = root.join("repos").join(name);
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    let mut files = vec![("file.txt", "first\n"), ("flag.txt", "broken\n")];
    if check {
        files.push((".github/acceptance-check", "acceptance\n"));
    }
    commit_in(&clone, "first", &files);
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
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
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
        person,
        daemon: None,
    }
}

impl Org {
    /// The person's own `config set repository_mode <mode>` for this project.
    fn repository_mode(&self, mode: &str) {
        let args = json!({"action": "set", "key": "repository_mode", "value": mode,
                          "project": self.name});
        self.door
            .handle(Some(&self.person), "config", args, None, false)
            .unwrap_or_else(|e| panic!("config: {e:?}"));
    }

    /// The branch's test commit, declaring tests/test_flag.py.
    fn test_commit(&self) -> String {
        commit_in(
            &self.worktree,
            "Flags are fixed (#7)\n\nAcceptance-Test: tests/test_flag.py",
            &[("tests/test_flag.py", TEST_FLAG)],
        )
    }

    /// The fix after the test commit.
    fn fix(&self) -> String {
        commit_in(&self.worktree, "Fix the flag", &[("flag.txt", "fixed\n")])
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

    fn posts(&self) -> usize {
        std::fs::read_to_string(self.answers.join("posts")).map_or(0, |t| t.lines().count())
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

    /// The worker's done report naming `test`, before makibad starts (a run with no report and no
    /// terminal is an anomaly makibad fails), then makibad, and the end of its own push of `test`:
    /// its status.
    fn report_test_commit(&mut self, test: &str) -> String {
        let r = self.door.handle(
            Some(&self.worker),
            "report",
            json!({"state": "done", "task": self.name,
                   "text": format!("test commit {test}: the test fails without the change."),
                   "lessons": "Lessons: none matched"}),
            None,
            true,
        );
        assert!(r.is_ok(), "report: {r:?}");
        self.start();
        let own = "SELECT status FROM commands WHERE verb = 'push' AND actor = 'makibad'
                   ORDER BY id DESC LIMIT 1";
        wait("makibad's own push", || {
            self.text(own).is_some_and(|s| s != "accepted")
        });
        self.text(own).unwrap()
    }

    /// The secretary's `push` of the task; waits for its end and returns its status.
    fn push(&self) -> String {
        let r = self.door.handle(
            Some(&self.secretary),
            "push",
            json!({"task": self.name}),
            None,
            true,
        );
        assert!(r.is_ok(), "push: {r:?}");
        let sql = "SELECT status FROM commands WHERE verb = 'push' AND actor != 'makibad'
                   ORDER BY id DESC LIMIT 1";
        wait("the secretary's push", || {
            self.text(sql).is_some_and(|s| s != "accepted")
        });
        self.text(sql).unwrap()
    }

    /// An answer to entry `id` with `key`.
    fn answer(&self, key: &str, id: i64, args: Value) -> Result<Value, String> {
        let mut args = args;
        args["id"] = json!(id);
        self.door
            .handle(Some(key), "answer", args, None, false)
            .map_err(|e| format!("{e:?}"))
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

    /// The payloads of the events of `kind`, in order.
    fn events(&self, kind: &str) -> Vec<Value> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        q.query_map([kind], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str(&p.unwrap()).unwrap())
            .collect()
    }

    /// The entries of `line`: (id, status, context), in order.
    fn entries(&self, line: &str) -> Vec<(i64, String, Value)> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT id, status, context_json FROM pending
                 WHERE json_valid(context_json)
                   AND json_extract(context_json, '$.stop_line') = ?1 ORDER BY id",
            )
            .unwrap();
        q.query_map([line], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .unwrap()
        .map(|r| {
            let (id, status, context) = r.unwrap();
            (id, status, serde_json::from_str(&context).unwrap())
        })
        .collect()
    }

    /// The bodies of makibad's messages to the worker, in order.
    fn to_worker(&self) -> Vec<String> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = ?1
                 ORDER BY id",
            )
            .unwrap();
        q.query_map([worker_agent_id(&self.name)], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The branch's head at origin, if it is there.
    fn at_origin(&self) -> Option<String> {
        let full = format!("refs/heads/{}", self.branch);
        let refs = git(
            root(),
            &[
                "ls-remote",
                "--heads",
                &self.origin.to_string_lossy(),
                &full,
            ],
        );
        refs.split_whitespace().next().map(str::to_string)
    }

    /// Wait until origin's branch is `head`.
    fn reaches(&self, head: &str) {
        wait(&format!("{head} at origin"), || {
            self.at_origin().as_deref() == Some(head)
        });
    }
}

/// The one record of `test`, after makibad's own push of it ended.
fn judged_once(o: &Org, test: &str) -> Value {
    let judged = o.events("test_commit_judged_locally");
    assert_eq!(judged.len(), 1, "{judged:?}");
    let j = judged[0].clone();
    assert_eq!(j["test_commit"], json!(test), "{j}");
    assert_eq!(j["task_id"], json!(o.name), "{j}");
    assert_eq!(j["branch"], json!(o.branch), "{j}");
    j
}

#[test]
fn a_limits_test_commit_is_not_pushed_and_the_worker_goes_on() {
    let mut o = org("proved", true);
    o.repository_mode("limits");
    let test = o.test_commit();
    assert_eq!(o.report_test_commit(&test), "done");
    assert_eq!(o.at_origin(), None, "the test commit does not go alone");
    assert_eq!(o.posts(), 0, "no pull request is opened");
    assert!(o.events("push_gate_waits").is_empty(), "no gate is asked");
    assert!(o.entries("push_gate").is_empty());
    let j = judged_once(&o, &test);
    if pytest_here() {
        assert_eq!(j["outcome"], json!("proved"), "{j}");
        assert_eq!(j["evidence"]["kind"], json!("judged"), "{j}");
        assert_eq!(j["evidence"]["side"], json!("test-commit"), "{j}");
        assert!(o.entries("local_proof").is_empty(), "nothing is asked");
        let told = o.to_worker();
        let go_on = format!("makibad did not push your test commit {}", &test[..7]);
        assert_eq!(
            told.iter()
                .filter(|t| t.contains(&go_on) && t.contains("Go on"))
                .count(),
            1,
            "the worker is told once to go on: {told:?}"
        );
    } else {
        assert_eq!(j["outcome"], json!("unproven"), "{j}");
        let id = j["pending"].as_i64().unwrap();
        o.answer(&o.person, id, json!({"answer": "yes"})).unwrap();
    }

    // The fix: its head is put to the person once, and goes after the yes.
    let head = o.fix();
    o.opens_at(&head);
    assert_eq!(o.push(), "rejected");
    assert_eq!(o.at_origin(), None);
    let open: Vec<_> = o
        .entries("push_gate")
        .into_iter()
        .filter(|(_, s, _)| s == "open" || s == "escalated")
        .collect();
    assert_eq!(open.len(), 1, "{open:?}");
    let (id, _, context) = open.into_iter().next().unwrap();
    assert_eq!(context["push_gate"]["head"], json!(head), "{context}");
    o.answer(&o.person, id, json!({"answer": "yes"})).unwrap();
    o.reaches(&head);
    wait("the end of the attempt to open", || {
        o.count("SELECT count(*) FROM events WHERE kind = 'pr_open_ended'") > 0
    });
    assert_eq!(o.posts(), 1, "the pull request is opened once");
    let ended = o.events("pr_open_ended");
    assert_eq!(ended[0]["outcome"], json!("recorded"), "{ended:?}");
    assert_eq!(o.events("push_gate_waits").len(), 1, "asked once");
    assert_eq!(o.events("test_commit_judged_locally").len(), 1);
}

#[test]
fn an_unjudged_test_commit_is_put_to_the_person() {
    let mut o = org("unjudged", false);
    o.repository_mode("limits");
    let test = o.test_commit();
    assert_eq!(o.report_test_commit(&test), "done");
    assert_eq!(o.at_origin(), None, "the test commit does not go alone");
    assert!(o.entries("push_gate").is_empty());
    let j = judged_once(&o, &test);
    assert_eq!(j["outcome"], json!("unproven"), "{j}");
    assert_eq!(j["evidence"]["kind"], json!("no_check"), "{j}");
    let entries = o.entries("local_proof");
    assert_eq!(entries.len(), 1, "{entries:?}");
    let (id, status, context) = entries[0].clone();
    assert_eq!(status, "escalated", "{context}");
    assert_eq!(j["pending"], json!(id), "{j}");
    assert_eq!(
        context["local_proof"]["test_commit"],
        json!(test),
        "{context}"
    );
    assert_eq!(context["local_proof"]["task"], json!(o.name), "{context}");
    let told = o.to_worker();
    assert!(
        told.iter()
            .any(|t| t.contains(&test[..7]) && t.contains("Wait: the person is asked")),
        "{told:?}"
    );

    // The fix does not go before the person's own yes.
    let head = o.fix();
    assert_eq!(o.push(), "failed");
    assert!(o.entries("push_gate").is_empty());
    assert!(
        o.answer(&o.secretary, id, json!({"answer": "yes"}))
            .is_err()
    );
    assert!(
        o.answer(&o.person, id, json!({"answer": "yes", "typed": true}))
            .is_err()
    );
    assert_eq!(o.push(), "failed");
    o.answer(&o.person, id, json!({"answer": "yes"})).unwrap();
    assert_eq!(o.push(), "rejected");
    let gate = o.entries("push_gate");
    assert_eq!(gate.len(), 1, "{gate:?}");
    assert_eq!(gate[0].2["push_gate"]["head"], json!(head));
    assert_eq!(o.at_origin(), None);
}

#[test]
fn a_no_leaves_the_fix_refused() {
    let mut o = org("refusedfix", false);
    o.repository_mode("limits");
    let test = o.test_commit();
    assert_eq!(o.report_test_commit(&test), "done");
    let j = judged_once(&o, &test);
    let id = j["pending"].as_i64().unwrap();
    o.answer(&o.person, id, json!({"answer": "no"})).unwrap();
    o.fix();
    assert_eq!(o.push(), "failed");
    assert!(o.entries("push_gate").is_empty());
    assert_eq!(o.at_origin(), None);
}

#[test]
fn a_test_commit_already_at_origin_goes_as_before() {
    let mut o = org("held", false);
    o.repository_mode("limits");
    let test = o.test_commit();
    git(
        &o.worktree,
        &[
            "push",
            "-q",
            &o.origin.to_string_lossy(),
            &format!("{test}:refs/heads/{}", o.branch),
        ],
    );
    assert_eq!(o.report_test_commit(&test), "done");
    assert_eq!(o.at_origin().as_deref(), Some(test.as_str()));
    assert!(o.events("test_commit_judged_locally").is_empty());
    assert!(o.entries("local_proof").is_empty());
    assert!(o.entries("push_gate").is_empty());
}

#[test]
fn under_adapt_the_test_commit_goes_as_today() {
    let mut o = org("adapt", true);
    o.repository_mode("adapt");
    let test = o.test_commit();
    o.opens_at(&test);
    assert_eq!(o.report_test_commit(&test), "done");
    o.reaches(&test);
    assert!(o.events("test_commit_judged_locally").is_empty());
    assert!(o.entries("local_proof").is_empty());
    assert!(o.entries("push_gate").is_empty());
}

// ==== Gate: the door on real git repositories ====================================================

const ACTIONS: i64 = 15368;
const T1: &str = "2026-11-05T01:00:00Z";
const TRAILED: &str = "Add the test\n\nAcceptance-Test: tests/t.rs";
const TEST_FILE: &str = "#[test]\nfn t() {}\n";

/// One commit of `files` with `message` in `dir`, whatever is staged; its id.
fn commit(dir: &Path, files: &[(&str, &str)], message: &str) -> String {
    for (path, text) in files {
        let dest = dir.join(path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, text).unwrap();
    }
    git(dir, &["add", "--all"]);
    git(dir, &["commit", "-q", "--allow-empty", "-m", message]);
    git(dir, &["rev-parse", "HEAD"])
}

/// One pull request's world: an origin, the project's clone, `state.db` and a door. PR 7 is from
/// the branch `feature` into `main` of task `t1`; its first commit is the test commit.
struct Case {
    _tmp: tempfile::TempDir,
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    person: String,
    base: String,
    test: String,
}

impl Case {
    /// `files` go into the base beside the code; the project's `repository_mode` is `mode`.
    fn new(name: &str, mode: &str, files: &[(&str, &str)]) -> Case {
        let home = root();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        let gh = home.join("answers").join(name);
        std::fs::create_dir_all(&gh).unwrap();
        let state = tmp.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let db = state.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let run = w
            .upsert_run(&RunUpsert {
                task_id: "t1",
                project_slug: name,
                title: Some("T"),
                status: Some("in_use"),
                branch: Some("feature"),
                ..Default::default()
            })
            .unwrap();
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2, default_branch = 'main' WHERE slug = ?1",
                [name, &format!("https://github.com/o/{name}")],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, 't1-s1', 'code', 'fake', 'b', '/nonexistent', 'verified')",
                [run],
            )
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        door.handle(
            Some(&person),
            "config",
            json!({"action": "set", "key": "repository_mode", "value": mode, "project": name}),
            None,
            false,
        )
        .unwrap_or_else(|e| panic!("config: {e:?}"));
        let mut base_files = vec![("calc.py", "def add(a, b):\n    return a - b\n")];
        base_files.extend_from_slice(files);
        let base = commit(&origin, &base_files, "base");
        let clone = home.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git(
            &home.join("repos"),
            &["clone", "-q", origin.to_str().unwrap(), name],
        );
        let url = format!("https://github.com/o/{name}");
        git(&clone, &["remote", "set-url", "origin", &url]);
        git(
            &clone,
            &[
                "config",
                &format!("url.{}.insteadOf", origin.display()),
                &url,
            ],
        );
        git(&origin, &["checkout", "-q", "-b", "feature"]);
        let test = commit(&origin, &[("tests/t.rs", TEST_FILE)], TRAILED);
        let c = Case {
            _tmp: tmp,
            name: name.into(),
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            person,
            base,
            test,
        };
        c.publish();
        c
    }

    /// Publish the origin's HEAD as PR 7's head, tied to `t1` by a watch; the head.
    fn publish(&self) -> String {
        let head = git(&self.origin, &["rev-parse", "HEAD"]);
        git(&self.origin, &["update-ref", "refs/pull/7/head", &head]);
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head,
                          "headRefName": "feature"});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
        self.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES
                 (?1, 7, ?2, (SELECT id FROM runs WHERE task_id = 't1'))",
                params![self.repo, head],
            )
            .unwrap();
        head
    }

    /// The fix after the test commit, published.
    fn fix(&self) -> String {
        commit(
            &self.origin,
            &[("calc.py", "def add(a, b):\n    return a + b\n")],
            "fix add",
        );
        self.publish()
    }

    fn conn(&self) -> Connection {
        let c = Connection::open(&self.db).unwrap();
        c.busy_timeout(Duration::from_secs(5)).unwrap();
        c
    }

    fn ci(&self, status: &str, head: &str) {
        append(
            &self.db,
            "ci_completed",
            Some("t1"),
            json!({"repo": self.repo, "pr": 7, "head_oid": head, "status": status,
                   "fail_count": 0, "pending_count": 0, "total_checks": 1, "probe_attempts": 1}),
        );
    }

    /// The local judgement's record of the test commit, as makibad writes it when the declared
    /// tests fail there.
    fn proved_locally(&self) {
        append(
            &self.db,
            "test_commit_judged_locally",
            Some("t1"),
            json!({"task_id": "t1", "branch": "feature", "test_commit": self.test,
                   "base": self.base, "outcome": "proved", "pending": null,
                   "evidence": {"kind": "judged", "side": "test-commit",
                                "last": "ACCEPTANCE: pass"}}),
        );
    }

    /// A passed diff review of `head` by the worker of `t1`, recorded as the door records it.
    fn review(&self, head: &str) {
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        self.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                params![worker_agent_id("t1"), json!({"result": answer}).to_string()],
            )
            .unwrap();
    }

    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), text).unwrap();
    }

    /// GitHub's pull request run at `sha`, on the base, and its check `name` concluded.
    fn check(&self, sha: &str, name: &str, conclusion: &str) {
        self.answer(
            sha,
            "runs",
            &[json!({"wf": 1, "suite": 1, "created": T1, "bases": [self.base]})],
        );
        self.answer(
            sha,
            "check-runs",
            &[json!({"app": ACTIONS, "name": name, "status": "completed",
                     "conclusion": conclusion, "completed_at": T1, "suite": 1, "id": 1})],
        );
    }

    /// The gate's verdict at `head`, asked with the person's key.
    fn verdict(&self, head: &str) -> Value {
        let v = self
            .door
            .handle(
                Some(&self.person),
                "gate",
                json!({"repo": self.repo, "pr": 7, "head": head}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("gate of {}: {e:?}", self.name));
        v["verdict"].clone()
    }
}

#[test]
fn the_merge_gate_takes_a_local_proof_as_ci_not_failed() {
    // No repository check: refused without the record, ci_not_failed with it.
    let c = Case::new("gatelimits", "limits", &[]);
    let fix = c.fix();
    c.ci("passed", &fix);
    c.review(&fix);
    let before = c.verdict(&fix);
    assert_ne!(before, json!("ci_not_failed"), "without the record");
    assert_ne!(before, json!("passed"), "without the record");
    c.proved_locally();
    assert_eq!(c.verdict(&fix), json!("ci_not_failed"));

    // The repository's own check succeeded at head: still ci_not_failed, never passed.
    let c = Case::new(
        "gatelimitsown",
        "limits",
        &[(".github/acceptance-check", "acc\n")],
    );
    let fix = c.fix();
    c.ci("passed", &fix);
    c.check(&fix, "acc", "success");
    c.review(&fix);
    c.proved_locally();
    assert_eq!(c.verdict(&fix), json!("ci_not_failed"));

    // Under adapt the record is not read: today's verdicts, by the repository check.
    let c = Case::new("gateadapt", "adapt", &[]);
    let fix = c.fix();
    c.ci("passed", &fix);
    c.review(&fix);
    c.proved_locally();
    let v = c.verdict(&fix);
    assert_ne!(v, json!("ci_not_failed"), "under adapt, with no check");
    assert_ne!(v, json!("passed"), "under adapt, with no check");
    let c = Case::new(
        "gateadaptown",
        "adapt",
        &[(".github/acceptance-check", "acc\n")],
    );
    let fix = c.fix();
    c.ci("passed", &fix);
    c.check(&fix, "acc", "success");
    c.review(&fix);
    c.proved_locally();
    assert_eq!(
        c.verdict(&fix),
        json!("passed"),
        "under adapt, the check passed"
    );
}

#[test]
fn a_failed_run_at_a_locally_proved_test_commit_keeps_todays_verdict() {
    let c = Case::new("gatefailedlocal", "limits", &[]);
    c.ci("failed", &c.test);
    c.check(&c.test, "test", "failure");
    let fix = c.fix();
    c.ci("passed", &fix);
    c.check(&fix, "test", "success");
    c.review(&fix);
    c.proved_locally();
    assert_eq!(c.verdict(&fix), json!("passed"));
}
