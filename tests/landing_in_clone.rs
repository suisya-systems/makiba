//! Issue 1210: makibad's merge act fetches the landing into the project's clone before it tells it.
//!
//! A worker's `git fetch origin` reads the project's clone (its `refs/remotes/origin/*`), not
//! GitHub. The merge act told the secretary "makibad merged ..." as soon as GitHub answered, while
//! the clone was fetched only after the PR watch recorded the landing, 25 to 45 s later; a worker
//! told at once to take the landing fetched an old main. Now the act's thread fetches the default
//! branch into the clone before the outcome is written, and the notice says whether the clone
//! holds the merge:
//!
//! - the clone's tracking ref holds the merge when `merge_done` is written, and the notice says so;
//! - a fetched branch that lacks the merge, or a fetch that fails, is told as not held.
//!
//! A local origin stands for GitHub: the project's clone sits in the repositories folder with the
//! origin URL `https://github.com/o/<name>` rewritten to the local origin (`insteadOf`). `gh` is a
//! stand-in script (`MAKIBA_GH`): the act's GraphQL read answers the pull request open at its head
//! with no merge queue, and the REST merge answers `merged` with the merge commit, after moving
//! the origin's `main` to it when the case says the merge lands. The attempt is written as the
//! door writes it; no makibad loop runs, the test calls the pass itself.

mod common;

use makiba::daemon::merge::{self, Merge};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

/// The sentences the notice ends with (Issue 1210).
const HOLDS: &str = "The project's clone holds it: a worker's git fetch origin sees it now.";
const LACKS: &str = "The project's clone does not hold it yet, so a worker's git fetch origin does not see it yet; makibad fetches it again once the PR watch records the landing.";

/// A hang watchdog only: the test waits for the outcome record.
const WATCHDOG: Duration = Duration::from_secs(20);

