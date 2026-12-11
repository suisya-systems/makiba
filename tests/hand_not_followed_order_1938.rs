//! Issue 1938: the hand-merge request makibad makes for a pull request it does not follow
//! (Issue 1791) names the merge orders the person set on that pull request.
//!
//! - The person ordered that the pull request merges only after pull request #41, which has not
//!   landed: the notice to the secretary says not before #41 has landed.
//! - An order whose pull request (#40) has landed is not named.
//!
//! The world is that of `tests/hand_not_followed_1791.rs`, shortened.

mod common;

use makiba::daemon::prwatch::{self, PrWatch};
use makiba::db::writer::{NewEvent, StateWriter};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(20);

const STAND_IN: &str = r#"#!/bin/sh
# gh pr view <n> --repo github.com/<o>/<n> --json ...: the file pr-<n>.json of the repository's
# folder, else a failure. gh api --paginate repos/<o>/<n>/...: the CI reads of a head, all
# passed and finished. Every call is logged whole, one line, in the repository's folder (calls).
all="$*"
case "$1 $2" in
  "pr view")
    num=$3; shift 3; repo=
    while [ $# -gt 0 ]; do
      case "$1" in
        --repo) repo=${2#github.com/}; shift 2 ;;
        --json) shift 2 ;;
        *) echo "unexpected argument: $1" >&2; exit 2 ;;
      esac
    done ;;
  "api --paginate")
    path=$3
    rest=${path#repos/}
    owner=${rest%%/*}; rest=${rest#*/}
    repo="$owner/${rest%%/*}" ;;
  *) echo "unexpected call: $all" >&2; exit 2 ;;
esac
case "$repo" in */*) ;; *) echo "unexpected repo: $repo" >&2; exit 2 ;; esac
dir="$FAKE_GH_DIR/${repo%%/*}_${repo#*/}"
mkdir -p "$dir"
echo "$all" >> "$dir/calls"
case "$all" in
  "pr view"*)
    f="$dir/pr-$num.json"
    if [ -e "$f" ]; then cat "$f"; else echo "not found" >&2; exit 1; fi ;;
  *check-runs*) echo '{"name":"ci","status":"completed","conclusion":"success"}' ;;
  */status*) ;;
  *actions/runs*) echo completed ;;
  *) echo "unexpected call: $all" >&2; exit 2 ;;
esac
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The folder the tests share (the stand-in and its answers), with the environment set once
/// before any test starts a thread.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(&script, STAND_IN);
        std::fs::create_dir_all(root.join("answers")).unwrap();
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "50");
            std::env::set_var("MAKIBA_PRWATCH_BUDGET_MS", "3000");
            std::env::set_var("MAKIBA_LAUNCH_AGENT", "fake");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

/// The stand-in's folder of `repo` (`o/n`).
fn answers(home: &Path, repo: &str) -> PathBuf {
    let dir = home.join("answers").join(repo.replace('/', "_"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The stand-in answers `repo#5` with `v` (written whole, then renamed into place).
fn answer(home: &Path, repo: &str, v: &Value) {
    let dir = answers(home, repo);
    let tmp = dir.join("pr-5.json.tmp");
    std::fs::write(&tmp, v.to_string()).unwrap();
    std::fs::rename(&tmp, dir.join("pr-5.json")).unwrap();
}

/// A pull request read open at `head` with the merge state `status`.
fn open(head: &str, status: &str, draft: bool) -> Value {
    let mergeable = match status {
        "DIRTY" => "CONFLICTING",
        "UNKNOWN" => "UNKNOWN",
        _ => "MERGEABLE",
    };
    json!({"state": "OPEN", "mergedAt": null, "mergedBy": null, "headRefOid": head,
           "mergeCommit": null, "title": "T", "mergeable": mergeable,
           "mergeStateStatus": status, "isDraft": draft})
}

/// A state database with one project, and a PR watch on it.
struct Org {
    _tmp: tempfile::TempDir,
    w: StateWriter,
    watch: PrWatch,
    project: i64,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        let project = w
            .ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        Org {
            _tmp: tmp,
            w,
            watch: PrWatch::from_env(),
            project,
        }
    }

    /// A run of `task` with `status`, and its pull request `repo#5` opened at `head`.
    fn opened(&self, task: &str, status: &str, repo: &str, head: &str) {
        self.w
            .conn()
            .execute(
                "INSERT INTO runs (task_id, project_id, pattern, title, status)
                 VALUES (?1, ?2, 'B', ?1, ?3)",
                rusqlite::params![task, self.project, status],
            )
            .unwrap();
        prwatch::register(&self.w, "pr_opened", task, repo, 5, head).unwrap();
    }

    /// Whether a `ci_completed` `passed` of `head` is recorded.
    fn passed(&self, head: &str) -> bool {
        self.w
            .conn()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'ci_completed'
                   AND json_extract(payload_json, '$.head_oid') = ?1
                   AND json_extract(payload_json, '$.status') = 'passed')",
                [head],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The bodies of the notices to the secretary, oldest first.
    fn notices(&self) -> Vec<String> {
        let mut q = self
            .w
            .conn()
            .prepare(
                "SELECT body FROM messages WHERE recipient = 'secretary' AND kind = 'notice'
                 ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|b| b.unwrap())
            .collect()
    }

    /// The notices that start with `prefix`.
    fn starting(&self, prefix: &str) -> Vec<String> {
        self.notices()
            .into_iter()
            .filter(|b| b.starts_with(prefix))
            .collect()
    }

    /// Run the pass until the CI-passed notice of `repo#5` at `head` is written.
    fn until_passed_notice(&mut self, repo: &str, head: &str) -> String {
        let prefix = passed_prefix(repo, head);
        let until = Instant::now() + WAIT;
        loop {
            self.watch.pass(&self.w).unwrap();
            if self.passed(head) {
                let n = self.starting(&prefix);
                if let Some(b) = n.first() {
                    return b.clone();
                }
            }
            assert!(Instant::now() < until, "timed out waiting for the notice");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn passed_prefix(repo: &str, head: &str) -> String {
    format!("CI passed for {repo}#5 at {}:", &head[..7])
}

/// The Issue's case: an order recorded on an unfollowed pull request is named in the notice.
#[test]
fn the_hand_merge_request_for_an_unfollowed_pull_request_names_its_merge_orders() {
    let home = init();
    let mut org = Org::new();
    let (repo, head) = ("o/ordered", "6".repeat(40));
    answer(&home, repo, &open(&head, "CLEAN", false));
    org.opened("t1", "abandoned", repo, &head);
    for after in [40, 41] {
        org.w
            .append_event(&NewEvent {
                kind: "merge_order_set",
                actor: Some("person"),
                payload: Some(
                    &json!({"repo": repo, "pr": 5, "after": "pr", "number": after,
                                      "project": null, "reason": "goes first", "by": "person"}),
                ),
                run_task_id: Some("t1"),
                ..Default::default()
            })
            .unwrap();
    }
    org.w
        .append_event(&NewEvent {
            kind: "pr_merged",
            actor: Some("makibad"),
            payload: Some(&json!({"repo": repo, "pr": 40})),
            ..Default::default()
        })
        .unwrap();

    org.until_passed_notice(repo, &head);
    let told = org.starting("A hand-merge request, pending entry");
    assert_eq!(told.len(), 1, "{:?}", org.notices());
    assert!(
        told[0].contains("Not before pull request #41 has landed."),
        "{:?}",
        told[0]
    );
    assert!(
        !told[0].contains("#40"),
        "a landed order is not named: {:?}",
        told[0]
    );
}
