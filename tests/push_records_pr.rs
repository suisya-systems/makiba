//! Issue 1558 (first slice): a `push` to a run whose pull request is open is recorded by makibad
//! itself, through the check the `pr pushed` verb runs, so the secretary is not woken to do it.
//!
//! - The pushed head is recorded (`fix_pushed`, a watch of it) and no notice of the push is sent.
//! - A check that refuses records nothing; the notice says why and to record it with `pr pushed`.
//! - A pull request read closed or merged while the check ran is not recorded.
//! - With no pull request recorded, or one read closed already, the notice is as before.
//!
//! The pull request's world is that of tests/pr_open_test_commit.rs: the project's clone has an
//! origin URL naming the repository, mapped to a local bare origin, and `gh` is a stand-in
//! (`MAKIBA_GH`) that answers `pr view` from a file. A bare origin does not move
//! `refs/pull/<n>/head` at a push, so the stand-in runs the case's script when the `pr` check
//! reads the pull request, which moves it, or holds the check until the test says go. `makibad`
//! runs in this process; a case waits on the push command's status. No network and no socket.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(60);

/// `pr view <n> --repo o/<name> --json <fields>` prints `<answers>/<name>/view`; for the fields
/// the `pr` check asks it first runs `<answers>/<name>/on-check`, if there. Other calls fail.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  d="$FAKE_GH_DIR/${5#*/}"
  if [ "$7" = "number,url,baseRefName,headRefOid,headRefName" ] && [ -e "$d/on-check" ]; then
    sh "$d/on-check" >/dev/null 2>&1
  fi
  if [ -e "$d/view" ]; then cat "$d/view"; exit 0; fi
fi
echo "unexpected call: $*" >&2; exit 1
"#;

/// The organization's folders and the stand-in, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs", "answers"] {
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

fn commit_in(dir: &Path, msg: &str, file: &str, text: &str) -> String {
    std::fs::write(dir.join(file), text).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// A code run `<name>` of the project `<name>` (`https://github.com/o/<name>`), its worktree on
/// `makiba/<name>`.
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
    daemon: Option<Daemon>,
}

impl Drop for Org {
    fn drop(&mut self) {
        // A held check is let go, so that its thread ends.
        let _ = std::fs::write(self.answers.join("go"), "");
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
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
    commit_in(&clone, "first", "file.txt", "first\n");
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
    let run = w
        .upsert_run(&RunUpsert {
            task_id: name,
            project_slug: name,
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
            [name, &url],
        )
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, format!("{name}-s1"), worktree.to_string_lossy()],
        )
        .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let answers = root.join("answers").join(name);
    std::fs::create_dir_all(&answers).unwrap();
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
        daemon: None,
    }
}

impl Org {
    fn commit(&self, text: &str) -> String {
        commit_in(&self.worktree, text.trim(), "file.txt", text)
    }

    /// The branch at `head` at origin, with pull request 1 there at it, recorded as opened.
    fn opened(&self, head: &str) {
        let origin = self.origin.to_string_lossy().into_owned();
        let to = format!("{head}:refs/heads/{}", self.branch);
        git(&self.worktree, &["push", "-q", &origin, &to]);
        git(&self.origin, &["update-ref", "refs/pull/1/head", head]);
        let view = json!({"number": 1, "url": format!("https://github.com/{}/pull/1", self.repo),
                          "baseRefName": "main", "headRefOid": head, "headRefName": self.branch});
        std::fs::write(self.answers.join("view"), view.to_string()).unwrap();
        let r = self.door.handle(
            Some(&self.secretary),
            "pr",
            json!({"state": "opened", "repo": self.repo, "pr": 1, "head": head, "task": self.name}),
            None,
            false,
        );
        assert!(r.is_ok(), "pr opened at {head}: {r:?}");
    }

    fn on_check(&self, script: &str) {
        std::fs::write(self.answers.join("on-check"), script).unwrap();
    }

    /// The `pr` check finds pull request 1 at `head`.
    fn pull_ref_moves_to(&self, head: &str) {
        self.on_check(&format!(
            "git --git-dir '{}' update-ref refs/pull/1/head {head}\n",
            self.origin.display()
        ));
    }

