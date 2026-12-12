//! Issue 1980: a done report whose head is the task's base commit, or an ancestor of a head
//! already pushed and recorded for the task, is not an unpushed head: no `unpushed_head` anomaly,
//! no `done_not_pushed` duty and no "does not push" refusal in the report. A report with a new
//! head that is not pushed still raises the anomaly and keeps the duty.
//!
//! The world is that of tests/auto_push_fix_1780.rs: a project clone with a local bare origin, a
//! run repository and worktree, and a door. No daemon, no network and no real clock.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::anomalies::Anomalies;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{Role, worker_agent_id};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

/// `pr view` answers from `<answers>/<name>/view`; other calls fail.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  d="$FAKE_GH_DIR/${5#*/}"
  if [ -e "$d/view" ]; then cat "$d/view"; exit 0; fi
fi
echo "unexpected call: $*" >&2; exit 1
"#;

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

fn commit_in(dir: &Path, file: &str, text: &str) -> String {
    std::fs::write(dir.join(file), text).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "-m", text.trim()]);
    git(dir, &["rev-parse", "HEAD"])
}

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
}

fn org(name: &str) -> Org {
    let root = root();
    let origin = root.join(format!("origin-{name}.git"));
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    let url = format!("https://github.com/o/{name}");
    let clone = root.join("repos").join(name);
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    commit_in(&clone, "file.txt", "first\n");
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
    }
}

impl Org {
    fn commit(&self, text: &str) -> String {
        commit_in(&self.worktree, "file.txt", text)
    }

    fn write(&self) -> StateWriter {
        StateWriter::open(&self.state.join("state.db")).unwrap()
    }

    /// The branch at `head` at origin, with pull request 1 there at it, recorded as opened.
    fn opened(&self, head: &str) {
        let origin = self.origin.to_string_lossy().into_owned();
        git(
            &self.worktree,
            &[
                "push",
                "-q",
                &origin,
                &format!("{head}:refs/heads/{}", self.branch),
            ],
        );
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

    /// The worker's done report, which puts the run in review at a fixed time long before the
    /// passes below.
    fn report_done(&self, text: &str) -> String {
        let r = self.door.handle(
            Some(&self.worker),
            "report",
            json!({"state": "done", "task": self.name, "text": text,
                   "lessons": "Lessons: none matched"}),
            None,
            true,
        );
        assert!(r.is_ok(), "report: {r:?}");
        let w = self.write();
        w.conn()
            .execute(
                "UPDATE runs SET status = 'review' WHERE task_id = ?1",
                [&self.name],
            )
            .unwrap();
        w.conn()
            .execute(
                "UPDATE events SET occurred_at = '2026-12-12T10:00:00.000Z'
                 WHERE kind = 'worker_reported' AND run_id = (SELECT id FROM runs WHERE task_id = ?1)",
                [&self.name],
            )
            .unwrap();
        w.conn()
            .query_row(
                "SELECT body FROM messages WHERE kind = 'report_done' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The anomalies raised by a pass eleven minutes after the report.
    fn raised(&self) -> Vec<String> {
        let w = self.write();
        Anomalies::new()
            .pass_at(&w, "2026-12-12T10:11:00.000Z")
            .unwrap();
        let mut q = w
            .conn()
            .prepare("SELECT payload_json FROM events WHERE kind = 'anomaly_raised'")
            .unwrap();
        q.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str::<serde_json::Value>(&p.unwrap()).unwrap())
            .filter(|p| p["rule"] == "unpushed_head" && p["task_id"] == self.name.as_str())
            .map(|p| p["head"].as_str().unwrap_or("-").to_string())
            .collect()
    }

    /// The kinds of the secretary's duties for this task.
    fn duties(&self) -> Vec<&'static str> {
        makiba::daemon::duties::read(self.write().conn())
            .unwrap()
            .into_iter()
            .filter(|d| d.task == self.name)
            .map(|d| d.kind)
            .collect()
    }

    fn own_pushes(&self) -> i64 {
        self.write()
            .conn()
            .query_row(
                "SELECT count(*) FROM commands WHERE verb = 'push' AND actor = 'makibad'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }
}

/// Nothing is owed or told for the report: no anomaly, no duty, no refusal in its body and no
/// push of makibad's.
fn assert_nothing_unpushed(o: &Org, body: &str) {
    assert!(!body.contains("does not push the head"), "{body}");
    assert_eq!(o.own_pushes(), 0);
    assert_eq!(o.raised(), Vec::<String>::new());
    assert_eq!(o.duties(), Vec::<&str>::new());
}

#[test]
fn a_report_whose_head_is_the_base_is_not_an_unpushed_head() {
    let o = org("cov-base");
    let base = git(&o.worktree, &["rev-parse", "HEAD"]);
    let a = o.commit("one\n");
    o.opened(&a);
    let body = o.report_done(&format!("Nothing changed; the base is {base}."));
    assert_nothing_unpushed(&o, &body);
}

#[test]
fn a_report_whose_head_is_an_ancestor_of_the_recorded_pull_request_head_is_not_one() {
    let o = org("cov-anc");
    let a = o.commit("one\n");
    let b = o.commit("two\n");
    o.opened(&b);
    let body = o.report_done(&format!("Nothing changed; the first commit is {a}."));
    assert_nothing_unpushed(&o, &body);
}

#[test]
fn a_report_with_a_new_head_that_is_not_pushed_still_raises_it() {
    let o = org("cov-new");
    let a = o.commit("one\n");
    o.opened(&a);
    let b = o.commit("two\n");
    o.report_done(&format!("A new commit {b}."));
    assert_eq!(o.raised(), vec![b]);
    assert_eq!(o.duties(), vec!["done_not_pushed"]);
}
