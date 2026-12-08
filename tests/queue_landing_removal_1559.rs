//! Issue 1559: when GitHub's merge queue lands a pull request it also writes a removal from the
//! queue on the timeline, with the reason `merged` and the queue itself (`github-merge-queue`) as
//! its actor. That removal is the landing, not an interruption: a landing of an entry makibad
//! made is `merged_via` `gate` with it on the timeline. Any other removal (another actor, another
//! reason, a field that is missing) still gives `unknown`.
//!
//! The PR watch's pass runs in this process on a state database of its own (makibad is not
//! started). The act's records are written as makibad's merge verb and merge pass write them.
//! `gh` is a stand-in script (`MAKIBA_GH`) that answers `gh pr view` and `gh api graphql` from one
//! file per pull request and logs every call. The timeline items have the shape GitHub answered.

mod common;

use makiba::daemon::prwatch::{self, PrWatch};
use makiba::db::writer::{NewEvent, StateWriter};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

/// A hang watchdog only: the tests wait for the `pr_merged` event.
const WAIT: Duration = Duration::from_secs(60);
const QUEUE: &str = "github-merge-queue";

const STAND_IN: &str = r#"#!/bin/sh
# gh pr view <n> --repo github.com/<o>/<r> --json ...: the file pr-<n>.json of the repository's
# folder. gh api graphql ... -f owner=<o> -f name=<r> -F number=<n>: the same file in
# data.repository.pullRequest. gh api --paginate repos/<o>/<r>/...: the CI reads of a head, one
# check still running. Every call is logged whole, one line, in the repository's folder (calls).
all="$*"
repo=; num=
case "$1 $2" in
  "pr view")
    num=$3; shift 3
    while [ $# -gt 0 ]; do
      case "$1" in
        --repo) repo=${2#github.com/}; shift 2 ;;
        --json) shift 2 ;;
        *) echo "unexpected argument: $1" >&2; exit 2 ;;
      esac
    done ;;
  "api graphql")
    owner=; name=
    for a in "$@"; do
      case "$a" in
        owner=*) owner=${a#owner=} ;;
        name=*) name=${a#name=} ;;
        number=*) num=${a#number=} ;;
      esac
    done
    repo="$owner/$name" ;;
  "api --paginate")
    path=$3
    rest=${path#repos/}
    owner=${rest%%/*}; rest=${rest#*/}
    repo="$owner/${rest%%/*}" ;;
  *) echo "unexpected call: $all" >&2; exit 2 ;;
esac
case "$repo" in ?*/?*) ;; *) echo "unexpected repo: $repo" >&2; exit 2 ;; esac
dir="$FAKE_GH_DIR/${repo%%/*}_${repo#*/}"
mkdir -p "$dir"
echo "$all" >> "$dir/calls"
case "$all" in
  "pr view"*|"api graphql"*)
    f="$dir/pr-$num.json"
    if [ ! -e "$f" ]; then echo "not found" >&2; exit 1; fi
    case "$all" in
      "pr view"*) cat "$f" ;;
      *) printf '{"data":{"repository":{"pullRequest":%s}}}\n' "$(cat "$f")" ;;
    esac ;;
  *check-runs*) echo '{"name":"ci","status":"in_progress","conclusion":null}' ;;
  */status*) ;;
  *actions/runs*) echo in_progress ;;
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

/// An addition to the merge queue.
fn added(at: &str) -> Value {
    json!({"__typename": "AddedToMergeQueueEvent", "createdAt": at})
}

/// A removal from the merge queue, with the reason and the actor GitHub gave, when it gave them.
fn removed(at: &str, reason: Option<&str>, actor: Option<&str>) -> Value {
    let mut v = json!({"__typename": "RemovedFromMergeQueueEvent", "createdAt": at});
    if let Some(reason) = reason {
        v["reason"] = json!(reason);
    }
    if let Some(actor) = actor {
        v["actor"] = json!({"login": actor});
    }
    v
}

/// A state database with one project, a PR watch on it, and one run whose pull request makibad
/// added to the merge queue.
struct Queued {
    _tmp: tempfile::TempDir,
    w: StateWriter,
    watch: PrWatch,
    home: PathBuf,
    repo: &'static str,
    attempt: i64,
}

const TASK: &str = "t";
const PR: i64 = 5;

