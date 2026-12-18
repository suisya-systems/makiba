//! Issue 2360 (follow-up of Issue 2351): GitHub's `refs/pull/<n>/head` can lag behind a pull
//! request's head while its head branch and the API's `headRefOid` are at the head. The landing
//! readers read the pull ref alone: the landing order check named every task unchecked ("#N is at
//! X at origin, not at Y"), and the landing scan could not read a head whose objects only the
//! head branch holds.
//!
//! Landing order check (`Crosscheck::pass`):
//! - The waiting pull request's ref lags: the check goes on to its candidates.
//! - A candidate's ref lags: the candidate is read at its head.
//! - A candidate whose API names another head is unchecked, naming every value.
//!
//! Landing scan (`Landing::pass`):
//! - A run's ref lags, its branch and the API at its head: its test commit is named.
//! - Its branch is at a commit that does not hold its head: not read, naming every value.
//! - Its branch is past its head: its test commit is still named.
//!
//! The world is tests/landing_crosscheck_2078.rs's, cut down: a local origin publishing
//! `refs/pull/<n>/head`, the project's clone made before any pull request's commit (so their
//! objects come only by fetch), a `gh` stand-in answering `pr view` from files, and
//! `.github/acceptance-check` on the base. No case reaches the checker, so no pytest runs. No
//! makibad loop: the test calls the passes and waits on their records.

mod common;

use makiba::daemon::crosscheck::Crosscheck;
use makiba::daemon::gate;
use makiba::daemon::landing::Landing;
use makiba::daemon::prepare::Places;
use makiba::daemon::prwatch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(120);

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
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "acceptance");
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

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < WAIT, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn short(sha: &str) -> &str {
    &sha[..12]
}

/// One project: an origin with `main` (an acceptance check on it), the project's clone made
/// from it, `state.db`.
struct Case {
    tmp: tempfile::TempDir,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    base: String,
}

