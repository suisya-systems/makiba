//! Issue 1220: the PR watch tells of a landing makibad did not make (by hand, or by a merge queue)
//! only after it fetched the landing into the project's clone.
//!
//! A worker's `git fetch origin` reads the project's clone (its `refs/remotes/origin/*`), not
//! GitHub. The PR watch's state poller read a pull request merged and the loop wrote `pr_merged`
//! with its notice to the secretary at once, while the clone was fetched only by the landing pass
//! that `pr_merged` makes due, 5 to 12 s later; a worker told at once to take the landing fetched
//! an old main. Now the poller fetches the default branch into the clone (`belt::in_clone`) before
//! it brings back a merged read, and the notice says whether the clone holds the merge, as the
//! merge act does since Issue 1210:
//!
//! - the clone's tracking ref holds the merge when `pr_merged` is written, and the notice says so;
//! - a fetched branch that lacks the merge, or a fetch that fails, is told as not held.
//!
//! A local origin stands for GitHub: the project's clone sits in the repositories folder with the
//! origin URL `https://github.com/o/<name>` rewritten to the local origin (`insteadOf`). `gh` is a
//! stand-in script (`MAKIBA_GH`): `gh pr view` answers the pull request merged by hand with the
//! case's merge commit, the CI reads answer one check still running, anything else fails. No
//! makibad loop runs and no belt: the test calls the PR watch's pass itself, so nothing else
//! fetches the clone.

mod common;

use makiba::daemon::prwatch::{self, PrWatch};
use makiba::db::writer::StateWriter;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

/// The sentences the notice ends with (Issue 1210's, reused).
const HOLDS: &str = "The project's clone holds it: a worker's git fetch origin sees it now.";
const LACKS: &str = "The project's clone does not hold it yet, so a worker's git fetch origin does not see it yet; makibad fetches it again once the PR watch records the landing.";

/// A hang watchdog only: the test waits for the `pr_merged` record.
const WATCHDOG: Duration = Duration::from_secs(20);
const MERGED_AT: &str = "2026-12-01T00:00:00Z";

/// The stand-in for `gh`. The case's folder is named by the repository in the arguments
/// (`--repo github.com/o/<name>` or `repos/o/<name>/...`). Every call is logged in `calls`.
const STAND_IN: &str = r#"#!/bin/sh
name=""
prev=""
for a in "$@"; do
  case "$prev" in
    --repo) r=${a#github.com/}; name=${r#*/} ;;
  esac
  case "$a" in
    repos/*) r=${a#repos/}; r=${r#*/}; name=${r%%/*} ;;
  esac
  prev=$a
done
dir="$FAKE_GH_DIR/$name"
mkdir -p "$dir"
echo "$*" >> "$dir/calls"
case "$*" in
  "pr view"*) cat "$dir/read.json"; exit 0 ;;
  *check-runs*) echo '{"name":"ci","status":"in_progress","conclusion":null}'; exit 0 ;;
  */status*) exit 0 ;;
  *actions/runs*) echo in_progress; exit 0 ;;
esac
echo "unexpected call: $*" >&2; exit 2
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The stand-in's folder, which also holds the repositories folder. The environment is set once.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| common::exe::private_folder("prwatch-landing-in-clone"));
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        std::fs::create_dir_all(home.path().join("repos")).unwrap();
        // SAFETY: set once, before this file's tests start a thread of their own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "50");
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
            "-c",
            "init.defaultBranch=main",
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

/// How the case's landing goes.
#[derive(PartialEq)]
enum Way {
    /// The origin's `main` holds the merge commit GitHub reads.
    Lands,
    /// GitHub reads the merge commit, but the origin's `main` does not hold it.
    MainStays,
    /// The clone's fetch fails: its origin URL is rewritten to a folder that does not exist.
    FetchFails,
}

/// One landing's world: an origin, the project's clone, `state.db` with one followed pull
/// request, and a PR watch on it.
struct Case {
    _tmp: tempfile::TempDir,
    clone: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    w: StateWriter,
    watch: PrWatch,
    /// The origin's `main` before the landing.
    base: String,
    /// The merge commit GitHub reads.
    merge: String,
}

