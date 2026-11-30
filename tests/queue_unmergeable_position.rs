//! Issue 633, two known limits of Issue 575's recovery of an `UNMERGEABLE` queue entry
//! (docs/design/queue-unmergeable.md):
//!
//! - The dequeue lists its base's queue for the entries ahead, then reads the pull request again
//!   just before sending. A pull request queued ahead of it between those two reads moves its
//!   position: the read again shows another position than the listing, so the queue is listed
//!   again, and that predecessor is among the entries the wait is for.
//! - A queue act makibad took out of the queue stays followed until the current head's newest
//!   `queue_readiness` is `ready` or `unknown` and a day old: a `hold` after a `ready` keeps a
//!   completed run's pull request followed past a day (the door's `merge` judges it as followed).
//!
//! The world of the first case, as `tests/queue_unmergeable_notice.rs`: `makibad` runs in this
//! process on a state database of its own, with one project whose repository sits under a
//! temporary repositories folder with a local bare `origin`, and one `review` code run whose
//! branch is at origin. `gh` is a stand-in script (`MAKIBA_GH`) answering from files per pull
//! request; right after it answers a queue listing it applies the folder `next/` once, so the
//! queue changes between the listing and the read that follows it. The second case runs no
//! makibad: it writes the events and asks the door. No network. The tests run one at a time (one
//! lock), since they share the process's environment.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prwatch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);

const STAND_IN: &str = r#"#!/bin/sh
# Answers from $FAKE_GH_DIR/<owner>_<name>/pr-<n>/: origin and branch (the head is that branch at
# origin) or head; state (default OPEN); status (mergeStateStatus, default CLEAN); queue (in or
# out, default out); entry_state and position (of the queue entry); timeline (one JSON node per
# line). Every call is logged whole, one line, in the repository's folder (calls). Right after
# a queue listing is answered, the folder next/ (when there is one) is copied over the
# repository's folder and removed: the queue changed between that listing and the next read.
all="$*"
now=$(date -u +%Y-%m-%dT%H:%M:%SZ)
fail() { echo "$1" >&2; exit 2; }
head_of() {
  f=$1
  if [ -e "$f/origin" ]; then
    git --git-dir="$(cat "$f/origin")" rev-parse --verify "refs/heads/$(cat "$f/branch")"
  else
    cat "$f/head"
  fi
}
val() { if [ -e "$1" ]; then cat "$1"; else echo "$2"; fi; }
pr_json() {
  # pr_json <dir of the repository> <owner> <name> <n>
  f="$1/pr-$4"
  if [ ! -d "$f" ]; then echo null; return; fi
  state=$(val "$f/state" OPEN)
  head=$(head_of "$f") || exit 1
  if [ "$(val "$f/queue" out)" = in ]; then
    inq=true
    entry=$(printf '{"id":"MQE_%s","state":"%s","position":%s}' "$4" "$(val "$f/entry_state" QUEUED)" "$(val "$f/position" 1)")
  else
    inq=false; entry=null
  fi
  if [ -e "$f/timeline" ]; then nodes=$(paste -sd, "$f/timeline"); else nodes=; fi
  if [ "$state" = MERGED ]; then
    merged='"mergedAt":"2026-11-27T00:00:00Z","mergedBy":{"login":"o"},"mergeCommit":{"oid":"9999999999999999999999999999999999999999"}'
  else
    merged='"mergedAt":null,"mergedBy":null,"mergeCommit":null'
  fi
  printf '{"id":"PR_%s_%s_%s","number":%s,"state":"%s",%s,"headRefOid":"%s","title":"T","mergeable":"MERGEABLE","mergeStateStatus":"%s","isDraft":false,"isMergeQueueEnabled":true,"baseRefName":"main","isInMergeQueue":%s,"mergeQueueEntry":%s,"timelineItems":{"nodes":[%s]}}' \
    "$2" "$3" "$4" "$4" "$state" "$merged" "$head" "$(val "$f/status" CLEAN)" "$inq" "$entry" "$nodes"
}
case "$1 $2" in
  "pr view")
    num=$3; shift 3; repo=
    while [ $# -gt 0 ]; do
      case "$1" in
        --repo) repo=${2#github.com/}; shift 2 ;;
        --json) shift 2 ;;
        *) fail "unexpected argument: $1" ;;
      esac
    done
    dir="$FAKE_GH_DIR/${repo%%/*}_${repo#*/}"
    mkdir -p "$dir"; echo "$all" >> "$dir/calls"
    f="$dir/pr-$num"
    [ -e "$f/origin" ] || { echo "not found" >&2; exit 1; }
    head=$(head_of "$f") || exit 1
    printf '{"state":"%s","mergedAt":null,"mergedBy":null,"headRefOid":"%s","mergeCommit":null,"title":"T","mergeable":"MERGEABLE","mergeStateStatus":"%s","isDraft":false}\n' "$(val "$f/state" OPEN)" "$head" "$(val "$f/status" CLEAN)"
    exit 0 ;;
  "api --paginate")
    rest=${3#repos/}; owner=${rest%%/*}; rest=${rest#*/}
    dir="$FAKE_GH_DIR/${owner}_${rest%%/*}"
    mkdir -p "$dir"; echo "$all" >> "$dir/calls"
    case "$all" in
      *check-runs*) echo '{"name":"ci","status":"completed","conclusion":"success"}' ;;
      */status*) ;;
      *actions/runs*) echo completed ;;
      *) fail "unexpected call: $all" ;;
    esac
    exit 0 ;;
  "api graphql") ;;
  *) fail "unexpected call: $all" ;;
