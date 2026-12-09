//! Issue 1791: makibad makes the hand-merge request for a pull request it does not follow.
//!
//! - CI passed on a pull request no run follows: a pending entry of kind `merge`, `escalated`,
//!   with `hand` in its context and the reason "not followed", is made by makibad itself; it
//!   holds the task, and the secretary gets one notice that names the entry.
//! - A pull request that is followed gets none (the queue-readiness rule decides it), and a
//!   second pass makes no second entry.
//!
//! The world is that of `tests/pr_merge_state.rs` (a stand-in `gh`, the PR watch's pass on a
//! state database of its own), shortened.

mod common;

use makiba::daemon::prwatch::{self, PrWatch};
use makiba::db::writer::StateWriter;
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

    /// The hand-merge entries: (question, context) of each pending entry of kind `merge`.
    fn hands(&self) -> Vec<(String, Value)> {
        let mut q = self
            .w
            .conn()
            .prepare("SELECT question, context_json FROM pending WHERE kind = 'merge' AND status = 'escalated' ORDER BY id")
            .unwrap();
        q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .unwrap()
            .map(|r| {
                let (q, c) = r.unwrap();
                (q, serde_json::from_str(&c).unwrap())
            })
            .collect()
    }

    /// How many ordinary holds (`merge_held` with `keep`) the task has.
    fn holds(&self, task: &str) -> i64 {
        self.w
            .conn()
            .query_row(
                "SELECT count(*) FROM events h JOIN runs r ON r.id = h.run_id
                 WHERE r.task_id = ?1 AND h.kind = 'merge_held'
                   AND json_extract(h.payload_json, '$.keep') = 1",
                [task],
                |r| r.get(0),
            )
            .unwrap()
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

    fn pass_for(&mut self, d: Duration) {
        let until = Instant::now() + d;
        while Instant::now() < until {
            self.watch.pass(&self.w).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn passed_prefix(repo: &str, head: &str) -> String {
    format!("CI passed for {repo}#5 at {}:", &head[..7])
}

/// The Issue's case: CI passed on a pull request no run follows. makibad makes the request.
#[test]
fn a_passed_unfollowed_pull_request_gets_a_hand_merge_request_from_makibad() {
    let home = init();
    let mut org = Org::new();
    let (repo, head) = ("o/unfollowed", "8".repeat(40));
    answer(&home, repo, &open(&head, "CLEAN", false));
    org.opened("t1", "abandoned", repo, &head);

    let body = org.until_passed_notice(repo, &head);
    assert!(body.contains("(not followed)"), "{body:?}");
    let hands = org.hands();
    assert_eq!(hands.len(), 1, "{hands:?}");
    let (question, ctx) = &hands[0];
    assert_eq!(ctx["hand"], json!(true));
    assert_eq!(ctx["repo"], json!(repo));
    assert_eq!(ctx["pr"], json!(5));
    assert_eq!(ctx["head"], json!(head));
    assert_eq!(ctx["reason"], json!("not followed"));
    assert!(question.contains("yourself on GitHub"), "{question:?}");
    assert!(
        question.to_lowercase().contains("not followed"),
        "{question:?}"
    );
    assert_eq!(org.holds("t1"), 1, "the request holds the task");
    let told = org.starting("A hand-merge request, pending entry");
    assert_eq!(told.len(), 1, "{:?}", org.notices());

    // Another pass of the watch makes no second entry, hold or notice.
    org.pass_for(Duration::from_millis(300));
    assert_eq!(org.hands().len(), 1);
    assert_eq!(org.holds("t1"), 1);
    assert_eq!(org.starting("A hand-merge request, pending entry").len(), 1);
}

/// The other side: a followed pull request gets no request from this path.
#[test]
fn a_followed_pull_request_gets_no_hand_merge_request() {
    let home = init();
    let mut org = Org::new();
    let (repo, head) = ("o/followed", "7".repeat(40));
    answer(&home, repo, &open(&head, "CLEAN", false));
    org.opened("t1", "review", repo, &head);

    let body = org.until_passed_notice(repo, &head);
    assert!(!body.contains("(not followed)"), "{body:?}");
    org.pass_for(Duration::from_millis(300));
    assert!(org.hands().is_empty(), "{:?}", org.hands());
    assert_eq!(org.holds("t1"), 0);
}

/// The moved step leaves the skill: the secretary is no longer told to read the state of a pull
/// request that is not followed, nor to tell the person that only they can merge it.
#[test]
fn the_pull_request_skill_no_longer_has_the_secretary_make_the_request() {
    let skill = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/pull-request/SKILL.md"),
    )
    .unwrap();
    let bullet = skill
        .lines()
        .find(|l| l.contains("**Not followed:**"))
        .expect("the skill keeps a bullet for a pull request that is not followed");
    assert!(
        bullet.contains("has made the hand-merge request itself"),
        "{bullet}"
    );
    for gone in ["Read its state", "only they can merge it"] {
        assert!(!bullet.contains(gone), "{gone:?} still in {bullet}");
    }
}
