//! Issue 1194: a merge commit of the base that the worker made (resolving a conflict) is not
//! counted against a range task's fix budget, as the budget stop's own words say ("merges of the
//! base are not counted").
//!
//! - The case of r80-29: the heads recorded after the first are one fix and two merges of the
//!   base the worker made by hand, each resolving a conflict; under `budget_fixes` 3 no stop is
//!   written. Real fixes after them are still counted.
//! - A merge whose first parent is not the head recorded before (a fix committed, then the base
//!   merged, and only the merge recorded) carries that fix, and counts.
//!
//! The world is that of tests/fix_budget_base_merge.rs, copied here: a local origin publishes
//! `refs/pull/<n>/head`, the project's clone sits in the repositories folder with its origin URL
//! mapped to the local origin, and `gh` is a stand-in (`MAKIBA_GH`) that answers `pr view` from
//! files. The task's run belongs to an active range written directly in `state.db`. No network
//! and no socket.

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

/// git in `dir`; with `ok` false a failure is allowed (a merge that stops at a conflict).
fn git_in(dir: &Path, args: &[&str], ok: bool) -> String {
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
            "-c",
            "merge.conflictstyle=merge",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        !ok || out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn git(dir: &Path, args: &[&str]) -> String {
    git_in(dir, args, true)
}

/// Write `files` under `dir`, then commit them all with `msg`; the new commit's id.
fn commit_in(dir: &Path, msg: &str, files: &[(&str, &str)]) -> String {
    for (path, text) in files {
        let dest = dir.join(path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, text).unwrap();
        git(dir, &["add", path]);
    }
    git(dir, &["commit", "-q", "--allow-empty", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// The answer of the stand-in's `pr view <n>` for `o/<name>`, from the run's branch `feature`.
fn view(name: &str, pr: i64, head: &str) {
    let dir = root().join("answers").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let v = json!({"number": pr, "url": format!("https://github.com/o/{name}/pull/{pr}"),
                   "baseRefName": "main", "headRefOid": head, "headRefName": "feature"});
    std::fs::write(dir.join(format!("view.{pr}")), v.to_string()).unwrap();
}

const PR: i64 = 5;
const FIVE: &str = "one\ntwo\nthree\nfour\nfive\n";

/// One range task's pull request: an origin (work on `feature`, the base on `main`), the
/// project's clone, `state.db` with an active range of `budget_fixes` holding the run `t1`, a
/// door and the secretary.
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
    fn new(name: &str, budget_fixes: i64) -> Case {
        let root = root();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        commit_in(&origin, "base", &[("src.txt", FIVE)]);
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
        w.upsert_run(&RunUpsert {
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
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &url],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, budget_fixes,
                                     brief_head, proposed_by, approved_by, approved_at, status)
                 VALUES ((SELECT id FROM projects WHERE slug = ?1), '[358]', 1, 5, ?2,
                         'the brief head', 'secretary', 'person',
                         strftime('%Y-%m-%dT%H:%M:%fZ','now'), 'active')",
                rusqlite::params![name, budget_fixes],
            )
            .unwrap();
        w.conn()
            .execute(
                "UPDATE runs SET range_id = last_insert_rowid() WHERE task_id = 't1'",
                [],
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

    /// A commit of the work on `feature`.
    fn work(&self, msg: &str, files: &[(&str, &str)]) -> String {
        commit_in(&self.origin, msg, files)
    }

    /// A commit on the base `main`, the work's branch checked out again after.
    fn base_moves(&self, msg: &str, files: &[(&str, &str)]) -> String {
        git(&self.origin, &["checkout", "-q", "main"]);
        let id = commit_in(&self.origin, msg, files);
        git(&self.origin, &["checkout", "-q", "feature"]);
        id
    }

    /// `main` merged into `feature` by the worker, as in r80-29: `git merge main` stops at a
    /// conflict, the worker writes `resolved` into `src.txt` and commits the merge. Its id; the
    /// case must be a merge commit whose first parent is the head before it.
    fn worker_merges_base(&self, resolved: &str) -> String {
        let before = git(&self.origin, &["rev-parse", "HEAD"]);
        git_in(
            &self.origin,
            &["merge", "-q", "--no-ff", "--no-edit", "main"],
            false,
        );
        std::fs::write(self.origin.join("src.txt"), resolved).unwrap();
        git(&self.origin, &["add", "src.txt"]);
        git(&self.origin, &["commit", "-q", "--no-edit"]);
        let parents = git(&self.origin, &["rev-list", "--parents", "-n", "1", "HEAD"]);
        let ids: Vec<&str> = parents.split_whitespace().collect();
        assert_eq!(ids.len(), 3, "the case is a merge commit: {parents}");
        assert_eq!(ids[1], before, "its first parent is the head before it");
        ids[0].to_string()
    }

    /// Publish HEAD as the pull request's head; its id.
    fn publish(&self) -> String {
        let head = git(&self.origin, &["rev-parse", "HEAD"]);
        git(
            &self.origin,
            &["update-ref", &format!("refs/pull/{PR}/head"), &head],
        );
        view(&self.name, PR, &head);
        head
    }

    fn pr(&self, state: &str, head: &str) -> Response {
        self.door.handle(
            Some(&self.secretary),
            "pr",
            json!({"state": state, "repo": self.repo, "pr": PR, "head": head, "task": "t1"}),
            None,
            false,
        )
    }

    /// Publish HEAD and record it with `state`; the record must be let through.
    fn record(&self, state: &str) -> String {
        let head = self.publish();
        let r = self.pr(state, &head);
        assert!(r.is_ok(), "pr {state} at {head}: {r:?}");
        head
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    /// The keys of the stops of line `budget`, oldest first.
    fn budget_stops(&self) -> Vec<String> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT json_extract(context_json, '$.key') FROM pending
                 WHERE json_extract(context_json, '$.stop_line') = 'budget' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn fix_pushed(&self) -> i64 {
        self.conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'fix_pushed'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }
}

/// The case of r80-29 (pending entry 335): one fix and two worker-made merges of the base, each
/// resolving a conflict, stay under `budget_fixes` 3; the third real fix reaches it.
#[test]
fn one_fix_and_two_worker_made_base_merges_stay_under_budget_fixes_3() {
    let c = Case::new("workermerges", 3);
    c.work(
        "feat: the work",
        &[("src.txt", "ONE\ntwo\nthree\nfour\nfive\n")],
    );
    c.record("opened");
    c.work("fix: the one fix", &[("work.txt", "fixed\n")]);
    c.record("pushed");
    c.base_moves(
        "base: a sibling lands",
        &[("src.txt", "uno\ntwo\nthree\nfour\nfive\n")],
    );
    c.worker_merges_base("ONE and uno\ntwo\nthree\nfour\nfive\n");
    c.record("pushed");
    c.base_moves(
        "base: two more siblings land",
        &[("src.txt", "eins\ntwo\nthree\nfour\nfive\n")],
    );
    c.worker_merges_base("ONE and eins\ntwo\nthree\nfour\nfive\n");
    c.record("pushed");
    assert_eq!(c.fix_pushed(), 3, "every push is recorded");
    assert_eq!(
        c.budget_stops(),
        Vec::<String>::new(),
        "one fix and two merges of the base are one fix"
    );

    c.work("fix: the second fix", &[("work.txt", "fixed twice\n")]);
    c.record("pushed");
    assert_eq!(c.budget_stops(), Vec::<String>::new());
    c.work("fix: the third fix", &[("work.txt", "fixed thrice\n")]);
    c.record("pushed");
    assert_eq!(c.budget_stops(), vec!["fixes:t1:3".to_string()]);
}

/// A fix committed and then the base merged, only the merge recorded: the merge's first parent is
/// not the head recorded before, so the head carries the fix and counts, under `budget_fixes` 1.
#[test]
fn a_merge_onto_an_unrecorded_fix_counts() {
    let c = Case::new("fixthenmerge", 1);
    c.work(
        "feat: the work",
        &[("src.txt", "ONE\ntwo\nthree\nfour\nfive\n")],
    );
    c.record("opened");
    c.work("fix: not recorded alone", &[("work.txt", "fixed\n")]);
    c.base_moves(
        "base: the same line",
        &[("src.txt", "uno\ntwo\nthree\nfour\nfive\n")],
    );
    c.worker_merges_base("ONE and uno\ntwo\nthree\nfour\nfive\n");
    c.record("pushed");
    assert_eq!(c.budget_stops(), vec!["fixes:t1:1".to_string()]);
}