esac
shift 2
query=; owner=; name=; number=; id=; nums=
while [ $# -gt 0 ]; do
  case "$1" in
    --hostname) shift 2 ;;
    -f|-F)
      case "$2" in
        query=*) query=${2#query=} ;;
        owner=*) owner=${2#owner=} ;;
        name=*) name=${2#name=} ;;
        number=*) number=${2#number=} ;;
        id=*) id=${2#id=} ;;
        n[0-9]*=*) nums="$nums ${2%%=*}:${2#*=}" ;;
        *) ;;
      esac
      shift 2 ;;
    *) fail "unexpected argument: $1" ;;
  esac
done
case "$query" in
  *dequeuePullRequest*)
    # id = PR_<owner>_<name>_<n>
    rest=${id#PR_}; owner=${rest%%_*}; rest=${rest#*_}; name=${rest%_*}; n=${rest##*_}
    dir="$FAKE_GH_DIR/${owner}_${name}"
    [ -d "$dir/pr-$n" ] || fail "no pull request of the id $id"
    echo "$all" >> "$dir/calls"
    echo out > "$dir/pr-$n/queue"
    printf '{"__typename":"RemovedFromMergeQueueEvent","createdAt":"%s","reason":"MANUAL"}\n' "$now" >> "$dir/pr-$n/timeline"
    printf '{"data":{"dequeuePullRequest":{"mergeQueueEntry":{"id":"MQE_%s"}}}}\n' "$n"
    exit 0 ;;
esac
[ -n "$owner" ] && [ -n "$name" ] || fail "no repository: $all"
dir="$FAKE_GH_DIR/${owner}_${name}"
mkdir -p "$dir"; echo "$all" >> "$dir/calls"
case "$query" in
  *mergeQueue\(*)
    nodes=
    for f in "$dir"/pr-*; do
      [ -d "$f" ] || continue
      [ "$(val "$f/queue" out)" = in ] || continue
      n=${f##*/pr-}
      node=$(printf '{"position":%s,"pullRequest":{"number":%s}}' "$(val "$f/position" 1)" "$n")
      if [ -n "$nodes" ]; then nodes="$nodes,$node"; else nodes=$node; fi
    done
    printf '{"data":{"repository":{"mergeQueue":{"entries":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[%s]}}}}}\n' "$nodes"
    # The queue as it is once this listing was answered (a data folder, applied once).
    if [ -d "$dir/next" ]; then cp -R "$dir/next/." "$dir/" && rm -rf "$dir/next"; fi ;;
  *p0:*)
    out=
    for pair in $nums; do
      alias=p${pair%%:*}; alias=p${alias#pn}
      part=$(printf '"%s":%s' "$alias" "$(pr_json "$dir" "$owner" "$name" "${pair#*:}")")
      if [ -n "$out" ]; then out="$out,$part"; else out=$part; fi
    done
    printf '{"data":{"repository":{%s}}}\n' "$out" ;;
  *pullRequest\(number:\$number\)*)
    [ -n "$number" ] || fail "no number: $all"
    printf '{"data":{"repository":{"pullRequest":%s}}}\n' "$(pr_json "$dir" "$owner" "$name" "$number")" ;;
  *) fail "unexpected query: $all" ;;
esac
"#;

static HOME: OnceLock<PathBuf> = OnceLock::new();
static INIT: Once = Once::new();
/// One test at a time: each runs in this process's environment.
static LOCK: Mutex<()> = Mutex::new(());

/// The folder the tests share (the stand-in, its answers, the repositories and workers folders),
/// with the environment set once before any test starts a thread.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs", "answers"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let script = root.join("gh");
        common::exe::write(&script, STAND_IN);
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "50");
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::remove_var("MAKIBA_UNMERGEABLE_HAND");
        }
        makibad::process_knowledge();
        HOME.set(root).unwrap();
    });
    HOME.get().unwrap().clone()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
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
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A commit in `dir` writing `text` to `name` (folders made); its id.
fn commit_in(dir: &Path, name: &str, text: &str) -> String {
    let path = dir.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, text).unwrap();
    git(dir, &["add", name]);
    git(dir, &["commit", "-q", "-m", &format!("change {name}")]);
    git(dir, &["rev-parse", "HEAD"])
}

