//! Issue 2363 (follow-up of Issue 2360): the merge order reads each other open pull request into
//! the same base. When that pull request's `refs/pull/<n>/head` is not at the head GitHub's API
//! names, and the head branch is not at that head either (the #2360 fallback refuses), the merge
//! order read the stale pull ref and could miss the test commit at the API's head. It now records
//! that pull request as not read, which holds the gate.
//!
//! The world is tests/gate_pull_ref_lag_2360.rs's: a served repository, the project's clone whose
//! `origin` is mapped to it by `url.<path>.insteadOf`, a `gh` stand-in answering `pr view` from
//! files, and the door's `gate` verb with the person's key. No network and no socket.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::gate;
use makiba::daemon::prwatch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};

/// `pr view <n> --repo o/<name> ...` prints `<name>/view.<n>`; any other call fails.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  name=${5#*/}; cat "$FAKE_GH_DIR/$name/view.$3"; exit 0
fi
echo "unexpected call: $*" >&2; exit 2
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        std::fs::create_dir_all(home.path().join("repos")).unwrap();
        // SAFETY: set once, before this file's tests read the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
            std::env::set_var(gate::MODE_ENV, "human");
            std::env::set_var(gate::READ_WAIT_ENV, "0");
            std::env::set_var("GIT_CONFIG_GLOBAL", "/dev/null");
            std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit(dir: &Path, msg: &str, file: &str, text: &str) -> String {
    let dest = dir.join(file);
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::fs::write(&dest, text).unwrap();
    git_in(dir, &["add", file]);
    git_in(dir, &["commit", "-q", "-m", msg]);
    git_in(dir, &["rev-parse", "HEAD"])
}

/// A served repository with `main`, the project's clone of it (made before any pull request's
/// commit, so their objects come only by the gate's fetches), `state.db` and a door.
struct Case {
    _tmp: tempfile::TempDir,
    name: String,
    served: PathBuf,
    gh: PathBuf,
    w: Option<StateWriter>,
    door: Option<Door>,
    person: String,
    base: String,
}

impl Case {
    fn new(name: &str) -> Case {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let served = tmp.path().join("served");
        std::fs::create_dir_all(&served).unwrap();
        git_in(&served, &["init", "-q", "-b", "main"]);
        let base = commit(&served, "base", "a.txt", "a\n");

        let repos = home.join("repos");
        let clone = repos.join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git_in(&repos, &["clone", "-q", served.to_str().unwrap(), name]);
        let url = format!("git@github.com:o/{name}.git");
        git_in(&clone, &["remote", "set-url", "origin", &url]);
        let rewrite = format!("url.{}.insteadOf", served.display());
        git_in(&clone, &["config", &rewrite, &url]);

        let gh = home.join(name);
        std::fs::create_dir_all(&gh).unwrap();

        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: name,
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &format!("https://github.com/o/{name}")],
            )
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        Case {
            _tmp: tmp,
            name: name.into(),
            served,
            gh,
            w: Some(w),
            door: None,
            person,
            base,
        }
    }

    fn w(&self) -> &StateWriter {
        self.w.as_ref().expect("the door is not made yet")
    }

    /// A branch `branch` from the base with `commits` (message, file, text), its commits' ids.
    fn branch(&self, branch: &str, commits: &[(&str, &str, &str)]) -> Vec<String> {
        git_in(&self.served, &["checkout", "-q", "-b", branch, &self.base]);
        let ids = commits
            .iter()
            .map(|(msg, file, text)| commit(&self.served, msg, file, text))
            .collect();
        git_in(&self.served, &["checkout", "-q", "main"]);
        ids
    }

    /// GitHub's pull ref of `pr` at `at`.
    fn pull_ref(&self, pr: i64, at: &str) {
        git_in(
            &self.served,
            &["update-ref", &format!("refs/pull/{pr}/head"), at],
        );
    }

    /// The API's answer for `pr`: its head `head` on `branch` into main.
    fn api(&self, pr: i64, head: &str, branch: &str) {
        let view = json!({"number": pr, "url": format!("https://github.com/o/{}/pull/{pr}", self.name),
                          "baseRefName": "main", "headRefOid": head, "headRefName": branch});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
    }

    /// CI passed at `head` of PR 7.
    fn passed(&self, head: &str) {
        self.w()
            .append_event(&NewEvent {
                kind: "ci_completed",
                actor: Some("makibad"),
                payload: Some(
                    &json!({"repo": format!("o/{}", self.name), "pr": 7, "head_oid": head,
                            "status": "passed", "fail_count": 0, "pending_count": 0,
                            "total_checks": 1, "probe_attempts": 1}),
                ),
                ..Default::default()
            })
            .unwrap();
    }

    /// The gate's verdict on PR 7 at `head`.
    fn gate(&mut self, head: &str) -> Value {
        if self.door.is_none() {
            let w = self.w.take().unwrap();
            self.door = Some(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        }
        self.door
            .as_ref()
            .unwrap()
            .handle(
                Some(&self.person),
                "gate",
                json!({"repo": format!("o/{}", self.name), "pr": 7, "head": head}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("gate: {e:?}"))
    }
}

/// PR 7 changes a check path. Open PR 11 of task c1: the API names its test commit, its pull ref
/// lags at the base, and its head branch sits one commit past the test commit: the #2360 fallback
/// refuses, so the merge order names #11 as not read and the gate holds PR 7 for the person.
#[test]
fn a_lagging_pull_request_the_fallback_refuses_is_held_as_not_read() {
    let mut c = Case::new("lag-unread");
    let seven = c.branch("feature", &[("checks", ".github/x", "x\n")]);
    let head = &seven[0];
    c.pull_ref(7, head);
    c.api(7, head, "feature");
    c.passed(head);
    let eleven = c.branch(
        "c1",
        &[
            (
                "test: c1\n\nAcceptance-Test: tests/test_c1.py",
                "tests/test_c1.py",
                "def test_c1():\n    assert True\n",
            ),
            ("elsewhere", "c.txt", "c\n"),
        ],
    );
    let (test_commit, elsewhere) = (&eleven[0], &eleven[1]);
    c.pull_ref(11, &c.base.clone());
    c.api(11, test_commit, "c1");
    c.w()
        .upsert_run(&RunUpsert {
            task_id: "c1",
            project_slug: &c.name.clone(),
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
    prwatch::register(
        c.w(),
        "pr_opened",
        "c1",
        &format!("o/{}", c.name),
        11,
        test_commit,
    )
    .unwrap();
    prwatch::register(c.w(), "pr_opened", "t1", &format!("o/{}", c.name), 7, head).unwrap();
    let v = c.gate(head);
    // In the human mode the merge order's hold is a warning the person decides on.
    assert_eq!(v["warn"], json!(true), "the merge order holds PR 7: {v}");
    let reason = v["reason"].as_str().unwrap();
    assert!(
        reason.contains("not read, so held as if waiting") && reason.contains("#11 (task c1"),
        "#11 is named as not read: {v}"
    );
    let base = c.base.clone();
    for (what, sha) in [
        ("the pull ref", &base),
        ("the head branch", elsewhere),
        ("the API head", test_commit),
    ] {
        assert!(
            reason.contains(&sha[..12]),
            "{what} {} is named: {v}",
            &sha[..12]
        );
    }
}
