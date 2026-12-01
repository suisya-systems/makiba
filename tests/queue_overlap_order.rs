//! Issue 1195 (docs/design/queue-overlap.md section 3.2): when the queue overlap rule (Issue 573)
//! picks which of two conflicting pull requests goes first, it honours the person's recorded merge
//! order (Issue 338): a pull request that the order makes wait is not chosen ahead of the one it
//! waits for, and recording the order recomputes the readiness of the pull requests it names.
//!
//! - Two pull requests change the same line; B is told ready first, so the overlap rule alone holds
//!   A behind B. The order "B after A" is recorded: A is then told "can be queued" and B is held
//!   behind A, and both stay so.
//! - The same with an order after an Issue that A's run builds.
//! - The same through a chain of orders: A after B, B after C, where only A and C conflict: C is
//!   told ready and A is held behind C.
//!
//! The world is that of `tests/queue_overlap.rs`: `makibad` runs in this process on a state
//! database of its own, per test, with one project whose repository sits under a temporary
//! repositories folder with a local bare `origin`, and `review` code runs whose worktrees are their
//! own repositories (`run_repo::create`) and whose branches are at origin. `gh` is a stand-in
//! script (`MAKIBA_GH`) that answers from a folder per pull request: `OPEN` at the head of the
//! branch at origin, `CLEAN`, never in the merge queue; every CI read answers passed and finished.
//! No network. The tests run one at a time (one lock), since they share the process's environment.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prwatch;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);
/// Ten intervals of the PR watch (`MAKIBA_PRWATCH_INTERVAL_MS`).
const TEN_INTERVALS: Duration = Duration::from_millis(500);
const READY: &str = "can be queued";
const NO_LONGER: &str = "is no longer ready for the queue";
const SHARED: &str = "docs/shared.md";

const STAND_IN: &str = r#"#!/bin/sh
# gh pr view <n> --repo github.com/<o>/<r> --json ...: the pull request of the folder pr-<n> of the
# repository's folder. gh api graphql ... -f owner=<o> -f name=<r> -F number=<n>: the same in
# data.repository.pullRequest. gh api graphql ... -F n<i>=<n> ...: each in data.repository.p<i>.
# A pull request is OPEN at the head of its branch at origin (the files origin and branch), with
# the merge state of the file status, in the merge queue while the file queued exists, and MERGED
# with the merge commit of the file merged (and the head of the file merged-head) once it exists.
# gh api --paginate repos/<o>/<r>/...: the CI reads of a head, all passed and finished. Every call
# is logged whole, one line, in the repository's folder (calls).
all="$*"
repo=; num=; members=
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
        n[0-9]*=*) members="$members ${a}" ;;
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
body() {
  f="$dir/pr-$1"
  if [ ! -e "$f/origin" ]; then return 1; fi
  if [ -e "$f/merged" ]; then
    printf '{"number":%s,"state":"MERGED","mergedAt":"2026-11-27T00:00:00Z","mergedBy":{"login":"owner"},"headRefOid":"%s","mergeCommit":{"oid":"%s"},"title":"T","mergeable":"UNKNOWN","mergeStateStatus":"UNKNOWN","isDraft":false,"isInMergeQueue":false,"mergeQueueEntry":null,"timelineItems":{"nodes":[]}}' \
      "$1" "$(cat "$f/merged-head")" "$(cat "$f/merged")"
    return 0
  fi
  head=$(git --git-dir="$(cat "$f/origin")" rev-parse --verify "refs/heads/$(cat "$f/branch")") || return 1
  if [ -e "$f/queued" ]; then q=true; e='{"id":"MQE_1","state":"QUEUED","position":1}'; else q=false; e=null; fi
  printf '{"number":%s,"state":"OPEN","mergedAt":null,"mergedBy":null,"headRefOid":"%s","mergeCommit":null,"title":"T","mergeable":"MERGEABLE","mergeStateStatus":"%s","isDraft":false,"isInMergeQueue":%s,"mergeQueueEntry":%s,"timelineItems":{"nodes":[]}}' \
    "$1" "$head" "$(cat "$f/status")" "$q" "$e"
}
case "$all" in
  "api graphql"*)
    if [ -z "$num" ] && [ -n "$members" ]; then
      out=; sep=
      for m in $members; do
        key=${m%%=*}; n=${m#*=}
        b=$(body "$n") || b=null
        out="$out$sep\"p${key#n}\":$b"; sep=,
      done
      printf '{"data":{"repository":{%s}}}\n' "$out"
      exit 0
    fi
    b=$(body "$num") || { echo "not found" >&2; exit 1; }
    printf '{"data":{"repository":{"pullRequest":%s}}}\n' "$b" ;;
  "pr view"*)
    b=$(body "$num") || { echo "not found" >&2; exit 1; }
    printf '%s\n' "$b" ;;
  *check-runs*) echo '{"name":"ci","status":"completed","conclusion":"success"}' ;;
  */status*) ;;
  *actions/runs*) echo completed ;;
  *) echo "unexpected call: $all" >&2; exit 2 ;;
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
        }
        makibad::process_knowledge();
        HOME.set(root).unwrap();
    });
    HOME.get().unwrap().clone()
}

