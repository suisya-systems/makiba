//! Issue 1189: the `pr` verb compares the task it names with the pull request's head branch at
//! GitHub (`headRefName`), not only with makibad's own push records (Issue 1188). A head pushed
//! by hand has no push record, so before this any task was let through.
//!
//! - `pr opened`, `pr pushed` and `pr rerun` naming a task whose run's branch is not the pull
//!   request's head branch are refused (`conflict`), naming the head branch and the task, with a
//!   hint naming the task whose branch it is; nothing is recorded. The task of that branch is
//!   accepted.
//! - A run with no branch of its own is on `makiba/<task>`.
//! - `pr rerun` whose pull request cannot be read is refused.
//!
//! The world is that of tests/pr_open_test_commit.rs: a local origin publishes
//! `refs/pull/<n>/head`, the project's clone sits in the repositories folder with its origin URL
//! mapped to the local origin, and `gh` is a stand-in (`MAKIBA_GH`) that answers `pr view` from
//! files. The door is called through `Door::handle` with the secretary's key. No push records, no
//! makibad thread, no network, no socket.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::Connection;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

/// `pr view <n> --repo o/<name> ...` prints `<answers>/<name>/view.<n>` (missing: it fails, as an
/// unreadable pull request); every other call fails.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  name=${5#*/}; f="$FAKE_GH_DIR/$name/view.$3"
  if [ -e "$f" ]; then cat "$f"; exit 0; fi
  echo "no pull request $3" >&2; exit 1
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

/// One project's world: an origin, the project's clone, `state.db`, a door and the secretary.
/// Runs t1 (branch `feature`), t2 (branch `other`) and t3 (no branch: `makiba/t3`).
struct Case {
    _tmp: tempfile::TempDir,
    name: String,
    repo: String,
    origin: PathBuf,
    db: PathBuf,
    door: Door,
    secretary: String,
}

