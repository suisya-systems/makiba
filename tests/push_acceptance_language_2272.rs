//! Issue 2272: makibad's local acceptance run before a push judges a declared test only by rules
//! that hold for it. A declared test in a place the checker cannot run (a Ruby `spec/a_spec.rb`;
//! until Issue 2308, which made the checker run Go tests, a Go `pkg/a_test.go`) is not refused: the
//! push goes on, and the secretary has the held notice that the local check could not judge it,
//! naming the path. CI and the gate decide.
//!
//! - A Ruby-layout project (`Gemfile`, `lib/a.rb`, `.github/acceptance-check`) whose test commit
//!   declares `Acceptance-Test: spec/a_spec.rb`: makibad's own push goes, origin holds the test
//!   commit, nobody is told of a refusal, and the held notice names the head and the path.
//! - A Rust-layout project is judged as today: a declared `tests/flag.rs` that already passes at
//!   the test commit is not pushed and the worker is told; one that fails there is pushed with no
//!   "could not judge" notice; a fix where it passes is pushed by the secretary's push with none.
//!
//! The world is that of tests/push_acceptance_local_2001.rs: the project's clone has an origin URL
//! naming the repository, mapped to a local bare origin, `gh` is a stand-in (`MAKIBA_GH`), and the
//! boundary is a stand-in (`MAKIBA_ACCEPTANCE_BOUNDARY`) that drops bubblewrap's arguments and runs
//! the checker as it is (the built-in copy: no base here holds scripts/acceptance-check.sh).
//! `makibad` runs in this process; a case waits on a record. No network and no socket.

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
const WAIT: Duration = Duration::from_secs(300);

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
/// is, in the scratch clone.
const BOUNDARY: &str = r#"#!/bin/sh
while [ $# -gt 0 ] && [ "$1" != "--" ]; do shift; done
shift
exec "$@"
"#;

const RB_TEST: &str = "describe \"a\" do\n  it \"works\" do\n  end\nend\n";

const CARGO_TOML: &str =
    "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n";

fn lib(v: &str) -> String {
    format!("pub fn flag() -> &'static str {{\n    \"{v}\"\n}}\n")
}

const RS_FLAG: &str = "#[test]\nfn flag() {\n    assert_eq!(fixture::flag(), \"fixed\");\n}\n";
const RS_ALREADY: &str =
    "#[test]\nfn already() {\n    assert_eq!(fixture::flag(), \"broken\");\n}\n";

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
/// an acceptance check and holds the files `base` names.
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

fn org(name: &str, base: &[(&str, &str)]) -> Org {
    let root = root();
    let origin = root.join(format!("origin-{name}.git"));
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    let url = format!("https://github.com/o/{name}");
    let clone = root.join("repos").join(name);
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    let mut files = vec![(".github/acceptance-check", "acceptance\n")];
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

    /// The test commit `m` at origin, its pull request 1 watched by this run, with a failed CI
    /// run at `m`, written while no makibad runs.
    fn failed_at_origin(&self, m: &str) {
        let to = format!("{m}:refs/heads/{}", self.branch);
        git(
            &self.worktree,
            &["push", "-q", &self.origin.to_string_lossy(), &to],
        );
        self.opens_at(m);
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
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

    /// The secretary's `push` of the worktree's head; waits for its end and returns its status.
    fn secretary_push(&self) -> String {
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

    /// The notices that say the local check could not judge the declared tests.
    fn unjudged(&self) -> Vec<(String, bool)> {
        self.notices()
            .into_iter()
            .filter(|(n, _)| n.contains("could not judge the declared tests"))
            .collect()
    }
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < until, "{what} is not there after {WAIT:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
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

fn rust_org(name: &str) -> Org {
    org(
        name,
        &[("Cargo.toml", CARGO_TOML), ("src/lib.rs", &lib("broken"))],
    )
}

#[test]
fn a_ruby_spec_test_commit_is_pushed_with_the_local_check_unjudged() {
    let mut o = org(
        "ruby",
        &[
            ("Gemfile", "source \"https://rubygems.org\"\n"),
            ("lib/a.rb", "module A\nend\n"),
        ],
    );
    let head = o.test_commit("spec/a_spec.rb", RB_TEST);
    o.opens_at(&head);
    o.report_done(&format!(
        "test commit {head}: the test fails without the change."
    ));
    o.start();
    assert_eq!(o.own_push_ended(), "done", "{:?}", o.notices());
    assert_eq!(o.at_origin().as_deref(), Some(head.as_str()));
    assert_not_refused(&o);
    assert_eq!(o.told_worker(), Vec::<String>::new());
    let unjudged = o.unjudged();
    assert_eq!(unjudged.len(), 1, "{:?}", o.notices());
    let (said, held) = &unjudged[0];
    assert!(said.contains(&head), "{said}");
    assert!(said.contains("spec/a_spec.rb"), "{said}");
    assert!(*held, "it asks nothing: {said}");
}

#[test]
fn a_rust_test_that_already_passes_at_the_test_commit_is_still_refused() {
    let mut o = rust_org("rsalready");
    let head = o.test_commit("tests/flag.rs", RS_ALREADY);
    o.opens_at(&head);
    o.report_done(&format!("test commit {head}."));
    o.start();
    assert_eq!(o.own_push_ended(), "failed", "{:?}", o.notices());
    assert_eq!(o.at_origin(), None, "nothing goes to origin");
    let told = o.told_worker();
    assert_eq!(told.len(), 1, "{told:?}; {:?}", o.notices());
    assert!(told[0].contains("tests/flag.rs"), "{}", told[0]);
    assert!(told[0].contains("passes at the test commit"), "{}", told[0]);
}

#[test]
fn a_rust_test_that_fails_at_the_test_commit_is_pushed_as_judged() {
    let mut o = rust_org("rsfails");
    let head = o.test_commit("tests/flag.rs", RS_FLAG);
    o.opens_at(&head);
    o.report_done(&format!("test commit {head}."));
    o.start();
    assert_eq!(o.own_push_ended(), "done", "{:?}", o.notices());
    assert_eq!(o.at_origin().as_deref(), Some(head.as_str()));
    assert_not_refused(&o);
    assert_eq!(o.unjudged(), Vec::new(), "it was judged");
}

#[test]
fn a_rust_fix_where_the_test_passes_is_pushed_as_judged() {
    let mut o = rust_org("rsfix");
    let m = o.test_commit("tests/flag.rs", RS_FLAG);
    o.failed_at_origin(&m);
    let fix = commit_in(&o.worktree, "The fix", &[("src/lib.rs", &lib("fixed"))]);
    o.report_done(&format!("fix committed at {fix}."));
    o.start();
    assert_eq!(o.secretary_push(), "done", "{:?}", o.notices());
    assert_eq!(o.at_origin().as_deref(), Some(fix.as_str()));
    assert_not_refused(&o);
    assert_eq!(o.unjudged(), Vec::new(), "it was judged");
}
