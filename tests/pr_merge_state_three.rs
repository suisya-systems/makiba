//! Issue 805: three pull requests followed at once, each with its own state poller and its own
//! three-interval cap, each get their own merge state in their CI-passed notice.
//!
//! Since Issue 797, tests/pr_merge_state.rs waits for one pull request at a time, because its wait
//! counts the reads of one pull request only. Here the three are opened together, and after each
//! pass the wait is for fresh state reads of every pull request whose notice is not yet written,
//! so none of the three can reach its cap unread while another one is waited for.
//!
//! The PR watch's pass runs in this process on a state database of its own (makibad is not
//! started). `gh` is a stand-in script (`MAKIBA_GH`) that answers `gh pr view` from a file per
//! repository, answers the CI reads of any head as passed, logs every call per repository and
//! refuses anything else (the stand-in of tests/pr_merge_state.rs).

mod common;

use makiba::daemon::prwatch::{self, PrWatch};
use makiba::db::writer::StateWriter;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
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

/// The stand-in's folder of `repo` (`o/n`) under `answers`.
fn folder(answers: &Path, repo: &str) -> PathBuf {
    let dir = answers.join(repo.replace('/', "_"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A pull request read open at `head` with the merge state `status`.
fn open(head: &str, status: &str) -> Value {
    let mergeable = if status == "DIRTY" {
        "CONFLICTING"
    } else {
        "MERGEABLE"
    };
    json!({"state": "OPEN", "mergedAt": null, "mergedBy": null, "headRefOid": head,
           "mergeCommit": null, "title": "T", "mergeable": mergeable,
           "mergeStateStatus": status, "isDraft": false})
}

/// The state reads of `repo#5` the stand-in logged.
fn reads(answers: &Path, repo: &str) -> usize {
    std::fs::read_to_string(folder(answers, repo).join("calls"))
        .unwrap_or_default()
        .lines()
        .filter(|c| c.starts_with("pr view 5"))
        .count()
}

/// The CI-passed notices of `repo#5` at `head`.
fn passed_notices(w: &StateWriter, repo: &str, head: &str) -> Vec<String> {
    let prefix = format!("CI passed for {repo}#5 at {}:", &head[..7]);
    let mut q = w
        .conn()
        .prepare(
            "SELECT body FROM messages WHERE recipient = 'secretary' AND kind = 'notice'
             ORDER BY id",
        )
        .unwrap();
    q.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|b| b.unwrap())
        .filter(|b| b.starts_with(&prefix))
        .collect()
}

/// Run the PR watch's pass until every one of `prs` (`repo`, `head`) has its CI-passed notice,
/// and after each pass wait until three more state reads have been logged of every pull request
/// whose notice is not yet written (the wait of tests/pr_merge_state.rs, Issue 748, taken over
/// all of them at once). Returns the notices in the order of `prs`.
fn until_all_passed_notices_read(
    w: &StateWriter,
    watch: &mut PrWatch,
    answers: &Path,
    prs: &[(&str, String)],
) -> Vec<String> {
    let until = Instant::now() + WAIT;
    loop {
        watch.pass(w).unwrap();
        let waiting: Vec<&(&str, String)> = prs
            .iter()
            .filter(|(repo, head)| passed_notices(w, repo, head).is_empty())
            .collect();
        if waiting.is_empty() {
            return prs
                .iter()
                .map(|(repo, head)| {
                    let n = passed_notices(w, repo, head);
                    assert_eq!(n.len(), 1, "one CI-passed notice of {repo} expected: {n:?}");
                    n[0].clone()
                })
                .collect();
        }
        let before: Vec<usize> = waiting
            .iter()
            .map(|(repo, _)| reads(answers, repo))
            .collect();
        while waiting
            .iter()
            .zip(&before)
            .any(|((repo, _), b)| reads(answers, repo) < b + 3)
        {
            assert!(
                Instant::now() < until,
                "timed out waiting for the CI-passed notices of {waiting:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// CLEAN, DIRTY and BLOCKED, followed at once: each notice names its own pull request's state and
/// none of the others'.
#[test]
fn three_followed_at_once_each_named_its_own_state() {
    let home = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(home.path()).unwrap();
    let script = root.join("gh");
    common::exe::write(&script, STAND_IN);
    let answers = root.join("answers");
    std::fs::create_dir_all(&answers).unwrap();
    // SAFETY: this file has one test, and it sets the environment before it starts a thread.
    unsafe {
        std::env::set_var("MAKIBA_GH", &script);
        std::env::set_var("FAKE_GH_DIR", &answers);
        std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "50");
        std::env::set_var("MAKIBA_PRWATCH_BUDGET_MS", "3000");
        std::env::set_var("MAKIBA_LAUNCH_AGENT", "fake");
    }

    let db = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&db.path().join("state.db")).unwrap();
    let project = w
        .ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    let mut watch = PrWatch::from_env();

    let cases = [
        ("o/clean", "2", "CLEAN", vec!["mergeable now (CLEAN)"]),
        (
            "o/dirty",
            "3",
            "DIRTY",
            vec!["conflicts with its base", "(DIRTY)"],
        ),
        ("o/blocked", "4", "BLOCKED", vec!["(BLOCKED)"]),
    ];
    let mut prs = Vec::new();
    for (i, (repo, c, status, _)) in cases.iter().enumerate() {
        let head = c.repeat(40);
        let dir = folder(&answers, repo);
        let tmp = dir.join("pr-5.json.tmp");
        std::fs::write(&tmp, open(&head, status).to_string()).unwrap();
        std::fs::rename(&tmp, dir.join("pr-5.json")).unwrap();
        let task = format!("t{i}");
        w.conn()
            .execute(
                "INSERT INTO runs (task_id, project_id, pattern, title, status)
                 VALUES (?1, ?2, 'B', ?1, 'review')",
                rusqlite::params![task, project],
            )
            .unwrap();
        prwatch::register(&w, "pr_opened", &task, repo, 5, &head).unwrap();
        prs.push((*repo, head));
    }

    let bodies = until_all_passed_notices_read(&w, &mut watch, &answers, &prs);
    for ((repo, _, status, wants), body) in cases.iter().zip(&bodies) {
        for want in wants {
            assert!(body.contains(want), "{repo}: {want:?} not in {body:?}");
        }
        for (_, _, other, _) in cases.iter().filter(|c| c.2 != *status) {
            assert!(
                !body.contains(&format!("({other})")),
                "{repo}: the state of another pull request ({other}) in {body:?}"
            );
        }
        assert!(!body.contains("behind"), "{repo}: {body:?}");
        assert!(!body.contains("not known"), "{repo}: {body:?}");
    }
}