/// GitHub's time now, as the stand-in writes it.
fn now_github() -> String {
    let out = Command::new("date")
        .args(["-u", "+%Y-%m-%dT%H:%M:%SZ"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// One project, its repository and origin, one `review` code run with its pull request recorded,
/// and (once started) a makibad of its own.
struct World {
    state: PathBuf,
    repo: PathBuf,
    origin: PathBuf,
    worktree: PathBuf,
    task: String,
    branch: String,
    /// `o/<slug>`.
    name: String,
    pr: i64,
    stop: Arc<AtomicBool>,
    daemon: Option<JoinHandle<Result<(), String>>>,
}

impl World {
    /// The project `slug` with `main` at one commit holding `shared.txt`.
    fn new(slug: &str, pr: i64) -> World {
        let home = init();
        let top = home.join("worlds").join(slug);
        std::fs::create_dir_all(&top).unwrap();
        let repo = home.join("repos").join(slug);
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        commit_in(&repo, "shared.txt", "base\n");
        let origin = top.join("origin.git");
        git(&top, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &origin,
            &["fetch", "-q", &repo.to_string_lossy(), "main:main"],
        );
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["fetch", "-q", "origin"]);
        let state = top.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let task = format!("{slug}-task");
        let branch = format!("makiba/{task}");
        let worktree = home.join("workers").join(slug).join(&task);
        StateWriter::open(&state.join("state.db")).unwrap();
        World {
            state,
            repo,
            origin,
            worktree,
            task,
            branch,
            name: format!("o/{slug}"),
            pr,
            stop: Arc::new(AtomicBool::new(false)),
            daemon: None,
        }
    }

    /// The stand-in's folder of this repository.
    fn answers_dir(&self) -> PathBuf {
        init().join("answers").join(self.name.replace('/', "_"))
    }

    /// The stand-in's answer `file` of pull request `pr` set to `text`, in the repository's
    /// folder, or under `next/` (applied right after the next queue listing) when `next`.
    fn put(&self, next: bool, pr: i64, file: &str, text: &str) {
        let mut dir = self.answers_dir();
        if next {
            dir = dir.join("next");
        }
        let dir = dir.join(format!("pr-{pr}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(file), text).unwrap();
    }

    fn set(&self, pr: i64, file: &str, text: &str) {
        self.put(false, pr, file, text);
    }

    /// Pull request `pr` in the queue at `position`, its entry in `entry_state`, with an addition
    /// to the queue on its timeline now (under `next/` when `next`).
    fn queued(&self, next: bool, pr: i64, position: i64, entry_state: &str) {
        self.put(next, pr, "queue", "in");
        self.put(next, pr, "position", &position.to_string());
        self.put(next, pr, "entry_state", entry_state);
        self.put(
            next,
            pr,
            "timeline",
            &format!(
                "{{\"__typename\":\"AddedToMergeQueueEvent\",\"createdAt\":\"{}\"}}\n",
                now_github()
            ),
        );
    }

    /// The run's worktree from the project's `main`, one commit writing `text` to `path`, its
    /// branch pushed to origin, the run `review` with its code launch, and the pull request
    /// recorded at that head with the stand-in reading `CLEAN`. The head.
    fn fork(&self, path: &str, text: &str) -> String {
        let state = &self.state;
        makiba::daemon::run_repo::create(
            &self.repo,
            &makiba::daemon::run_repo::dir(&state.join("settings"), &self.task),
            &self.worktree,
            &self.branch,
            "main",
            &state.join("git-hooks"),
        )
        .unwrap();
        let head = commit_in(&self.worktree, path, text);
        git(
            &self.origin,
            &[
                "fetch",
                "-q",
                &self.worktree.to_string_lossy(),
                &format!("{}:refs/heads/{}", self.branch, self.branch),
            ],
        );
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        let run = w
            .upsert_run(&RunUpsert {
                task_id: &self.task,
                project_slug: self.name.split('/').nth(1).unwrap(),
                status: Some("review"),
                branch: Some(&self.branch),
                ..Default::default()
            })
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
                rusqlite::params![
                    run,
                    format!("{}-s1", self.task),
                    self.worktree.to_string_lossy()
                ],
            )
            .unwrap();
        self.set(self.pr, "origin", &self.origin.to_string_lossy());
        self.set(self.pr, "branch", &self.branch);
        self.set(self.pr, "status", "CLEAN");
        self.set(self.pr, "state", "OPEN");
        prwatch::register(&w, "pr_opened", &self.task, &self.name, self.pr, &head).unwrap();
        head
    }

    /// makibad's queue act of the pull request at `head`, as the door's `merge` and the merge pass
    /// write it (an attempt of an earlier start, ended `merge_enqueued`): the attempt's id.
    fn act(&self, head: &str) -> i64 {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        act(&w, &self.task, &self.name, self.pr, head)
    }

    /// makibad started, once a Resync newer than any before is handled (`base_resynced`).
    fn start(&mut self) {
        let before = self.count("SELECT count(*) FROM events WHERE kind = 'base_resynced'");
        self.stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.state.clone(), self.stop.clone());
        self.daemon = Some(std::thread::spawn(move || {
            makibad::run_until(&dir, &|| Box::new(Stub::new()), flag)
        }));
        let until = Instant::now() + WAIT;
        while self.count("SELECT count(*) FROM events WHERE kind = 'base_resynced'") <= before {
            assert!(
                Instant::now() < until,
                "makibad did not handle its first Resync"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn read(&self) -> Connection {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.read().query_row(sql, [], |r| r.get(0)).unwrap_or(0)
    }

    fn payloads(&self, kind: &str) -> Vec<Value> {
        let c = self.read();
        let mut q = c
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        q.query_map([kind], |r| r.get::<_, Option<String>>(0))
            .unwrap()
            .map(|p| serde_json::from_str(&p.unwrap().unwrap_or_default()).unwrap_or(Value::Null))
            .collect()
    }

    /// The stand-in's logged calls of this repository.
    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.answers_dir().join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// Wait until `done` holds, or panic with what makibad wrote.
    fn until(&self, what: &str, done: impl Fn(&World) -> bool) {
        let until = Instant::now() + WAIT;
        while !done(self) {
            assert!(
                Instant::now() < until,
                "{what} not seen after {WAIT:?}; queue_readiness: {:?}; dequeue requests: {:?}; \
                 ended: {:?}; merge_dequeued: {:?}",
                self.payloads("queue_readiness"),
                self.payloads("queue_dequeue_requested"),
                self.payloads("queue_dequeue_ended"),
                self.payloads("merge_dequeued"),
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(d) = self.daemon.take() {
            let _ = d.join();
        }
    }
}

impl Drop for World {
    fn drop(&mut self) {
        self.stop();
    }
}

/// An event of makibad's for `task`; its id.
fn event(w: &StateWriter, kind: &str, task: &str, payload: Value) -> i64 {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: Some(task),
        ..Default::default()
    })
    .unwrap()
}

/// makibad's queue act of `repo#pr` at `head` (an attempt of an earlier start, ended
/// `merge_enqueued`): the attempt's id.
fn act(w: &StateWriter, task: &str, repo: &str, pr: i64, head: &str) -> i64 {
    let attempt = event(
        w,
        "merge_attempted",
        task,
        json!({"repo": repo, "pr": pr, "head": head, "method": "squash",
               "gate_event": null, "command": null, "approved_by": null,
               "boot": "0".repeat(32), "task_id": task}),
    );
    event(
        w,
        "merge_enqueued",
        task,
        json!({"attempt": attempt,
               "entry": {"id": format!("MQE_{pr}"), "state": "QUEUED", "position": 2}}),
    );
    attempt
}

/// Limit 1: the run's queue act (PR 1) is `UNMERGEABLE` alone in the queue when makibad lists it;
/// right after that listing PR 5 is queued at position 1 and PR 1 moves to position 2. The read
/// before sending shows position 2, not the listing's 1, so the queue is listed again: the
/// dequeue's entries ahead, and so the wait, name PR 5.
#[test]
fn a_predecessor_queued_between_the_listing_and_the_read_again_is_ahead() {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut w = World::new("qp", 1);
    let h1 = w.fork("a.txt", "a\n");
    w.queued(false, 1, 1, "UNMERGEABLE");
    // Applied by the stand-in right after it answers the first queue listing.
    w.put(true, 5, "head", &"5".repeat(40));
    w.put(true, 5, "state", "OPEN");
    w.queued(true, 5, 1, "AWAITING_CHECKS");
    w.put(true, 1, "position", "2");
    let attempt = w.act(&h1);
    w.start();

    w.until("the dequeue's outcome", |w| {
        !w.payloads("queue_dequeue_ended").is_empty()
    });
    w.until("merge_dequeued", |w| {
        !w.payloads("merge_dequeued").is_empty()
    });
    w.stop();
    let ended = w.payloads("queue_dequeue_ended");
    let dequeued = w.payloads("merge_dequeued");
    let listings = w
        .calls()
        .iter()
        .filter(|c| c.contains("mergeQueue("))
        .count();
    let sent = w
        .calls()
        .iter()
        .filter(|c| c.contains("dequeuePullRequest"))
        .count();

    assert!(
        !w.answers_dir().join("next").exists(),
        "the stand-in applied the change after the first listing"
    );
    assert_eq!(sent, 1, "one dequeue sent");
    assert_eq!(ended.len(), 1, "one outcome: {ended:?}");
    assert_eq!(ended[0]["outcome"], "dequeued", "{ended:?}");
    assert_eq!(dequeued.len(), 1, "one merge_dequeued: {dequeued:?}");
    assert_eq!(dequeued[0]["attempt"], json!(attempt), "{dequeued:?}");
    assert_eq!(
        ended[0]["ahead"],
        json!([5]),
        "PR 5, queued ahead between the listing and the read again, is ahead: {ended:?}"
    );
    assert_eq!(
        dequeued[0]["ahead"],
        json!([5]),
        "the wait is for PR 5: {dequeued:?}"
    );
    assert!(listings >= 2, "the queue listed again: {listings} listings");
}

/// Limit 2: a completed run closed two days ago, its queue act taken out of the queue as
/// `UNMERGEABLE`, its head told `ready` three days ago and then held (`hold`) two days ago. The
/// newest record of the current head is the `hold`, so the pull request is still followed: the
/// door's `merge` refuses it as not ready for the queue, not as a pull request makibad does not
/// follow. A `ready` newer than the `hold`, a day old, ends the follow.
#[test]
fn a_hold_after_a_ready_keeps_the_dequeued_pull_request_followed_past_a_day() {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let home = init();
    let top = home.join("worlds").join("qh");
    std::fs::create_dir_all(&top).unwrap();
    let db = top.join("state.db");
    let w = StateWriter::open(&db).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let (task, repo, pr) = ("qh-task", "o/qh", 7);
    let head = "a".repeat(40);
    w.upsert_run(&RunUpsert {
        task_id: task,
        project_slug: "qh",
        title: Some("T"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    prwatch::register(&w, "pr_opened", task, repo, pr, &head).unwrap();
    let attempt = act(&w, task, repo, pr, &head);
    event(
        &w,
        "merge_dequeued",
        task,
        json!({"repo": repo, "pr": pr, "head": head, "attempt": attempt,
               "why": "unmergeable", "reason": null, "ahead": []}),
    );
    let readiness = |verdict: &str, days: i64| {
        let id = event(
            &w,
            "queue_readiness",
            task,
            json!({"repo": repo, "pr": pr, "head_oid": head, "verdict": verdict}),
        );
        w.conn()
            .execute(
                "UPDATE events SET occurred_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?2)
                 WHERE id = ?1",
                rusqlite::params![id, format!("-{days} days")],
            )
            .unwrap();
    };
    readiness("ready", 3);
    readiness("hold", 2);
    w.conn()
        .execute(
            "UPDATE runs SET status = 'completed',
               completed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-2 days')
             WHERE task_id = ?1",
            [task],
        )
        .unwrap();
    drop(w);
    let ask = || {
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        door.handle(
            Some(&secretary),
            "merge",
            json!({"repo": repo, "pr": pr, "head": head}),
            None,
            true,
        )
    };

    let held = ask().expect_err("a held head is not queued");
    assert_eq!(held.kind, ErrorKind::Conflict, "{held:?}");
    assert!(
        held.message.contains("not ready for the queue"),
        "a hold after a ready keeps the pull request followed past a day: {held:?}"
    );

    let w = StateWriter::open(&db).unwrap();
    readiness_again(&w, task, repo, pr, &head);
    drop(w);
    let gone = ask().expect_err("a pull request no longer followed is not judged");
    assert!(
        gone.message
            .contains("is not a pull request makibad follows"),
        "a ready a day old, newest of the head, ends the follow: {gone:?}"
    );
}

/// A `ready` of `repo#pr` at `head` made a day and a half ago.
fn readiness_again(w: &StateWriter, task: &str, repo: &str, pr: i64, head: &str) {
    let id = event(
        w,
        "queue_readiness",
        task,
        json!({"repo": repo, "pr": pr, "head_oid": head, "verdict": "ready"}),
    );
    w.conn()
        .execute(
            "UPDATE events SET occurred_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-36 hours')
             WHERE id = ?1",
            [id],
        )
        .unwrap();
}