const GIT_CONFIG: &[&str] = &[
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
];

/// git in `dir`, which must succeed; its trimmed output.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(GIT_CONFIG)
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

/// The shared document: ten lines, `line <n>`, with line `n` replaced by `text` when given.
fn shared(changes: &[(usize, &str)]) -> String {
    (1..=10)
        .map(|n| {
            let line = changes
                .iter()
                .find(|(at, _)| *at == n)
                .map_or_else(|| format!("line {n}"), |(_, t)| (*t).to_string());
            format!("{line}\n")
        })
        .collect()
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

fn short(head: &str) -> &str {
    &head[..7]
}

/// One project, its repository and origin, and (once started) a makibad of its own.
struct World {
    state: PathBuf,
    /// The project's repository (`$MAKIBA_REPOS_DIR/<slug>`).
    repo: PathBuf,
    origin: PathBuf,
    slug: String,
    /// `o/<slug>`.
    name: String,
    secretary: String,
    stop: Arc<AtomicBool>,
    daemon: Option<JoinHandle<Result<(), String>>>,
}

impl World {
    /// The project `slug` with `main` at one commit (M0) holding the shared document.
    fn new(slug: &str) -> World {
        let home = init();
        let top = home.join("worlds").join(slug);
        std::fs::create_dir_all(&top).unwrap();
        let repo = home.join("repos").join(slug);
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        commit_in(&repo, SHARED, &shared(&[]));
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
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        World {
            state,
            repo,
            origin,
            slug: slug.to_string(),
            name: format!("o/{slug}"),
            secretary,
            stop: Arc::new(AtomicBool::new(false)),
            daemon: None,
        }
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.state.join("state.db")).unwrap()
    }

    /// The stand-in's folder of pull request `pr`.
    fn answers(&self, pr: i64) -> PathBuf {
        init()
            .join("answers")
            .join(self.name.replace('/', "_"))
            .join(format!("pr-{pr}"))
    }

    /// The run `<slug>-<name>` building the Issues `issues` of the project: its worktree from the
    /// project's `main` (M0), one commit writing the shared document with line `line` set to
    /// `text`, its branch pushed to origin, the run `review` with its code launch, and its pull
    /// request `pr` recorded at that head, read `CLEAN`. The task and the head.
    fn fork(
        &self,
        name: &str,
        pr: i64,
        line: usize,
        text: &str,
        issues: &[i64],
    ) -> (String, String) {
        let task = format!("{}-{name}", self.slug);
        let branch = format!("makiba/{task}");
        let worktree = init().join("workers").join(&self.slug).join(&task);
        let state = &self.state;
        makiba::daemon::run_repo::create(
            &self.repo,
            &makiba::daemon::run_repo::dir(&state.join("settings"), &task),
            &worktree,
            &branch,
            "main",
            &state.join("git-hooks"),
        )
        .unwrap();
        let head = commit_in(&worktree, SHARED, &shared(&[(line, text)]));
        git(
            &self.origin,
            &[
                "fetch",
                "-q",
                &worktree.to_string_lossy(),
                &format!("{branch}:refs/heads/{branch}"),
            ],
        );
        let w = self.writer();
        let run = w
            .upsert_run(&RunUpsert {
                task_id: &task,
                project_slug: &self.slug,
                status: Some("review"),
                branch: Some(&branch),
                ..Default::default()
            })
            .unwrap();
        let refs: Vec<String> = issues
            .iter()
            .map(|n| format!("{}#{n}", self.slug))
            .collect();
        w.conn()
            .execute(
                "UPDATE runs SET issue_refs = ?1 WHERE id = ?2",
                rusqlite::params![json!(refs).to_string(), run],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
                rusqlite::params![run, format!("{task}-s1"), worktree.to_string_lossy()],
            )
            .unwrap();
        // The project's repository at GitHub, so that an order after an Issue finds its project.
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?1 WHERE slug = ?2",
                rusqlite::params![format!("https://github.com/{}", self.name), self.slug],
            )
            .unwrap();
        let answers = self.answers(pr);
        std::fs::create_dir_all(&answers).unwrap();
        std::fs::write(
            answers.join("origin"),
            self.origin.to_string_lossy().as_bytes(),
        )
        .unwrap();
        std::fs::write(answers.join("branch"), &branch).unwrap();
        std::fs::write(answers.join("status"), "CLEAN").unwrap();
        prwatch::register(&w, "pr_opened", &task, &self.name, pr, &head).unwrap();
        (task, head)
    }

    /// The secretary records the person's order "`pr` merges only after `after`" (`after_pr` or
    /// `after_issue` and its number) through the door.
    fn order(&self, pr: i64, after: &str, number: i64) {
        let mut args = json!({"action": "order", "repo": self.name, "pr": pr,
                              "reason": "the person host-checked the other one first"});
        args[after] = json!(number);
        let answer = self
            .door()
            .handle(Some(&self.secretary), "merge", args, None, true)
            .expect("the order is recorded");
        assert_eq!(answer["status"], "recorded", "{answer}");
    }

    /// makibad started, once its first Resync is handled (`base_resynced`), so the door's writes
    /// cannot race its start writes (Issue 181).
    fn start(&mut self) {
        let (dir, flag) = (self.state.clone(), self.stop.clone());
        self.daemon = Some(std::thread::spawn(move || {
            makibad::run_until(&dir, &|| Box::new(Stub::new()), flag)
        }));
        let c = self.read();
        let until = Instant::now() + WAIT;
        while c
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'base_resynced'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            == 0
        {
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

    fn door(&self) -> Door {
        Door::new(self.writer(), Arc::new(Stub::new()), "fake".into())
    }

    /// The `queue_readiness` payloads of `head`, oldest first.
    fn readiness_of(&self, head: &str) -> Vec<Value> {
        let c = self.read();
        let mut q = c
            .prepare(
                "SELECT payload_json FROM events WHERE kind = 'queue_readiness'
                   AND json_extract(payload_json, '$.head_oid') = ?1 ORDER BY id",
            )
            .unwrap();
        q.query_map([head], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str(&p.unwrap()).unwrap_or(Value::Null))
            .collect()
    }

    /// The verdict of the newest `queue_readiness` of `head`.
    fn newest(&self, head: &str) -> Option<Value> {
        self.readiness_of(head).pop()
    }

    /// Whether the newest `queue_readiness` of `head` is `hold` naming exactly the pull request
    /// `pr` at `at`, out of the queue, conflicting in the shared document.
    fn held_by(&self, head: &str, task: &str, pr: i64, at: &str) -> bool {
        self.newest(head).is_some_and(|d| {
            d["verdict"] == "hold"
                && d["holds"]
                    == json!([{"pr": pr, "task": task, "head": at, "queued": false,
                               "files": [SHARED]}])
        })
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

    /// How many notices contain `part`.
    fn told(&self, part: &str) -> usize {
        self.notices().iter().filter(|n| n.contains(part)).count()
    }

    /// Wait until `done` holds, or panic with what makibad wrote.
    fn until(&self, what: &str, done: impl Fn(&World) -> bool) {
        let until = Instant::now() + WAIT;
        while !done(self) {
            assert!(
                Instant::now() < until,
                "{what} not seen after {WAIT:?}; queue_readiness: {:#?}; notices: {:#?}",
                self.all_readiness(),
                self.notices()
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn all_readiness(&self) -> Vec<String> {
        let c = self.read();
        let mut q = c
            .prepare("SELECT payload_json FROM events WHERE kind = 'queue_readiness' ORDER BY id")
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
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

/// The Issue's case, with the order given by `after` (`after_pr` 1, or `after_issue` 7, the Issue
/// A's run builds): B (PR 2) is told ready first and A (PR 1) is held behind it; once "B after A" is
/// recorded, A is told ready and B is held behind A, and both stay so.
fn an_order_puts_the_one_it_names_first(slug: &str, after: &str, number: i64) {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut w = World::new(slug);
    let (bee, hb) = w.fork("bee", 2, 3, "bee", &[]);
    w.start();
    let ready_b = format!("{}#2 at {} {READY}", w.name, short(&hb));
    w.until("PR 2 told ready", |w| w.told(&ready_b) > 0);
    let (a, ha) = w.fork("a", 1, 3, "a", &[7]);
    w.until("PR 1 held behind PR 2", |w| w.held_by(&ha, &bee, 2, &hb));

    w.order(2, after, number);
    let ready_a = format!("{}#1 at {} {READY}", w.name, short(&ha));
    w.until("PR 1 told ready", |w| w.told(&ready_a) > 0);
    w.until("PR 2 held behind PR 1", |w| w.held_by(&hb, &a, 1, &ha));
    let no_longer = format!("{}#2 at {} {NO_LONGER}", w.name, short(&hb));
    assert!(w.told(&no_longer) > 0, "{:#?}", w.notices());
    assert_eq!(
        w.newest(&hb).unwrap()["watched"],
        true,
        "{:?}",
        w.newest(&hb)
    );

    std::thread::sleep(TEN_INTERVALS);
    let (newest_a, newest_b) = (w.newest(&ha), w.newest(&hb));
    let (told_a, told_b) = (w.told(&ready_a), w.told(&ready_b));
    let held_b = w.held_by(&hb, &a, 1, &ha);
    w.stop();
    assert_eq!(
        newest_a.as_ref().map(|d| d["verdict"].clone()),
        Some(json!("ready")),
        "{newest_a:?}"
    );
    assert!(held_b, "{newest_b:?}");
    assert_eq!(told_a, 1, "{:#?}", w.notices());
    assert_eq!(told_b, 1, "{:#?}", w.notices());
}

/// The Issue's test: an order after a pull request.
#[test]
fn an_order_after_a_pull_request_lets_it_be_ready_and_holds_the_one_that_waits() {
    an_order_puts_the_one_it_names_first("qa", "after_pr", 1);
}

/// An order after an Issue names the pull request of the run that builds it.
#[test]
fn an_order_after_an_issue_lets_its_pull_request_be_ready_and_holds_the_one_that_waits() {
    an_order_puts_the_one_it_names_first("qi", "after_issue", 7);
}

/// A chain of orders: A (PR 1) after B (PR 2), B after C (PR 3); only A and C conflict. A is told
/// ready first and C is held behind it; once the orders are recorded, C is told ready and A is held
/// behind C, and B (no conflict) is not held.
#[test]
fn orders_through_another_pull_request_put_the_last_one_first() {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut w = World::new("qc");
    let (a, ha) = w.fork("a", 1, 3, "a", &[]);
    w.start();
    let ready_a = format!("{}#1 at {} {READY}", w.name, short(&ha));
    w.until("PR 1 told ready", |w| w.told(&ready_a) > 0);
    let (_bee, hb) = w.fork("bee", 2, 8, "bee", &[]);
    let ready_b = format!("{}#2 at {} {READY}", w.name, short(&hb));
    w.until("PR 2 told ready", |w| w.told(&ready_b) > 0);
    let (cee, hc) = w.fork("cee", 3, 3, "cee", &[]);
    w.until("PR 3 held behind PR 1", |w| w.held_by(&hc, &a, 1, &ha));

    w.order(1, "after_pr", 2);
    w.order(2, "after_pr", 3);
    let ready_c = format!("{}#3 at {} {READY}", w.name, short(&hc));
    w.until("PR 3 told ready", |w| w.told(&ready_c) > 0);
    w.until("PR 1 held behind PR 3", |w| w.held_by(&ha, &cee, 3, &hc));

    std::thread::sleep(TEN_INTERVALS);
    let held_a = w.held_by(&ha, &cee, 3, &hc);
    let (newest_b, newest_c) = (w.newest(&hb), w.newest(&hc));
    let told_c = w.told(&ready_c);
    w.stop();
    assert!(held_a, "{:?}", w.newest(&ha));
    assert_eq!(
        newest_c.as_ref().map(|d| d["verdict"].clone()),
        Some(json!("ready")),
        "{newest_c:?}"
    );
    assert_eq!(
        newest_b.as_ref().map(|d| d["verdict"].clone()),
        Some(json!("ready")),
        "{newest_b:?}"
    );
    assert_eq!(told_c, 1, "{:#?}", w.notices());
}