impl Case {
    fn new(name: &str) -> Case {
        let root = root();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        std::fs::write(origin.join("src.txt"), "base\n").unwrap();
        git(&origin, &["add", "src.txt"]);
        git(&origin, &["commit", "-q", "-m", "base"]);
        let url = format!("https://github.com/o/{name}");
        let clone = root.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git(
            &root.join("repos"),
            &["clone", "-q", origin.to_str().unwrap(), name],
        );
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
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        for (task, branch) in [("t1", Some("feature")), ("t2", Some("other")), ("t3", None)] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: name,
                title: Some("T"),
                status: Some("in_use"),
                branch,
                ..Default::default()
            })
            .unwrap();
        }
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &url],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        Case {
            _tmp: tmp,
            name: name.into(),
            repo: format!("o/{name}"),
            origin,
            db,
            door,
            secretary,
        }
    }

    /// A new commit on the origin's branch; publish it as pull request `pr`'s head, from the head
    /// branch `branch` at GitHub. Its id.
    fn publish(&self, pr: i64, branch: &str, text: &str) -> String {
        std::fs::write(self.origin.join("src.txt"), text).unwrap();
        git(&self.origin, &["add", "src.txt"]);
        git(&self.origin, &["commit", "-q", "-m", text.trim()]);
        let head = git(&self.origin, &["rev-parse", "HEAD"]);
        git(
            &self.origin,
            &["update-ref", &format!("refs/pull/{pr}/head"), &head],
        );
        let dir = root().join("answers").join(&self.name);
        std::fs::create_dir_all(&dir).unwrap();
        let v = json!({"number": pr, "url": format!("https://github.com/{}/pull/{pr}", self.repo),
                       "baseRefName": "main", "headRefOid": head, "headRefName": branch});
        std::fs::write(dir.join(format!("view.{pr}")), v.to_string()).unwrap();
        head
    }

    /// Make pull request `pr` unreadable at GitHub.
    fn unpublish(&self, pr: i64) {
        let f = root()
            .join("answers")
            .join(&self.name)
            .join(format!("view.{pr}"));
        std::fs::remove_file(f).unwrap();
    }

    fn pr(&self, state: &str, pr: i64, head: &str, task: &str) -> Response {
        self.door.handle(
            Some(&self.secretary),
            "pr",
            json!({"state": state, "repo": self.repo, "pr": pr, "head": head, "task": task}),
            None,
            false,
        )
    }

    /// A failed `ci_completed` of pull request `pr` at `head`.
    fn ci_failed(&self, pr: i64, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind: "ci_completed",
            actor: Some("makibad"),
            payload: Some(
                &json!({"repo": self.repo, "pr": pr, "head_oid": head, "status": "failed",
                        "fail_count": 1, "pending_count": 0, "total_checks": 1,
                        "probe_attempts": 1}),
            ),
            ..Default::default()
        })
        .unwrap();
    }

    /// The task of each watch of `head`.
    fn watches(&self, head: &str) -> Vec<String> {
        let c = Connection::open(&self.db).unwrap();
        let mut st = c
            .prepare(
                "SELECT r.task_id FROM pr_watches w JOIN runs r ON r.id = w.run_id
                  WHERE w.head_oid = ?1 ORDER BY w.id",
            )
            .unwrap();
        st.query_map([head], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn events(&self, kind: &str) -> i64 {
        Connection::open(&self.db)
            .unwrap()
            .query_row("SELECT count(*) FROM events WHERE kind = ?1", [kind], |r| {
                r.get(0)
            })
            .unwrap()
    }
}

/// A refusal of `conflict` that names the head branch `branch`, the task named `task` and, in its
/// hint, `owner`, the task whose branch it is.
fn refused(r: &Response, branch: &str, task: &str, owner: &str) {
    match r {
        Err(e) => {
            assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
            assert!(
                e.message.contains(branch) && e.message.contains(task),
                "the refusal names the head branch {branch} and the task {task}: {e:?}"
            );
            assert!(
                e.hint.contains(owner),
                "the hint names {owner}, whose branch it is: {e:?}"
            );
        }
        Ok(v) => panic!("accepted, but the pull request's head branch is {branch}: {v}"),
    }
}

#[test]
fn opened_naming_a_task_of_another_branch_is_refused() {
    let c = Case::new("opened");
    let head = c.publish(5, "feature", "one\n");
    let r = c.pr("opened", 5, &head, "t2");
    refused(&r, "feature", "t2", "t1");
    assert!(c.watches(&head).is_empty(), "no watch is written");
    assert_eq!(c.events("pr_opened"), 0, "no pr_opened is written");

    let r = c.pr("opened", 5, &head, "t1");
    assert!(r.is_ok(), "the task of the head branch is accepted: {r:?}");
    assert_eq!(c.watches(&head), ["t1"]);
}

#[test]
fn pushed_naming_a_task_of_another_branch_is_refused() {
    let c = Case::new("pushed");
    let first = c.publish(6, "feature", "one\n");
    let r = c.pr("opened", 6, &first, "t1");
    assert!(r.is_ok(), "{r:?}");
    let head = c.publish(6, "feature", "two\n");
    let r = c.pr("pushed", 6, &head, "t2");
    refused(&r, "feature", "t2", "t1");
    assert!(c.watches(&head).is_empty(), "no watch is written");
    assert_eq!(c.events("fix_pushed"), 0, "no fix_pushed is written");

    let r = c.pr("pushed", 6, &head, "t1");
    assert!(r.is_ok(), "the task of the head branch is accepted: {r:?}");
    assert_eq!(c.watches(&head), ["t1"]);
}

#[test]
fn rerun_naming_a_task_of_another_branch_is_refused() {
    let c = Case::new("rerun");
    let head = c.publish(7, "feature", "one\n");
    let r = c.pr("opened", 7, &head, "t1");
    assert!(r.is_ok(), "{r:?}");
    c.ci_failed(7, &head);
    let r = c.pr("rerun", 7, &head, "t2");
    refused(&r, "feature", "t2", "t1");
    assert_eq!(c.events("ci_rerun"), 0, "no ci_rerun is written");
    assert_eq!(c.watches(&head), ["t1"], "the watch stays t1's");

    let r = c.pr("rerun", 7, &head, "t1");
    assert!(r.is_ok(), "the task of the head branch is accepted: {r:?}");
}

#[test]
fn a_run_with_no_branch_is_on_makiba_task() {
    let c = Case::new("nobranch");
    let head = c.publish(8, "makiba/t3", "one\n");
    let r = c.pr("opened", 8, &head, "t1");
    refused(&r, "makiba/t3", "t1", "t3");
    let r = c.pr("opened", 8, &head, "t3");
    assert!(r.is_ok(), "the run with no branch is on makiba/t3: {r:?}");
    assert_eq!(c.watches(&head), ["t3"]);
}

#[test]
fn rerun_of_a_pull_request_that_cannot_be_read_is_refused() {
    let c = Case::new("unread");
    let head = c.publish(9, "feature", "one\n");
    let r = c.pr("opened", 9, &head, "t1");
    assert!(r.is_ok(), "{r:?}");
    c.ci_failed(9, &head);
    c.unpublish(9);
    let r = c.pr("rerun", 9, &head, "t1");
    match r {
        Err(e) => assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}"),
        Ok(v) => panic!("accepted, though the pull request could not be read: {v}"),
    }
    assert_eq!(c.events("ci_rerun"), 0, "no ci_rerun is written");
}
