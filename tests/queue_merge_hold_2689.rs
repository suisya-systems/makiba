//! Issue 2689: a pull request under a merge hold keeps no other one out of the queue.
//!
//! - Two pull requests change the same line. A is told ready first, so B is held behind it. A merge
//!   hold is then put on A, an ordinary one or one for the person's answer: B is told ready, and A,
//!   judged against B, is held behind it. The end of A's merge hold changes neither.
//! - Right after A's merge hold ends, before makibad judged A again, a merge request for A on its
//!   old readiness is refused; once A is judged again it is not refused for that.
//! - A hold set and lifted while no other pull request was told ready leaves A first.
//! - A recorded merge order "B after A" stays as it is: B is not told ready while A is held.
//!
//! The world is that of `tests/queue_overlap_order.rs`: `makibad` runs in this process on a state
//! database of its own, per test, with one project whose repository sits under a temporary
//! repositories folder with a local bare `origin`, and `review` code runs whose worktrees are their
//! own repositories and whose branches are at origin. `gh` is a stand-in script (`MAKIBA_GH`): each
//! pull request is `OPEN` at the head of its branch at origin, `CLEAN`, never in the merge queue;
//! every CI read answers passed and finished. No network. The tests run one at a time (one lock),
//! since they share the process's environment.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prwatch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, ErrorKind, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(60);
/// Ten intervals of the PR watch (`MAKIBA_PRWATCH_INTERVAL_MS`).
const TEN_INTERVALS: Duration = Duration::from_millis(500);
const SHARED: &str = "docs/shared.md";

const STAND_IN: &str = r#"#!/bin/sh
# gh pr view <n> --repo github.com/<o>/<r> --json ...: the pull request of the folder pr-<n> of the
# repository's folder. gh api graphql ... -f owner=<o> -f name=<r> -F number=<n>: the same in
# data.repository.pullRequest. gh api graphql ... -F n<i>=<n> ...: each in data.repository.p<i>.
# gh api --paginate repos/<o>/<r>/...: the CI reads of a head, all passed and finished.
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
  "api --paginate") ;;
  *) echo "unexpected call: $all" >&2; exit 2 ;;
