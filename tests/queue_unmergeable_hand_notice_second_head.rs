//! Issue 762 (follow-up of 618): a pull request queued by hand (outside makibad) whose merge queue
//! entry reads `UNMERGEABLE`, with `MAKIBA_UNMERGEABLE_HAND` off, is told to the secretary once per
//! head: a second head of the same pull request, its entry `UNMERGEABLE` too, is told again, once,
//! and is not taken out of the queue. `tests/queue_unmergeable_hand_notice.rs` reads one head only.
//!
//! The world is that of `tests/queue_unmergeable_hand_notice.rs`, copied: `makibad` runs in this
//! process on a state database of its own, with one project whose repository sits under a
//! temporary repositories folder with a local bare `origin`, and one `review` code run whose branch
//! is at origin. `gh` is a stand-in script (`MAKIBA_GH`) answering from files per pull request (its
//! state, whether it is in the queue, its entry's state and position, its timeline; the head is the
//! branch at origin): `gh pr view`, every CI read (passed, finished), and every `gh api graphql`
//! call (a read of one pull request, the membership read, the queue of a base, and the dequeue
//! mutation, which is logged). No network.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::prwatch;
use makiba::db::writer::{RunUpsert, StateWriter};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);
/// Ten intervals of the PR watch (`MAKIBA_PRWATCH_INTERVAL_MS`).
const TEN_INTERVALS: Duration = Duration::from_millis(500);
const HAND: &str = "MAKIBA_UNMERGEABLE_HAND";

const STAND_IN: &str = r#"#!/bin/sh
# Answers from $FAKE_GH_DIR/<owner>_<name>/pr-<n>/: origin and branch (the head is that branch at
# origin) or head; state (default OPEN); status (mergeStateStatus, default CLEAN); queue (in or
# out, default out); entry_state and position (of the queue entry); timeline (one JSON node per
# line). Every call is logged whole, one line, in the repository's folder (calls).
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
    printf '{"data":{"repository":{"mergeQueue":{"entries":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[%s]}}}}}\n' "$nodes" ;;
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
/// One test at a time: each runs a makibad of its own in this process.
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
            std::env::remove_var(HAND);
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
    /// The project's repository (`$MAKIBA_REPOS_DIR/<slug>`).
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

    /// The stand-in's folder of pull request `pr` of this repository.
    fn answers(&self, pr: i64) -> PathBuf {
        let dir = init()
            .join("answers")
            .join(self.name.replace('/', "_"))
            .join(format!("pr-{pr}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The stand-in's answer `file` of pull request `pr` set to `text`.
    fn set(&self, pr: i64, file: &str, text: &str) {
        std::fs::write(self.answers(pr).join(file), text).unwrap();
    }

    /// Pull request `pr` in the queue at `position`, its entry in `entry_state`, with an addition
    /// to the queue on its timeline now.
    fn queued(&self, pr: i64, position: i64, entry_state: &str) {
        self.set(pr, "queue", "in");
        self.set(pr, "position", &position.to_string());
        self.set(pr, "entry_state", entry_state);
        self.set(
            pr,
            "timeline",
            &format!(
                "{{\"__typename\":\"AddedToMergeQueueEvent\",\"createdAt\":\"{}\"}}\n",
                now_github()
            ),
        );
    }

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

    /// door's writes cannot race its start writes (Issue 181).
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

    /// makibad's notices to the secretary, oldest first.
    fn notices(&self) -> Vec<String> {
        let c = self.read();
        let mut q = c
            .prepare(
                "SELECT body FROM messages WHERE kind = 'notice' AND sender = 'makibad'
                   AND recipient = 'secretary' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The stand-in's logged calls of this repository that hold `what`.
    fn calls(&self, what: &str) -> Vec<String> {
        let log = init()
            .join("answers")
            .join(self.name.replace('/', "_"))
            .join("calls");
        std::fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains(what))
            .map(str::to_string)
            .collect()
    }

    /// The stand-in's logged calls of this repository that send the dequeue mutation.
    fn dequeue_calls(&self) -> Vec<String> {
        self.calls("dequeuePullRequest")
    }

    /// How many reads of the merge queue membership or entry (GraphQL) the stand-in answered.
    fn queue_reads(&self) -> usize {
        self.calls("isInMergeQueue").len()
    }

    /// Wait until `done` holds, or panic with what makibad wrote.
    fn until(&self, what: &str, done: impl Fn(&World) -> bool) {
        let until = Instant::now() + WAIT;
        while !done(self) {
            assert!(
                Instant::now() < until,
                "{what} not seen after {WAIT:?}; merge_queue_entered: {:?}; dequeue requests: \
                 {:?}; merge_dequeued: {:?}; notices: {:#?}",
                self.payloads("merge_queue_entered"),
                self.payloads("queue_dequeue_requested"),
                self.payloads("merge_dequeued"),
                self.notices()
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

/// The notices of makibad to the secretary that tell `repo#pr` at `head` turned `UNMERGEABLE` in
/// the queue: they name the pull request, its full head and `UNMERGEABLE`.
fn unmergeable_notices(w: &World, head: &str) -> Vec<String> {
    let at = format!("{}#{}", w.name, w.pr);
    w.notices()
        .into_iter()
        .filter(|n| n.contains(&at) && n.contains(head) && n.contains("UNMERGEABLE"))
        .collect()
}

/// With the switch off, a pull request queued by hand whose entry is `UNMERGEABLE` is told once at
/// its first head; a second head pushed to its branch, still in the queue with its entry
/// `UNMERGEABLE`, gives one new notice naming the second head, and no dequeue request is written
/// or sent at either head.
#[test]
fn a_second_head_of_an_unmergeable_entry_queued_by_hand_is_told_again_once() {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut w = World::new("qs", 4);
    let first = w.fork("b.txt", "b\n");
    w.queued(4, 1, "UNMERGEABLE");
    w.start();

    w.until("the notice of the first head", |w| {
        !unmergeable_notices(w, &first).is_empty()
    });

    // A second head of the same pull request, pushed to its branch at origin; the stand-in keeps
    // it in the queue with its entry UNMERGEABLE.
    let second = commit_in(&w.worktree, "c.txt", "c\n");
    assert_ne!(first, second);
    git(
        &w.origin,
        &[
            "fetch",
            "-q",
            &w.worktree.to_string_lossy(),
            &format!("+{}:refs/heads/{}", w.branch, w.branch),
        ],
    );
    w.until("the notice of the second head", |w| {
        !unmergeable_notices(w, &second).is_empty()
    });
    // More reads at the second head tell nothing new.
    let before = w.queue_reads();
    w.until("two queue reads after the second notice", |w| {
        w.queue_reads() >= before + 2
    });
    std::thread::sleep(TEN_INTERVALS);
    let entered = w.payloads("merge_queue_entered");
    let told_first = unmergeable_notices(&w, &first);
    let told_second = unmergeable_notices(&w, &second);
    let calls = w.dequeue_calls();
    let requested = w.payloads("queue_dequeue_requested");
    w.stop();
    let heads: Vec<&str> = entered.iter().filter_map(|e| e["head"].as_str()).collect();
    assert_eq!(heads, [first.as_str(), second.as_str()], "{entered:?}");
    assert!(calls.is_empty(), "dequeued with the switch off: {calls:#?}");
    assert!(requested.is_empty(), "{requested:?}");
    assert_eq!(
        told_first.len(),
        1,
        "one notice at the first head: {told_first:#?}"
    );
    assert_eq!(
        told_second.len(),
        1,
        "one notice at the second head: {told_second:#?}"
    );
}
