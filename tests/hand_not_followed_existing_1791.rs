//! Issue 1791 (diff review): a request that already stands for the head is left as it is.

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

/// A result of a pull request the task replaced asks nothing: only the task's current pull
/// request gets the request.
impl Org {
    /// A hand-merge entry of `repo#5` at `head` with `status`, made before CI passed.
    fn entry(&self, repo: &str, head: &str, status: &str) {
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json, status)
                 VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 'merge', 'older',
                         json_object('hand', 1, 'repo', ?1, 'pr', 5, 'head', ?2,
                                     'reason', 'older reason'), ?3)",
                rusqlite::params![repo, head, status],
            )
            .unwrap();
    }

    fn rows(&self) -> Vec<(String, String)> {
        let mut q = self
            .w
            .conn()
            .prepare(
                "SELECT status, json_extract(context_json, '$.reason') FROM pending ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    fn held(&self) -> i64 {
        self.w
            .conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'merge_held'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }
}

fn run(repo: &str, status: &str) -> Vec<(String, String)> {
    let home = init();
    let mut org = Org::new();
    let head = "4".repeat(40);
    answer(&home, repo, &open(&head, "CLEAN", false));
    org.opened("t1", "abandoned", repo, &head);
    org.entry(repo, &head, status);
    org.until_passed_notice(repo, &head);
    org.pass_for(Duration::from_millis(400));
    assert_eq!(
        org.held(),
        0,
        "an existing request is not made again with a hold"
    );
    org.rows()
}

/// A request that already stands keeps its reason: makibad does not rewrite it.
#[test]
fn an_escalated_request_for_the_head_is_not_rewritten() {
    assert_eq!(
        run("o/existing", "escalated"),
        vec![("escalated".to_string(), "older reason".to_string())]
    );
}

/// A request withdrawn before CI passed is not made again.
#[test]
fn a_withdrawn_request_for_the_head_is_not_made_again() {
    assert_eq!(
        run("o/withdrawn", "withdrawn"),
        vec![("withdrawn".to_string(), "older reason".to_string())]
    );
}