impl Case {
    fn new(name: &str, way: Way) -> Case {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git_in(&origin, &["init", "-q", "-b", "main"]);
        std::fs::write(origin.join("a.txt"), "base\n").unwrap();
        git_in(&origin, &["add", "a.txt"]);
        git_in(&origin, &["commit", "-q", "-m", "base"]);
        let base = git_in(&origin, &["rev-parse", "HEAD"]);
        git_in(&origin, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(origin.join("a.txt"), "feature\n").unwrap();
        git_in(&origin, &["commit", "-q", "-am", "feature"]);
        let head = git_in(&origin, &["rev-parse", "HEAD"]);
        git_in(&origin, &["checkout", "-q", "main"]);
        git_in(
            &origin,
            &["merge", "-q", "--no-ff", "-m", "merge", "feature"],
        );
        let merge = git_in(&origin, &["rev-parse", "HEAD"]);
        git_in(&origin, &["update-ref", "refs/merged", &merge]);
        git_in(&origin, &["reset", "-q", "--hard", &base]);

        // The clone, made before the landing: its origin/main is the base.
        let clone = home.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git_in(
            &home.join("repos"),
            &["clone", "-q", origin.to_str().unwrap(), name],
        );
        let url = format!("https://github.com/o/{name}");
        git_in(&clone, &["remote", "set-url", "origin", &url]);
        let to = if way == Way::FetchFails {
            tmp.path().join("no-such-origin")
        } else {
            origin.clone()
        };
        git_in(
            &clone,
            &["config", &format!("url.{}.insteadOf", to.display()), &url],
        );
        // The landing on GitHub, by hand.
        if way != Way::MainStays {
            git_in(&origin, &["update-ref", "refs/heads/main", &merge]);
        }

        let gh = home.join(name);
        std::fs::create_dir_all(&gh).unwrap();
        let read = json!({"state": "MERGED", "mergedAt": MERGED_AT,
                          "mergedBy": {"login": "owner"}, "headRefOid": head,
                          "mergeCommit": {"oid": merge}, "title": "T"});
        std::fs::write(gh.join("read.json"), read.to_string()).unwrap();

        let state = tmp.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let db = state.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let project = w.ensure_project(name, None, Some(&url)).unwrap();
        w.conn()
            .execute(
                "INSERT INTO runs (task_id, project_id, pattern, title, status)
                 VALUES ('t1', ?1, 'B', 't1', 'in_use')",
                [project],
            )
            .unwrap();
        prwatch::register(&w, "pr_opened", "t1", &format!("o/{name}"), 7, &head).unwrap();
        Case {
            _tmp: tmp,
            clone,
            gh,
            db,
            w,
            watch: PrWatch::from_env(),
            base,
            merge,
        }
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.gh.join("calls")).unwrap_or_default()
    }

    fn merged(&self) -> Vec<Value> {
        let db = self.conn();
        let mut st = db
            .prepare("SELECT payload_json FROM events WHERE kind = 'pr_merged' ORDER BY id")
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    }

    fn notices(&self) -> Vec<String> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = 'secretary'
                 AND kind = 'notice' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The clone's tracking ref of `main`, which a worker's `git fetch origin` reads.
    fn tracking(&self) -> String {
        git_in(&self.clone, &["rev-parse", "refs/remotes/origin/main"])
    }

    /// Run the PR watch's pass until `pr_merged` is recorded; the clone's tracking ref at that
    /// moment.
    fn run_until_merged(&mut self) -> String {
        let deadline = Instant::now() + WATCHDOG;
        loop {
            self.watch.pass(&self.w).unwrap();
            if !self.merged().is_empty() {
                return self.tracking();
            }
            assert!(
                Instant::now() < deadline,
                "no pr_merged within the watchdog; calls:\n{}",
                self.calls()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The one landing notice, which tells the hand merge and names the merge commit.
    fn the_notice(&self) -> String {
        let notices: Vec<String> = self
            .notices()
            .into_iter()
            .filter(|n| n.contains("was merged by hand"))
            .collect();
        assert_eq!(notices.len(), 1, "{:?}", self.notices());
        let n = notices[0].clone();
        assert!(n.contains(&self.merge[..7]), "{n}");
        n
    }
}

#[test]
fn a_hand_landing_is_told_after_the_clone_holds_it() {
    let mut c = Case::new("lands", Way::Lands);
    assert_eq!(c.tracking(), c.base, "the clone starts at the base");
    let tracking = c.run_until_merged();
    assert_eq!(
        tracking,
        c.merge,
        "when pr_merged is recorded, the clone's origin/main holds the merge; calls:\n{}",
        c.calls()
    );
    assert_eq!(c.merged().len(), 1);
    let n = c.the_notice();
    assert!(n.ends_with(HOLDS), "{n}");
    assert!(!n.contains(LACKS), "{n}");
}

#[test]
fn a_landing_the_fetched_tip_lacks_is_told_not_held() {
    let mut c = Case::new("stays", Way::MainStays);
    let tracking = c.run_until_merged();
    assert_eq!(tracking, c.base, "the origin's main did not move");
    assert_eq!(c.merged().len(), 1);
    let n = c.the_notice();
    assert!(n.ends_with(LACKS), "{n}");
    assert!(!n.contains(HOLDS), "{n}");
}

#[test]
fn a_failed_fetch_is_told_not_held() {
    let mut c = Case::new("fails", Way::FetchFails);
    let tracking = c.run_until_merged();
    assert_eq!(tracking, c.base, "the fetch failed");
    assert_eq!(c.merged().len(), 1);
    let n = c.the_notice();
    assert!(n.ends_with(LACKS), "{n}");
    assert!(!n.contains(HOLDS), "{n}");
}