/// The stand-in for `gh`. The case's folder is named by the repository in the arguments
/// (`repos/o/<name>/...` or `name=<name>`). Every call is logged in `calls`. The REST merge
/// (`-X PUT`) moves the origin named in `origin` to the commit in `land` when that file exists,
/// then prints `put.out`; any GraphQL call prints `read.json`.
const STAND_IN: &str = r#"#!/bin/sh
name=""
for a in "$@"; do
  case "$a" in
    repos/*) r=${a#repos/}; r=${r#*/}; name=${r%%/*} ;;
    name=*) name=${a#name=} ;;
  esac
done
dir="$FAKE_GH_DIR/$name"
echo "$*" >> "$dir/calls"
case "$*" in
  *"-X PUT"*)
    if [ -e "$dir/land" ]; then
      git -C "$(cat "$dir/origin")" update-ref refs/heads/main "$(cat "$dir/land")" || exit 3
    fi
    cat "$dir/put.out"; exit 0 ;;
  *graphql*) cat "$dir/read.json"; exit 0 ;;
esac
echo "unexpected call: $*" >&2; exit 2
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The stand-in's folder, which also holds the repositories folder. The environment is set once.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| common::exe::private_folder("landing-in-clone"));
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        std::fs::create_dir_all(home.path().join("repos")).unwrap();
        // SAFETY: set once, before this file's tests read the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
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

/// How the case's merge goes.
#[derive(PartialEq)]
enum Way {
    /// The REST merge moves the origin's `main` to the merge commit.
    Lands,
    /// The REST merge answers the merge commit, but the origin's `main` does not move.
    MainStays,
    /// The clone's fetch fails: its origin URL is rewritten to a folder that does not exist.
    FetchFails,
}

/// One merge act's world: an origin, the project's clone, `state.db` with one open attempt.
struct Case {
    _tmp: tempfile::TempDir,
    clone: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    /// The origin's `main` before the merge.
    base: String,
    /// The merge commit GitHub answers.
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
        // The pull request's head and the merge commit GitHub makes of it, off `main` until the
        // merge lands.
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

        let gh = home.join(name);
        std::fs::create_dir_all(&gh).unwrap();
        std::fs::write(gh.join("origin"), origin.display().to_string()).unwrap();
        if way == Way::Lands {
            std::fs::write(gh.join("land"), &merge).unwrap();
        }
        let read = json!({"data": {"repository": {"pullRequest": {
            "id": format!("PR_{name}"), "state": "OPEN", "headRefOid": head,
            "isMergeQueueEnabled": false, "isInMergeQueue": false, "mergeQueueEntry": null,
            "mergeCommit": null, "mergedAt": null}}}});
        std::fs::write(gh.join("read.json"), read.to_string()).unwrap();
        let body =
            json!({"sha": merge, "merged": true, "message": "Pull Request successfully merged"});
        std::fs::write(
            gh.join("put.out"),
            format!("HTTP/2.0 200 OK\nContent-Type: application/json; charset=utf-8\n\n{body}\n"),
        )
        .unwrap();

        let state = tmp.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let db = state.join("state.db");
        let w = StateWriter::open(&db).unwrap();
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
                "INSERT OR IGNORE INTO projects (slug, display_name) VALUES (?1, ?1)",
                [name],
            )
            .unwrap();
        // The attempt as the door's verb `merge` writes it, of this start.
        w.append_event(&NewEvent {
            kind: "merge_attempted",
            actor: Some("secretary"),
            payload: Some(&json!({"repo": format!("o/{name}"), "pr": 7, "head": head,
                                  "method": "squash", "command": null, "task_id": "t1",
                                  "boot": merge::boot(), "approved_by": null})),
            run_task_id: Some("t1"),
            ..Default::default()
        })
        .unwrap();
        Case {
            _tmp: tmp,
            clone,
            gh,
            db,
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

    fn outcomes(&self, kind: &str) -> Vec<Value> {
        let db = self.conn();
        let mut st = db
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        st.query_map([kind], |r| r.get::<_, String>(0))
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

    /// Run the merge pass until `merge_done` is recorded; the clone's tracking ref at that moment.
    fn run_until_done(&self) -> String {
        let w = StateWriter::open(&self.db).unwrap();
        let mut m = Merge::new();
        let deadline = Instant::now() + WATCHDOG;
        loop {
            m.pass(&w).unwrap();
            if !self.outcomes("merge_done").is_empty() {
                return self.tracking();
            }
            for kind in ["merge_failed", "merge_unknown"] {
                assert!(
                    self.outcomes(kind).is_empty(),
                    "{kind}: {:?}; calls:\n{}",
                    self.outcomes(kind),
                    self.calls()
                );
            }
            assert!(
                Instant::now() < deadline,
                "no outcome within the watchdog; calls:\n{}",
                self.calls()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The one merge notice, which names the merge.
    fn the_notice(&self) -> String {
        let notices = self.notices();
        assert_eq!(notices.len(), 1, "{notices:?}");
        let n = notices[0].clone();
        assert!(n.contains("makibad merged o/"), "{n}");
        assert!(n.contains(&self.merge[..7]), "{n}");
        n
    }
}

#[test]
fn makibads_merge_is_told_after_the_clone_holds_it() {
    let c = Case::new("lands", Way::Lands);
    assert_eq!(c.tracking(), c.base, "the clone starts at the base");
    let tracking = c.run_until_done();
    assert_eq!(
        tracking,
        c.merge,
        "when merge_done is recorded, the clone's origin/main holds the merge; calls:\n{}",
        c.calls()
    );
    assert_eq!(c.outcomes("merge_done").len(), 1);
    let n = c.the_notice();
    assert!(n.ends_with(HOLDS), "{n}");
    assert!(!n.contains(LACKS), "{n}");
}

#[test]
fn a_merge_the_fetched_tip_lacks_is_told_not_held() {
    let c = Case::new("stays", Way::MainStays);
    let tracking = c.run_until_done();
    assert_eq!(tracking, c.base, "the origin's main did not move");
    assert_eq!(c.outcomes("merge_done").len(), 1);
    let n = c.the_notice();
    assert!(n.ends_with(LACKS), "{n}");
    assert!(!n.contains(HOLDS), "{n}");
}

#[test]
fn a_failed_fetch_is_told_not_held() {
    let c = Case::new("fails", Way::FetchFails);
    let tracking = c.run_until_done();
    assert_eq!(tracking, c.base, "the fetch failed");
    assert_eq!(c.outcomes("merge_done").len(), 1);
    let n = c.the_notice();
    assert!(n.ends_with(LACKS), "{n}");
    assert!(!n.contains(HOLDS), "{n}");
}