impl Queued {
    fn new(repo: &'static str) -> Queued {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        let project = w
            .ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO runs (task_id, project_id, pattern, title, status)
                 VALUES (?1, ?2, 'B', ?1, 'in_use')",
                rusqlite::params![TASK, project],
            )
            .unwrap();
        let head = "1".repeat(40);
        prwatch::register(&w, "pr_opened", TASK, repo, PR, &head).unwrap();
        let attempt = event(
            &w,
            "merge_attempted",
            json!({"repo": repo, "pr": PR, "head": head, "method": "squash",
                   "gate_event": null, "command": null, "approved_by": null,
                   "boot": "0".repeat(32), "task_id": TASK}),
        );
        event(
            &w,
            "merge_enqueued",
            json!({"attempt": attempt,
                   "entry": {"id": "MQE_1", "state": "QUEUED", "position": 1}}),
        );
        Queued {
            _tmp: tmp,
            w,
            watch: PrWatch::from_env(),
            home,
            repo,
            attempt,
        }
    }

    /// The attempt's time, moved by `shift` (an SQLite modifier), as GitHub writes a time.
    fn at(&self, shift: &str) -> String {
        self.w
            .conn()
            .query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%SZ', occurred_at, ?2) FROM events WHERE id = ?1",
                rusqlite::params![self.attempt, shift],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// GitHub reads the pull request merged with this queue timeline; the one `pr_merged`.
    fn land(&mut self, timeline: &[Value]) -> Value {
        let read = json!({
            "state": "MERGED", "mergedAt": "2026-11-20T00:00:00Z",
            "mergedBy": {"login": "owner"}, "headRefOid": "1".repeat(40),
            "mergeCommit": {"oid": "a".repeat(40)}, "title": "T", "isInMergeQueue": false,
            "mergeQueueEntry": null, "timelineItems": {"nodes": timeline}});
        let dir = answers(&self.home, self.repo);
        let tmp = dir.join(format!("pr-{PR}.json.tmp"));
        std::fs::write(&tmp, read.to_string()).unwrap();
        std::fs::rename(&tmp, dir.join(format!("pr-{PR}.json"))).unwrap();
        let until = Instant::now() + WAIT;
        loop {
            self.watch.pass(&self.w).unwrap();
            let all =
                self.texts("SELECT payload_json FROM events WHERE kind = 'pr_merged' ORDER BY id");
            if let Some(first) = all.first() {
                assert_eq!(all.len(), 1, "{all:?}");
                return serde_json::from_str(first).unwrap();
            }
            assert!(Instant::now() < until, "timed out waiting for the landing");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn texts(&self, sql: &str) -> Vec<String> {
        let mut q = self.w.conn().prepare(sql).unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(|t| t.unwrap())
            .collect()
    }

    /// The notices to the secretary about this pull request.
    fn notices(&self) -> Vec<String> {
        let named = format!("{}#{PR} ", self.repo);
        self.texts(
            "SELECT body FROM messages WHERE recipient = 'secretary' AND kind = 'notice'
             ORDER BY id",
        )
        .into_iter()
        .filter(|b| b.contains(&named))
        .collect()
    }
}

fn event(w: &StateWriter, kind: &str, payload: Value) -> i64 {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: Some(TASK),
        ..Default::default()
    })
    .unwrap()
}

fn assert_gate(q: &Queued, m: &Value) {
    assert_eq!(m["merged_via"], "gate", "{m}");
    assert_eq!(m["attempt"], json!(q.attempt), "{m}");
    let notices = q.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].contains("landed (makibad's merge)"),
        "{notices:?}"
    );
}

fn assert_unknown(q: &Queued, m: &Value) {
    assert_eq!(m["merged_via"], "unknown", "{m}");
    assert_eq!(m["attempt"], json!(q.attempt), "{m}");
}

#[test]
fn the_queues_own_removal_at_the_landing_leaves_it_makibads() {
    let mut q = Queued::new("o/own");
    let timeline = [
        added(&q.at("+2 seconds")),
        removed(&q.at("+3 seconds"), Some("merged"), Some(QUEUE)),
    ];
    let m = q.land(&timeline);
    assert_gate(&q, &m);
}

#[test]
fn queue_history_before_the_attempt_does_not_count() {
    let mut q = Queued::new("o/older");
    let timeline = [
        added(&q.at("-2 hours")),
        removed(&q.at("-1 hours"), Some("failed_checks"), Some(QUEUE)),
        added(&q.at("+2 seconds")),
        removed(&q.at("+3 seconds"), Some("merged"), Some(QUEUE)),
    ];
    let m = q.land(&timeline);
    assert_gate(&q, &m);
}

#[test]
fn a_merged_removal_by_another_actor_gives_unknown() {
    let mut q = Queued::new("o/actor");
    let timeline = [
        added(&q.at("+2 seconds")),
        removed(&q.at("+3 seconds"), Some("merged"), Some("owner")),
    ];
    let m = q.land(&timeline);
    assert_unknown(&q, &m);
}

#[test]
fn an_entry_removed_and_added_again_gives_unknown() {
    let mut q = Queued::new("o/again");
    let timeline = [
        added(&q.at("+2 seconds")),
        removed(&q.at("+3 seconds"), Some("failed_checks"), Some(QUEUE)),
        added(&q.at("+4 seconds")),
        removed(&q.at("+5 seconds"), Some("merged"), Some(QUEUE)),
    ];
    let m = q.land(&timeline);
    assert_unknown(&q, &m);
}

#[test]
fn another_reason_of_the_queues_removal_gives_unknown() {
    let mut q = Queued::new("o/reason");
    let timeline = [
        added(&q.at("+2 seconds")),
        removed(&q.at("+3 seconds"), Some("failed_checks"), Some(QUEUE)),
    ];
    let m = q.land(&timeline);
    assert_unknown(&q, &m);
}

#[test]
fn a_removal_with_no_reason_gives_unknown() {
    let mut q = Queued::new("o/noreason");
    let timeline = [
        added(&q.at("+2 seconds")),
        removed(&q.at("+3 seconds"), None, Some(QUEUE)),
    ];
    let m = q.land(&timeline);
    assert_unknown(&q, &m);
}

#[test]
fn a_removal_with_no_actor_gives_unknown() {
    let mut q = Queued::new("o/noactor");
    let timeline = [
        added(&q.at("+2 seconds")),
        removed(&q.at("+3 seconds"), Some("merged"), None),
    ];
    let m = q.land(&timeline);
    assert_unknown(&q, &m);
}

#[test]
fn the_state_read_asks_who_removed_the_entry() {
    let mut q = Queued::new("o/query");
    let timeline = [added(&q.at("+2 seconds"))];
    q.land(&timeline);
    let calls = std::fs::read_to_string(answers(&q.home, q.repo).join("calls")).unwrap();
    let reads: Vec<&str> = calls
        .lines()
        .filter(|c| c.contains("timelineItems"))
        .collect();
    assert!(!reads.is_empty(), "{calls}");
    assert!(
        reads
            .iter()
            .all(|c| c.contains("RemovedFromMergeQueueEvent{createdAt reason actor{login}}")),
        "{reads:?}"
    );
}