esac
dir="$FAKE_GH_DIR/${repo%%/*}_${repo#*/}"
body() {
  f="$dir/pr-$1"
  if [ ! -e "$f/origin" ]; then return 1; fi
  head=$(git --git-dir="$(cat "$f/origin")" rev-parse --verify "refs/heads/$(cat "$f/branch")") || return 1
  printf '{"number":%s,"state":"OPEN","mergedAt":null,"mergedBy":null,"headRefOid":"%s","mergeCommit":null,"title":"T","mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","isDraft":false,"isInMergeQueue":false,"mergeQueueEntry":null,"timelineItems":{"nodes":[]}}' \
    "$1" "$head"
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

/// The folder the tests share, with the environment set once before any test starts a thread.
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

/// A commit in `dir` writing the shared document, ten lines, with `third` as its third line; its
/// id.
fn commit_shared(dir: &Path, third: &str) -> String {
    let text: String = (1..=10)
        .map(|n| match n {
            3 => format!("{third}\n"),
            _ => format!("line {n}\n"),
        })
        .collect();
    std::fs::create_dir_all(dir.join("docs")).unwrap();
    std::fs::write(dir.join(SHARED), text).unwrap();
    git(dir, &["add", SHARED]);
    git(dir, &["commit", "-q", "-m", &format!("write {third}")]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A pull request of the world: its number, task and head.
struct Pr {
    n: i64,
    task: String,
    head: String,
}

/// One project, its repository and origin, and (once started) a makibad of its own.
struct World {
    state: PathBuf,
    repo: PathBuf,
    origin: PathBuf,
    slug: String,
    /// `o/<slug>`.
    name: String,
    secretary: String,
    person: String,
    stop: Arc<AtomicBool>,
    daemon: Option<JoinHandle<Result<(), String>>>,
}

impl World {
    /// The project `slug` with `main` at one commit holding the shared document; no makibad yet.
    fn new(slug: &str) -> World {
        let home = init();
        let top = home.join("worlds").join(slug);
        std::fs::create_dir_all(&top).unwrap();
        let repo = home.join("repos").join(slug);
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        commit_shared(&repo, "line 3");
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
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        World {
            state,
            repo,
            origin,
            slug: slug.to_string(),
            name: format!("o/{slug}"),
            secretary,
            person,
            stop: Arc::new(AtomicBool::new(false)),
            daemon: None,
        }
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.state.join("state.db")).unwrap()
    }

    /// makibad started, once its first Resync is handled (`base_resynced`), so the door's writes
    /// cannot race its start writes (Issue 181).
    fn started(mut self) -> World {
        let (dir, flag) = (self.state.clone(), self.stop.clone());
        self.daemon = Some(std::thread::spawn(move || {
            makibad::run_until(&dir, &|| Box::new(Stub::new()), flag)
        }));
        self.until("makibad's first Resync", |w| {
            w.count("SELECT count(*) FROM events WHERE kind = 'base_resynced'") > 0
        });
        self
    }

    /// The run `<slug>-<name>`, `review`, with its worktree from the project's `main`, one commit
    /// writing `name` in the shared document's third line, its branch at origin, and its pull
    /// request `n` recorded at that head.
    fn fork(&self, name: &str, n: i64) -> Pr {
        let task = format!("{}-{name}", self.slug);
        let branch = format!("makiba/{task}");
        let worktree = init().join("workers").join(&self.slug).join(&task);
        makiba::daemon::run_repo::create(
            &self.repo,
            &makiba::daemon::run_repo::dir(&self.state.join("settings"), &task),
            &worktree,
            &branch,
            "main",
            &self.state.join("git-hooks"),
        )
        .unwrap();
        let head = commit_shared(&worktree, name);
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
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
                rusqlite::params![run, format!("{task}-s1"), worktree.to_string_lossy()],
            )
            .unwrap();
        let answers = init()
            .join("answers")
            .join(self.name.replace('/', "_"))
            .join(format!("pr-{n}"));
        std::fs::create_dir_all(&answers).unwrap();
        std::fs::write(answers.join("branch"), &branch).unwrap();
        std::fs::write(
            answers.join("origin"),
            self.origin.to_string_lossy().as_bytes(),
        )
        .unwrap();
        prwatch::register(&w, "pr_opened", &task, &self.name, n, &head).unwrap();
        Pr { n, task, head }
    }

    /// The door's answer to `verb` with `args` by the holder of `key`.
    fn door(&self, key: &str, verb: &str, args: Value) -> Result<Value, DoorError> {
        Door::new(self.writer(), Arc::new(Stub::new()), "fake".into()).handle(
            Some(key),
            verb,
            args,
            None,
            true,
        )
    }

    /// The secretary's `merge` with `action` on `pr`, and the arguments `more`, answered yes.
    fn merge(&self, pr: &Pr, action: &str, more: Value) -> Value {
        let mut args = json!({"action": action, "repo": self.name, "pr": pr.n});
        for (k, v) in more.as_object().unwrap() {
            args[k] = v.clone();
        }
        self.door(&self.secretary, "merge", args)
            .unwrap_or_else(|e| panic!("merge {action}: {e:?}"))
    }

    /// The secretary's merge request for `pr` at its head.
    fn request(&self, pr: &Pr) -> Result<Value, DoorError> {
        self.door(
            &self.secretary,
            "merge",
            json!({"repo": self.name, "pr": pr.n, "head": pr.head}),
        )
    }

    /// A `ready` record of `pr` at its head, as makibad writes one, for a world with no makibad.
    fn tell_ready(&self, pr: &Pr) {
        self.writer()
            .append_event(&NewEvent {
                kind: "queue_readiness",
                actor: Some("makibad"),
                payload: Some(&json!({"repo": self.name, "pr": pr.n, "head_oid": pr.head,
                                      "task_id": pr.task, "verdict": "ready"})),
                run_task_id: Some(&pr.task),
                ..Default::default()
            })
            .unwrap();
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

    /// The `queue_readiness` payloads of `pr` at its head, oldest first.
    fn readiness(&self, pr: &Pr) -> Vec<Value> {
        let c = self.read();
        let mut q = c
            .prepare(
                "SELECT payload_json FROM events WHERE kind = 'queue_readiness'
                   AND json_extract(payload_json, '$.head_oid') = ?1 ORDER BY id",
            )
            .unwrap();
        q.query_map([&pr.head], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str(&p.unwrap()).unwrap())
            .collect()
    }

    /// Whether the newest verdict of `pr` is `ready`.
    fn ready(&self, pr: &Pr) -> bool {
        self.readiness(pr)
            .last()
            .is_some_and(|d| d["verdict"] == "ready")
    }

    /// Whether the newest verdict of `pr` is `hold`, naming exactly `first`.
    fn behind(&self, pr: &Pr, first: &Pr) -> bool {
        self.readiness(pr).last().is_some_and(|d| {
            d["verdict"] == "hold"
                && d["holds"]
                    == json!([{"pr": first.n, "task": first.task, "head": first.head,
                               "queued": false, "files": [SHARED]}])
        })
    }

    /// Wait until `done` holds, or panic with the readiness makibad wrote.
    fn until(&self, what: &str, done: impl Fn(&World) -> bool) {
        let until = Instant::now() + WAIT;
        while !done(self) {
            assert!(
                Instant::now() < until,
                "{what} not seen after {WAIT:?}; queue_readiness: {:#?}",
                self.all_readiness()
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
}

impl Drop for World {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(d) = self.daemon.take() {
            let _ = d.join();
        }
    }
}

/// A (PR 1) told ready, then B (PR 2), which conflicts with it, held behind it.
fn a_before_b(w: &World) -> (Pr, Pr) {
    let a = w.fork("a", 1);
    w.until("PR 1 told ready", |w| w.ready(&a));
    let b = w.fork("b", 2);
    w.until("PR 2 held behind PR 1", |w| w.behind(&b, &a));
    (a, b)
}

/// The Issue's case: A gets a merge hold with the arguments `hold`, then `end` ends it.
fn a_held_one_lets_the_other_go(slug: &str, hold: Value, end: impl Fn(&World, &Pr, &Value)) {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let w = World::new(slug).started();
    let (a, b) = a_before_b(&w);

    let held = w.merge(&a, "hold", hold);
    assert_eq!(held["status"], "held", "{held}");
    w.until("PR 2 told ready", |w| w.ready(&b));
    w.until("PR 1 held behind PR 2", |w| w.behind(&a, &b));

    end(&w, &a, &held);
    std::thread::sleep(TEN_INTERVALS);
    assert!(w.ready(&b), "PR 2 stays ready: {:#?}", w.readiness(&b));
    assert!(
        w.behind(&a, &b),
        "PR 1 stays behind PR 2: {:#?}",
        w.readiness(&a)
    );
}

#[test]
fn a_pull_request_under_an_ordinary_hold_keeps_no_other_one_out() {
    a_held_one_lets_the_other_go(
        "mo",
        json!({"reason": "another one has to land first"}),
        |w, a, _| {
            let lifted = w.merge(a, "lift", json!({}));
            assert_eq!(lifted["status"], "lifted", "{lifted}");
        },
    );
}

#[test]
fn a_pull_request_held_for_the_person_keeps_no_other_one_out() {
    a_held_one_lets_the_other_go(
        "mp",
        json!({"for_person": true, "reason": "Land PR 1 once you have checked it?",
               "background": "The pull request is ready.",
               "if_yes": "makibad asks for its merge.", "if_no": "It stays held.",
               "recommend": "Yes.", "why": "The check passed."}),
        |w, _, held| {
            w.door(
                &w.person,
                "answer",
                json!({"id": held["pending_id"], "answer": "yes"}),
            )
            .unwrap();
        },
    );
}

/// No makibad runs, so nothing judges A again between the end of its hold and the request.
#[test]
fn a_request_right_after_the_hold_does_not_go_on_the_old_readiness() {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let w = World::new("mq");
    let (a, b) = (w.fork("a", 1), w.fork("b", 2));
    let unready = "SELECT count(*) FROM events WHERE kind = 'merge_request_unready'
                     AND json_extract(payload_json, '$.pr') = 1";
    w.tell_ready(&a);
    w.merge(&a, "hold", json!({"reason": "wait a moment"}));
    w.tell_ready(&b);
    w.merge(&a, "lift", json!({}));

    let refused = w.request(&a).expect_err("A is not judged against B yet");
    assert_eq!(refused.kind, ErrorKind::Conflict, "{refused:?}");
    assert_eq!(w.count(unready), 1, "{refused:?}");

    // Judged again and told ready, it goes on to the gate, whatever that answers.
    w.tell_ready(&a);
    let answer = w.request(&a);
    assert_eq!(w.count(unready), 1, "{answer:?}");
}

/// A hold during which nothing else was told ready changes no order.
#[test]
fn a_hold_that_ended_before_the_other_was_ready_leaves_the_first_first() {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let w = World::new("mf").started();
    let a = w.fork("a", 1);
    w.until("PR 1 told ready", |w| w.ready(&a));
    w.merge(&a, "hold", json!({"reason": "wait a moment"}));
    w.merge(&a, "lift", json!({}));
    let b = w.fork("b", 2);
    w.until("PR 2 held behind PR 1", |w| w.behind(&b, &a));
    std::thread::sleep(TEN_INTERVALS);
    assert!(w.ready(&a), "{:#?}", w.readiness(&a));
    assert!(w.behind(&b, &a), "{:#?}", w.readiness(&b));
}

/// The person's merge order still decides: B, which waits for A, is not told ready while A is held.
#[test]
fn a_recorded_order_after_a_held_one_stays_as_it_is() {
    let _one = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let w = World::new("mr").started();
    let (a, b) = a_before_b(&w);
    w.merge(
        &b,
        "order",
        json!({"after_pr": 1, "reason": "the first one comes first"}),
    );
    w.merge(&a, "hold", json!({"reason": "wait a moment"}));
    std::thread::sleep(TEN_INTERVALS);
    assert!(w.ready(&a), "{:#?}", w.readiness(&a));
    assert!(w.behind(&b, &a), "{:#?}", w.readiness(&b));
}