    /// An event of this run, as the PR watch writes it.
    fn event(&self, kind: &str) {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&json!({"repo": self.repo, "pr": 1})),
            run_task_id: Some(&self.name),
            ..Default::default()
        })
        .unwrap();
    }

    /// Start `makibad` and ask for the push, as the secretary does.
    fn push(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.state.clone(), stop.clone());
        let d =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
        self.daemon = Some((stop, d));
        wait("makibad's first Resync", || {
            let n: Option<i64> = self.conn().and_then(|c| {
                c.query_row(
                    "SELECT count(*) FROM events WHERE kind = 'base_resynced'",
                    [],
                    |r| r.get(0),
                )
                .ok()
            });
            n.is_some_and(|n| n > 0)
        });
        let r = self.door.handle(
            Some(&self.secretary),
            "push",
            json!({"task": self.name}),
            None,
            true,
        );
        assert!(r.is_ok(), "push: {r:?}");
    }

    fn conn(&self) -> Option<Connection> {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .ok()
    }

    /// The push command's status, once it is finished.
    fn status(&self) -> Option<String> {
        self.conn()?
            .query_row(
                "SELECT status FROM commands WHERE verb = 'push' AND status != 'accepted'",
                [],
                |r| r.get(0),
            )
            .optional()
            .ok()?
    }

    fn done(&self) {
        wait("the push", || self.status().is_some());
        assert_eq!(
            self.status().as_deref(),
            Some("done"),
            "{:?}",
            self.notices()
        );
    }

    /// makibad's notices of the push.
    fn notices(&self) -> Vec<String> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT body FROM messages WHERE kind = 'notice' AND sender = 'makibad'
                   AND recipient = 'secretary' AND body LIKE '%pushed to origin at%' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The notice of a successful push that makibad does not record.
    fn plain_notice(&self, head: &str) -> String {
        format!(
            "The branch {} of {} is pushed to origin at {head}. Record it with pr (opened or \
             pushed) and this head.",
            self.branch, self.name
        )
    }

    /// The heads recorded for the run, in order.
    fn recorded(&self) -> Vec<(String, String)> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT kind, payload_json FROM events
                 WHERE kind IN ('pr_opened', 'fix_pushed') ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .unwrap()
            .map(|r| {
                let (kind, payload) = r.unwrap();
                let p: Value = serde_json::from_str(&payload).unwrap();
                (kind, p["head_oid"].as_str().unwrap().to_string())
            })
            .collect()
    }

    fn watches_of(&self, head: &str) -> i64 {
        self.conn()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM pr_watches WHERE pr = 1 AND head_oid = ?1",
                [head],
                |r| r.get(0),
            )
            .unwrap()
    }
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < until, "{what} is not there after {WAIT:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn opened_only(head: &str) -> Vec<(String, String)> {
    vec![("pr_opened".into(), head.into())]
}

#[test]
fn a_push_to_an_open_pull_request_is_recorded_without_a_notice() {
    let mut o = org("records");
    let a = o.commit("one\n");
    o.opened(&a);
    let b = o.commit("two\n");
    o.pull_ref_moves_to(&b);
    o.push();
    o.done();
    assert_eq!(
        o.recorded(),
        vec![
            ("pr_opened".to_string(), a),
            ("fix_pushed".to_string(), b.clone())
        ],
        "{:?}",
        o.notices()
    );
    assert_eq!(o.watches_of(&b), 1);
    assert_eq!(o.notices(), Vec::<String>::new());
}

#[test]
fn a_check_that_refuses_records_nothing_and_says_so() {
    let mut o = org("refused");
    let a = o.commit("one\n");
    o.opened(&a);
    let b = o.commit("two\n");
    // The pull ref stays at `a`.
    o.push();
    o.done();
    assert_eq!(o.recorded(), opened_only(&a));
    let notices = o.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    let said = &notices[0];
    assert!(said.starts_with(&o.plain_notice(&b)), "{said}");
    assert!(said.contains("makibad could not record it ("), "{said}");
    assert!(said.contains(&a), "it does not say why: {said}");
    assert!(
        said.contains("record it with pr pushed and this head"),
        "{said}"
    );
}

/// The pull request is read `kind` while the check of the push is held.
fn read_while_the_check_runs(name: &str, kind: &str) {
    let mut o = org(name);
    let a = o.commit("one\n");
    o.opened(&a);
    let b = o.commit("two\n");
    let reached = o.answers.join("reached");
    let go = o.answers.join("go");
    o.on_check(&format!(
        "git --git-dir '{}' update-ref refs/pull/1/head {b}\ntouch '{}'\n\
         while [ ! -e '{}' ]; do sleep 0.05; done\n",
        o.origin.display(),
        reached.display(),
        go.display()
    ));
    o.push();
    wait("the check or the push's end", || {
        reached.exists() || o.status().is_some()
    });
    assert!(reached.exists(), "the push ran no check: {:?}", o.notices());
    o.event(kind);
    std::fs::write(&go, "").unwrap();
    o.done();
    assert_eq!(o.recorded(), opened_only(&a));
    assert_eq!(o.notices(), vec![o.plain_notice(&b)]);
}

#[test]
fn a_pull_request_closed_while_the_check_runs_is_not_recorded() {
    read_while_the_check_runs("closed-during", "pr_closed");
}

#[test]
fn a_pull_request_merged_while_the_check_runs_is_not_recorded() {
    read_while_the_check_runs("merged-during", "pr_merged");
}

#[test]
fn a_push_with_no_pull_request_recorded_is_told_as_before() {
    let mut o = org("no-pr");
    let a = o.commit("one\n");
    o.push();
    o.done();
    assert_eq!(o.recorded(), Vec::new());
    assert_eq!(o.notices(), vec![o.plain_notice(&a)]);
}

#[test]
fn a_push_to_a_closed_pull_request_is_told_as_before() {
    let mut o = org("closed-before");
    let a = o.commit("one\n");
    o.opened(&a);
    o.event("pr_closed");
    let b = o.commit("two\n");
    o.pull_ref_moves_to(&b);
    o.push();
    o.done();
    assert_eq!(o.recorded(), opened_only(&a));
    assert_eq!(o.notices(), vec![o.plain_notice(&b)]);
}