impl Case {
    fn new(name: &str) -> Case {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git_in(&origin, &["init", "-q", "-b", "main"]);
        let gh = home.join(name);
        std::fs::create_dir_all(&gh).unwrap();
        let db = tmp.path().join("state.db");
        let mut c = Case {
            tmp,
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            base: String::new(),
        };
        c.base = c.commit(
            "base",
            &[
                ("a.txt", "a\n"),
                (".github/acceptance-check", "acceptance\n"),
            ],
        );
        let repos = home.join("repos");
        let clone = repos.join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git_in(&repos, &["clone", "-q", c.origin.to_str().unwrap(), name]);
        let url = format!("https://github.com/o/{name}");
        git_in(&clone, &["remote", "set-url", "origin", &url]);
        git_in(
            &clone,
            &[
                "config",
                &format!("url.{}.insteadOf", c.origin.display()),
                &url,
            ],
        );
        let w = c.writer();
        for task in ["p", "c1", "q"] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: name,
                title: Some("T"),
                status: Some("in_use"),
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
        c
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.db).unwrap()
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn commit(&self, msg: &str, files: &[(&str, &str)]) -> String {
        for (path, content) in files {
            let dest = self.origin.join(path);
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::write(&dest, content).unwrap();
        }
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Commits on a new branch `branch` from the base: their ids.
    fn branch(&self, branch: &str, commits: &[(&str, &[(&str, &str)])]) -> Vec<String> {
        self.git(&["checkout", "-q", "-b", branch, &self.base]);
        let ids = commits
            .iter()
            .map(|(msg, files)| self.commit(msg, files))
            .collect();
        self.git(&["checkout", "-q", "main"]);
        ids
    }

    fn pull_ref(&self, pr: i64, at: &str) {
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), at]);
    }

    fn api(&self, pr: i64, head: &str, branch: &str) {
        let view = json!({"number": pr, "url": format!("https://github.com/{}/pull/{pr}", self.repo),
                          "baseRefName": "main", "headRefOid": head, "headRefName": branch});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
    }

    /// Task c1's pull request 11: its test commit alone on branch `c1`. Its id.
    fn c1_test_commit(&self) -> String {
        let ids = self.branch(
            "c1",
            &[(
                "test: c1\n\nAcceptance-Test: tests/test_c1.py",
                &[("tests/test_c1.py", "def test_c1():\n    assert True\n")],
            )],
        );
        ids[0].clone()
    }

    /// `task`'s pull request `pr` recorded at `head`.
    fn opened(&self, task: &str, pr: i64, head: &str) {
        prwatch::register(&self.writer(), "pr_opened", task, &self.repo, pr, head).unwrap();
    }

    fn append(&self, task: &str, kind: &str, payload: Value) {
        self.writer()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some(task),
                ..Default::default()
            })
            .unwrap();
    }

    /// The PR watch told pull request 7 of task p ready at `head`.
    fn ready(&self, head: &str) {
        self.append(
            "p",
            "queue_readiness",
            json!({"repo": self.repo, "pr": 7, "head_oid": head, "task_id": "p",
                   "base": "main", "base_tip": self.base, "ci_base": self.base,
                   "merge_state": "clean", "verdict": "ready", "reason": Value::Null,
                   "own_checks": [], "landings": [], "watched": false, "command": Value::Null}),
        );
    }

    fn events(&self, kind: &str) -> Vec<Value> {
        let db = Connection::open(&self.db).unwrap();
        let mut st = db
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        st.query_map([kind], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    }

    fn places(&self) -> Places {
        Places {
            workers: self.tmp.path().join("workers"),
            docs: self.tmp.path().join("docs"),
            repos: init().join("repos"),
            settings: self.tmp.path().join("settings"),
            state_db: self.db.clone(),
        }
    }

    /// Pull request 7 of task p, its head ready: lagging at its first commit when `lag`. Its head.
    fn waiting(&self, lag: bool) -> String {
        let ids = self.branch(
            "feature",
            &[("one", &[("b.txt", "1\n")]), ("two", &[("b.txt", "2\n")])],
        );
        let head = ids[1].clone();
        self.pull_ref(7, if lag { &ids[0] } else { &head });
        self.api(7, &head, "feature");
        self.opened("p", 7, &head);
        self.ready(&head);
        head
    }

    /// The first landing order check: c1's entry.
    fn crosscheck_c1(&self) -> Value {
        let mut cc = Crosscheck::new(self.places()).every(Duration::ZERO);
        let w = self.writer();
        wait("crosscheck_ended", || {
            cc.pass(&w).unwrap();
            !self.events("crosscheck_ended").is_empty()
        });
        let ended = self.events("crosscheck_ended").remove(0);
        ended["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["task_id"] == "c1")
            .unwrap_or_else(|| panic!("c1 is not in {ended}"))
            .clone()
    }

    /// Another pull request of task q lands a change of `.github/x` on main; the first landing
    /// scan's record.
    fn landing_scan(&self) -> Value {
        let merge = self.commit("landing of q", &[(".github/x", "x\n")]);
        self.append(
            "q",
            "pr_merged",
            json!({"repo": self.repo, "pr": 90, "title": "T", "task_id": "q",
                   "merge_commit": merge}),
        );
        let mut l = Landing::from_env(init().join("repos"));
        let w = self.writer();
        wait("landing_scanned", || {
            l.pass(&w).unwrap();
            !self.events("landing_scanned").is_empty()
        });
        self.events("landing_scanned").remove(0)
    }
}

// ---- the landing order check -----------------------------------------------------------------

/// The waiting pull request's ref lags; its branch and the API are at its head: the check reaches
/// the candidate, which holds its test commit alone.
#[test]
fn the_check_goes_on_past_a_lagging_waiting_pull_request() {
    let c = Case::new("cc-lag-waiting");
    c.waiting(true);
    let m = c.c1_test_commit();
    c.pull_ref(11, &m);
    c.api(11, &m, "c1");
    c.opened("c1", 11, &m);
    let t = c.crosscheck_c1();
    let why = t["why"].as_str().unwrap_or_default();
    assert!(why.contains("only its test commit"), "{t}");
}

/// A candidate's ref lags at the base; its branch and the API are at its test commit: it is read
/// at its head.
#[test]
fn a_lagging_candidate_is_read_at_its_head() {
    let c = Case::new("cc-lag-candidate");
    c.waiting(false);
    let m = c.c1_test_commit();
    c.pull_ref(11, &c.base);
    c.api(11, &m, "c1");
    c.opened("c1", 11, &m);
    let t = c.crosscheck_c1();
    let why = t["why"].as_str().unwrap_or_default();
    assert!(why.contains("only its test commit"), "{t}");
}

/// A candidate's ref lags and the API names another commit: unchecked, naming the pull ref's and
/// the API's values, its recorded head, and the branch unread.
#[test]
fn a_candidate_the_api_does_not_name_is_unchecked_with_every_value() {
    let c = Case::new("cc-lag-api");
    c.waiting(false);
    let m = c.c1_test_commit();
    let other = c.branch("other", &[("other", &[("o.txt", "o\n")])]);
    c.pull_ref(11, &c.base);
    c.api(11, &other[0], "c1");
    c.opened("c1", 11, &m);
    let t = c.crosscheck_c1();
    assert_eq!(t["outcome"], "unchecked", "{t}");
    let why = t["why"].as_str().unwrap();
    for sha in [&c.base, &other[0], &m] {
        assert!(why.contains(sha.as_str()), "{} is named: {t}", short(sha));
    }
    assert!(why.contains("unread"), "the branch is named unread: {t}");
}

// ---- the landing scan ------------------------------------------------------------------------

/// A run's ref lags at the base; its branch and the API are at its head: its test commit is named.
#[test]
fn the_scan_reads_a_lagging_run_at_its_head() {
    let c = Case::new("ls-lag");
    let m = c.c1_test_commit();
    c.pull_ref(11, &c.base);
    c.api(11, &m, "c1");
    c.opened("c1", 11, &m);
    let s = c.landing_scan();
    let tasks = s["tasks"].as_array().unwrap();
    assert!(
        tasks
            .iter()
            .any(|t| t["task_id"] == "c1" && t["test_commit"] == json!(m)),
        "c1's test commit is named: {s}"
    );
}

/// A run's ref lags; its branch is at a commit that does not hold its head (the head's objects
/// reachable from no ref at origin): not read, naming the pull ref's, the branch's and the API's
/// values.
#[test]
fn the_scan_names_every_value_when_the_branch_does_not_hold_the_head() {
    let c = Case::new("ls-lag-away");
    let m = c.c1_test_commit();
    let away = c.branch("away", &[("away", &[("w.txt", "w\n")])]);
    c.git(&["update-ref", "refs/heads/c1", &away[0]]);
    c.git(&["branch", "-q", "-D", "away"]);
    c.pull_ref(11, &c.base);
    c.api(11, &m, "c1");
    c.opened("c1", 11, &m);
    let s = c.landing_scan();
    let not_read = s["not_read"].as_array().unwrap();
    let why = not_read
        .iter()
        .find(|t| t["task_id"] == "c1")
        .and_then(|t| t["why"].as_str())
        .unwrap_or_else(|| panic!("c1 is not read: {s}"));
    for sha in [&c.base, &away[0], &m] {
        assert!(why.contains(sha.as_str()), "{} is named: {s}", short(sha));
    }
}

/// A run's ref lags; its branch is one commit past its head: the branch brought the head, and its
/// test commit is named as before.
#[test]
fn the_scan_reads_a_run_whose_branch_is_past_its_head() {
    let c = Case::new("ls-lag-past");
    let m = c.c1_test_commit();
    c.git(&["checkout", "-q", "c1"]);
    c.commit("fix", &[("c1.py", "x = 1\n")]);
    c.git(&["checkout", "-q", "main"]);
    c.pull_ref(11, &c.base);
    c.api(11, &m, "c1");
    c.opened("c1", 11, &m);
    let s = c.landing_scan();
    let tasks = s["tasks"].as_array().unwrap();
    assert!(
        tasks
            .iter()
            .any(|t| t["task_id"] == "c1" && t["test_commit"] == json!(m)),
        "c1's test commit is named: {s}"
    );
}
