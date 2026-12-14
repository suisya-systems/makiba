//! Issue 2133: makibad's side-mode acceptance run keeps hooks off for the checker's own git
//! commands in the scratch clone of the worker's tree, and runs the declared tests without a
//! hook setting in their environment, so a test's own temporary repositories keep their hooks.
//!
//! - A declared test that runs a post-checkout hook in its own temporary repository passes the
//!   side run, and the push goes.
//! - A hook that makibad's own git templates put into the scratch clone does not run on the
//!   checker's `git worktree add`.
//!
//! Both cases first require that the check was judged, not waved through: no "could not judge"
//! notice, and the fixture's declared test ran inside a worktree the checker made.
//!
//! The world is that of tests/push_acceptance_local_2001.rs, whose harness is copied here and
//! trimmed: the project's clone has an origin URL naming the repository, mapped to a local bare
//! origin; `gh` is a stand-in (`MAKIBA_GH`); the boundary is a stand-in
//! (`MAKIBA_ACCEPTANCE_BOUNDARY`) that drops bubblewrap's arguments and runs the checker with the
//! environment makibad gave it. `makibad` runs in this process; a case waits on a record. No
//! network and no socket.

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
  path=
  for a in "$@"; do
    case "$a" in
      repos/*) path=${a#repos/o/} ;;
    esac
  done
  d="$FAKE_GH_DIR/${path%%/*}"
  if [ -e "$d/list" ]; then cat "$d/list"; exit 0; fi
fi
echo "unexpected call: $*" >&2; exit 1
"#;

/// The stand-in boundary: bubblewrap's arguments up to `--` are dropped and the rest is run as it
/// is, in the scratch clone, with the environment makibad gave it.
const BOUNDARY: &str = r#"#!/bin/sh
while [ $# -gt 0 ] && [ "$1" != "--" ]; do shift; done
shift
exec "$@"
"#;

/// The file the template hook of makibad's git writes the folder it ran in to.
fn template_hook_ran() -> PathBuf {
    root().join("template-hook-ran")
}

/// The organization's folders and the stand-ins, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        common::makibad::process_knowledge();
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs", "answers", "template/hooks"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let gh = root.join("gh");
        common::exe::write(&gh, STAND_IN);
        let boundary = root.join("boundary");
        common::exe::write(&boundary, BOUNDARY);
        // A post-checkout hook in every repository makibad's git makes (the scratch clone among
        // them): it writes the folder it ran in.
        common::exe::write(
            &root.join("template/hooks/post-checkout"),
            format!(
                "#!/bin/sh\necho \"$PWD\" >> '{}'\n",
                root.join("template-hook-ran").display()
            ),
        );
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_GH", &gh);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_ACCEPTANCE_BOUNDARY", &boundary);
            std::env::set_var("GIT_TEMPLATE_DIR", root.join("template"));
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

/// The fixture's declared test: it writes `ran <its folder>` to `evidence`, runs a post-checkout
/// hook in a repository of its own through `git switch`, and writes `passed` once the hook's file
/// is there.
fn own_repo_test(evidence: &Path) -> String {
    let evidence = evidence.display();
    format!(
        r##"use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

fn note(line: &str) {{
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(r#"{evidence}"#)
        .unwrap();
    writeln!(f, "{{line}}").unwrap();
}}

fn git(dir: &Path, args: &[&str]) {{
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {{args:?}}");
}}

#[test]
fn a_post_checkout_hook_of_its_own_repository_runs() {{
    note(&format!("ran {{}}", std::env::current_dir().unwrap().display()));
    let dir = std::env::temp_dir().join(format!("own-repo-{{}}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q"]);
    let hooks = dir.join(".git").join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let hook = hooks.join("post-checkout");
    std::fs::write(&hook, "#!/bin/sh\necho ran > touched\n").unwrap();
    // not an executable: text of the fixture's own test, run in its own one-test process
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(dir.join("a.txt"), "a\n").unwrap();
    git(&dir, &["add", "a.txt"]);
    git(&dir, &["commit", "-q", "-m", "a"]);
    git(&dir, &["switch", "-q", "-c", "other"]);
    assert!(dir.join("touched").exists(), "the post-checkout hook did not run");
    note("passed");
}}
"##
    )
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// A code run `<name>` of the project `<name>` (`https://github.com/o/<name>`) for Issue 7, its
/// worktree on `makiba/<name>`, with the keys of its worker and of the secretary. The base names
/// an acceptance check and holds a Cargo fixture.
struct Org {
    name: String,
    repo: String,
    origin: PathBuf,
    state: PathBuf,
    worktree: PathBuf,
    answers: PathBuf,
    evidence: PathBuf,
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
        &[
            ("file.txt", "first\n"),
            (".github/acceptance-check", "acceptance\n"),
            (
                "Cargo.toml",
                "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
            ),
            ("src/lib.rs", "pub fn one() -> u8 {\n    1\n}\n"),
        ],
    );
    let out = Command::new("cargo")
        .args(["generate-lockfile", "--offline"])
        .current_dir(&clone)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    git(&clone, &["add", "Cargo.lock"]);
    git(&clone, &["commit", "-q", "-m", "lock"]);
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
        origin,
        state,
        worktree,
        answers,
        evidence: root.join(format!("fixture-{name}")),
        door: Door::new(w, Arc::new(Stub::new()), "fake".into()),
        secretary,
        worker,
        daemon: None,
    }
}

impl Org {
    /// The test commit declaring tests/own_repo.rs at origin with a failed CI run, a fix of the
    /// worker's after it, and the secretary's push of the fix: the push's status and the fix.
    fn push_a_fix(&mut self) -> (String, String) {
        let m = commit_in(
            &self.worktree,
            "Hooks run in a test's own repository (#7)\n\nAcceptance-Test: tests/own_repo.rs",
            &[("tests/own_repo.rs", &own_repo_test(&self.evidence))],
        );
        self.failed_at_origin(&m);
        let fix = commit_in(&self.worktree, "The fix", &[("file.txt", "fixed\n")]);
        self.report_done(&format!("fix committed at {fix}."));
        self.start();
        (self.secretary("push", json!({"task": self.name})), fix)
    }

    /// The test commit `m` at origin, its pull request 1 watched by this run, with a failed CI
    /// run at `m`, written while no makibad runs.
    fn failed_at_origin(&self, m: &str) {
        let to = format!("{m}:refs/heads/makiba/{}", self.name);
        git(
            &self.worktree,
            &["push", "-q", &self.origin.to_string_lossy(), &to],
        );
        let view = json!({"number": 1, "url": format!("https://github.com/{}/pull/1", self.repo),
                          "baseRefName": "main", "headRefOid": m,
                          "headRefName": format!("makiba/{}", self.name)});
        std::fs::write(self.answers.join("view"), view.to_string()).unwrap();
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

    /// The secretary's `verb` of the worktree's head; waits for its end and returns its status.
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

    /// makibad's notices to the secretary about this task.
    fn notices(&self) -> Vec<String> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT body FROM messages
                 WHERE kind = 'notice' AND sender = 'makibad' AND recipient = 'secretary'
                   AND run_id = (SELECT id FROM runs WHERE task_id = ?1)
                 ORDER BY id",
            )
            .unwrap();
        q.query_map([&self.name], |r| r.get(0))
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
        let full = format!("refs/heads/makiba/{}", self.name);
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

    /// The lines the fixture's declared test wrote.
    fn evidence(&self) -> Vec<String> {
        std::fs::read_to_string(&self.evidence)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The check was judged: no notice says it could not be, and the declared test ran inside a
    /// worktree the checker made.
    fn assert_judged(&self) {
        let notices = self.notices();
        for n in &notices {
            assert!(
                !n.contains("could not judge the declared tests"),
                "the check was not judged: {n}"
            );
        }
        let evidence = self.evidence();
        assert!(
            evidence
                .iter()
                .any(|l| l.starts_with("ran ") && l.contains("/acceptance-check/")),
            "the declared test did not run in a worktree of the checker: {evidence:?}; \
             notices: {notices:?}"
        );
    }
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < until, "{what} is not there after {WAIT:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn a_declared_test_running_a_hook_in_its_own_repository_passes_the_side_run() {
    let mut o = org("ownhook");
    let (status, fix) = o.push_a_fix();
    o.assert_judged();
    assert!(
        o.evidence().iter().any(|l| l == "passed"),
        "the hook of the test's own repository did not run: {:?}; notices: {:?}",
        o.evidence(),
        o.notices()
    );
    assert_eq!(status, "done", "{:?}", o.notices());
    assert_eq!(o.at_origin().as_deref(), Some(fix.as_str()));
    for n in o.notices() {
        assert!(!n.contains("acceptance check's judgement"), "{n}");
    }
    for m in o.told_worker() {
        assert!(!m.contains("acceptance check's judgement"), "{m}");
    }
}

#[test]
fn the_checker_runs_no_hook_in_the_scratch_clone() {
    let mut o = org("clonehook");
    o.push_a_fix();
    o.assert_judged();
    let ran = std::fs::read_to_string(template_hook_ran()).unwrap_or_default();
    for line in ran.lines() {
        assert!(
            !line.contains("/acceptance-check/"),
            "a hook of the scratch clone ran on the checker's git command in {line}"
        );
    }
}
