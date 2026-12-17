//! Issue 2360 (follow-up of Issue 2351): GitHub's `refs/pull/<n>/head` can lag behind a pull
//! request's head for hours while its head branch and the API's `headRefOid` are at the new head.
//! The merge gate refused such a pull request ("the PR head moved while fetching"), and its merge
//! order read another pull request at whatever its lagging pull ref held.
//!
//! - The pull ref lags, the head branch and the API are at the head: the gate allows the head.
//! - The head branch is past the head: refused, naming the pull ref's, the branch's and the
//!   API's values.
//! - The API names another head: refused.
//! - The merge order reads another open pull request whose pull ref lags at the head the API and
//!   its branch name, so its test commit is seen and this pull request waits for it.
//!
//! The world is tests/gate_fetch_remote.rs's: a served repository, the project's clone whose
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
    clone: PathBuf,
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
            clone,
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

    /// A branch `branch` from the base with `commits` (file, text), its commits' ids.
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

    fn branch_ref(&self) -> String {
        git_in(
            &self.clone,
            &[
                "for-each-ref",
                "--format=%(objectname)",
                &format!("refs/makiba/gate/o/{}/7/branch", self.name),
            ],
        )
    }
}

fn short(sha: &str) -> &str {
    &sha[..12]
}

/// The pull ref lags at `old`; the head branch and the API are at `new`: the gate allows `new`.
#[test]
fn a_lagging_pull_ref_does_not_refuse_the_head_the_api_and_branch_name() {
    let mut c = Case::new("lag-allowed");
    let ids = c.branch(
        "feature",
        &[("old", "b.txt", "1\n"), ("new", "b.txt", "2\n")],
    );
    let (old, new) = (&ids[0], &ids[1]);
    c.pull_ref(7, old);
    c.api(7, new, "feature");
    c.passed(new);
    let v = c.gate(new);
    assert_eq!(v["allow"], json!(true), "{v}");
    assert_eq!(v["verdict"], json!("no_manifest"), "{v}");
    assert_eq!(&c.branch_ref(), new, "the head branch is read at the head");
}

/// The head branch is one commit past the head given: refused, naming every value.
#[test]
fn a_head_branch_past_the_head_is_refused_with_every_value() {
    let mut c = Case::new("lag-branch");
    let ids = c.branch(
        "feature",
        &[
            ("old", "b.txt", "1\n"),
            ("new", "b.txt", "2\n"),
            ("tip", "b.txt", "3\n"),
        ],
    );
    let (old, new, tip) = (&ids[0], &ids[1], &ids[2]);
    c.pull_ref(7, old);
    c.api(7, new, "feature");
    c.passed(new);
    let v = c.gate(new);
    assert_eq!(v["allow"], json!(false), "{v}");
    let reason = v["reason"].as_str().unwrap();
    for sha in [old, new, tip] {
        assert!(reason.contains(short(sha)), "{} is named: {v}", short(sha));
    }
}

/// The API names another head than the one asked: still refused.
#[test]
fn a_head_the_api_does_not_name_is_refused() {
    let mut c = Case::new("lag-api");
    let ids = c.branch(
        "feature",
        &[
            ("old", "b.txt", "1\n"),
            ("new", "b.txt", "2\n"),
            ("tip", "b.txt", "3\n"),
        ],
    );
    let (old, new, tip) = (&ids[0], &ids[1], &ids[2]);
    c.pull_ref(7, old);
    c.api(7, tip, "feature");
    c.passed(new);
    let v = c.gate(new);
    assert_eq!(v["allow"], json!(false), "{v}");
}

/// PR 7 changes a check path; open PR 11 of task c1 has a test commit at the head its API and
/// branch name, while its pull ref lags at the base: the merge order sees the test commit.
#[test]
fn the_merge_order_reads_a_lagging_pull_request_at_the_api_head() {
    let mut c = Case::new("lag-order");
    let seven = c.branch("feature", &[("checks", ".github/x", "x\n")]);
    let head = &seven[0];
    c.pull_ref(7, head);
    c.api(7, head, "feature");
    c.passed(head);
    let eleven = c.branch(
        "c1",
        &[(
            "test: c1\n\nAcceptance-Test: tests/test_c1.py",
            "tests/test_c1.py",
            "def test_c1():\n    assert True\n",
        )],
    );
    let test_commit = &eleven[0];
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
    let reason = v["reason"].as_str().unwrap();
    let waited = format!(
        "#11 (task c1, test commit {}: tests/test_c1.py)",
        &test_commit[..7]
    );
    assert!(
        reason.contains(&waited),
        "#11's test commit is waited for: {v}"
    );
}
