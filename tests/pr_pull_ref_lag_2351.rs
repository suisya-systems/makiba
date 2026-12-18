//! Issue 2351: GitHub's `refs/pull/<n>/head` can lag behind the pull request's head for minutes
//! while the REST API and the head branch already have the new head. The `pr` verb's check before
//! CI then refused the head the pull request really has, and its CI was never watched.
//!
//! - The pull ref at origin is at an older commit, the head branch and the API's `headRefOid` are
//!   at the new head: `pr opened` with the new head is recorded and watched.
//! - The API's head is not the head given: refused, as before, naming the values.
//! - The head branch at origin is not at the head given: refused, naming the values.
//!
//! The world is built as in tests/pr_before_ci_review.rs: a local origin, the project's clone in
//! the repositories folder, a `gh` stand-in (`MAKIBA_GH`) answering `pr view` from files, and the
//! door in this process. No network and no socket.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  name=${5#*/}; f="$FAKE_GH_DIR/$name/view.$3"
  if [ -e "$f" ]; then cat "$f"; exit 0; fi
  echo "no pull request $3" >&2; exit 1
fi
echo "unexpected call: $*" >&2; exit 1
"#;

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

struct World {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    key: String,
    name: String,
    /// The pull request's head at GitHub: the head branch's tip and the API's `headRefOid`.
    new: String,
    /// What the lagging pull ref holds.
    old: String,
    /// The head branch's tip when it is past `new` (else `new`).
    tip: String,
}

/// A project `name` whose origin has `main`, the head branch `makiba/t1` at `new`, and
/// `refs/pull/3/head` at `old` (its ancestor). The API answers `new`; with `branch_ahead` the head
/// branch at origin is one commit past `new`.
fn world(name: &str, branch_ahead: bool) -> World {
    let tmp = tempfile::tempdir().unwrap();
    let origin = tmp.path().join("origin");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "-q", "-b", "main"]);
    commit_in(&origin, "base", "src.txt", "base\n");
    let url = format!("https://github.com/o/{name}");
    let repos = root().join("repos");
    git(&repos, &["clone", "-q", origin.to_str().unwrap(), name]);
    let clone = repos.join(name);
    git(&clone, &["remote", "set-url", "origin", &url]);
    git(
        &clone,
        &[
            "config",
            &format!("url.{}.insteadOf", origin.display()),
            &url,
        ],
    );
    git(&origin, &["checkout", "-q", "-b", "makiba/t1"]);
    let old = commit_in(&origin, "first", "src.txt", "first\n");
    let new = commit_in(&origin, "second", "src.txt", "second\n");
    let tip = if branch_ahead {
        commit_in(&origin, "third", "src.txt", "third\n")
    } else {
        new.clone()
    };
    git(&origin, &["update-ref", "refs/pull/3/head", &old]);
    let dir = root().join("answers").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let v = json!({"number": 3, "url": format!("{url}/pull/3"), "baseRefName": "main",
                   "headRefOid": new, "headRefName": "makiba/t1"});
    std::fs::write(dir.join("view.3"), v.to_string()).unwrap();

    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t1",
        project_slug: name,
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute(
            "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
            [name, &url],
        )
        .unwrap();
    let key = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
    World {
        _tmp: tmp,
        db,
        door,
        key,
        name: name.to_string(),
        new,
        old,
        tip,
    }
}

impl World {
    fn pr(&self, head: &str) -> Response {
        self.door.handle(
            Some(&self.key),
            "pr",
            json!({"state": "opened", "repo": format!("o/{}", self.name), "pr": 3, "head": head,
                   "task": "t1"}),
            None,
            false,
        )
    }

    fn watches(&self) -> i64 {
        Connection::open(&self.db)
            .unwrap()
            .query_row("SELECT count(*) FROM pr_watches", [], |r| r.get(0))
            .unwrap()
    }
}

/// The pull ref lags at `old`; the head branch and the API are at `new`: the head is recorded and
/// its pull request is watched.
#[test]
fn a_lagging_pull_ref_does_not_refuse_the_head_the_api_names() {
    root();
    let w = world("lagref", false);
    let r = w.pr(&w.new);
    assert!(r.is_ok(), "the head the API and the branch name: {r:?}");
    assert_eq!(w.watches(), 1, "its pull request is watched");
}

/// The API names another head than the one given: refused as before, with the values named.
#[test]
fn a_head_the_api_does_not_name_is_refused_with_every_value() {
    root();
    let w = world("lagapi", true);
    // The head branch's tip is neither the pull ref's commit nor the API's head.
    let r = w.pr(&w.tip);
    let why = format!("{r:?}");
    assert!(r.is_err(), "a head the API does not name: {why}");
    for v in [&w.old, &w.new, &w.tip] {
        assert!(why.contains(&v[..12]), "{} is named: {why}", &v[..12]);
    }
    assert_eq!(w.watches(), 0);
}

/// The API names the head given, but the head branch at origin is somewhere else: refused, with
/// the pull ref's, the branch's and the API's values named.
#[test]
fn a_head_branch_at_another_commit_is_refused_with_every_value() {
    root();
    let w = world("lagbranch", true);
    let r = w.pr(&w.new);
    let why = format!("{r:?}");
    assert!(r.is_err(), "the branch is past the head given: {why}");
    for v in [&w.old, &w.new, &w.tip] {
        assert!(why.contains(&v[..12]), "{} is named: {why}", &v[..12]);
    }
    assert_eq!(w.watches(), 0);
}
